//! GENERATED FILE - do not edit by hand.
//!
//! Regenerate with `python3 pi-rust/scripts/parity/generate_model_catalog.py`
//! (add `--check` to fail instead of rewriting when the module is stale).
//! Source of truth: `packages/ai/src/providers/data/*.json`, the same files
//! the TypeScript build loads, plus the per-provider metadata in
//! `packages/ai/src/providers/*.ts`.
//!
//! One `const` per upstream provider, consumed by
//! [`crate::providers::registry`]. Every row is a `ModelSpec`; a row whose
//! wire family differs from the provider default carries
//! `.with_api(Api::...)`, which is how the six multi-api providers
//! (cloudflare-ai-gateway, fireworks, github-copilot, opencode, opencode-go,
//! openrouter) route each model to its own family.
//!
//! Provider ids are transcribed 1:1 from upstream, so `--provider openai`
//! names the same Responses catalogue here as it does in TypeScript. The only
//! deliberate departure is `SUPPLEMENTAL` in the generator: a handful of
//! port-only mirror rows appended to `deepseek`.
//!
//! Model count: 1614 across 41 providers.

use pi_protocol::{Api, ThinkingLevel};

use super::registry::{ModelSpec, Pricing};

/// `generatedAt` of the upstream model data this module was generated from
/// (Unix ms): upstream's `getBuiltinModelDataGeneratedAt()`.
pub(crate) const GENERATED_AT_MS: i64 = 1792090855287;

pub(crate) const AMAZON_BEDROCK_MODELS: &[ModelSpec] = &[
    ModelSpec::new("amazon.nova-2-lite-v1:0", "Nova 2 Lite")
        .with_limits(1000000, 65535)
        .with_pricing(Pricing::micro_usd(330000, 2750000, 82500, 330000))
        .with_reasoning(true)
        .with_input_image(true),
    ModelSpec::new("amazon.nova-lite-v1:0", "Nova Lite")
        .with_limits(300000, 10000)
        .with_pricing(Pricing::micro_usd(60000, 240000, 15000, 60000))
        .with_reasoning(false)
        .with_input_image(true),
    ModelSpec::new("amazon.nova-micro-v1:0", "Nova Micro")
        .with_limits(128000, 10000)
        .with_pricing(Pricing::micro_usd(35000, 140000, 8750, 35000))
        .with_reasoning(false)
        .with_input_image(false),
    ModelSpec::new("amazon.nova-pro-v1:0", "Nova Pro")
        .with_limits(300000, 10000)
        .with_pricing(Pricing::micro_usd(800000, 3200000, 200000, 800000))
        .with_reasoning(false)
        .with_input_image(true),
    ModelSpec::new("anthropic.claude-fable-5", "Claude Fable 5")
        .with_limits(1000000, 128000)
        .with_pricing(Pricing::micro_usd(10000000, 50000000, 1000000, 12500000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, None),
            (ThinkingLevel::Xhigh, Some("xhigh")),
            (ThinkingLevel::Max, Some("max")),
        ]),
    ModelSpec::new("anthropic.claude-fable-5-1", "Claude Fable 5.1")
        .with_limits(1000000, 128000)
        .with_pricing(Pricing::micro_usd(10000000, 50000000, 250000, 12500000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, None),
            (ThinkingLevel::Xhigh, Some("xhigh")),
            (ThinkingLevel::Max, Some("max")),
        ]),
    ModelSpec::new(
        "anthropic.claude-haiku-4-5-20251001-v1:0",
        "Claude Haiku 4.5",
    )
    .with_limits(200000, 64000)
    .with_pricing(Pricing::micro_usd(1000000, 5000000, 100000, 1250000))
    .with_reasoning(true)
    .with_input_image(true)
    .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("anthropic.claude-haiku-5-5", "Claude Haiku 5.5")
        .with_limits(1000000, 128000)
        .with_pricing(Pricing::micro_usd(100000, 500000, 10000, 125000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Xhigh, Some("xhigh")),
            (ThinkingLevel::Max, Some("max")),
        ]),
    ModelSpec::new("anthropic.claude-opus-4-1-20250805-v1:0", "Claude Opus 4.1")
        .with_limits(200000, 32000)
        .with_pricing(Pricing::micro_usd(15000000, 75000000, 1500000, 18750000))
        .with_reasoning(true)
        .with_input_image(true),
    ModelSpec::new("anthropic.claude-opus-4-5-20251101-v1:0", "Claude Opus 4.5")
        .with_limits(200000, 64000)
        .with_pricing(Pricing::micro_usd(5000000, 25000000, 500000, 6250000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("anthropic.claude-opus-4-6-v1", "Claude Opus 4.6")
        .with_limits(1000000, 128000)
        .with_pricing(Pricing::micro_usd(5500000, 27500000, 550000, 6875000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[(ThinkingLevel::Max, Some("max"))])
        .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("anthropic.claude-opus-4-7", "Claude Opus 4.7")
        .with_limits(1000000, 128000)
        .with_pricing(Pricing::micro_usd(5000000, 25000000, 500000, 6250000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Xhigh, Some("xhigh")),
            (ThinkingLevel::Max, Some("max")),
        ]),
    ModelSpec::new("anthropic.claude-opus-4-8", "Claude Opus 4.8")
        .with_limits(1000000, 128000)
        .with_pricing(Pricing::micro_usd(5000000, 25000000, 500000, 6250000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Xhigh, Some("xhigh")),
            (ThinkingLevel::Max, Some("max")),
        ]),
    ModelSpec::new("anthropic.claude-opus-5-5", "Claude Opus 5.5")
        .with_limits(1000000, 128000)
        .with_pricing(Pricing::micro_usd(4000000, 20000000, 200000, 5000000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Xhigh, Some("xhigh")),
            (ThinkingLevel::Max, Some("max")),
        ]),
    ModelSpec::new(
        "anthropic.claude-sonnet-4-5-20250929-v1:0",
        "Claude Sonnet 4.5",
    )
    .with_limits(200000, 64000)
    .with_pricing(Pricing::micro_usd(3000000, 15000000, 300000, 3750000))
    .with_reasoning(true)
    .with_input_image(true)
    .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("anthropic.claude-sonnet-4-6", "Claude Sonnet 4.6")
        .with_limits(1000000, 128000)
        .with_pricing(Pricing::micro_usd(3300000, 16500000, 330000, 4125000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[(ThinkingLevel::Max, Some("max"))])
        .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("anthropic.claude-sonnet-5", "Claude Sonnet 5")
        .with_limits(1000000, 128000)
        .with_pricing(Pricing::micro_usd(2000000, 10000000, 200000, 2500000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Xhigh, Some("xhigh")),
            (ThinkingLevel::Max, Some("max")),
        ]),
    ModelSpec::new("anthropic.claude-sonnet-5-5", "Claude Sonnet 5.5")
        .with_limits(1000000, 128000)
        .with_pricing(Pricing::micro_usd(2000000, 10000000, 100000, 2500000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Xhigh, Some("xhigh")),
            (ThinkingLevel::Max, Some("max")),
        ]),
    ModelSpec::new("apac.amazon.nova-lite-v1:0", "Nova Lite (APAC)")
        .with_limits(300000, 10000)
        .with_pricing(Pricing::micro_usd(63000, 252000, 15750, 63000))
        .with_reasoning(false)
        .with_input_image(true),
    ModelSpec::new("apac.amazon.nova-micro-v1:0", "Nova Micro (APAC)")
        .with_limits(128000, 10000)
        .with_pricing(Pricing::micro_usd(37000, 148000, 9250, 37000))
        .with_reasoning(false)
        .with_input_image(false),
    ModelSpec::new("apac.amazon.nova-pro-v1:0", "Nova Pro (APAC)")
        .with_limits(300000, 10000)
        .with_pricing(Pricing::micro_usd(840000, 3360000, 210000, 840000))
        .with_reasoning(false)
        .with_input_image(true),
    ModelSpec::new(
        "apac.anthropic.claude-sonnet-4-20250514-v1:0",
        "Claude Sonnet 4 (APAC)",
    )
    .with_limits(200000, 64000)
    .with_pricing(Pricing::micro_usd(3000000, 15000000, 300000, 3750000))
    .with_reasoning(true)
    .with_input_image(true),
    ModelSpec::new(
        "au.anthropic.claude-haiku-4-5-20251001-v1:0",
        "Claude Haiku 4.5 (AU)",
    )
    .with_limits(200000, 64000)
    .with_pricing(Pricing::micro_usd(1100000, 5500000, 110000, 1375000))
    .with_reasoning(true)
    .with_input_image(true)
    .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("au.anthropic.claude-haiku-5-5", "Claude Haiku 5.5 (AU)")
        .with_limits(1000000, 128000)
        .with_pricing(Pricing::micro_usd(110000, 550000, 11000, 137500))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Xhigh, Some("xhigh")),
            (ThinkingLevel::Max, Some("max")),
        ]),
    ModelSpec::new(
        "au.anthropic.claude-opus-4-6-v1",
        "AU Anthropic Claude Opus 4.6",
    )
    .with_limits(1000000, 128000)
    .with_pricing(Pricing::micro_usd(5500000, 27500000, 550000, 6875000))
    .with_reasoning(true)
    .with_input_image(true)
    .with_thinking_level_map(&[(ThinkingLevel::Max, Some("max"))])
    .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("au.anthropic.claude-opus-4-7", "Claude Opus 4.7 (AU)")
        .with_limits(1000000, 128000)
        .with_pricing(Pricing::micro_usd(5500000, 27500000, 550000, 6875000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Xhigh, Some("xhigh")),
            (ThinkingLevel::Max, Some("max")),
        ]),
    ModelSpec::new("au.anthropic.claude-opus-4-8", "Claude Opus 4.8 (AU)")
        .with_limits(1000000, 128000)
        .with_pricing(Pricing::micro_usd(5500000, 27500000, 550000, 6875000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Xhigh, Some("xhigh")),
            (ThinkingLevel::Max, Some("max")),
        ]),
    ModelSpec::new("au.anthropic.claude-opus-5", "Claude Opus 5 (AU)")
        .with_limits(1000000, 128000)
        .with_pricing(Pricing::micro_usd(5500000, 27500000, 550000, 6875000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Xhigh, Some("xhigh")),
            (ThinkingLevel::Max, Some("max")),
        ]),
    ModelSpec::new("au.anthropic.claude-opus-5-5", "Claude Opus 5.5 (AU)")
        .with_limits(1000000, 128000)
        .with_pricing(Pricing::micro_usd(4400000, 22000000, 220000, 5500000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Xhigh, Some("xhigh")),
            (ThinkingLevel::Max, Some("max")),
        ]),
    ModelSpec::new(
        "au.anthropic.claude-sonnet-4-5-20250929-v1:0",
        "Claude Sonnet 4.5 (AU)",
    )
    .with_limits(200000, 64000)
    .with_pricing(Pricing::micro_usd(3300000, 16500000, 330000, 4125000))
    .with_reasoning(true)
    .with_input_image(true)
    .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new(
        "au.anthropic.claude-sonnet-4-6",
        "AU Anthropic Claude Sonnet 4.6",
    )
    .with_limits(1000000, 128000)
    .with_pricing(Pricing::micro_usd(3300000, 16500000, 330000, 4125000))
    .with_reasoning(true)
    .with_input_image(true)
    .with_thinking_level_map(&[(ThinkingLevel::Max, Some("max"))])
    .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("au.anthropic.claude-sonnet-5", "Claude Sonnet 5 (AU)")
        .with_limits(1000000, 128000)
        .with_pricing(Pricing::micro_usd(2200000, 11000000, 220000, 2750000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Xhigh, Some("xhigh")),
            (ThinkingLevel::Max, Some("max")),
        ]),
    ModelSpec::new("ca.amazon.nova-lite-v1:0", "Nova Lite (CA)")
        .with_limits(300000, 10000)
        .with_pricing(Pricing::micro_usd(64000, 256000, 16000, 64000))
        .with_reasoning(false)
        .with_input_image(true),
    ModelSpec::new("deepseek.v3-v1:0", "DeepSeek-V3.1")
        .with_limits(163840, 81920)
        .with_pricing(Pricing::micro_usd(580000, 1680000, 0, 0))
        .with_reasoning(true)
        .with_input_image(false)
        .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("deepseek.v3.2", "DeepSeek V3.2")
        .with_limits(163840, 81920)
        .with_pricing(Pricing::micro_usd(620000, 1850000, 0, 0))
        .with_reasoning(true)
        .with_input_image(false)
        .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("eu.amazon.nova-2-lite-v1:0", "Nova 2 Lite (EU)")
        .with_limits(1000000, 65535)
        .with_pricing(Pricing::micro_usd(374000, 3157000, 93500, 374000))
        .with_reasoning(true)
        .with_input_image(true),
    ModelSpec::new("eu.amazon.nova-lite-v1:0", "Nova Lite (EU)")
        .with_limits(300000, 10000)
        .with_pricing(Pricing::micro_usd(69000, 276000, 17250, 69000))
        .with_reasoning(false)
        .with_input_image(true),
    ModelSpec::new("eu.amazon.nova-micro-v1:0", "Nova Micro (EU)")
        .with_limits(128000, 10000)
        .with_pricing(Pricing::micro_usd(40000, 160000, 10000, 40000))
        .with_reasoning(false)
        .with_input_image(false),
    ModelSpec::new("eu.amazon.nova-pro-v1:0", "Nova Pro (EU)")
        .with_limits(300000, 10000)
        .with_pricing(Pricing::micro_usd(920000, 3680000, 230000, 920000))
        .with_reasoning(false)
        .with_input_image(true),
    ModelSpec::new("eu.anthropic.claude-fable-5", "Claude Fable 5 (EU)")
        .with_limits(1000000, 128000)
        .with_pricing(Pricing::micro_usd(11000000, 55000000, 1100000, 13750000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, None),
            (ThinkingLevel::Xhigh, Some("xhigh")),
            (ThinkingLevel::Max, Some("max")),
        ]),
    ModelSpec::new(
        "eu.anthropic.claude-haiku-4-5-20251001-v1:0",
        "Claude Haiku 4.5 (EU)",
    )
    .with_limits(200000, 64000)
    .with_pricing(Pricing::micro_usd(1100000, 5500000, 110000, 1375000))
    .with_reasoning(true)
    .with_input_image(true)
    .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("eu.anthropic.claude-haiku-5-5", "Claude Haiku 5.5 (EU)")
        .with_limits(1000000, 128000)
        .with_pricing(Pricing::micro_usd(110000, 550000, 11000, 137500))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Xhigh, Some("xhigh")),
            (ThinkingLevel::Max, Some("max")),
        ]),
    ModelSpec::new(
        "eu.anthropic.claude-opus-4-5-20251101-v1:0",
        "Claude Opus 4.5 (EU)",
    )
    .with_limits(200000, 64000)
    .with_pricing(Pricing::micro_usd(5500000, 27500000, 550000, 6875000))
    .with_reasoning(true)
    .with_input_image(true)
    .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("eu.anthropic.claude-opus-4-6-v1", "Claude Opus 4.6 (EU)")
        .with_limits(1000000, 128000)
        .with_pricing(Pricing::micro_usd(5500000, 27500000, 550000, 6875000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[(ThinkingLevel::Max, Some("max"))])
        .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("eu.anthropic.claude-opus-4-7", "Claude Opus 4.7 (EU)")
        .with_limits(1000000, 128000)
        .with_pricing(Pricing::micro_usd(5500000, 27500000, 550000, 6875000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Xhigh, Some("xhigh")),
            (ThinkingLevel::Max, Some("max")),
        ]),
    ModelSpec::new("eu.anthropic.claude-opus-4-8", "Claude Opus 4.8 (EU)")
        .with_limits(1000000, 128000)
        .with_pricing(Pricing::micro_usd(5500000, 27500000, 550000, 6875000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Xhigh, Some("xhigh")),
            (ThinkingLevel::Max, Some("max")),
        ]),
    ModelSpec::new("eu.anthropic.claude-opus-5", "Claude Opus 5 (EU)")
        .with_limits(1000000, 128000)
        .with_pricing(Pricing::micro_usd(5500000, 27500000, 550000, 6875000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Xhigh, Some("xhigh")),
            (ThinkingLevel::Max, Some("max")),
        ]),
    ModelSpec::new("eu.anthropic.claude-opus-5-5", "Claude Opus 5.5 (EU)")
        .with_limits(1000000, 128000)
        .with_pricing(Pricing::micro_usd(4400000, 22000000, 220000, 5500000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Xhigh, Some("xhigh")),
            (ThinkingLevel::Max, Some("max")),
        ]),
    ModelSpec::new(
        "eu.anthropic.claude-sonnet-4-20250514-v1:0",
        "Claude Sonnet 4 (EU)",
    )
    .with_limits(200000, 64000)
    .with_pricing(Pricing::micro_usd(3000000, 15000000, 300000, 3750000))
    .with_reasoning(true)
    .with_input_image(true),
    ModelSpec::new(
        "eu.anthropic.claude-sonnet-4-5-20250929-v1:0",
        "Claude Sonnet 4.5 (EU)",
    )
    .with_limits(200000, 64000)
    .with_pricing(Pricing::micro_usd(3300000, 16500000, 330000, 4125000))
    .with_reasoning(true)
    .with_input_image(true)
    .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("eu.anthropic.claude-sonnet-4-6", "Claude Sonnet 4.6 (EU)")
        .with_limits(1000000, 128000)
        .with_pricing(Pricing::micro_usd(3300000, 16500000, 330000, 4125000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[(ThinkingLevel::Max, Some("max"))])
        .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("eu.anthropic.claude-sonnet-5", "Claude Sonnet 5 (EU)")
        .with_limits(1000000, 128000)
        .with_pricing(Pricing::micro_usd(2200000, 11000000, 220000, 2750000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Xhigh, Some("xhigh")),
            (ThinkingLevel::Max, Some("max")),
        ]),
    ModelSpec::new("eu.anthropic.claude-sonnet-5-5", "Claude Sonnet 5.5 (EU)")
        .with_limits(1000000, 128000)
        .with_pricing(Pricing::micro_usd(2200000, 11000000, 110000, 2750000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Xhigh, Some("xhigh")),
            (ThinkingLevel::Max, Some("max")),
        ]),
    ModelSpec::new(
        "eu.mistral.pixtral-large-2502-v1:0",
        "Pixtral Large (25.02) (EU)",
    )
    .with_limits(128000, 8192)
    .with_pricing(Pricing::micro_usd(2000000, 6000000, 0, 0))
    .with_reasoning(false)
    .with_input_image(true),
    ModelSpec::new("global.amazon.nova-2-lite-v1:0", "Nova 2 Lite (Global)")
        .with_limits(1000000, 65535)
        .with_pricing(Pricing::micro_usd(300000, 2500000, 75000, 300000))
        .with_reasoning(true)
        .with_input_image(true),
    ModelSpec::new("global.anthropic.claude-fable-5", "Claude Fable 5 (Global)")
        .with_limits(1000000, 128000)
        .with_pricing(Pricing::micro_usd(10000000, 50000000, 1000000, 12500000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, None),
            (ThinkingLevel::Xhigh, Some("xhigh")),
            (ThinkingLevel::Max, Some("max")),
        ]),
    ModelSpec::new(
        "global.anthropic.claude-fable-5-1",
        "Claude Fable 5.1 (Global)",
    )
    .with_limits(1000000, 128000)
    .with_pricing(Pricing::micro_usd(10000000, 50000000, 250000, 12500000))
    .with_reasoning(true)
    .with_input_image(true)
    .with_thinking_level_map(&[
        (ThinkingLevel::Off, None),
        (ThinkingLevel::Xhigh, Some("xhigh")),
        (ThinkingLevel::Max, Some("max")),
    ]),
    ModelSpec::new(
        "global.anthropic.claude-haiku-4-5-20251001-v1:0",
        "Claude Haiku 4.5 (Global)",
    )
    .with_limits(200000, 64000)
    .with_pricing(Pricing::micro_usd(1000000, 5000000, 100000, 1250000))
    .with_reasoning(true)
    .with_input_image(true)
    .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new(
        "global.anthropic.claude-haiku-5-5",
        "Claude Haiku 5.5 (Global)",
    )
    .with_limits(1000000, 128000)
    .with_pricing(Pricing::micro_usd(100000, 500000, 10000, 125000))
    .with_reasoning(true)
    .with_input_image(true)
    .with_thinking_level_map(&[
        (ThinkingLevel::Xhigh, Some("xhigh")),
        (ThinkingLevel::Max, Some("max")),
    ]),
    ModelSpec::new(
        "global.anthropic.claude-opus-4-5-20251101-v1:0",
        "Claude Opus 4.5 (Global)",
    )
    .with_limits(200000, 64000)
    .with_pricing(Pricing::micro_usd(5000000, 25000000, 500000, 6250000))
    .with_reasoning(true)
    .with_input_image(true)
    .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new(
        "global.anthropic.claude-opus-4-6-v1",
        "Claude Opus 4.6 (Global)",
    )
    .with_limits(1000000, 128000)
    .with_pricing(Pricing::micro_usd(5000000, 25000000, 500000, 6250000))
    .with_reasoning(true)
    .with_input_image(true)
    .with_thinking_level_map(&[(ThinkingLevel::Max, Some("max"))])
    .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new(
        "global.anthropic.claude-opus-4-7",
        "Claude Opus 4.7 (Global)",
    )
    .with_limits(1000000, 128000)
    .with_pricing(Pricing::micro_usd(5000000, 25000000, 500000, 6250000))
    .with_reasoning(true)
    .with_input_image(true)
    .with_thinking_level_map(&[
        (ThinkingLevel::Xhigh, Some("xhigh")),
        (ThinkingLevel::Max, Some("max")),
    ]),
    ModelSpec::new(
        "global.anthropic.claude-opus-4-8",
        "Claude Opus 4.8 (Global)",
    )
    .with_limits(1000000, 128000)
    .with_pricing(Pricing::micro_usd(5000000, 25000000, 500000, 6250000))
    .with_reasoning(true)
    .with_input_image(true)
    .with_thinking_level_map(&[
        (ThinkingLevel::Xhigh, Some("xhigh")),
        (ThinkingLevel::Max, Some("max")),
    ]),
    ModelSpec::new("global.anthropic.claude-opus-5", "Claude Opus 5 (Global)")
        .with_limits(1000000, 128000)
        .with_pricing(Pricing::micro_usd(5000000, 25000000, 500000, 6250000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Xhigh, Some("xhigh")),
            (ThinkingLevel::Max, Some("max")),
        ]),
    ModelSpec::new(
        "global.anthropic.claude-opus-5-5",
        "Claude Opus 5.5 (Global)",
    )
    .with_limits(1000000, 128000)
    .with_pricing(Pricing::micro_usd(4000000, 20000000, 200000, 5000000))
    .with_reasoning(true)
    .with_input_image(true)
    .with_thinking_level_map(&[
        (ThinkingLevel::Xhigh, Some("xhigh")),
        (ThinkingLevel::Max, Some("max")),
    ]),
    ModelSpec::new(
        "global.anthropic.claude-sonnet-4-20250514-v1:0",
        "Claude Sonnet 4 (Global)",
    )
    .with_limits(200000, 64000)
    .with_pricing(Pricing::micro_usd(3000000, 15000000, 300000, 3750000))
    .with_reasoning(true)
    .with_input_image(true),
    ModelSpec::new(
        "global.anthropic.claude-sonnet-4-5-20250929-v1:0",
        "Claude Sonnet 4.5 (Global)",
    )
    .with_limits(200000, 64000)
    .with_pricing(Pricing::micro_usd(3000000, 15000000, 300000, 3750000))
    .with_reasoning(true)
    .with_input_image(true)
    .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new(
        "global.anthropic.claude-sonnet-4-6",
        "Claude Sonnet 4.6 (Global)",
    )
    .with_limits(1000000, 128000)
    .with_pricing(Pricing::micro_usd(3000000, 15000000, 300000, 3750000))
    .with_reasoning(true)
    .with_input_image(true)
    .with_thinking_level_map(&[(ThinkingLevel::Max, Some("max"))])
    .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new(
        "global.anthropic.claude-sonnet-5",
        "Claude Sonnet 5 (Global)",
    )
    .with_limits(1000000, 128000)
    .with_pricing(Pricing::micro_usd(2000000, 10000000, 200000, 2500000))
    .with_reasoning(true)
    .with_input_image(true)
    .with_thinking_level_map(&[
        (ThinkingLevel::Xhigh, Some("xhigh")),
        (ThinkingLevel::Max, Some("max")),
    ]),
    ModelSpec::new(
        "global.anthropic.claude-sonnet-5-5",
        "Claude Sonnet 5.5 (Global)",
    )
    .with_limits(1000000, 128000)
    .with_pricing(Pricing::micro_usd(2000000, 10000000, 100000, 2500000))
    .with_reasoning(true)
    .with_input_image(true)
    .with_thinking_level_map(&[
        (ThinkingLevel::Xhigh, Some("xhigh")),
        (ThinkingLevel::Max, Some("max")),
    ]),
    ModelSpec::new("global.moonshotai.kimi-k3", "Kimi K3 (Global)")
        .with_limits(1048576, 128000)
        .with_pricing(Pricing::micro_usd(3000000, 15000000, 300000, 3750000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("global.openai.gpt-5.6-luna", "GPT-5.6 Luna (Global)")
        .with_limits(1050000, 128000)
        .with_pricing(Pricing::micro_usd(200000, 1200000, 20000, 250000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh"))])
        .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("global.openai.gpt-5.6-sol", "GPT-5.6 Sol (Global)")
        .with_limits(1050000, 128000)
        .with_pricing(Pricing::micro_usd(4000000, 20000000, 400000, 5000000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh"))]),
    ModelSpec::new("global.openai.gpt-5.6-terra", "GPT-5.6 Terra (Global)")
        .with_limits(1050000, 128000)
        .with_pricing(Pricing::micro_usd(2000000, 12000000, 200000, 2500000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh"))]),
    ModelSpec::new("global.openai.gpt-6-astra", "GPT-6 Astra (Global)")
        .with_limits(1050000, 128000)
        .with_pricing(Pricing::micro_usd(10000000, 50000000, 1000000, 12500000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh"))])
        .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("global.openai.gpt-6-luna", "GPT-6 Luna (Global)")
        .with_limits(1050000, 128000)
        .with_pricing(Pricing::micro_usd(100000, 500000, 10000, 125000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh"))])
        .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("global.openai.gpt-6-sol", "GPT-6 Sol (Global)")
        .with_limits(1050000, 128000)
        .with_pricing(Pricing::micro_usd(2000000, 10000000, 200000, 2500000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh"))])
        .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("global.openai.gpt-6.1-sol", "GPT-6.1 Sol (Global)")
        .with_limits(1050000, 128000)
        .with_pricing(Pricing::micro_usd(2000000, 10000000, 100000, 2500000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh"))])
        .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("global.xai.grok-4.6", "Grok 4.6 (Global)")
        .with_limits(500000, 500000)
        .with_pricing(Pricing::micro_usd(2000000, 6000000, 500000, 0))
        .with_reasoning(true)
        .with_input_image(true),
    ModelSpec::new("global.xai.grok-4.7", "Grok 4.7 (Global)")
        .with_limits(500000, 500000)
        .with_pricing(Pricing::micro_usd(2000000, 6000000, 500000, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("global.zai.glm-5.3", "GLM-5.3 (Global)")
        .with_limits(1000000, 128000)
        .with_pricing(Pricing::micro_usd(1680000, 5280000, 312000, 2100000))
        .with_reasoning(true)
        .with_input_image(false)
        .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("google.gemma-4-26b-a4b", "Gemma 4 26B A4B IT")
        .with_limits(262144, 32768)
        .with_pricing(Pricing::micro_usd(130000, 400000, 0, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("google.gemma-4-31b", "Gemma 4 31B IT")
        .with_limits(262144, 32768)
        .with_pricing(Pricing::micro_usd(140000, 400000, 0, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("google.gemma-4-e2b", "Gemma 4 E2B IT")
        .with_limits(131072, 8192)
        .with_pricing(Pricing::micro_usd(40000, 80000, 0, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new(
        "in.anthropic.claude-haiku-4-5-20251001-v1:0",
        "Claude Haiku 4.5 (India)",
    )
    .with_limits(200000, 64000)
    .with_pricing(Pricing::micro_usd(1100000, 5500000, 110000, 1375000))
    .with_reasoning(true)
    .with_input_image(true),
    ModelSpec::new("in.anthropic.claude-opus-5", "Claude Opus 5 (India)")
        .with_limits(1000000, 128000)
        .with_pricing(Pricing::micro_usd(5500000, 27500000, 550000, 6875000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Xhigh, Some("xhigh")),
            (ThinkingLevel::Max, Some("max")),
        ]),
    ModelSpec::new("in.anthropic.claude-sonnet-5", "Claude Sonnet 5 (India)")
        .with_limits(1000000, 128000)
        .with_pricing(Pricing::micro_usd(2200000, 11000000, 220000, 2750000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Xhigh, Some("xhigh")),
            (ThinkingLevel::Max, Some("max")),
        ]),
    ModelSpec::new("in.openai.gpt-5.6-luna", "GPT-5.6 Luna (India)")
        .with_limits(1050000, 128000)
        .with_pricing(Pricing::micro_usd(220000, 1320000, 22000, 275000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh"))])
        .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("in.openai.gpt-5.6-terra", "GPT-5.6 Terra (India)")
        .with_limits(1050000, 128000)
        .with_pricing(Pricing::micro_usd(2200000, 13200000, 220000, 2750000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh"))]),
    ModelSpec::new("jp.amazon.nova-2-lite-v1:0", "Nova 2 Lite (JP)")
        .with_limits(1000000, 65535)
        .with_pricing(Pricing::micro_usd(396000, 3311000, 99000, 396000))
        .with_reasoning(true)
        .with_input_image(true),
    ModelSpec::new(
        "jp.anthropic.claude-haiku-4-5-20251001-v1:0",
        "Claude Haiku 4.5 (JP)",
    )
    .with_limits(200000, 64000)
    .with_pricing(Pricing::micro_usd(1100000, 5500000, 110000, 1375000))
    .with_reasoning(true)
    .with_input_image(true)
    .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("jp.anthropic.claude-haiku-5-5", "Claude Haiku 5.5 (JP)")
        .with_limits(1000000, 128000)
        .with_pricing(Pricing::micro_usd(110000, 550000, 11000, 137500))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Xhigh, Some("xhigh")),
            (ThinkingLevel::Max, Some("max")),
        ]),
    ModelSpec::new("jp.anthropic.claude-opus-4-7", "Claude Opus 4.7 (JP)")
        .with_limits(1000000, 128000)
        .with_pricing(Pricing::micro_usd(5500000, 27500000, 550000, 6875000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Xhigh, Some("xhigh")),
            (ThinkingLevel::Max, Some("max")),
        ]),
    ModelSpec::new("jp.anthropic.claude-opus-4-8", "Claude Opus 4.8 (JP)")
        .with_limits(1000000, 128000)
        .with_pricing(Pricing::micro_usd(5500000, 27500000, 550000, 6875000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Xhigh, Some("xhigh")),
            (ThinkingLevel::Max, Some("max")),
        ]),
    ModelSpec::new("jp.anthropic.claude-opus-5", "Claude Opus 5 (JP)")
        .with_limits(1000000, 128000)
        .with_pricing(Pricing::micro_usd(5500000, 27500000, 550000, 6875000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Xhigh, Some("xhigh")),
            (ThinkingLevel::Max, Some("max")),
        ]),
    ModelSpec::new("jp.anthropic.claude-opus-5-5", "Claude Opus 5.5 (JP)")
        .with_limits(1000000, 128000)
        .with_pricing(Pricing::micro_usd(4400000, 22000000, 220000, 5500000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Xhigh, Some("xhigh")),
            (ThinkingLevel::Max, Some("max")),
        ]),
    ModelSpec::new(
        "jp.anthropic.claude-sonnet-4-5-20250929-v1:0",
        "Claude Sonnet 4.5 (JP)",
    )
    .with_limits(200000, 64000)
    .with_pricing(Pricing::micro_usd(3300000, 16500000, 330000, 4125000))
    .with_reasoning(true)
    .with_input_image(true)
    .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("jp.anthropic.claude-sonnet-4-6", "Claude Sonnet 4.6 (JP)")
        .with_limits(1000000, 128000)
        .with_pricing(Pricing::micro_usd(3300000, 16500000, 330000, 4125000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[(ThinkingLevel::Max, Some("max"))])
        .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("jp.anthropic.claude-sonnet-5", "Claude Sonnet 5 (JP)")
        .with_limits(1000000, 128000)
        .with_pricing(Pricing::micro_usd(2200000, 11000000, 220000, 2750000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Xhigh, Some("xhigh")),
            (ThinkingLevel::Max, Some("max")),
        ]),
    ModelSpec::new("meta.llama3-1-70b-instruct-v1:0", "Llama 3.1 70B Instruct")
        .with_limits(128000, 4096)
        .with_pricing(Pricing::micro_usd(720000, 720000, 0, 0))
        .with_reasoning(false)
        .with_input_image(false),
    ModelSpec::new("meta.llama3-1-8b-instruct-v1:0", "Llama 3.1 8B Instruct")
        .with_limits(128000, 4096)
        .with_pricing(Pricing::micro_usd(220000, 220000, 0, 0))
        .with_reasoning(false)
        .with_input_image(false),
    ModelSpec::new("meta.llama3-3-70b-instruct-v1:0", "Llama 3.3 70B Instruct")
        .with_limits(128000, 4096)
        .with_pricing(Pricing::micro_usd(720000, 720000, 0, 0))
        .with_reasoning(false)
        .with_input_image(false),
    ModelSpec::new(
        "meta.llama4-maverick-17b-instruct-v1:0",
        "Llama 4 Maverick 17B Instruct",
    )
    .with_limits(1000000, 8192)
    .with_pricing(Pricing::micro_usd(240000, 970000, 0, 0))
    .with_reasoning(false)
    .with_input_image(true),
    ModelSpec::new(
        "meta.llama4-scout-17b-instruct-v1:0",
        "Llama 4 Scout 17B Instruct",
    )
    .with_limits(10000000, 8192)
    .with_pricing(Pricing::micro_usd(170000, 660000, 0, 0))
    .with_reasoning(false)
    .with_input_image(true),
    ModelSpec::new("minimax.minimax-m2", "MiniMax-M2")
        .with_limits(204608, 128000)
        .with_pricing(Pricing::micro_usd(300000, 1200000, 0, 0))
        .with_reasoning(true)
        .with_input_image(false)
        .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("minimax.minimax-m2.1", "MiniMax-M2.1")
        .with_limits(196608, 131072)
        .with_pricing(Pricing::micro_usd(300000, 1200000, 0, 0))
        .with_reasoning(true)
        .with_input_image(false)
        .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("minimax.minimax-m2.5", "MiniMax-M2.5")
        .with_limits(196608, 98304)
        .with_pricing(Pricing::micro_usd(300000, 1200000, 0, 0))
        .with_reasoning(true)
        .with_input_image(false)
        .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("mistral.devstral-2-123b", "Devstral 2 123B")
        .with_limits(262144, 8192)
        .with_pricing(Pricing::micro_usd(400000, 2000000, 0, 0))
        .with_reasoning(false)
        .with_input_image(false)
        .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("mistral.magistral-small-2509", "Magistral Small 1.2")
        .with_limits(128000, 40000)
        .with_pricing(Pricing::micro_usd(500000, 1500000, 0, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("mistral.ministral-3-14b-instruct", "Ministral 14B 3.0")
        .with_limits(128000, 4096)
        .with_pricing(Pricing::micro_usd(200000, 200000, 0, 0))
        .with_reasoning(false)
        .with_input_image(true)
        .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("mistral.ministral-3-3b-instruct", "Ministral 3 3B")
        .with_limits(256000, 8192)
        .with_pricing(Pricing::micro_usd(100000, 100000, 0, 0))
        .with_reasoning(false)
        .with_input_image(true)
        .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("mistral.ministral-3-8b-instruct", "Ministral 3 8B")
        .with_limits(128000, 4096)
        .with_pricing(Pricing::micro_usd(150000, 150000, 0, 0))
        .with_reasoning(false)
        .with_input_image(true)
        .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("mistral.mistral-large-3-675b-instruct", "Mistral Large 3")
        .with_limits(262144, 8192)
        .with_pricing(Pricing::micro_usd(500000, 1500000, 0, 0))
        .with_reasoning(false)
        .with_input_image(true)
        .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("mistral.pixtral-large-2502-v1:0", "Pixtral Large (25.02)")
        .with_limits(128000, 8192)
        .with_pricing(Pricing::micro_usd(2000000, 6000000, 0, 0))
        .with_reasoning(false)
        .with_input_image(true),
    ModelSpec::new("mistral.voxtral-mini-3b-2507", "Voxtral Mini 3B 2507")
        .with_limits(32768, 4096)
        .with_pricing(Pricing::micro_usd(40000, 40000, 0, 0))
        .with_reasoning(false)
        .with_input_image(false)
        .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("mistral.voxtral-small-24b-2507", "Voxtral Small 24B 2507")
        .with_limits(32768, 8192)
        .with_pricing(Pricing::micro_usd(100000, 300000, 0, 0))
        .with_reasoning(false)
        .with_input_image(false)
        .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("moonshot.kimi-k2-thinking", "Kimi K2 Thinking")
        .with_limits(262144, 16000)
        .with_pricing(Pricing::micro_usd(600000, 2500000, 0, 0))
        .with_reasoning(true)
        .with_input_image(false)
        .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("moonshotai.kimi-k2.5", "Kimi K2.5")
        .with_limits(262144, 16384)
        .with_pricing(Pricing::micro_usd(600000, 3000000, 0, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new(
        "nvidia.nemotron-nano-12b-v2",
        "NVIDIA Nemotron Nano 12B v2 VL BF16",
    )
    .with_limits(131072, 8192)
    .with_pricing(Pricing::micro_usd(200000, 600000, 0, 0))
    .with_reasoning(false)
    .with_input_image(true)
    .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("nvidia.nemotron-nano-3-30b", "NVIDIA Nemotron Nano 3 30B")
        .with_limits(262144, 8192)
        .with_pricing(Pricing::micro_usd(60000, 240000, 0, 0))
        .with_reasoning(true)
        .with_input_image(false)
        .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("nvidia.nemotron-nano-9b-v2", "NVIDIA Nemotron Nano 9B v2")
        .with_limits(131072, 8192)
        .with_pricing(Pricing::micro_usd(60000, 230000, 0, 0))
        .with_reasoning(false)
        .with_input_image(false)
        .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new(
        "nvidia.nemotron-super-3-120b",
        "NVIDIA Nemotron 3 Super 120B A12B",
    )
    .with_limits(262144, 131072)
    .with_pricing(Pricing::micro_usd(150000, 650000, 0, 0))
    .with_reasoning(true)
    .with_input_image(false)
    .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("openai.gpt-5.4", "GPT-5.4")
        .with_limits(1000000, 128000)
        .with_pricing(Pricing::micro_usd(2750000, 16500000, 275000, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh"))])
        .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("openai.gpt-5.5", "GPT-5.5")
        .with_limits(1000000, 128000)
        .with_pricing(Pricing::micro_usd(5500000, 33000000, 550000, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh"))])
        .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("openai.gpt-5.6-luna", "GPT-5.6 Luna")
        .with_limits(1050000, 128000)
        .with_pricing(Pricing::micro_usd(220000, 1320000, 22000, 275000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh"))])
        .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("openai.gpt-5.6-sol", "GPT-5.6 Sol")
        .with_limits(1050000, 128000)
        .with_pricing(Pricing::micro_usd(4400000, 22000000, 440000, 5500000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh"))])
        .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("openai.gpt-5.6-terra", "GPT-5.6 Terra")
        .with_limits(1050000, 128000)
        .with_pricing(Pricing::micro_usd(2200000, 13200000, 220000, 2750000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh"))])
        .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("openai.gpt-6-astra", "GPT-6 Astra")
        .with_limits(1050000, 128000)
        .with_pricing(Pricing::micro_usd(11000000, 55000000, 1100000, 13750000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh"))])
        .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("openai.gpt-6-luna", "GPT-6 Luna")
        .with_limits(1050000, 128000)
        .with_pricing(Pricing::micro_usd(110000, 550000, 11000, 137500))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh"))])
        .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("openai.gpt-6-sol", "GPT-6 Sol")
        .with_limits(1050000, 128000)
        .with_pricing(Pricing::micro_usd(2200000, 11000000, 220000, 2750000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh"))])
        .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("openai.gpt-6.1-sol", "GPT-6.1 Sol")
        .with_limits(1050000, 128000)
        .with_pricing(Pricing::micro_usd(2200000, 11000000, 110000, 2750000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh"))])
        .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("openai.gpt-oss-120b", "gpt-oss-120b")
        .with_limits(131072, 131072)
        .with_pricing(Pricing::micro_usd(150000, 600000, 0, 0))
        .with_reasoning(true)
        .with_input_image(false)
        .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("openai.gpt-oss-120b-1:0", "gpt-oss-120b")
        .with_limits(131072, 128000)
        .with_pricing(Pricing::micro_usd(150000, 600000, 0, 0))
        .with_reasoning(true)
        .with_input_image(false)
        .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("openai.gpt-oss-20b", "gpt-oss-20b")
        .with_limits(131072, 131072)
        .with_pricing(Pricing::micro_usd(70000, 300000, 0, 0))
        .with_reasoning(true)
        .with_input_image(false)
        .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("openai.gpt-oss-20b-1:0", "gpt-oss-20b")
        .with_limits(131072, 128000)
        .with_pricing(Pricing::micro_usd(70000, 300000, 0, 0))
        .with_reasoning(true)
        .with_input_image(false)
        .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("openai.gpt-oss-safeguard-120b", "GPT OSS Safeguard 120B")
        .with_limits(128000, 16384)
        .with_pricing(Pricing::micro_usd(150000, 600000, 0, 0))
        .with_reasoning(true)
        .with_input_image(false)
        .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("openai.gpt-oss-safeguard-20b", "GPT OSS Safeguard 20B")
        .with_limits(128000, 16384)
        .with_pricing(Pricing::micro_usd(70000, 200000, 0, 0))
        .with_reasoning(true)
        .with_input_image(false)
        .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new(
        "qwen.qwen3-235b-a22b-2507-v1:0",
        "Qwen3 235B-A22B Instruct 2507",
    )
    .with_limits(262144, 131072)
    .with_pricing(Pricing::micro_usd(220000, 880000, 0, 0))
    .with_reasoning(false)
    .with_input_image(false)
    .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("qwen.qwen3-32b-v1:0", "Qwen3 32B")
        .with_limits(32768, 16384)
        .with_pricing(Pricing::micro_usd(150000, 600000, 0, 0))
        .with_reasoning(true)
        .with_input_image(false)
        .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new(
        "qwen.qwen3-coder-30b-a3b-v1:0",
        "Qwen3-Coder 30B-A3B Instruct",
    )
    .with_limits(262144, 131072)
    .with_pricing(Pricing::micro_usd(150000, 600000, 0, 0))
    .with_reasoning(false)
    .with_input_image(false)
    .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new(
        "qwen.qwen3-coder-480b-a35b-v1:0",
        "Qwen3-Coder 480B-A35B Instruct",
    )
    .with_limits(131072, 65536)
    .with_pricing(Pricing::micro_usd(450000, 1800000, 0, 0))
    .with_reasoning(false)
    .with_input_image(false)
    .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("qwen.qwen3-coder-next", "Qwen3 Coder Next")
        .with_limits(262144, 65536)
        .with_pricing(Pricing::micro_usd(500000, 1200000, 0, 0))
        .with_reasoning(false)
        .with_input_image(false)
        .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("qwen.qwen3-next-80b-a3b", "Qwen3-Next 80B-A3B Instruct")
        .with_limits(262144, 262000)
        .with_pricing(Pricing::micro_usd(150000, 1200000, 0, 0))
        .with_reasoning(false)
        .with_input_image(false)
        .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("qwen.qwen3-vl-235b-a22b", "Qwen3 VL 235B A22B Instruct")
        .with_limits(262144, 262000)
        .with_pricing(Pricing::micro_usd(530000, 2660000, 0, 0))
        .with_reasoning(false)
        .with_input_image(true)
        .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("us-gov.openai.gpt-oss-120b-1:0", "gpt-oss-120b (GovCloud)")
        .with_limits(128000, 16384)
        .with_pricing(Pricing::micro_usd(180000, 720000, 0, 0))
        .with_reasoning(true)
        .with_input_image(false)
        .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("us-gov.openai.gpt-oss-20b-1:0", "gpt-oss-20b (GovCloud)")
        .with_limits(128000, 16384)
        .with_pricing(Pricing::micro_usd(84000, 360000, 0, 0))
        .with_reasoning(true)
        .with_input_image(false)
        .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("us.amazon.nova-2-lite-v1:0", "Nova 2 Lite (US)")
        .with_limits(1000000, 65535)
        .with_pricing(Pricing::micro_usd(330000, 2750000, 82500, 330000))
        .with_reasoning(true)
        .with_input_image(true),
    ModelSpec::new("us.amazon.nova-lite-v1:0", "Nova Lite (US)")
        .with_limits(300000, 10000)
        .with_pricing(Pricing::micro_usd(60000, 240000, 15000, 60000))
        .with_reasoning(false)
        .with_input_image(true),
    ModelSpec::new("us.amazon.nova-micro-v1:0", "Nova Micro (US)")
        .with_limits(128000, 10000)
        .with_pricing(Pricing::micro_usd(35000, 140000, 8750, 35000))
        .with_reasoning(false)
        .with_input_image(false),
    ModelSpec::new("us.amazon.nova-premier-v1:0", "Nova Premier (US)")
        .with_limits(1000000, 10000)
        .with_pricing(Pricing::micro_usd(2500000, 12500000, 625000, 2500000))
        .with_reasoning(false)
        .with_input_image(true),
    ModelSpec::new("us.amazon.nova-pro-v1:0", "Nova Pro (US)")
        .with_limits(300000, 10000)
        .with_pricing(Pricing::micro_usd(800000, 3200000, 200000, 800000))
        .with_reasoning(false)
        .with_input_image(true),
    ModelSpec::new("us.anthropic.claude-fable-5", "Claude Fable 5 (US)")
        .with_limits(1000000, 128000)
        .with_pricing(Pricing::micro_usd(11000000, 55000000, 1100000, 13750000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, None),
            (ThinkingLevel::Xhigh, Some("xhigh")),
            (ThinkingLevel::Max, Some("max")),
        ]),
    ModelSpec::new("us.anthropic.claude-fable-5-1", "Claude Fable 5.1 (US)")
        .with_limits(1000000, 128000)
        .with_pricing(Pricing::micro_usd(11000000, 55000000, 275000, 13750000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, None),
            (ThinkingLevel::Xhigh, Some("xhigh")),
            (ThinkingLevel::Max, Some("max")),
        ]),
    ModelSpec::new(
        "us.anthropic.claude-haiku-4-5-20251001-v1:0",
        "Claude Haiku 4.5 (US)",
    )
    .with_limits(200000, 64000)
    .with_pricing(Pricing::micro_usd(1100000, 5500000, 110000, 1375000))
    .with_reasoning(true)
    .with_input_image(true)
    .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("us.anthropic.claude-haiku-5-5", "Claude Haiku 5.5 (US)")
        .with_limits(1000000, 128000)
        .with_pricing(Pricing::micro_usd(110000, 550000, 11000, 137500))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Xhigh, Some("xhigh")),
            (ThinkingLevel::Max, Some("max")),
        ]),
    ModelSpec::new(
        "us.anthropic.claude-opus-4-1-20250805-v1:0",
        "Claude Opus 4.1 (US)",
    )
    .with_limits(200000, 32000)
    .with_pricing(Pricing::micro_usd(15000000, 75000000, 1500000, 18750000))
    .with_reasoning(true)
    .with_input_image(true),
    ModelSpec::new(
        "us.anthropic.claude-opus-4-5-20251101-v1:0",
        "Claude Opus 4.5 (US)",
    )
    .with_limits(200000, 64000)
    .with_pricing(Pricing::micro_usd(5500000, 27500000, 550000, 6875000))
    .with_reasoning(true)
    .with_input_image(true)
    .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("us.anthropic.claude-opus-4-6-v1", "Claude Opus 4.6 (US)")
        .with_limits(1000000, 128000)
        .with_pricing(Pricing::micro_usd(5500000, 27500000, 550000, 6875000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[(ThinkingLevel::Max, Some("max"))])
        .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("us.anthropic.claude-opus-4-7", "Claude Opus 4.7 (US)")
        .with_limits(1000000, 128000)
        .with_pricing(Pricing::micro_usd(5500000, 27500000, 550000, 6875000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Xhigh, Some("xhigh")),
            (ThinkingLevel::Max, Some("max")),
        ]),
    ModelSpec::new("us.anthropic.claude-opus-4-8", "Claude Opus 4.8 (US)")
        .with_limits(1000000, 128000)
        .with_pricing(Pricing::micro_usd(5500000, 27500000, 550000, 6875000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Xhigh, Some("xhigh")),
            (ThinkingLevel::Max, Some("max")),
        ]),
    ModelSpec::new("us.anthropic.claude-opus-5", "Claude Opus 5 (US)")
        .with_limits(1000000, 128000)
        .with_pricing(Pricing::micro_usd(5500000, 27500000, 550000, 6875000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Xhigh, Some("xhigh")),
            (ThinkingLevel::Max, Some("max")),
        ]),
    ModelSpec::new("us.anthropic.claude-opus-5-5", "Claude Opus 5.5 (US)")
        .with_limits(1000000, 128000)
        .with_pricing(Pricing::micro_usd(4400000, 22000000, 220000, 5500000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Xhigh, Some("xhigh")),
            (ThinkingLevel::Max, Some("max")),
        ]),
    ModelSpec::new(
        "us.anthropic.claude-sonnet-4-20250514-v1:0",
        "Claude Sonnet 4 (US)",
    )
    .with_limits(200000, 64000)
    .with_pricing(Pricing::micro_usd(3000000, 15000000, 300000, 3750000))
    .with_reasoning(true)
    .with_input_image(true),
    ModelSpec::new(
        "us.anthropic.claude-sonnet-4-5-20250929-v1:0",
        "Claude Sonnet 4.5 (US)",
    )
    .with_limits(200000, 64000)
    .with_pricing(Pricing::micro_usd(3300000, 16500000, 330000, 4125000))
    .with_reasoning(true)
    .with_input_image(true)
    .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("us.anthropic.claude-sonnet-4-6", "Claude Sonnet 4.6 (US)")
        .with_limits(1000000, 128000)
        .with_pricing(Pricing::micro_usd(3300000, 16500000, 330000, 4125000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[(ThinkingLevel::Max, Some("max"))])
        .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("us.anthropic.claude-sonnet-5", "Claude Sonnet 5 (US)")
        .with_limits(1000000, 128000)
        .with_pricing(Pricing::micro_usd(2200000, 11000000, 220000, 2750000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Xhigh, Some("xhigh")),
            (ThinkingLevel::Max, Some("max")),
        ]),
    ModelSpec::new("us.anthropic.claude-sonnet-5-5", "Claude Sonnet 5.5 (US)")
        .with_limits(1000000, 128000)
        .with_pricing(Pricing::micro_usd(2200000, 11000000, 110000, 2750000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Xhigh, Some("xhigh")),
            (ThinkingLevel::Max, Some("max")),
        ]),
    ModelSpec::new(
        "us.meta.llama3-1-70b-instruct-v1:0",
        "Llama 3.1 70B Instruct (US)",
    )
    .with_limits(128000, 4096)
    .with_pricing(Pricing::micro_usd(720000, 720000, 0, 0))
    .with_reasoning(false)
    .with_input_image(false),
    ModelSpec::new(
        "us.meta.llama3-1-8b-instruct-v1:0",
        "Llama 3.1 8B Instruct (US)",
    )
    .with_limits(128000, 4096)
    .with_pricing(Pricing::micro_usd(220000, 220000, 0, 0))
    .with_reasoning(false)
    .with_input_image(false),
    ModelSpec::new(
        "us.meta.llama3-3-70b-instruct-v1:0",
        "Llama 3.3 70B Instruct (US)",
    )
    .with_limits(128000, 4096)
    .with_pricing(Pricing::micro_usd(720000, 720000, 0, 0))
    .with_reasoning(false)
    .with_input_image(false),
    ModelSpec::new(
        "us.meta.llama4-maverick-17b-instruct-v1:0",
        "Llama 4 Maverick 17B Instruct (US)",
    )
    .with_limits(1000000, 8192)
    .with_pricing(Pricing::micro_usd(240000, 970000, 0, 0))
    .with_reasoning(false)
    .with_input_image(true),
    ModelSpec::new(
        "us.meta.llama4-scout-17b-instruct-v1:0",
        "Llama 4 Scout 17B Instruct (US)",
    )
    .with_limits(10000000, 8192)
    .with_pricing(Pricing::micro_usd(170000, 660000, 0, 0))
    .with_reasoning(false)
    .with_input_image(true),
    ModelSpec::new(
        "us.mistral.pixtral-large-2502-v1:0",
        "Pixtral Large (25.02) (US)",
    )
    .with_limits(128000, 8192)
    .with_pricing(Pricing::micro_usd(2000000, 6000000, 0, 0))
    .with_reasoning(false)
    .with_input_image(true),
    ModelSpec::new("us.moonshotai.kimi-k3", "Kimi K3 (US)")
        .with_limits(1048576, 128000)
        .with_pricing(Pricing::micro_usd(3300000, 16500000, 330000, 4125000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("us.openai.gpt-5.6-luna", "GPT-5.6 Luna (US)")
        .with_limits(1050000, 128000)
        .with_pricing(Pricing::micro_usd(220000, 1320000, 22000, 275000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh"))])
        .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("us.openai.gpt-5.6-sol", "GPT-5.6 Sol (US)")
        .with_limits(1050000, 128000)
        .with_pricing(Pricing::micro_usd(4400000, 22000000, 440000, 5500000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh"))]),
    ModelSpec::new("us.openai.gpt-5.6-terra", "GPT-5.6 Terra (US)")
        .with_limits(1050000, 128000)
        .with_pricing(Pricing::micro_usd(2200000, 13200000, 220000, 2750000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh"))]),
    ModelSpec::new("us.openai.gpt-6-astra", "GPT-6 Astra (US)")
        .with_limits(1050000, 128000)
        .with_pricing(Pricing::micro_usd(11000000, 55000000, 1100000, 13750000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh"))])
        .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("us.openai.gpt-6-luna", "GPT-6 Luna (US)")
        .with_limits(1050000, 128000)
        .with_pricing(Pricing::micro_usd(110000, 550000, 11000, 137500))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh"))])
        .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("us.openai.gpt-6-sol", "GPT-6 Sol (US)")
        .with_limits(1050000, 128000)
        .with_pricing(Pricing::micro_usd(2200000, 11000000, 220000, 2750000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh"))])
        .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("us.openai.gpt-6.1-sol", "GPT-6.1 Sol (US)")
        .with_limits(1050000, 128000)
        .with_pricing(Pricing::micro_usd(2200000, 11000000, 110000, 2750000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh"))])
        .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("us.writer.palmyra-x4-v1:0", "Palmyra X4 (US)")
        .with_limits(122880, 8192)
        .with_pricing(Pricing::micro_usd(2500000, 10000000, 0, 0))
        .with_reasoning(true)
        .with_input_image(false),
    ModelSpec::new("us.writer.palmyra-x5-v1:0", "Palmyra X5 (US)")
        .with_limits(1040000, 8192)
        .with_pricing(Pricing::micro_usd(600000, 6000000, 0, 0))
        .with_reasoning(true)
        .with_input_image(false),
    ModelSpec::new("us.xai.grok-4.6", "Grok 4.6 (US)")
        .with_limits(500000, 500000)
        .with_pricing(Pricing::micro_usd(2200000, 6600000, 550000, 0))
        .with_reasoning(true)
        .with_input_image(true),
    ModelSpec::new("us.xai.grok-4.7", "Grok 4.7 (US)")
        .with_limits(500000, 500000)
        .with_pricing(Pricing::micro_usd(2200000, 6600000, 550000, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("us.zai.glm-5.3", "GLM-5.3 (US)")
        .with_limits(1000000, 128000)
        .with_pricing(Pricing::micro_usd(1848000, 5808000, 343200, 2310000))
        .with_reasoning(true)
        .with_input_image(false)
        .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("writer.palmyra-x4-v1:0", "Palmyra X4")
        .with_limits(122880, 8192)
        .with_pricing(Pricing::micro_usd(2500000, 10000000, 0, 0))
        .with_reasoning(true)
        .with_input_image(false),
    ModelSpec::new("writer.palmyra-x5-v1:0", "Palmyra X5")
        .with_limits(1040000, 8192)
        .with_pricing(Pricing::micro_usd(600000, 6000000, 0, 0))
        .with_reasoning(true)
        .with_input_image(false),
    ModelSpec::new("xai.grok-4.3", "Grok 4.3")
        .with_limits(1000000, 131072)
        .with_pricing(Pricing::micro_usd(1250000, 2500000, 200000, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("xai.grok-4.6", "Grok 4.6")
        .with_limits(500000, 500000)
        .with_pricing(Pricing::micro_usd(2200000, 6600000, 550000, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("zai.glm-4.7", "GLM-4.7")
        .with_limits(202752, 131072)
        .with_pricing(Pricing::micro_usd(600000, 2200000, 0, 0))
        .with_reasoning(true)
        .with_input_image(false)
        .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("zai.glm-4.7-flash", "GLM-4.7-Flash")
        .with_limits(202752, 131072)
        .with_pricing(Pricing::micro_usd(70000, 400000, 0, 0))
        .with_reasoning(true)
        .with_input_image(false)
        .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("zai.glm-5", "GLM-5")
        .with_limits(202752, 131072)
        .with_pricing(Pricing::micro_usd(1000000, 3200000, 0, 0))
        .with_reasoning(true)
        .with_input_image(false)
        .with_compat("{\"supportsStrictMode\":true}"),
];

pub(crate) const ANT_LING_MODELS: &[ModelSpec] = &[
    ModelSpec::new("Ling-2.6-1T", "Ling 2.6 1T").with_limits(262144, 65536).with_pricing(Pricing::micro_usd(60000, 250000, 0, 0)).with_reasoning(false).with_input_image(false).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"ant-ling\"}"),
    ModelSpec::new("Ling-2.6-flash", "Ling 2.6 Flash").with_limits(262144, 65536).with_pricing(Pricing::micro_usd(10000, 20000, 0, 0)).with_reasoning(false).with_input_image(false).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"ant-ling\"}"),
    ModelSpec::new("Ring-2.6-1T", "Ring 2.6 1T").with_limits(262144, 65536).with_pricing(Pricing::micro_usd(60000, 250000, 0, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh"))]).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"ant-ling\"}"),
];

pub(crate) const ANTHROPIC_MODELS: &[ModelSpec] = &[
    ModelSpec::new("claude-fable-5", "Claude Fable 5").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(10000000, 50000000, 1000000, 12500000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"forceAdaptiveThinking\":true,\"supportsMidConvoSystemMessages\":true,\"supportsMidConvoToolChanges\":true,\"supportsStrictTools\":true}"),
    ModelSpec::new("claude-fable-5-1", "Claude Fable 5.1").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(10000000, 50000000, 250000, 12500000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"forceAdaptiveThinking\":true,\"supportsMidConvoEffort\":true,\"supportsMidConvoSystemMessages\":true,\"supportsMidConvoToolChanges\":true,\"supportsStrictTools\":true}"),
    ModelSpec::new("claude-haiku-4-5", "Claude Haiku 4.5 (latest)").with_limits(200000, 64000).with_pricing(Pricing::micro_usd(1000000, 5000000, 100000, 1250000)).with_reasoning(true).with_input_image(true).with_compat("{\"supportsStrictTools\":true}"),
    ModelSpec::new("claude-haiku-4-5-20251001", "Claude Haiku 4.5").with_limits(200000, 64000).with_pricing(Pricing::micro_usd(1000000, 5000000, 100000, 1250000)).with_reasoning(true).with_input_image(true).with_compat("{\"supportsStrictTools\":true}"),
    ModelSpec::new("claude-haiku-5-5", "Claude Haiku 5.5").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(100000, 500000, 10000, 125000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"forceAdaptiveThinking\":true,\"supportsMidConvoEffort\":true,\"supportsMidConvoSystemMessages\":true,\"supportsMidConvoToolChanges\":true,\"supportsStrictTools\":true,\"supportsTemperature\":false}"),
    ModelSpec::new("claude-opus-4-5", "Claude Opus 4.5 (latest)").with_limits(200000, 64000).with_pricing(Pricing::micro_usd(5000000, 25000000, 500000, 6250000)).with_reasoning(true).with_input_image(true).with_compat("{\"supportsStrictTools\":true}"),
    ModelSpec::new("claude-opus-4-5-20251101", "Claude Opus 4.5").with_limits(200000, 64000).with_pricing(Pricing::micro_usd(5000000, 25000000, 500000, 6250000)).with_reasoning(true).with_input_image(true).with_compat("{\"supportsStrictTools\":true}"),
    ModelSpec::new("claude-opus-4-6", "Claude Opus 4.6").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(5000000, 25000000, 500000, 6250000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Max, Some("max"))]).with_compat("{\"forceAdaptiveThinking\":true,\"supportsStrictTools\":true}"),
    ModelSpec::new("claude-opus-4-7", "Claude Opus 4.7").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(5000000, 25000000, 500000, 6250000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"forceAdaptiveThinking\":true,\"supportsStrictTools\":true,\"supportsTemperature\":false}"),
    ModelSpec::new("claude-opus-4-8", "Claude Opus 4.8").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(5000000, 25000000, 500000, 6250000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"forceAdaptiveThinking\":true,\"supportsMidConvoSystemMessages\":true,\"supportsMidConvoToolChanges\":true,\"supportsStrictTools\":true,\"supportsTemperature\":false}"),
    ModelSpec::new("claude-opus-5", "Claude Opus 5").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(5000000, 25000000, 500000, 6250000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"forceAdaptiveThinking\":true,\"supportsMidConvoEffort\":true,\"supportsMidConvoSystemMessages\":true,\"supportsMidConvoToolChanges\":true,\"supportsStrictTools\":true,\"supportsTemperature\":false}"),
    ModelSpec::new("claude-opus-5-5", "Claude Opus 5.5").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(4000000, 20000000, 200000, 5000000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"forceAdaptiveThinking\":true,\"supportsMidConvoEffort\":true,\"supportsMidConvoSystemMessages\":true,\"supportsMidConvoToolChanges\":true,\"supportsStrictTools\":true,\"supportsTemperature\":false}"),
    ModelSpec::new("claude-sonnet-4-5", "Claude Sonnet 4.5 (latest)").with_limits(200000, 64000).with_pricing(Pricing::micro_usd(3000000, 15000000, 300000, 3750000)).with_reasoning(true).with_input_image(true).with_compat("{\"supportsStrictTools\":true}"),
    ModelSpec::new("claude-sonnet-4-5-20250929", "Claude Sonnet 4.5").with_limits(200000, 64000).with_pricing(Pricing::micro_usd(3000000, 15000000, 300000, 3750000)).with_reasoning(true).with_input_image(true).with_compat("{\"supportsStrictTools\":true}"),
    ModelSpec::new("claude-sonnet-4-6", "Claude Sonnet 4.6").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(3000000, 15000000, 300000, 3750000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Max, Some("max"))]).with_compat("{\"forceAdaptiveThinking\":true,\"supportsStrictTools\":true}"),
    ModelSpec::new("claude-sonnet-5", "Claude Sonnet 5").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(2000000, 10000000, 200000, 2500000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"forceAdaptiveThinking\":true,\"supportsStrictTools\":true}"),
    ModelSpec::new("claude-sonnet-5-5", "Claude Sonnet 5.5").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(2000000, 10000000, 100000, 2500000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"forceAdaptiveThinking\":true,\"supportsMidConvoEffort\":true,\"supportsMidConvoSystemMessages\":true,\"supportsMidConvoToolChanges\":true,\"supportsStrictTools\":true,\"supportsTemperature\":false}"),
];

// MULTI-API: upstream routes `azure-openai-responses` across azure-openai-responses, openai-completions; rows carry their own family via `.with_api(...)`.
pub(crate) const AZURE_OPENAI_RESPONSES_MODELS: &[ModelSpec] = &[
    ModelSpec::new("deepseek-v4-pro", "DeepSeek V4 Pro").with_limits(1000000, 384000).with_pricing(Pricing::micro_usd(1925000, 3828000, 165000, 0)).with_reasoning(true).with_api(Api::OpenAiChatCompletions).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"requiresReasoningContentOnAssistantMessages\":true,\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsMidConvoSystemMessages\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openai\"}"),
    ModelSpec::new("gpt-4", "GPT-4").with_limits(8192, 8192).with_pricing(Pricing::micro_usd(30000000, 60000000, 0, 0)).with_reasoning(false).with_input_image(false),
    ModelSpec::new("gpt-4-turbo", "GPT-4 Turbo").with_limits(128000, 4096).with_pricing(Pricing::micro_usd(10000000, 30000000, 0, 0)).with_reasoning(false).with_input_image(true),
    ModelSpec::new("gpt-4.1", "GPT-4.1").with_limits(1047576, 32768).with_pricing(Pricing::micro_usd(2000000, 8000000, 500000, 0)).with_reasoning(false).with_input_image(true),
    ModelSpec::new("gpt-4.1-mini", "GPT-4.1 mini").with_limits(1047576, 32768).with_pricing(Pricing::micro_usd(400000, 1600000, 100000, 0)).with_reasoning(false).with_input_image(true),
    ModelSpec::new("gpt-4.1-nano", "GPT-4.1 nano").with_limits(1047576, 32768).with_pricing(Pricing::micro_usd(100000, 400000, 25000, 0)).with_reasoning(false).with_input_image(true),
    ModelSpec::new("gpt-4o", "GPT-4o").with_limits(128000, 16384).with_pricing(Pricing::micro_usd(2500000, 10000000, 1250000, 0)).with_reasoning(false).with_input_image(true),
    ModelSpec::new("gpt-4o-2024-05-13", "GPT-4o (2024-05-13)").with_limits(128000, 4096).with_pricing(Pricing::micro_usd(5000000, 15000000, 0, 0)).with_reasoning(false).with_input_image(true),
    ModelSpec::new("gpt-4o-2024-08-06", "GPT-4o (2024-08-06)").with_limits(128000, 16384).with_pricing(Pricing::micro_usd(2500000, 10000000, 1250000, 0)).with_reasoning(false).with_input_image(true),
    ModelSpec::new("gpt-4o-2024-11-20", "GPT-4o (2024-11-20)").with_limits(128000, 16384).with_pricing(Pricing::micro_usd(2500000, 10000000, 1250000, 0)).with_reasoning(false).with_input_image(true),
    ModelSpec::new("gpt-4o-mini", "GPT-4o mini").with_limits(128000, 16384).with_pricing(Pricing::micro_usd(150000, 600000, 75000, 0)).with_reasoning(false).with_input_image(true),
    ModelSpec::new("gpt-5", "GPT-5").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(1250000, 10000000, 125000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None)]).with_compat("{\"supportsOpenAIGrammarTools\":true}"),
    ModelSpec::new("gpt-5-chat-latest", "GPT-5 Chat Latest").with_limits(128000, 16384).with_pricing(Pricing::micro_usd(1250000, 10000000, 125000, 0)).with_reasoning(false).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None)]).with_compat("{\"supportsOpenAIGrammarTools\":true}"),
    ModelSpec::new("gpt-5-mini", "GPT-5 Mini").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(250000, 2000000, 25000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None)]).with_compat("{\"supportsOpenAIGrammarTools\":true}"),
    ModelSpec::new("gpt-5-nano", "GPT-5 Nano").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(50000, 400000, 5000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None)]).with_compat("{\"supportsOpenAIGrammarTools\":true}"),
    ModelSpec::new("gpt-5-pro", "GPT-5 Pro").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(15000000, 120000000, 0, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None)]).with_compat("{\"supportsOpenAIGrammarTools\":true}"),
    ModelSpec::new("gpt-5.1", "GPT-5.1").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(1250000, 10000000, 125000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None)]).with_compat("{\"supportsOpenAIGrammarTools\":true}"),
    ModelSpec::new("gpt-5.2", "GPT-5.2").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(1750000, 14000000, 175000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Xhigh, Some("xhigh"))]).with_compat("{\"supportsOpenAIGrammarTools\":true}"),
    ModelSpec::new("gpt-5.2-chat-latest", "GPT-5.2 Chat").with_limits(128000, 16384).with_pricing(Pricing::micro_usd(1750000, 14000000, 175000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Xhigh, Some("xhigh"))]).with_compat("{\"supportsOpenAIGrammarTools\":true}"),
    ModelSpec::new("gpt-5.2-pro", "GPT-5.2 Pro").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(21000000, 168000000, 0, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Xhigh, Some("xhigh"))]).with_compat("{\"supportsOpenAIGrammarTools\":true}"),
    ModelSpec::new("gpt-5.3-chat-latest", "GPT-5.3 Chat (latest)").with_limits(128000, 16384).with_pricing(Pricing::micro_usd(1750000, 14000000, 175000, 0)).with_reasoning(false).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Xhigh, Some("xhigh"))]).with_compat("{\"supportsOpenAIGrammarTools\":true}"),
    ModelSpec::new("gpt-5.3-codex", "GPT-5.3 Codex").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(1750000, 14000000, 175000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Xhigh, Some("xhigh"))]).with_compat("{\"supportsOpenAIGrammarTools\":true}"),
    ModelSpec::new("gpt-5.3-codex-spark", "GPT-5.3 Codex Spark").with_limits(128000, 32000).with_pricing(Pricing::micro_usd(1750000, 14000000, 175000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Xhigh, Some("xhigh"))]).with_compat("{\"supportsOpenAIGrammarTools\":true}"),
    ModelSpec::new("gpt-5.4", "GPT-5.4").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(2500000, 15000000, 250000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Xhigh, Some("xhigh"))]).with_compat("{\"supportsOpenAIGrammarTools\":true}"),
    ModelSpec::new("gpt-5.4-mini", "GPT-5.4 mini").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(750000, 4500000, 75000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Xhigh, Some("xhigh"))]).with_compat("{\"supportsOpenAIGrammarTools\":true}"),
    ModelSpec::new("gpt-5.4-nano", "GPT-5.4 nano").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(200000, 1250000, 20000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Xhigh, Some("xhigh"))]).with_compat("{\"supportsOpenAIGrammarTools\":true}"),
    ModelSpec::new("gpt-5.4-pro", "GPT-5.4 Pro").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(30000000, 180000000, 0, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Xhigh, Some("xhigh"))]).with_compat("{\"supportsOpenAIGrammarTools\":true}"),
    ModelSpec::new("gpt-5.5", "GPT-5.5").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(5000000, 30000000, 500000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Xhigh, Some("xhigh"))]).with_compat("{\"supportsOpenAIGrammarTools\":true}"),
    ModelSpec::new("gpt-5.5-pro", "GPT-5.5 Pro").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(30000000, 180000000, 0, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None)]).with_compat("{\"supportsOpenAIGrammarTools\":true}"),
    ModelSpec::new("gpt-5.6-luna", "GPT-5.6 Luna").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(200000, 1200000, 20000, 250000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"supportsOpenAIGrammarTools\":true}"),
    ModelSpec::new("gpt-5.6-sol", "GPT-5.6 Sol").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(4000000, 20000000, 400000, 5000000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"supportsOpenAIGrammarTools\":true}"),
    ModelSpec::new("gpt-5.6-terra", "GPT-5.6 Terra").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(2000000, 12000000, 200000, 2500000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"supportsOpenAIGrammarTools\":true}"),
    ModelSpec::new("gpt-6-astra", "GPT-6 Astra").with_limits(272000, 128000).with_pricing(Pricing::micro_usd(10000000, 50000000, 1000000, 12500000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"supportsOpenAIGrammarTools\":true}"),
    ModelSpec::new("gpt-6-luna", "GPT-6 Luna").with_limits(272000, 128000).with_pricing(Pricing::micro_usd(100000, 500000, 10000, 125000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"supportsOpenAIGrammarTools\":true}"),
    ModelSpec::new("gpt-6-sol", "GPT-6 Sol").with_limits(272000, 128000).with_pricing(Pricing::micro_usd(2000000, 10000000, 200000, 2500000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"supportsOpenAIGrammarTools\":true}"),
    ModelSpec::new("gpt-6.1-sol", "GPT-6.1 Sol").with_limits(272000, 128000).with_pricing(Pricing::micro_usd(2000000, 10000000, 100000, 2500000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"supportsOpenAIGrammarTools\":true}"),
    ModelSpec::new("gpt-daybreak-blue-latest", "Daybreak Blue").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(4000000, 20000000, 400000, 5000000)).with_reasoning(true).with_input_image(true),
    ModelSpec::new("gpt-daybreak-red-latest", "Daybreak Red").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(12500000, 75000000, 1250000, 15625000)).with_reasoning(true).with_input_image(true),
    ModelSpec::new("gpt-realtime-2.1", "GPT-Realtime-2.1").with_limits(128000, 32000).with_pricing(Pricing::micro_usd(4000000, 24000000, 400000, 0)).with_reasoning(true).with_input_image(true),
    ModelSpec::new("o1", "o1").with_limits(200000, 100000).with_pricing(Pricing::micro_usd(15000000, 60000000, 7500000, 0)).with_reasoning(true).with_input_image(true),
    ModelSpec::new("o1-pro", "o1-pro").with_limits(200000, 100000).with_pricing(Pricing::micro_usd(150000000, 600000000, 0, 0)).with_reasoning(true).with_input_image(true),
    ModelSpec::new("o3", "o3").with_limits(200000, 100000).with_pricing(Pricing::micro_usd(2000000, 8000000, 500000, 0)).with_reasoning(true).with_input_image(true),
    ModelSpec::new("o3-mini", "o3-mini").with_limits(200000, 100000).with_pricing(Pricing::micro_usd(1100000, 4400000, 550000, 0)).with_reasoning(true).with_input_image(false),
    ModelSpec::new("o3-pro", "o3-pro").with_limits(200000, 100000).with_pricing(Pricing::micro_usd(20000000, 80000000, 0, 0)).with_reasoning(true).with_input_image(true),
    ModelSpec::new("o4-mini", "o4-mini").with_limits(200000, 100000).with_pricing(Pricing::micro_usd(1100000, 4400000, 275000, 0)).with_reasoning(true).with_input_image(true),
];

pub(crate) const BASETEN_MODELS: &[ModelSpec] = &[
    ModelSpec::new("deepseek-ai/DeepSeek-V4-Flash-0731", "DeepSeek V4 Flash 0731").with_limits(1048576, 384000).with_pricing(Pricing::micro_usd(130000, 260000, 28000, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, Some("minimal")), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"maxTokensField\":\"max_tokens\",\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":true,\"supportsStore\":false,\"supportsStrictMode\":true,\"supportsUsageInStreaming\":true,\"thinkingFormat\":\"openai\"}"),
    ModelSpec::new("deepseek-ai/DeepSeek-V4-Pro", "DeepSeek V4 Pro").with_limits(1048576, 262144).with_pricing(Pricing::micro_usd(1740000, 3480000, 145000, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, Some("minimal")), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"maxTokensField\":\"max_tokens\",\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":true,\"supportsStore\":false,\"supportsStrictMode\":true,\"supportsUsageInStreaming\":true,\"thinkingFormat\":\"openai\"}"),
    ModelSpec::new("deepseek-ai/DeepSeek-V4-Pro-0813", "DeepSeek V4 Pro 0813").with_limits(1048576, 262144).with_pricing(Pricing::micro_usd(1320000, 3960000, 0, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"maxTokensField\":\"max_tokens\",\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":true,\"supportsStore\":false,\"supportsStrictMode\":true,\"supportsUsageInStreaming\":true,\"thinkingFormat\":\"openai\"}"),
    ModelSpec::new("deepseek-ai/DeepSeek-V4.1-Flash", "DeepSeek V4.1 Flash").with_limits(1048576, 32768).with_pricing(Pricing::micro_usd(300000, 1200000, 30000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"maxTokensField\":\"max_tokens\",\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":true,\"supportsStore\":false,\"supportsStrictMode\":true,\"supportsUsageInStreaming\":true,\"thinkingFormat\":\"openai\"}"),
    ModelSpec::new("deepseek-ai/DeepSeek-V4.1-Flash-Fast", "DeepSeek V4.1 Flash Fast").with_limits(1048576, 32768).with_pricing(Pricing::micro_usd(600000, 2400000, 0, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"maxTokensField\":\"max_tokens\",\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":true,\"supportsStore\":false,\"supportsStrictMode\":true,\"supportsUsageInStreaming\":true,\"thinkingFormat\":\"openai\"}"),
    ModelSpec::new("moonshotai/Kimi-K2.5", "Kimi K2.5").with_limits(262000, 262000).with_pricing(Pricing::micro_usd(600000, 3000000, 120000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("off")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"chatTemplateArgs\":{\"enable_thinking\":{\"$var\":\"thinking.enabled\"}},\"maxTokensField\":\"max_tokens\",\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":true,\"supportsUsageInStreaming\":true,\"thinkingFormat\":\"baseten\"}"),
    ModelSpec::new("moonshotai/Kimi-K2.6", "Kimi K2.6").with_limits(262000, 262000).with_pricing(Pricing::micro_usd(950000, 4000000, 160000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("off")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"chatTemplateArgs\":{\"enable_thinking\":{\"$var\":\"thinking.enabled\"}},\"maxTokensField\":\"max_tokens\",\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":true,\"supportsUsageInStreaming\":true,\"thinkingFormat\":\"baseten\"}"),
    ModelSpec::new("moonshotai/Kimi-K2.7-Code", "Kimi K2.7 Code").with_limits(262000, 262000).with_pricing(Pricing::micro_usd(950000, 4000000, 160000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("off")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"chatTemplateArgs\":{\"enable_thinking\":{\"$var\":\"thinking.enabled\"}},\"maxTokensField\":\"max_tokens\",\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":true,\"supportsUsageInStreaming\":true,\"thinkingFormat\":\"baseten\"}"),
    ModelSpec::new("moonshotai/Kimi-K3", "Kimi K3").with_limits(1048576, 262144).with_pricing(Pricing::micro_usd(3000000, 15000000, 0, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"maxTokensField\":\"max_tokens\",\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":true,\"supportsStore\":false,\"supportsStrictMode\":true,\"supportsUsageInStreaming\":true,\"thinkingFormat\":\"openai\"}"),
    ModelSpec::new("nvidia/NVIDIA-Nemotron-3-Ultra-550B-A55B", "Nemotron Ultra").with_limits(202800, 202800).with_pricing(Pricing::micro_usd(600000, 2400000, 120000, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, Some("off")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"chatTemplateArgs\":{\"enable_thinking\":{\"$var\":\"thinking.enabled\"}},\"maxTokensField\":\"max_tokens\",\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":true,\"supportsUsageInStreaming\":true,\"thinkingFormat\":\"baseten\"}"),
    ModelSpec::new("nvidia/Nemotron-120B-A12B", "Nemotron Super").with_limits(202800, 202800).with_pricing(Pricing::micro_usd(300000, 750000, 60000, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, Some("off")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"chatTemplateArgs\":{\"enable_thinking\":{\"$var\":\"thinking.enabled\"}},\"maxTokensField\":\"max_tokens\",\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":true,\"supportsUsageInStreaming\":true,\"thinkingFormat\":\"baseten\"}"),
    ModelSpec::new("openai/gpt-oss-120b", "OpenAI GPT 120B").with_limits(128072, 128072).with_pricing(Pricing::micro_usd(100000, 500000, 0, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, Some("minimal")), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"maxTokensField\":\"max_tokens\",\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":true,\"supportsStore\":false,\"supportsStrictMode\":true,\"supportsUsageInStreaming\":true,\"thinkingFormat\":\"openai\"}"),
    ModelSpec::new("thinkingmachines/inkling", "Inkling").with_limits(1048576, 32768).with_pricing(Pricing::micro_usd(1000000, 4050000, 0, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, Some("minimal")), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"maxTokensField\":\"max_tokens\",\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":true,\"supportsStore\":false,\"supportsStrictMode\":true,\"supportsUsageInStreaming\":true,\"thinkingFormat\":\"openai\"}"),
    ModelSpec::new("thinkingmachines/inkling-small", "Inkling Small").with_limits(1048576, 32768).with_pricing(Pricing::micro_usd(500000, 1200000, 100000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, Some("minimal")), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"maxTokensField\":\"max_tokens\",\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":true,\"supportsStore\":false,\"supportsStrictMode\":true,\"supportsUsageInStreaming\":true,\"thinkingFormat\":\"openai\"}"),
    ModelSpec::new("zai-org/GLM-4.7", "GLM 4.7").with_limits(200000, 200000).with_pricing(Pricing::micro_usd(600000, 2200000, 120000, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, Some("off")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"chatTemplateArgs\":{\"enable_thinking\":{\"$var\":\"thinking.enabled\"}},\"maxTokensField\":\"max_tokens\",\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":true,\"supportsUsageInStreaming\":true,\"thinkingFormat\":\"baseten\"}"),
    ModelSpec::new("zai-org/GLM-5", "GLM 5").with_limits(202800, 202800).with_pricing(Pricing::micro_usd(950000, 3150000, 200000, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, Some("off")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"chatTemplateArgs\":{\"enable_thinking\":{\"$var\":\"thinking.enabled\"}},\"maxTokensField\":\"max_tokens\",\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":true,\"supportsUsageInStreaming\":true,\"thinkingFormat\":\"baseten\"}"),
    ModelSpec::new("zai-org/GLM-5.1", "GLM 5.1").with_limits(202800, 202800).with_pricing(Pricing::micro_usd(1300000, 4300000, 260000, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, Some("off")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"chatTemplateArgs\":{\"enable_thinking\":{\"$var\":\"thinking.enabled\"}},\"maxTokensField\":\"max_tokens\",\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":true,\"supportsUsageInStreaming\":true,\"thinkingFormat\":\"baseten\"}"),
    ModelSpec::new("zai-org/GLM-5.2", "GLM 5.2").with_limits(1048576, 262144).with_pricing(Pricing::micro_usd(1400000, 4400000, 300000, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"chatTemplateArgs\":{\"enable_thinking\":{\"$var\":\"thinking.enabled\"}},\"maxTokensField\":\"max_tokens\",\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":true,\"supportsStore\":false,\"supportsStrictMode\":true,\"supportsUsageInStreaming\":true,\"thinkingFormat\":\"baseten\"}"),
    ModelSpec::new("zai-org/GLM-5.2-Fast", "GLM 5.2 Fast").with_limits(1048576, 262144).with_pricing(Pricing::micro_usd(2100000, 6600000, 210000, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"chatTemplateArgs\":{\"enable_thinking\":{\"$var\":\"thinking.enabled\"}},\"maxTokensField\":\"max_tokens\",\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":true,\"supportsStore\":false,\"supportsStrictMode\":true,\"supportsUsageInStreaming\":true,\"thinkingFormat\":\"baseten\"}"),
    ModelSpec::new("zai-org/GLM-5.3", "GLM 5.3").with_limits(1048576, 262144).with_pricing(Pricing::micro_usd(1400000, 4400000, 140000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"maxTokensField\":\"max_tokens\",\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":true,\"supportsStore\":false,\"supportsStrictMode\":true,\"supportsUsageInStreaming\":true,\"thinkingFormat\":\"openai\"}"),
    ModelSpec::new("zai-org/GLM-5.3-Fast", "GLM 5.3 Fast").with_limits(1048576, 262144).with_pricing(Pricing::micro_usd(2100000, 6600000, 0, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"maxTokensField\":\"max_tokens\",\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":true,\"supportsStore\":false,\"supportsStrictMode\":true,\"supportsUsageInStreaming\":true,\"thinkingFormat\":\"openai\"}"),
    ModelSpec::new("zai-org/GLM-5.3-Flash", "GLM 5.3 Flash").with_limits(1048576, 131072).with_pricing(Pricing::micro_usd(150000, 500000, 0, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"maxTokensField\":\"max_tokens\",\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":true,\"supportsStore\":false,\"supportsStrictMode\":true,\"supportsUsageInStreaming\":true,\"thinkingFormat\":\"openai\"}"),
];

pub(crate) const CEREBRAS_MODELS: &[ModelSpec] = &[
    ModelSpec::new("gpt-oss-120b", "GPT OSS 120B")
        .with_limits(131072, 40960)
        .with_pricing(Pricing::micro_usd(350000, 750000, 0, 0))
        .with_reasoning(true)
        .with_input_image(false)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, None),
            (ThinkingLevel::Minimal, None),
            (ThinkingLevel::Low, Some("low")),
            (ThinkingLevel::Medium, Some("medium")),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, None),
            (ThinkingLevel::Max, None),
        ])
        .with_compat("{\"supportsDeveloperRole\":false,\"supportsStore\":false}"),
    ModelSpec::new("qwen-3.8-27b", "Qwen3.8 27B")
        .with_limits(131072, 40960)
        .with_pricing(Pricing::micro_usd(990000, 1490000, 990000, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, Some("none")),
            (ThinkingLevel::Minimal, None),
            (ThinkingLevel::Low, Some("low")),
            (ThinkingLevel::Medium, Some("medium")),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, None),
            (ThinkingLevel::Max, None),
        ])
        .with_compat("{\"supportsDeveloperRole\":false,\"supportsStore\":false}"),
];

// MULTI-API: upstream routes `cloudflare-ai-gateway` across anthropic-messages, openai-completions, openai-responses; rows carry their own family via `.with_api(...)`.
pub(crate) const CLOUDFLARE_AI_GATEWAY_MODELS: &[ModelSpec] = &[
    ModelSpec::new("claude-fable-5", "Claude Fable 5").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(10000000, 50000000, 1000000, 12500000)).with_reasoning(true).with_api(Api::AnthropicMessages).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"forceAdaptiveThinking\":true,\"sendSessionAffinityHeaders\":true}"),
    ModelSpec::new("claude-fable-5-1", "Claude Fable 5.1").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(10000000, 50000000, 250000, 12500000)).with_reasoning(true).with_api(Api::AnthropicMessages).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"forceAdaptiveThinking\":true,\"sendSessionAffinityHeaders\":true}"),
    ModelSpec::new("claude-haiku-4-5", "Claude Haiku 4.5 (latest)").with_limits(200000, 64000).with_pricing(Pricing::micro_usd(1000000, 5000000, 100000, 1250000)).with_reasoning(true).with_api(Api::AnthropicMessages).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true}"),
    ModelSpec::new("claude-haiku-5-5", "Claude Haiku 5.5").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(100000, 500000, 10000, 125000)).with_reasoning(true).with_api(Api::AnthropicMessages).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"forceAdaptiveThinking\":true,\"sendSessionAffinityHeaders\":true,\"supportsTemperature\":false}"),
    ModelSpec::new("claude-opus-4-5", "Claude Opus 4.5 (latest)").with_limits(200000, 64000).with_pricing(Pricing::micro_usd(5000000, 25000000, 500000, 6250000)).with_reasoning(true).with_api(Api::AnthropicMessages).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true}"),
    ModelSpec::new("claude-opus-4-6", "Claude Opus 4.6").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(5000000, 25000000, 500000, 6250000)).with_reasoning(true).with_api(Api::AnthropicMessages).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Max, Some("max"))]).with_compat("{\"forceAdaptiveThinking\":true,\"sendSessionAffinityHeaders\":true}"),
    ModelSpec::new("claude-opus-4-7", "Claude Opus 4.7").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(5000000, 25000000, 500000, 6250000)).with_reasoning(true).with_api(Api::AnthropicMessages).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"forceAdaptiveThinking\":true,\"sendSessionAffinityHeaders\":true,\"supportsTemperature\":false}"),
    ModelSpec::new("claude-opus-4-8", "Claude Opus 4.8").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(5000000, 25000000, 500000, 6250000)).with_reasoning(true).with_api(Api::AnthropicMessages).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"forceAdaptiveThinking\":true,\"sendSessionAffinityHeaders\":true,\"supportsTemperature\":false}"),
    ModelSpec::new("claude-opus-5", "Claude Opus 5").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(5000000, 25000000, 500000, 6250000)).with_reasoning(true).with_api(Api::AnthropicMessages).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"forceAdaptiveThinking\":true,\"sendSessionAffinityHeaders\":true,\"supportsTemperature\":false}"),
    ModelSpec::new("claude-opus-5-5", "Claude Opus 5.5").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(4000000, 20000000, 200000, 5000000)).with_reasoning(true).with_api(Api::AnthropicMessages).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"forceAdaptiveThinking\":true,\"sendSessionAffinityHeaders\":true,\"supportsTemperature\":false}"),
    ModelSpec::new("claude-sonnet-4-5", "Claude Sonnet 4.5 (latest)").with_limits(200000, 64000).with_pricing(Pricing::micro_usd(3000000, 15000000, 300000, 3750000)).with_reasoning(true).with_api(Api::AnthropicMessages).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true}"),
    ModelSpec::new("claude-sonnet-4-6", "Claude Sonnet 4.6").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(3000000, 15000000, 300000, 3750000)).with_reasoning(true).with_api(Api::AnthropicMessages).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Max, Some("max"))]).with_compat("{\"forceAdaptiveThinking\":true,\"sendSessionAffinityHeaders\":true}"),
    ModelSpec::new("claude-sonnet-5", "Claude Sonnet 5").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(2000000, 10000000, 200000, 2500000)).with_reasoning(true).with_api(Api::AnthropicMessages).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"forceAdaptiveThinking\":true,\"sendSessionAffinityHeaders\":true}"),
    ModelSpec::new("claude-sonnet-5-5", "Claude Sonnet 5.5").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(2000000, 10000000, 200000, 2500000)).with_reasoning(true).with_api(Api::AnthropicMessages).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"forceAdaptiveThinking\":true,\"sendSessionAffinityHeaders\":true,\"supportsTemperature\":false}"),
    ModelSpec::new("gpt-4.1", "GPT-4.1").with_limits(1047576, 32768).with_pricing(Pricing::micro_usd(2000000, 8000000, 500000, 0)).with_reasoning(false).with_api(Api::OpenAiResponses).with_input_image(true).with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("gpt-4.1-mini", "GPT-4.1 mini").with_limits(1047576, 32768).with_pricing(Pricing::micro_usd(400000, 1600000, 100000, 0)).with_reasoning(false).with_api(Api::OpenAiResponses).with_input_image(true).with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("gpt-4.1-nano", "GPT-4.1 nano").with_limits(1000000, 32768).with_pricing(Pricing::micro_usd(100000, 400000, 25000, 0)).with_reasoning(false).with_api(Api::OpenAiResponses).with_input_image(true).with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("gpt-4o", "GPT-4o").with_limits(128000, 16384).with_pricing(Pricing::micro_usd(1250000, 5000000, 625000, 0)).with_reasoning(false).with_api(Api::OpenAiResponses).with_input_image(true).with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("gpt-4o-mini", "GPT-4o mini").with_limits(128000, 16384).with_pricing(Pricing::micro_usd(75000, 300000, 37500, 0)).with_reasoning(false).with_api(Api::OpenAiResponses).with_input_image(true).with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("gpt-5", "GPT-5").with_limits(128000, 128000).with_pricing(Pricing::micro_usd(1250000, 10000000, 125000, 0)).with_reasoning(true).with_api(Api::OpenAiResponses).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, Some("minimal")), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"supportsOpenAIGrammarTools\":true,\"supportsStrictMode\":true}"),
    ModelSpec::new("gpt-5-mini", "GPT-5 Mini").with_limits(128000, 128000).with_pricing(Pricing::micro_usd(250000, 2000000, 25000, 0)).with_reasoning(true).with_api(Api::OpenAiResponses).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, Some("minimal")), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"supportsOpenAIGrammarTools\":true,\"supportsStrictMode\":true}"),
    ModelSpec::new("gpt-5-nano", "GPT-5 Nano").with_limits(128000, 128000).with_pricing(Pricing::micro_usd(50000, 400000, 5000, 0)).with_reasoning(true).with_api(Api::OpenAiResponses).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, Some("minimal")), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"supportsOpenAIGrammarTools\":true,\"supportsStrictMode\":true}"),
    ModelSpec::new("gpt-5.1", "GPT-5.1").with_limits(128000, 128000).with_pricing(Pricing::micro_usd(1250000, 10000000, 125000, 0)).with_reasoning(true).with_api(Api::OpenAiResponses).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"supportsOpenAIGrammarTools\":true,\"supportsStrictMode\":true}"),
    ModelSpec::new("gpt-5.4", "GPT-5.4").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(2500000, 15000000, 250000, 0)).with_reasoning(true).with_api(Api::OpenAiResponses).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"supportsOpenAIGrammarTools\":true,\"supportsStrictMode\":true}"),
    ModelSpec::new("gpt-5.4-mini", "GPT-5.4 mini").with_limits(128000, 128000).with_pricing(Pricing::micro_usd(750000, 4500000, 75000, 0)).with_reasoning(true).with_api(Api::OpenAiResponses).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"supportsOpenAIGrammarTools\":true,\"supportsStrictMode\":true}"),
    ModelSpec::new("gpt-5.4-nano", "GPT-5.4 nano").with_limits(128000, 128000).with_pricing(Pricing::micro_usd(200000, 1250000, 20000, 0)).with_reasoning(true).with_api(Api::OpenAiResponses).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"supportsOpenAIGrammarTools\":true,\"supportsStrictMode\":true}"),
    ModelSpec::new("gpt-5.4-pro", "GPT-5.4 Pro").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(30000000, 180000000, 0, 0)).with_reasoning(true).with_api(Api::OpenAiResponses).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"supportsOpenAIGrammarTools\":true,\"supportsStrictMode\":true}"),
    ModelSpec::new("gpt-5.5", "GPT-5.5").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(5000000, 30000000, 0, 0)).with_reasoning(true).with_api(Api::OpenAiResponses).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"supportsOpenAIGrammarTools\":true,\"supportsStrictMode\":true}"),
    ModelSpec::new("gpt-5.5-pro", "GPT-5.5 Pro").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(30000000, 180000000, 0, 0)).with_reasoning(true).with_api(Api::OpenAiResponses).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"supportsOpenAIGrammarTools\":true,\"supportsStrictMode\":true}"),
    ModelSpec::new("gpt-5.6-luna", "GPT-5.6 Luna").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(200000, 1200000, 20000, 250000)).with_reasoning(true).with_api(Api::OpenAiResponses).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"supportsOpenAIGrammarTools\":true,\"supportsStrictMode\":true}"),
    ModelSpec::new("gpt-5.6-sol", "GPT-5.6 Sol").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(4000000, 20000000, 400000, 5000000)).with_reasoning(true).with_api(Api::OpenAiResponses).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"supportsOpenAIGrammarTools\":true,\"supportsStrictMode\":true}"),
    ModelSpec::new("gpt-5.6-terra", "GPT-5.6 Terra").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(2000000, 12000000, 200000, 2500000)).with_reasoning(true).with_api(Api::OpenAiResponses).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"supportsOpenAIGrammarTools\":true,\"supportsStrictMode\":true}"),
    ModelSpec::new("gpt-6-astra", "GPT-6 Astra").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(10000000, 50000000, 1000000, 12500000)).with_reasoning(true).with_api(Api::OpenAiResponses).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"supportsOpenAIGrammarTools\":true,\"supportsStrictMode\":true}"),
    ModelSpec::new("gpt-6-luna", "GPT-6 Luna").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(100000, 500000, 10000, 125000)).with_reasoning(true).with_api(Api::OpenAiResponses).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"supportsOpenAIGrammarTools\":true,\"supportsStrictMode\":true}"),
    ModelSpec::new("gpt-6-sol", "GPT-6 Sol").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(2000000, 10000000, 200000, 2500000)).with_reasoning(true).with_api(Api::OpenAiResponses).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"supportsOpenAIGrammarTools\":true,\"supportsStrictMode\":true}"),
    ModelSpec::new("gpt-6.1-sol", "GPT-6.1 Sol").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(2000000, 10000000, 100000, 2500000)).with_reasoning(true).with_api(Api::OpenAiResponses).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"supportsOpenAIGrammarTools\":true,\"supportsStrictMode\":true}"),
    ModelSpec::new("o3", "o3").with_limits(200000, 100000).with_pricing(Pricing::micro_usd(2000000, 8000000, 500000, 0)).with_reasoning(true).with_api(Api::OpenAiResponses).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("o3-mini", "o3-mini").with_limits(200000, 100000).with_pricing(Pricing::micro_usd(1100000, 4400000, 550000, 0)).with_reasoning(true).with_api(Api::OpenAiResponses).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("o4-mini", "o4-mini").with_limits(200000, 100000).with_pricing(Pricing::micro_usd(1100000, 4400000, 275000, 0)).with_reasoning(true).with_api(Api::OpenAiResponses).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("workers-ai/@cf/deepseek-ai/deepseek-v4-flash-0731", "DeepSeek V4 Flash 0731").with_limits(1048576, 1048576).with_pricing(Pricing::micro_usd(440000, 1320000, 14000, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"maxTokensField\":\"max_tokens\",\"requiresReasoningContentOnAssistantMessages\":true,\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"thinkingFormat\":\"deepseek\"}"),
    ModelSpec::new("workers-ai/@cf/deepseek-ai/deepseek-v4-pro-0813", "DeepSeek V4 Pro 0813").with_limits(1048576, 1048576).with_pricing(Pricing::micro_usd(1320000, 3960000, 44000, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"maxTokensField\":\"max_tokens\",\"requiresReasoningContentOnAssistantMessages\":true,\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"thinkingFormat\":\"deepseek\"}"),
    ModelSpec::new("workers-ai/@cf/google/gemma-4-26b-a4b-it", "Gemma 4 26B A4B IT").with_limits(256000, 16384).with_pricing(Pricing::micro_usd(100000, 300000, 50000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"maxTokensField\":\"max_tokens\",\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false}"),
    ModelSpec::new("workers-ai/@cf/ibm-granite/granite-4.0-h-micro", "Granite 4.0 H Micro").with_limits(131000, 131000).with_pricing(Pricing::micro_usd(17000, 112000, 0, 0)).with_reasoning(false).with_input_image(false).with_compat("{\"maxTokensField\":\"max_tokens\",\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false}"),
    ModelSpec::new("workers-ai/@cf/meta/llama-3.3-70b-instruct-fp8-fast", "Llama 3.3 70B Instruct fp8 Fast").with_limits(24000, 24000).with_pricing(Pricing::micro_usd(293000, 2253000, 0, 0)).with_reasoning(false).with_input_image(false).with_compat("{\"maxTokensField\":\"max_tokens\",\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false}"),
    ModelSpec::new("workers-ai/@cf/meta/llama-4-scout-17b-16e-instruct", "Llama 4 Scout 17B 16E Instruct").with_limits(131000, 16384).with_pricing(Pricing::micro_usd(270000, 850000, 0, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"maxTokensField\":\"max_tokens\",\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false}"),
    ModelSpec::new("workers-ai/@cf/mistralai/mistral-small-3.1-24b-instruct", "Mistral Small 3.1 24B Instruct").with_limits(128000, 128000).with_pricing(Pricing::micro_usd(351000, 555000, 0, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"maxTokensField\":\"max_tokens\",\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false}"),
    ModelSpec::new("workers-ai/@cf/moonshotai/kimi-k2.6", "Kimi K2.6").with_limits(262144, 256000).with_pricing(Pricing::micro_usd(950000, 4000000, 160000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"maxTokensField\":\"max_tokens\",\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false}"),
    ModelSpec::new("workers-ai/@cf/moonshotai/kimi-k2.7-code", "Kimi K2.7 Code").with_limits(262144, 262144).with_pricing(Pricing::micro_usd(950000, 4000000, 190000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"maxTokensField\":\"max_tokens\",\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false}"),
    ModelSpec::new("workers-ai/@cf/nvidia/nemotron-3-120b-a12b", "Nemotron 3 Super 120B").with_limits(256000, 256000).with_pricing(Pricing::micro_usd(500000, 1500000, 0, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"maxTokensField\":\"max_tokens\",\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false}"),
    ModelSpec::new("workers-ai/@cf/openai/gpt-oss-120b", "GPT OSS 120B").with_limits(128000, 16384).with_pricing(Pricing::micro_usd(350000, 750000, 0, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"maxTokensField\":\"max_tokens\",\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false}"),
    ModelSpec::new("workers-ai/@cf/openai/gpt-oss-20b", "GPT OSS 20B").with_limits(128000, 16384).with_pricing(Pricing::micro_usd(200000, 300000, 0, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"maxTokensField\":\"max_tokens\",\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false}"),
    ModelSpec::new("workers-ai/@cf/qwen/qwen3-30b-a3b-fp8", "Qwen3 30B A3b fp8").with_limits(32768, 32768).with_pricing(Pricing::micro_usd(50900, 335000, 0, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"maxTokensField\":\"max_tokens\",\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false}"),
    ModelSpec::new("workers-ai/@cf/qwen/qwen3.8-27b", "Qwen3.8 27B").with_limits(262144, 262144).with_pricing(Pricing::micro_usd(450000, 3200000, 50000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"maxTokensField\":\"max_tokens\",\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false}"),
    ModelSpec::new("workers-ai/@cf/zai-org/glm-4.7-flash", "GLM-4.7-Flash").with_limits(131072, 131072).with_pricing(Pricing::micro_usd(60500, 400000, 0, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"maxTokensField\":\"max_tokens\",\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false}"),
    ModelSpec::new("workers-ai/@cf/zai-org/glm-5.2", "Glm 5.2").with_limits(262144, 256000).with_pricing(Pricing::micro_usd(1400000, 4400000, 260000, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"maxTokensField\":\"max_tokens\",\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false}"),
    ModelSpec::new("workers-ai/@cf/zai-org/glm-5.3", "Glm 5.3").with_limits(1048576, 1048576).with_pricing(Pricing::micro_usd(1400000, 4400000, 260000, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"maxTokensField\":\"max_tokens\",\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false}"),
    ModelSpec::new("workers-ai/@cf/zai-org/glm-5.3-flash", "Glm 5.3 Flash").with_limits(1048576, 1048576).with_pricing(Pricing::micro_usd(150000, 500000, 30000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"maxTokensField\":\"max_tokens\",\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false}"),
];

pub(crate) const CLOUDFLARE_WORKERS_AI_MODELS: &[ModelSpec] = &[
    ModelSpec::new("@cf/deepseek-ai/deepseek-v4-flash-0731", "DeepSeek V4 Flash 0731").with_limits(1048576, 1048576).with_pricing(Pricing::micro_usd(440000, 1320000, 14000, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"requiresReasoningContentOnAssistantMessages\":true,\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsStore\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"deepseek\"}"),
    ModelSpec::new("@cf/deepseek-ai/deepseek-v4-pro-0813", "DeepSeek V4 Pro 0813").with_limits(1048576, 1048576).with_pricing(Pricing::micro_usd(1320000, 3960000, 44000, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"requiresReasoningContentOnAssistantMessages\":true,\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsStore\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"deepseek\"}"),
    ModelSpec::new("@cf/google/gemma-4-26b-a4b-it", "Gemma 4 26B A4B IT").with_limits(256000, 16384).with_pricing(Pricing::micro_usd(100000, 300000, 50000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsStore\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("@cf/ibm-granite/granite-4.0-h-micro", "Granite 4.0 H Micro").with_limits(131000, 131000).with_pricing(Pricing::micro_usd(17000, 112000, 0, 0)).with_reasoning(false).with_input_image(false).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsStore\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("@cf/meta/llama-3.3-70b-instruct-fp8-fast", "Llama 3.3 70B Instruct fp8 Fast").with_limits(24000, 24000).with_pricing(Pricing::micro_usd(293000, 2253000, 0, 0)).with_reasoning(false).with_input_image(false).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsStore\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("@cf/meta/llama-4-scout-17b-16e-instruct", "Llama 4 Scout 17B 16E Instruct").with_limits(131000, 16384).with_pricing(Pricing::micro_usd(270000, 850000, 0, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsStore\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("@cf/mistralai/mistral-small-3.1-24b-instruct", "Mistral Small 3.1 24B Instruct").with_limits(128000, 128000).with_pricing(Pricing::micro_usd(351000, 555000, 0, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsStore\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("@cf/moonshotai/kimi-k2.6", "Kimi K2.6").with_limits(262144, 256000).with_pricing(Pricing::micro_usd(950000, 4000000, 160000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsStore\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("@cf/moonshotai/kimi-k2.7-code", "Kimi K2.7 Code").with_limits(262144, 262144).with_pricing(Pricing::micro_usd(950000, 4000000, 190000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsStore\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("@cf/nvidia/nemotron-3-120b-a12b", "Nemotron 3 Super 120B").with_limits(256000, 256000).with_pricing(Pricing::micro_usd(500000, 1500000, 0, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsStore\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("@cf/openai/gpt-oss-120b", "GPT OSS 120B").with_limits(128000, 16384).with_pricing(Pricing::micro_usd(350000, 750000, 0, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsStore\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("@cf/openai/gpt-oss-20b", "GPT OSS 20B").with_limits(128000, 16384).with_pricing(Pricing::micro_usd(200000, 300000, 0, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsStore\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("@cf/qwen/qwen3-30b-a3b-fp8", "Qwen3 30B A3b fp8").with_limits(32768, 32768).with_pricing(Pricing::micro_usd(50900, 335000, 0, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsStore\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("@cf/qwen/qwen3.8-27b", "Qwen3.8 27B").with_limits(262144, 262144).with_pricing(Pricing::micro_usd(450000, 3200000, 50000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, None), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsStore\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("@cf/zai-org/glm-4.7-flash", "GLM-4.7-Flash").with_limits(131072, 131072).with_pricing(Pricing::micro_usd(60500, 400000, 0, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsStore\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("@cf/zai-org/glm-5.2", "Glm 5.2").with_limits(262144, 256000).with_pricing(Pricing::micro_usd(1400000, 4400000, 260000, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsStore\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("@cf/zai-org/glm-5.3", "Glm 5.3").with_limits(1048576, 1048576).with_pricing(Pricing::micro_usd(1400000, 4400000, 260000, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsStore\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("@cf/zai-org/glm-5.3-flash", "Glm 5.3 Flash").with_limits(1048576, 1048576).with_pricing(Pricing::micro_usd(150000, 500000, 30000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsStore\":false,\"supportsStrictMode\":true}"),
];

pub(crate) const DEEPSEEK_MODELS: &[ModelSpec] = &[
    ModelSpec::new("deepseek-flash", "DeepSeek V4.1 Flash").with_limits(1000000, 384000).with_pricing(Pricing::micro_usd(300000, 1200000, 6000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"maxTokensField\":\"max_tokens\",\"requiresReasoningContentOnAssistantMessages\":true,\"supportsDeveloperRole\":false,\"supportsStore\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"deepseek\"}"),
    ModelSpec::new("deepseek-v4-pro", "DeepSeek V4 Pro").with_limits(1000000, 384000).with_pricing(Pricing::micro_usd(1320000, 3960000, 44000, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"maxTokensField\":\"max_tokens\",\"requiresReasoningContentOnAssistantMessages\":true,\"supportsDeveloperRole\":false,\"supportsMidConvoSystemMessages\":true,\"supportsStore\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"deepseek\"}"),
    // port-only: absent from the upstream snapshot
    ModelSpec::new("deepseek-chat", "DeepSeek Chat").with_limits(128000, 32768),
    // port-only: absent from the upstream snapshot
    ModelSpec::new("deepseek-r1", "DeepSeek R1").with_limits(128000, 65536),
    // port-only: absent from the upstream snapshot
    ModelSpec::new("deepseek-v3.2", "DeepSeek V3.2").with_limits(128000, 65536),
    // port-only: absent from the upstream snapshot
    ModelSpec::new("deepseek-v4-flash", "DeepSeek V4 Flash").with_limits(1000000, 384000).with_reasoning(true),
];

// MULTI-API: upstream routes `fireworks` across anthropic-messages, openai-completions; rows carry their own family via `.with_api(...)`.
pub(crate) const FIREWORKS_MODELS: &[ModelSpec] = &[
    ModelSpec::new("accounts/fireworks/models/deepseek-v4p1-flash", "DeepSeek V4.1 Flash").with_limits(1000000, 384000).with_pricing(Pricing::micro_usd(300000, 1200000, 6000, 0)).with_reasoning(true).with_api(Api::AnthropicMessages).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"allowEmptySignature\":true,\"forceAdaptiveThinking\":true,\"sendSessionAffinityHeaders\":true,\"supportsCacheControlOnTools\":false,\"supportsEagerToolInputStreaming\":false,\"supportsLongCacheRetention\":false}"),
    ModelSpec::new("accounts/fireworks/models/ember-1", "Ember-1").with_limits(1048576, 131072).with_pricing(Pricing::micro_usd(3000000, 15000000, 300000, 0)).with_reasoning(true).with_api(Api::AnthropicMessages).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"allowEmptySignature\":true,\"forceAdaptiveThinking\":true,\"sendSessionAffinityHeaders\":true,\"supportsCacheControlOnTools\":false,\"supportsEagerToolInputStreaming\":false,\"supportsLongCacheRetention\":false}"),
    ModelSpec::new("accounts/fireworks/models/glm-5p3", "GLM 5.3").with_limits(1048573, 262144).with_pricing(Pricing::micro_usd(1400000, 4400000, 260000, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsStore\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("accounts/fireworks/models/glm-5p3-flash", "GLM 5.3 Flash").with_limits(1048573, 131072).with_pricing(Pricing::micro_usd(150000, 500000, 30000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsStore\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("accounts/fireworks/models/gpt-oss-120b", "GPT OSS 120B").with_limits(131072, 32768).with_pricing(Pricing::micro_usd(150000, 600000, 15000, 0)).with_reasoning(true).with_api(Api::AnthropicMessages).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"allowEmptySignature\":true,\"forceAdaptiveThinking\":true,\"sendSessionAffinityHeaders\":true,\"supportsCacheControlOnTools\":false,\"supportsEagerToolInputStreaming\":false,\"supportsLongCacheRetention\":false}"),
    ModelSpec::new("accounts/fireworks/models/inkling", "Inkling").with_limits(1048576, 1048576).with_pricing(Pricing::micro_usd(1000000, 4050000, 170000, 0)).with_reasoning(true).with_api(Api::AnthropicMessages).with_input_image(true).with_compat("{\"allowEmptySignature\":true,\"sendSessionAffinityHeaders\":true,\"supportsCacheControlOnTools\":false,\"supportsEagerToolInputStreaming\":false,\"supportsLongCacheRetention\":false}"),
    ModelSpec::new("accounts/fireworks/models/kimi-k3", "Kimi K3").with_limits(1048576, 131072).with_pricing(Pricing::micro_usd(3000000, 15000000, 300000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"requiresReasoningContentOnAssistantMessages\":true,\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsMidConvoSystemMessages\":true,\"supportsMidConvoToolAdditions\":true,\"supportsStore\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openai\"}"),
    ModelSpec::new("accounts/fireworks/models/minimax-m3", "MiniMax-M3").with_limits(512000, 512000).with_pricing(Pricing::micro_usd(300000, 1200000, 60000, 0)).with_reasoning(true).with_api(Api::AnthropicMessages).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"allowEmptySignature\":true,\"forceAdaptiveThinking\":true,\"sendSessionAffinityHeaders\":true,\"supportsCacheControlOnTools\":false,\"supportsEagerToolInputStreaming\":false,\"supportsLongCacheRetention\":false}"),
    ModelSpec::new("accounts/fireworks/models/nemotron-3-ultra-nvfp4", "Nemotron 3 Ultra 550B A55B").with_limits(262144, 128000).with_pricing(Pricing::micro_usd(600000, 2400000, 120000, 0)).with_reasoning(true).with_api(Api::AnthropicMessages).with_input_image(false).with_compat("{\"allowEmptySignature\":true,\"sendSessionAffinityHeaders\":true,\"supportsCacheControlOnTools\":false,\"supportsEagerToolInputStreaming\":false,\"supportsLongCacheRetention\":false}"),
    ModelSpec::new("accounts/fireworks/models/nemotron-lightning-3p5-30b-a3b", "Nemotron 3.5 Lightning 30B A3B").with_limits(262144, 262144).with_pricing(Pricing::micro_usd(50000, 200000, 10000, 0)).with_reasoning(true).with_api(Api::AnthropicMessages).with_input_image(false).with_compat("{\"allowEmptySignature\":true,\"sendSessionAffinityHeaders\":true,\"supportsCacheControlOnTools\":false,\"supportsEagerToolInputStreaming\":false,\"supportsLongCacheRetention\":false}"),
    ModelSpec::new("accounts/fireworks/models/qwen3p8-2p4t-a95b", "Qwen3.8 2.4T A95B").with_limits(262144, 131072).with_pricing(Pricing::micro_usd(2000000, 6000000, 250000, 0)).with_reasoning(true).with_api(Api::AnthropicMessages).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, None), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"allowEmptySignature\":true,\"forceAdaptiveThinking\":true,\"sendSessionAffinityHeaders\":true,\"supportsCacheControlOnTools\":false,\"supportsEagerToolInputStreaming\":false,\"supportsLongCacheRetention\":false}"),
    ModelSpec::new("accounts/fireworks/models/qwen3p8-max", "Qwen3.8 Max").with_limits(262144, 131072).with_pricing(Pricing::micro_usd(2000000, 6000000, 250000, 0)).with_reasoning(true).with_api(Api::AnthropicMessages).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, None), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"allowEmptySignature\":true,\"forceAdaptiveThinking\":true,\"sendSessionAffinityHeaders\":true,\"supportsCacheControlOnTools\":false,\"supportsEagerToolInputStreaming\":false,\"supportsLongCacheRetention\":false}"),
    ModelSpec::new("accounts/fireworks/routers/deepseek-flash-latest", "DeepSeek Flash Latest").with_limits(1000000, 384000).with_pricing(Pricing::micro_usd(300000, 1200000, 6000, 0)).with_reasoning(true).with_api(Api::AnthropicMessages).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"allowEmptySignature\":true,\"forceAdaptiveThinking\":true,\"sendSessionAffinityHeaders\":true,\"supportsCacheControlOnTools\":false,\"supportsEagerToolInputStreaming\":false,\"supportsLongCacheRetention\":false}"),
    ModelSpec::new("accounts/fireworks/routers/glm-5p3-fast", "GLM 5.3 Fast").with_limits(1048572, 262144).with_pricing(Pricing::micro_usd(2100000, 6600000, 390000, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsStore\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("accounts/fireworks/routers/glm-fast-latest", "GLM 5.3 Fast (Latest)").with_limits(1048572, 262144).with_pricing(Pricing::micro_usd(2100000, 6600000, 390000, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsStore\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("accounts/fireworks/routers/glm-flash-latest", "GLM Flash Latest (GLM 5.3 Flash)").with_limits(1048573, 131072).with_pricing(Pricing::micro_usd(150000, 500000, 30000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsStore\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("accounts/fireworks/routers/glm-latest", "GLM Latest").with_limits(1048573, 262144).with_pricing(Pricing::micro_usd(1400000, 4400000, 260000, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsStore\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("accounts/fireworks/routers/kimi-fast-latest", "Kimi Fast Latest").with_limits(1048576, 131072).with_pricing(Pricing::micro_usd(4500000, 22500000, 450000, 0)).with_reasoning(true).with_api(Api::AnthropicMessages).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"allowEmptySignature\":true,\"forceAdaptiveThinking\":true,\"sendSessionAffinityHeaders\":true,\"supportsCacheControlOnTools\":false,\"supportsEagerToolInputStreaming\":false,\"supportsLongCacheRetention\":false}"),
    ModelSpec::new("accounts/fireworks/routers/kimi-k3-fast", "Kimi K3 Fast").with_limits(1048576, 131072).with_pricing(Pricing::micro_usd(4500000, 22500000, 450000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"requiresReasoningContentOnAssistantMessages\":true,\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsMidConvoSystemMessages\":true,\"supportsMidConvoToolAdditions\":true,\"supportsStore\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openai\"}"),
    ModelSpec::new("accounts/fireworks/routers/kimi-latest", "Kimi Latest").with_limits(1048576, 131072).with_pricing(Pricing::micro_usd(3000000, 15000000, 300000, 0)).with_reasoning(true).with_api(Api::AnthropicMessages).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"allowEmptySignature\":true,\"forceAdaptiveThinking\":true,\"sendSessionAffinityHeaders\":true,\"supportsCacheControlOnTools\":false,\"supportsEagerToolInputStreaming\":false,\"supportsLongCacheRetention\":false}"),
    ModelSpec::new("accounts/fireworks/routers/minimax-latest", "MiniMax Latest").with_limits(512000, 512000).with_pricing(Pricing::micro_usd(300000, 1200000, 60000, 0)).with_reasoning(true).with_api(Api::AnthropicMessages).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"allowEmptySignature\":true,\"forceAdaptiveThinking\":true,\"sendSessionAffinityHeaders\":true,\"supportsCacheControlOnTools\":false,\"supportsEagerToolInputStreaming\":false,\"supportsLongCacheRetention\":false}"),
    ModelSpec::new("accounts/fireworks/routers/qwen-max-latest", "Qwen Max Latest (Qwen3.8 Max)").with_limits(262144, 131072).with_pricing(Pricing::micro_usd(2000000, 6000000, 250000, 0)).with_reasoning(true).with_api(Api::AnthropicMessages).with_input_image(true).with_compat("{\"allowEmptySignature\":true,\"sendSessionAffinityHeaders\":true,\"supportsCacheControlOnTools\":false,\"supportsEagerToolInputStreaming\":false,\"supportsLongCacheRetention\":false}"),
];

// MULTI-API: upstream routes `github-copilot` across anthropic-messages, openai-completions, openai-responses; rows carry their own family via `.with_api(...)`.
pub(crate) const GITHUB_COPILOT_MODELS: &[ModelSpec] = &[
    ModelSpec::new("claude-fable-5", "Claude Fable 5").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(10000000, 50000000, 1000000, 12500000)).with_reasoning(true).with_api(Api::AnthropicMessages).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"forceAdaptiveThinking\":true,\"supportsMidConvoSystemMessages\":true}"),
    ModelSpec::new("claude-fable-5.1", "Claude Fable 5.1").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(10000000, 50000000, 250000, 12500000)).with_reasoning(true).with_api(Api::AnthropicMessages).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"forceAdaptiveThinking\":true,\"supportsMidConvoSystemMessages\":true}"),
    ModelSpec::new("claude-haiku-4.5", "Claude Haiku 4.5 (latest)").with_limits(200000, 64000).with_pricing(Pricing::micro_usd(1000000, 5000000, 100000, 1250000)).with_reasoning(true).with_api(Api::AnthropicMessages).with_input_image(true).with_compat("{\"supportsEagerToolInputStreaming\":false}"),
    ModelSpec::new("claude-haiku-5.5", "Claude Haiku 5.5").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(100000, 500000, 10000, 125000)).with_reasoning(true).with_api(Api::AnthropicMessages).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"forceAdaptiveThinking\":true,\"supportsMidConvoSystemMessages\":true,\"supportsTemperature\":false}"),
    ModelSpec::new("claude-opus-4.7", "Claude Opus 4.7").with_limits(1000000, 32000).with_pricing(Pricing::micro_usd(5000000, 25000000, 500000, 6250000)).with_reasoning(true).with_api(Api::AnthropicMessages).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max")), (ThinkingLevel::Minimal, Some("low"))]).with_compat("{\"forceAdaptiveThinking\":true,\"supportsTemperature\":false}"),
    ModelSpec::new("claude-opus-4.8", "Claude Opus 4.8").with_limits(1000000, 64000).with_pricing(Pricing::micro_usd(5000000, 25000000, 500000, 6250000)).with_reasoning(true).with_api(Api::AnthropicMessages).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max")), (ThinkingLevel::Minimal, Some("low"))]).with_compat("{\"forceAdaptiveThinking\":true,\"supportsMidConvoSystemMessages\":true,\"supportsTemperature\":false}"),
    ModelSpec::new("claude-opus-5", "Claude Opus 5").with_limits(1000000, 64000).with_pricing(Pricing::micro_usd(5000000, 25000000, 500000, 6250000)).with_reasoning(true).with_api(Api::AnthropicMessages).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max")), (ThinkingLevel::Minimal, Some("low"))]).with_compat("{\"forceAdaptiveThinking\":true,\"supportsMidConvoSystemMessages\":true,\"supportsTemperature\":false}"),
    ModelSpec::new("claude-opus-5.5", "Claude Opus 5.5").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(4000000, 20000000, 200000, 5000000)).with_reasoning(true).with_api(Api::AnthropicMessages).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"forceAdaptiveThinking\":true,\"supportsMidConvoSystemMessages\":true,\"supportsTemperature\":false}"),
    ModelSpec::new("claude-sonnet-4.6", "Claude Sonnet 4.6").with_limits(1000000, 32000).with_pricing(Pricing::micro_usd(3000000, 15000000, 300000, 3750000)).with_reasoning(true).with_api(Api::AnthropicMessages).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Max, Some("max")), (ThinkingLevel::Minimal, Some("low"))]).with_compat("{\"forceAdaptiveThinking\":true}"),
    ModelSpec::new("claude-sonnet-5", "Claude Sonnet 5").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(2000000, 10000000, 200000, 2500000)).with_reasoning(true).with_api(Api::AnthropicMessages).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"forceAdaptiveThinking\":true}"),
    ModelSpec::new("claude-sonnet-5.5", "Claude Sonnet 5.5").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(2000000, 10000000, 100000, 2500000)).with_reasoning(true).with_api(Api::AnthropicMessages).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"forceAdaptiveThinking\":true,\"supportsMidConvoSystemMessages\":true,\"supportsTemperature\":false}"),
    ModelSpec::new("gemini-3.5-flash", "Gemini 3.5 Flash").with_limits(200000, 64000).with_pricing(Pricing::micro_usd(1500000, 9000000, 150000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"supportsDeveloperRole\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("gemini-3.6-flash", "Gemini 3.6 Flash").with_limits(1000000, 64000).with_pricing(Pricing::micro_usd(750000, 3750000, 75000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"supportsDeveloperRole\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("gemini-3.7-flash", "Gemini 3.7 Flash").with_limits(1000000, 64000).with_pricing(Pricing::micro_usd(750000, 3750000, 75000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"supportsDeveloperRole\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("gemini-3.8-flash", "Gemini 3.8 Flash").with_limits(1000000, 64000).with_pricing(Pricing::micro_usd(750000, 3750000, 75000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"supportsDeveloperRole\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("gemini-4-argon", "Gemini 4 Argon").with_limits(1048576, 65536).with_pricing(Pricing::micro_usd(2000000, 10000000, 100000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"supportsDeveloperRole\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("gpt-5-mini", "GPT-5 Mini").with_limits(264000, 64000).with_pricing(Pricing::micro_usd(250000, 2000000, 25000, 0)).with_reasoning(true).with_api(Api::OpenAiResponses).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, Some("low")), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"supportsOpenAIGrammarTools\":true}"),
    ModelSpec::new("gpt-5.3-codex", "GPT-5.3 Codex").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(1750000, 14000000, 175000, 0)).with_reasoning(true).with_api(Api::OpenAiResponses).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, Some("low")), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"supportsOpenAIGrammarTools\":true}"),
    ModelSpec::new("gpt-5.4", "GPT-5.4").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(2500000, 15000000, 250000, 0)).with_reasoning(true).with_api(Api::OpenAiResponses).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, Some("low")), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"supportsAdditionalTools\":true,\"supportsMidConvoSystemMessages\":true,\"supportsOpenAIGrammarTools\":true}"),
    ModelSpec::new("gpt-5.4-mini", "GPT-5.4 mini").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(750000, 4500000, 75000, 0)).with_reasoning(true).with_api(Api::OpenAiResponses).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, Some("low")), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"supportsAdditionalTools\":true,\"supportsMidConvoSystemMessages\":true,\"supportsOpenAIGrammarTools\":true}"),
    ModelSpec::new("gpt-5.4-nano", "GPT-5.4 nano").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(200000, 1250000, 20000, 0)).with_reasoning(true).with_api(Api::OpenAiResponses).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, Some("low")), (ThinkingLevel::Xhigh, Some("xhigh"))]).with_compat("{\"supportsOpenAIGrammarTools\":true}"),
    ModelSpec::new("gpt-5.5", "GPT-5.5").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(5000000, 30000000, 500000, 0)).with_reasoning(true).with_api(Api::OpenAiResponses).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, Some("low")), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"supportsAdditionalTools\":true,\"supportsMidConvoSystemMessages\":true,\"supportsOpenAIGrammarTools\":true}"),
    ModelSpec::new("gpt-5.6-luna", "GPT-5.6 Luna").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(200000, 1200000, 20000, 250000)).with_reasoning(true).with_api(Api::OpenAiResponses).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, Some("low")), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"supportsAdditionalTools\":true,\"supportsMidConvoSystemMessages\":true,\"supportsOpenAIGrammarTools\":true}"),
    ModelSpec::new("gpt-5.6-sol", "GPT-5.6 Sol").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(4000000, 20000000, 400000, 5000000)).with_reasoning(true).with_api(Api::OpenAiResponses).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, Some("low")), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"supportsAdditionalTools\":true,\"supportsMidConvoSystemMessages\":true,\"supportsOpenAIGrammarTools\":true}"),
    ModelSpec::new("gpt-5.6-terra", "GPT-5.6 Terra").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(2000000, 12000000, 200000, 2500000)).with_reasoning(true).with_api(Api::OpenAiResponses).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, Some("low")), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"supportsAdditionalTools\":true,\"supportsMidConvoSystemMessages\":true,\"supportsOpenAIGrammarTools\":true}"),
    ModelSpec::new("gpt-6-astra", "GPT-6 Astra").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(10000000, 50000000, 1000000, 12500000)).with_reasoning(true).with_api(Api::OpenAiResponses).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"supportsAdditionalTools\":true,\"supportsMidConvoSystemMessages\":true,\"supportsOpenAIGrammarTools\":true}"),
    ModelSpec::new("gpt-6-luna", "GPT-6 Luna").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(100000, 500000, 10000, 125000)).with_reasoning(true).with_api(Api::OpenAiResponses).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"supportsAdditionalTools\":true,\"supportsMidConvoSystemMessages\":true,\"supportsOpenAIGrammarTools\":true}"),
    ModelSpec::new("gpt-6-sol", "GPT-6 Sol").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(2000000, 10000000, 200000, 2500000)).with_reasoning(true).with_api(Api::OpenAiResponses).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"supportsAdditionalTools\":true,\"supportsMidConvoSystemMessages\":true,\"supportsOpenAIGrammarTools\":true}"),
    ModelSpec::new("gpt-6.1-sol", "GPT-6.1 Sol").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(2000000, 10000000, 100000, 2500000)).with_reasoning(true).with_api(Api::OpenAiResponses).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"supportsAdditionalTools\":true,\"supportsMidConvoSystemMessages\":true,\"supportsOpenAIGrammarTools\":true}"),
    ModelSpec::new("grok-4.5", "Grok 4.5").with_limits(500000, 128000).with_pricing(Pricing::micro_usd(2000000, 6000000, 500000, 0)).with_reasoning(true).with_api(Api::OpenAiResponses).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]),
    ModelSpec::new("grok-4.6", "Grok 4.6").with_limits(500000, 128000).with_pricing(Pricing::micro_usd(2000000, 6000000, 500000, 0)).with_reasoning(true).with_api(Api::OpenAiResponses).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]),
    ModelSpec::new("grok-4.7", "Grok 4.7").with_limits(500000, 128000).with_pricing(Pricing::micro_usd(2000000, 6000000, 500000, 0)).with_reasoning(true).with_api(Api::OpenAiResponses).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]),
    ModelSpec::new("kimi-k2.7-code", "Kimi K2.7 Code").with_limits(256000, 32000).with_pricing(Pricing::micro_usd(950000, 4000000, 190000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"supportsDeveloperRole\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("kimi-k3", "Kimi K3").with_limits(1048576, 131072).with_pricing(Pricing::micro_usd(3000000, 15000000, 300000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"supportsDeveloperRole\":false,\"supportsMidConvoSystemMessages\":true,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("mai-code-1-flash-picker", "MAI-Code-1-Flash").with_limits(256000, 128000).with_pricing(Pricing::micro_usd(750000, 4500000, 75000, 0)).with_reasoning(true).with_api(Api::OpenAiResponses).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]),
    ModelSpec::new("mai-code-1.1-flash", "MAI-Code-1.1-Flash").with_limits(256000, 128000).with_pricing(Pricing::micro_usd(200000, 1200000, 20000, 0)).with_reasoning(true).with_api(Api::OpenAiResponses).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]),
];

pub(crate) const GOOGLE_MODELS: &[ModelSpec] = &[
    ModelSpec::new(
        "deep-research-max-preview-04-2026",
        "Deep Research Max Preview (Apr-21-2026)",
    )
    .with_limits(131072, 65536)
    .with_pricing(Pricing::micro_usd(2000000, 12000000, 200000, 0))
    .with_reasoning(true)
    .with_input_image(true),
    ModelSpec::new(
        "deep-research-preview-04-2026",
        "Deep Research Preview (Apr-21-2026)",
    )
    .with_limits(131072, 65536)
    .with_pricing(Pricing::micro_usd(2000000, 12000000, 200000, 0))
    .with_reasoning(true)
    .with_input_image(true),
    ModelSpec::new(
        "gemini-2.5-computer-use-preview-10-2025",
        "Gemini 2.5 Computer Use Preview 10-2025",
    )
    .with_limits(128000, 64000)
    .with_pricing(Pricing::micro_usd(1250000, 10000000, 0, 0))
    .with_reasoning(true)
    .with_input_image(true),
    ModelSpec::new("gemini-2.5-flash", "Gemini 2.5 Flash")
        .with_limits(1048576, 65536)
        .with_pricing(Pricing::micro_usd(300000, 2500000, 30000, 0))
        .with_reasoning(true)
        .with_input_image(true),
    ModelSpec::new("gemini-2.5-flash-lite", "Gemini 2.5 Flash-Lite")
        .with_limits(1048576, 65536)
        .with_pricing(Pricing::micro_usd(100000, 400000, 10000, 0))
        .with_reasoning(true)
        .with_input_image(true),
    ModelSpec::new("gemini-2.5-pro", "Gemini 2.5 Pro")
        .with_limits(1048576, 65536)
        .with_pricing(Pricing::micro_usd(1250000, 10000000, 125000, 0))
        .with_reasoning(true)
        .with_input_image(true),
    ModelSpec::new("gemini-3-flash-preview", "Gemini 3 Flash Preview")
        .with_limits(1048576, 65536)
        .with_pricing(Pricing::micro_usd(500000, 3000000, 50000, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, None),
            (ThinkingLevel::Minimal, Some("minimal")),
            (ThinkingLevel::Low, Some("low")),
            (ThinkingLevel::Medium, Some("medium")),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, None),
            (ThinkingLevel::Max, None),
        ]),
    ModelSpec::new("gemini-3.1-flash-lite", "Gemini 3.1 Flash Lite")
        .with_limits(1048576, 65536)
        .with_pricing(Pricing::micro_usd(250000, 1500000, 25000, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, None),
            (ThinkingLevel::Minimal, Some("minimal")),
            (ThinkingLevel::Low, Some("low")),
            (ThinkingLevel::Medium, Some("medium")),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, None),
            (ThinkingLevel::Max, None),
        ]),
    ModelSpec::new("gemini-3.1-flash-lite-image", "Nano Banana 2 Lite")
        .with_limits(65536, 4096)
        .with_pricing(Pricing::micro_usd(250000, 30000000, 0, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, None),
            (ThinkingLevel::Minimal, Some("minimal")),
            (ThinkingLevel::Low, None),
            (ThinkingLevel::Medium, None),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, None),
            (ThinkingLevel::Max, None),
        ]),
    ModelSpec::new(
        "gemini-3.1-flash-lite-preview",
        "Gemini 3.1 Flash Lite Preview",
    )
    .with_limits(1048576, 65536)
    .with_pricing(Pricing::micro_usd(250000, 1500000, 25000, 0))
    .with_reasoning(true)
    .with_input_image(true)
    .with_thinking_level_map(&[
        (ThinkingLevel::Off, None),
        (ThinkingLevel::Minimal, Some("minimal")),
        (ThinkingLevel::Low, Some("low")),
        (ThinkingLevel::Medium, Some("medium")),
        (ThinkingLevel::High, Some("high")),
        (ThinkingLevel::Xhigh, None),
        (ThinkingLevel::Max, None),
    ]),
    ModelSpec::new(
        "gemini-3.1-flash-live-preview",
        "Gemini 3.1 Flash Live Preview",
    )
    .with_limits(131072, 65536)
    .with_pricing(Pricing::micro_usd(750000, 4500000, 0, 0))
    .with_reasoning(true)
    .with_input_image(true)
    .with_thinking_level_map(&[
        (ThinkingLevel::Off, None),
        (ThinkingLevel::Minimal, Some("minimal")),
        (ThinkingLevel::Low, Some("low")),
        (ThinkingLevel::Medium, Some("medium")),
        (ThinkingLevel::High, Some("high")),
        (ThinkingLevel::Xhigh, None),
        (ThinkingLevel::Max, None),
    ]),
    ModelSpec::new("gemini-3.1-pro-preview", "Gemini 3.1 Pro Preview")
        .with_limits(1048576, 65536)
        .with_pricing(Pricing::micro_usd(2000000, 12000000, 200000, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, None),
            (ThinkingLevel::Minimal, None),
            (ThinkingLevel::Low, Some("low")),
            (ThinkingLevel::Medium, Some("medium")),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, None),
            (ThinkingLevel::Max, None),
        ]),
    ModelSpec::new(
        "gemini-3.1-pro-preview-customtools",
        "Gemini 3.1 Pro Preview Custom Tools",
    )
    .with_limits(1048576, 65536)
    .with_pricing(Pricing::micro_usd(2000000, 12000000, 200000, 0))
    .with_reasoning(true)
    .with_input_image(true)
    .with_thinking_level_map(&[
        (ThinkingLevel::Off, None),
        (ThinkingLevel::Minimal, None),
        (ThinkingLevel::Low, Some("low")),
        (ThinkingLevel::Medium, Some("medium")),
        (ThinkingLevel::High, Some("high")),
        (ThinkingLevel::Xhigh, None),
        (ThinkingLevel::Max, None),
    ]),
    ModelSpec::new("gemini-3.5-flash", "Gemini 3.5 Flash")
        .with_limits(1048576, 65536)
        .with_pricing(Pricing::micro_usd(1500000, 9000000, 150000, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, None),
            (ThinkingLevel::Minimal, Some("minimal")),
            (ThinkingLevel::Low, Some("low")),
            (ThinkingLevel::Medium, Some("medium")),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, None),
            (ThinkingLevel::Max, None),
        ]),
    ModelSpec::new("gemini-3.5-flash-lite", "Gemini 3.5 Flash Lite")
        .with_limits(1048576, 65536)
        .with_pricing(Pricing::micro_usd(300000, 2500000, 30000, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, None),
            (ThinkingLevel::Minimal, Some("minimal")),
            (ThinkingLevel::Low, Some("low")),
            (ThinkingLevel::Medium, Some("medium")),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, None),
            (ThinkingLevel::Max, None),
        ]),
    ModelSpec::new("gemini-3.6-flash", "Gemini 3.6 Flash")
        .with_limits(1048576, 65536)
        .with_pricing(Pricing::micro_usd(750000, 3750000, 75000, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, None),
            (ThinkingLevel::Minimal, Some("minimal")),
            (ThinkingLevel::Low, Some("low")),
            (ThinkingLevel::Medium, Some("medium")),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, None),
            (ThinkingLevel::Max, None),
        ]),
    ModelSpec::new("gemini-3.7-flash", "Gemini 3.7 Flash")
        .with_limits(1048576, 65536)
        .with_pricing(Pricing::micro_usd(750000, 3750000, 75000, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, None),
            (ThinkingLevel::Minimal, None),
            (ThinkingLevel::Low, Some("low")),
            (ThinkingLevel::Medium, Some("medium")),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, None),
            (ThinkingLevel::Max, None),
        ]),
    ModelSpec::new("gemini-3.8-flash", "Gemini 3.8 Flash")
        .with_limits(1048576, 65536)
        .with_pricing(Pricing::micro_usd(750000, 3750000, 75000, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, None),
            (ThinkingLevel::Minimal, None),
            (ThinkingLevel::Low, Some("low")),
            (ThinkingLevel::Medium, Some("medium")),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, None),
            (ThinkingLevel::Max, None),
        ]),
    ModelSpec::new("gemini-4-argon", "Gemini 4 Argon")
        .with_limits(1048576, 32768)
        .with_pricing(Pricing::micro_usd(2000000, 10000000, 100000, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, None),
            (ThinkingLevel::Minimal, None),
            (ThinkingLevel::Low, Some("low")),
            (ThinkingLevel::Medium, Some("medium")),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, None),
            (ThinkingLevel::Max, None),
        ]),
    ModelSpec::new("gemini-flash-latest", "Gemini Flash Latest")
        .with_limits(1048576, 65536)
        .with_pricing(Pricing::micro_usd(1500000, 9000000, 150000, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, None),
            (ThinkingLevel::Minimal, Some("minimal")),
            (ThinkingLevel::Low, Some("low")),
            (ThinkingLevel::Medium, Some("medium")),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, None),
            (ThinkingLevel::Max, None),
        ]),
    ModelSpec::new("gemini-flash-lite-latest", "Gemini Flash-Lite Latest")
        .with_limits(1048576, 65536)
        .with_pricing(Pricing::micro_usd(250000, 1500000, 25000, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, None),
            (ThinkingLevel::Minimal, Some("minimal")),
            (ThinkingLevel::Low, Some("low")),
            (ThinkingLevel::Medium, Some("medium")),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, None),
            (ThinkingLevel::Max, None),
        ]),
    ModelSpec::new("gemma-4-26b-a4b-it", "Gemma 4 26B A4B IT")
        .with_limits(262144, 32768)
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, None),
            (ThinkingLevel::Minimal, Some("MINIMAL")),
            (ThinkingLevel::Low, None),
            (ThinkingLevel::Medium, None),
            (ThinkingLevel::High, Some("HIGH")),
        ]),
    ModelSpec::new("gemma-4-31b-it", "Gemma 4 31B IT")
        .with_limits(262144, 32768)
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, None),
            (ThinkingLevel::Minimal, Some("MINIMAL")),
            (ThinkingLevel::Low, None),
            (ThinkingLevel::Medium, None),
            (ThinkingLevel::High, Some("HIGH")),
        ]),
];

pub(crate) const GOOGLE_VERTEX_MODELS: &[ModelSpec] = &[
    ModelSpec::new("gemini-2.5-flash", "Gemini 2.5 Flash")
        .with_limits(1048576, 65536)
        .with_pricing(Pricing::micro_usd(300000, 2500000, 30000, 0))
        .with_reasoning(true)
        .with_input_image(true),
    ModelSpec::new("gemini-2.5-flash-lite", "Gemini 2.5 Flash-Lite")
        .with_limits(1048576, 65536)
        .with_pricing(Pricing::micro_usd(100000, 400000, 10000, 0))
        .with_reasoning(true)
        .with_input_image(true),
    ModelSpec::new("gemini-2.5-pro", "Gemini 2.5 Pro")
        .with_limits(1048576, 65536)
        .with_pricing(Pricing::micro_usd(1250000, 10000000, 125000, 0))
        .with_reasoning(true)
        .with_input_image(true),
    ModelSpec::new("gemini-3-flash-preview", "Gemini 3 Flash Preview")
        .with_limits(1048576, 65536)
        .with_pricing(Pricing::micro_usd(500000, 3000000, 50000, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, None),
            (ThinkingLevel::Minimal, Some("minimal")),
            (ThinkingLevel::Low, Some("low")),
            (ThinkingLevel::Medium, Some("medium")),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, None),
            (ThinkingLevel::Max, None),
        ]),
    ModelSpec::new("gemini-3.1-flash-lite", "Gemini 3.1 Flash Lite")
        .with_limits(1048576, 65536)
        .with_pricing(Pricing::micro_usd(250000, 1500000, 25000, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, None),
            (ThinkingLevel::Minimal, Some("minimal")),
            (ThinkingLevel::Low, Some("low")),
            (ThinkingLevel::Medium, Some("medium")),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, None),
            (ThinkingLevel::Max, None),
        ]),
    ModelSpec::new("gemini-3.1-flash-lite-image", "Nano Banana 2 Lite")
        .with_limits(65536, 4096)
        .with_pricing(Pricing::micro_usd(250000, 30000000, 25000, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, None),
            (ThinkingLevel::Minimal, Some("minimal")),
            (ThinkingLevel::Low, None),
            (ThinkingLevel::Medium, None),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, None),
            (ThinkingLevel::Max, None),
        ]),
    ModelSpec::new("gemini-3.1-pro-preview", "Gemini 3.1 Pro Preview")
        .with_limits(1048576, 65536)
        .with_pricing(Pricing::micro_usd(2000000, 12000000, 200000, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, None),
            (ThinkingLevel::Minimal, None),
            (ThinkingLevel::Low, Some("low")),
            (ThinkingLevel::Medium, Some("medium")),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, None),
            (ThinkingLevel::Max, None),
        ]),
    ModelSpec::new(
        "gemini-3.1-pro-preview-customtools",
        "Gemini 3.1 Pro Preview Custom Tools",
    )
    .with_limits(1048576, 65536)
    .with_pricing(Pricing::micro_usd(2000000, 12000000, 200000, 0))
    .with_reasoning(true)
    .with_input_image(true)
    .with_thinking_level_map(&[
        (ThinkingLevel::Off, None),
        (ThinkingLevel::Minimal, None),
        (ThinkingLevel::Low, Some("low")),
        (ThinkingLevel::Medium, Some("medium")),
        (ThinkingLevel::High, Some("high")),
        (ThinkingLevel::Xhigh, None),
        (ThinkingLevel::Max, None),
    ]),
    ModelSpec::new("gemini-3.5-flash", "Gemini 3.5 Flash")
        .with_limits(1048576, 65536)
        .with_pricing(Pricing::micro_usd(1500000, 9000000, 150000, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, None),
            (ThinkingLevel::Minimal, Some("minimal")),
            (ThinkingLevel::Low, Some("low")),
            (ThinkingLevel::Medium, Some("medium")),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, None),
            (ThinkingLevel::Max, None),
        ]),
    ModelSpec::new("gemini-3.5-flash-lite", "Gemini 3.5 Flash Lite")
        .with_limits(1048576, 65536)
        .with_pricing(Pricing::micro_usd(300000, 2500000, 30000, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, None),
            (ThinkingLevel::Minimal, Some("minimal")),
            (ThinkingLevel::Low, Some("low")),
            (ThinkingLevel::Medium, Some("medium")),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, None),
            (ThinkingLevel::Max, None),
        ]),
    ModelSpec::new("gemini-3.6-flash", "Gemini 3.6 Flash")
        .with_limits(1048576, 65536)
        .with_pricing(Pricing::micro_usd(750000, 3750000, 75000, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, None),
            (ThinkingLevel::Minimal, Some("minimal")),
            (ThinkingLevel::Low, Some("low")),
            (ThinkingLevel::Medium, Some("medium")),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, None),
            (ThinkingLevel::Max, None),
        ]),
    ModelSpec::new("gemini-3.7-flash", "Gemini 3.7 Flash")
        .with_limits(1048576, 65536)
        .with_pricing(Pricing::micro_usd(750000, 3750000, 75000, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, None),
            (ThinkingLevel::Minimal, None),
            (ThinkingLevel::Low, Some("low")),
            (ThinkingLevel::Medium, Some("medium")),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, None),
            (ThinkingLevel::Max, None),
        ]),
    ModelSpec::new("gemini-3.8-flash", "Gemini 3.8 Flash")
        .with_limits(1048576, 65536)
        .with_pricing(Pricing::micro_usd(750000, 3750000, 75000, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, None),
            (ThinkingLevel::Minimal, None),
            (ThinkingLevel::Low, Some("low")),
            (ThinkingLevel::Medium, Some("medium")),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, None),
            (ThinkingLevel::Max, None),
        ]),
    ModelSpec::new("gemini-4-argon", "Gemini 4 Argon")
        .with_limits(1048576, 65536)
        .with_pricing(Pricing::micro_usd(2000000, 10000000, 100000, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, None),
            (ThinkingLevel::Minimal, None),
            (ThinkingLevel::Low, Some("low")),
            (ThinkingLevel::Medium, Some("medium")),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, None),
            (ThinkingLevel::Max, None),
        ]),
];

pub(crate) const GROQ_MODELS: &[ModelSpec] = &[
    ModelSpec::new("llama-3.1-8b-instant", "Llama 3.1 8B")
        .with_limits(131072, 131072)
        .with_pricing(Pricing::micro_usd(50000, 80000, 0, 0))
        .with_reasoning(false)
        .with_input_image(false)
        .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("llama-3.3-70b-versatile", "Llama 3.3 70B")
        .with_limits(131072, 32768)
        .with_pricing(Pricing::micro_usd(590000, 790000, 0, 0))
        .with_reasoning(false)
        .with_input_image(false)
        .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("openai/gpt-oss-120b", "GPT OSS 120B")
        .with_limits(131072, 65536)
        .with_pricing(Pricing::micro_usd(150000, 600000, 75000, 0))
        .with_reasoning(true)
        .with_input_image(false)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, None),
            (ThinkingLevel::Minimal, None),
            (ThinkingLevel::Low, Some("low")),
            (ThinkingLevel::Medium, Some("medium")),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, None),
            (ThinkingLevel::Max, None),
        ])
        .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("openai/gpt-oss-20b", "GPT OSS 20B")
        .with_limits(131072, 65536)
        .with_pricing(Pricing::micro_usd(75000, 300000, 37500, 0))
        .with_reasoning(true)
        .with_input_image(false)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, None),
            (ThinkingLevel::Minimal, None),
            (ThinkingLevel::Low, Some("low")),
            (ThinkingLevel::Medium, Some("medium")),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, None),
            (ThinkingLevel::Max, None),
        ])
        .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("openai/gpt-oss-safeguard-20b", "Safety GPT OSS 20B")
        .with_limits(131072, 65536)
        .with_pricing(Pricing::micro_usd(75000, 300000, 0, 0))
        .with_reasoning(true)
        .with_input_image(false)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, None),
            (ThinkingLevel::Minimal, None),
            (ThinkingLevel::Low, Some("low")),
            (ThinkingLevel::Medium, Some("medium")),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, None),
            (ThinkingLevel::Max, None),
        ])
        .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("qwen/qwen3.6-27b", "Qwen3.6 27B")
        .with_limits(131072, 16384)
        .with_pricing(Pricing::micro_usd(600000, 3000000, 300000, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, Some("none")),
            (ThinkingLevel::Minimal, None),
            (ThinkingLevel::Low, None),
            (ThinkingLevel::Medium, None),
            (ThinkingLevel::High, Some("default")),
            (ThinkingLevel::Xhigh, None),
            (ThinkingLevel::Max, None),
        ])
        .with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("qwen/qwen3.8-27b", "Qwen3.8 27B")
        .with_limits(131042, 16384)
        .with_pricing(Pricing::micro_usd(800000, 4000000, 0, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, Some("none")),
            (ThinkingLevel::Minimal, None),
            (ThinkingLevel::Low, Some("low")),
            (ThinkingLevel::Medium, Some("medium")),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, None),
            (ThinkingLevel::Max, None),
        ])
        .with_compat("{\"supportsStrictMode\":true}"),
];

pub(crate) const HUGGINGFACE_MODELS: &[ModelSpec] = &[
    ModelSpec::new("MiniMaxAI/MiniMax-M1-80k", "MiniMax M1 80K")
        .with_limits(1000000, 80000)
        .with_pricing(Pricing::micro_usd(550000, 2200000, 0, 0))
        .with_reasoning(true)
        .with_input_image(false)
        .with_compat("{\"supportsDeveloperRole\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("MiniMaxAI/MiniMax-M2", "MiniMax-M2")
        .with_limits(204800, 131072)
        .with_pricing(Pricing::micro_usd(300000, 1200000, 0, 0))
        .with_reasoning(true)
        .with_input_image(false)
        .with_compat("{\"supportsDeveloperRole\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("MiniMaxAI/MiniMax-M2.1", "MiniMax-M2.1")
        .with_limits(204800, 131072)
        .with_pricing(Pricing::micro_usd(300000, 1200000, 0, 0))
        .with_reasoning(true)
        .with_input_image(false)
        .with_compat("{\"supportsDeveloperRole\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("MiniMaxAI/MiniMax-M2.5", "MiniMax-M2.5")
        .with_limits(204800, 131072)
        .with_pricing(Pricing::micro_usd(300000, 1200000, 30000, 0))
        .with_reasoning(true)
        .with_input_image(false)
        .with_compat("{\"supportsDeveloperRole\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("MiniMaxAI/MiniMax-M2.7", "MiniMax-M2.7")
        .with_limits(204800, 131072)
        .with_pricing(Pricing::micro_usd(300000, 1200000, 60000, 0))
        .with_reasoning(true)
        .with_input_image(false)
        .with_compat("{\"supportsDeveloperRole\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("MiniMaxAI/MiniMax-M3", "MiniMax-M3")
        .with_limits(524288, 512000)
        .with_pricing(Pricing::micro_usd(300000, 1200000, 0, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_compat("{\"supportsDeveloperRole\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new(
        "Qwen/Qwen2.5-Coder-32B-Instruct",
        "Qwen2.5-Coder-32B-Instruct",
    )
    .with_limits(131072, 8192)
    .with_pricing(Pricing::micro_usd(60000, 200000, 0, 0))
    .with_reasoning(false)
    .with_input_image(false)
    .with_compat("{\"supportsDeveloperRole\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("Qwen/Qwen3-235B-A22B", "Qwen3 235B-A22B")
        .with_limits(40960, 16384)
        .with_pricing(Pricing::micro_usd(200000, 800000, 0, 0))
        .with_reasoning(true)
        .with_input_image(false)
        .with_compat("{\"supportsDeveloperRole\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new(
        "Qwen/Qwen3-235B-A22B-Instruct-2507",
        "Qwen3 235B-A22B Instruct 2507",
    )
    .with_limits(262144, 16384)
    .with_pricing(Pricing::micro_usd(855000, 2565000, 0, 0))
    .with_reasoning(false)
    .with_input_image(false)
    .with_compat("{\"supportsDeveloperRole\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new(
        "Qwen/Qwen3-235B-A22B-Thinking-2507",
        "Qwen3-235B-A22B-Thinking-2507",
    )
    .with_limits(262144, 131072)
    .with_pricing(Pricing::micro_usd(300000, 3000000, 0, 0))
    .with_reasoning(true)
    .with_input_image(false)
    .with_compat("{\"supportsDeveloperRole\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("Qwen/Qwen3-30B-A3B", "Qwen3 30B A3B")
        .with_limits(40960, 16384)
        .with_pricing(Pricing::micro_usd(120000, 500000, 0, 0))
        .with_reasoning(true)
        .with_input_image(false)
        .with_compat("{\"supportsDeveloperRole\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("Qwen/Qwen3-32B", "Qwen3 32B")
        .with_limits(131072, 16384)
        .with_pricing(Pricing::micro_usd(290000, 590000, 0, 0))
        .with_reasoning(true)
        .with_input_image(false)
        .with_compat("{\"supportsDeveloperRole\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new(
        "Qwen/Qwen3-Coder-30B-A3B-Instruct",
        "Qwen3-Coder 30B-A3B Instruct",
    )
    .with_limits(262144, 65536)
    .with_pricing(Pricing::micro_usd(70000, 260000, 0, 0))
    .with_reasoning(false)
    .with_input_image(false)
    .with_compat("{\"supportsDeveloperRole\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new(
        "Qwen/Qwen3-Coder-480B-A35B-Instruct",
        "Qwen3-Coder-480B-A35B-Instruct",
    )
    .with_limits(262144, 66536)
    .with_pricing(Pricing::micro_usd(2000000, 2000000, 0, 0))
    .with_reasoning(false)
    .with_input_image(false)
    .with_compat("{\"supportsDeveloperRole\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("Qwen/Qwen3-Coder-Next", "Qwen3-Coder-Next")
        .with_limits(262144, 65536)
        .with_pricing(Pricing::micro_usd(200000, 1500000, 0, 0))
        .with_reasoning(false)
        .with_input_image(false)
        .with_compat("{\"supportsDeveloperRole\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new(
        "Qwen/Qwen3-Next-80B-A3B-Instruct",
        "Qwen3-Next-80B-A3B-Instruct",
    )
    .with_limits(262144, 66536)
    .with_pricing(Pricing::micro_usd(250000, 1000000, 0, 0))
    .with_reasoning(false)
    .with_input_image(false)
    .with_compat("{\"supportsDeveloperRole\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new(
        "Qwen/Qwen3-Next-80B-A3B-Thinking",
        "Qwen3-Next-80B-A3B-Thinking",
    )
    .with_limits(262144, 131072)
    .with_pricing(Pricing::micro_usd(300000, 2000000, 0, 0))
    .with_reasoning(false)
    .with_input_image(false)
    .with_compat("{\"supportsDeveloperRole\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new(
        "Qwen/Qwen3-VL-235B-A22B-Instruct",
        "Qwen3 VL 235B A22B Instruct",
    )
    .with_limits(131072, 32768)
    .with_pricing(Pricing::micro_usd(300000, 1500000, 0, 0))
    .with_reasoning(false)
    .with_input_image(true)
    .with_compat("{\"supportsDeveloperRole\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new(
        "Qwen/Qwen3-VL-235B-A22B-Thinking",
        "Qwen3 VL 235B A22B Thinking",
    )
    .with_limits(131072, 32768)
    .with_pricing(Pricing::micro_usd(980000, 3950000, 0, 0))
    .with_reasoning(true)
    .with_input_image(true)
    .with_thinking_level_map(&[
        (ThinkingLevel::Off, None),
        (ThinkingLevel::Minimal, None),
        (ThinkingLevel::Low, Some("low")),
        (ThinkingLevel::Medium, Some("medium")),
        (ThinkingLevel::High, Some("high")),
        (ThinkingLevel::Xhigh, None),
        (ThinkingLevel::Max, None),
    ])
    .with_compat("{\"supportsDeveloperRole\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new(
        "Qwen/Qwen3-VL-30B-A3B-Instruct",
        "Qwen3 VL 30B A3B Instruct",
    )
    .with_limits(131072, 32768)
    .with_pricing(Pricing::micro_usd(200000, 700000, 0, 0))
    .with_reasoning(false)
    .with_input_image(true)
    .with_compat("{\"supportsDeveloperRole\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("Qwen/Qwen3.5-122B-A10B", "Qwen3.5 122B-A10B")
        .with_limits(262144, 65536)
        .with_pricing(Pricing::micro_usd(400000, 3200000, 0, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_compat("{\"supportsDeveloperRole\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("Qwen/Qwen3.5-27B", "Qwen3.5 27B")
        .with_limits(262144, 65536)
        .with_pricing(Pricing::micro_usd(300000, 2400000, 0, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_compat("{\"supportsDeveloperRole\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("Qwen/Qwen3.5-35B-A3B", "Qwen3.5 35B-A3B")
        .with_limits(262144, 65536)
        .with_pricing(Pricing::micro_usd(250000, 2000000, 0, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_compat("{\"supportsDeveloperRole\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("Qwen/Qwen3.5-397B-A17B", "Qwen3.5-397B-A17B")
        .with_limits(262144, 32768)
        .with_pricing(Pricing::micro_usd(600000, 3600000, 0, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, Some("none")),
            (ThinkingLevel::Minimal, None),
            (ThinkingLevel::Low, Some("low")),
            (ThinkingLevel::Medium, Some("medium")),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, None),
            (ThinkingLevel::Max, None),
        ])
        .with_compat("{\"supportsDeveloperRole\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("Qwen/Qwen3.5-9B", "Qwen3.5 9B")
        .with_limits(262144, 65536)
        .with_pricing(Pricing::micro_usd(170000, 250000, 0, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_compat("{\"supportsDeveloperRole\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("Qwen/Qwen3.6-27B", "Qwen3.6 27B")
        .with_limits(262144, 65536)
        .with_pricing(Pricing::micro_usd(470000, 3190000, 0, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_compat("{\"supportsDeveloperRole\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("Qwen/Qwen3.6-35B-A3B", "Qwen3.6 35B-A3B")
        .with_limits(262144, 65536)
        .with_pricing(Pricing::micro_usd(150000, 950000, 0, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_compat("{\"supportsDeveloperRole\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("Qwen/Qwen3.8-2.4T-A95B", "Qwen3.8 2.4T A95B")
        .with_limits(262144, 131072)
        .with_pricing(Pricing::micro_usd(2500000, 6250000, 0, 0))
        .with_reasoning(true)
        .with_input_image(false)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, None),
            (ThinkingLevel::Minimal, None),
            (ThinkingLevel::Low, Some("low")),
            (ThinkingLevel::Medium, Some("medium")),
            (ThinkingLevel::High, None),
            (ThinkingLevel::Xhigh, Some("xhigh")),
            (ThinkingLevel::Max, None),
        ])
        .with_compat("{\"supportsDeveloperRole\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("Qwen/Qwen3.8-27B", "Qwen3.8 27B")
        .with_limits(262144, 32768)
        .with_pricing(Pricing::micro_usd(400000, 3000000, 0, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, None),
            (ThinkingLevel::Minimal, None),
            (ThinkingLevel::Low, Some("low")),
            (ThinkingLevel::Medium, Some("medium")),
            (ThinkingLevel::High, None),
            (ThinkingLevel::Xhigh, Some("xhigh")),
            (ThinkingLevel::Max, None),
        ])
        .with_compat("{\"supportsDeveloperRole\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("XiaomiMiMo/MiMo-V2-Flash", "MiMo-V2-Flash")
        .with_limits(262144, 4096)
        .with_pricing(Pricing::micro_usd(100000, 300000, 0, 0))
        .with_reasoning(true)
        .with_input_image(false)
        .with_compat("{\"supportsDeveloperRole\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("XiaomiMiMo/MiMo-V2.5", "MiMo-V2.5")
        .with_limits(262144, 131072)
        .with_pricing(Pricing::micro_usd(400000, 2000000, 0, 0))
        .with_reasoning(true)
        .with_input_image(false)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, Some("none")),
            (ThinkingLevel::Minimal, None),
            (ThinkingLevel::Low, Some("low")),
            (ThinkingLevel::Medium, Some("medium")),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, Some("xhigh")),
            (ThinkingLevel::Max, None),
        ])
        .with_compat("{\"supportsDeveloperRole\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("XiaomiMiMo/MiMo-V2.5-Pro", "MiMo-V2.5-Pro")
        .with_limits(1048576, 131072)
        .with_pricing(Pricing::micro_usd(1000000, 3000000, 0, 0))
        .with_reasoning(true)
        .with_input_image(false)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, Some("none")),
            (ThinkingLevel::Minimal, None),
            (ThinkingLevel::Low, Some("low")),
            (ThinkingLevel::Medium, Some("medium")),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, Some("xhigh")),
            (ThinkingLevel::Max, None),
        ])
        .with_compat("{\"supportsDeveloperRole\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("deepseek-ai/DeepSeek-R1", "DeepSeek-R1")
        .with_limits(64000, 32768)
        .with_pricing(Pricing::micro_usd(700000, 2500000, 0, 0))
        .with_reasoning(true)
        .with_input_image(false)
        .with_compat("{\"supportsDeveloperRole\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("deepseek-ai/DeepSeek-R1-0528", "DeepSeek-R1-0528")
        .with_limits(163840, 163840)
        .with_pricing(Pricing::micro_usd(3000000, 5000000, 0, 0))
        .with_reasoning(true)
        .with_input_image(false)
        .with_compat("{\"supportsDeveloperRole\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("deepseek-ai/DeepSeek-V3", "DeepSeek-V3")
        .with_limits(64000, 8192)
        .with_pricing(Pricing::micro_usd(400000, 1300000, 0, 0))
        .with_reasoning(false)
        .with_input_image(false)
        .with_compat("{\"supportsDeveloperRole\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("deepseek-ai/DeepSeek-V3-0324", "DeepSeek V3 0324")
        .with_limits(163840, 163840)
        .with_pricing(Pricing::micro_usd(270000, 1120000, 0, 0))
        .with_reasoning(false)
        .with_input_image(false)
        .with_compat("{\"supportsDeveloperRole\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("deepseek-ai/DeepSeek-V3.1", "DeepSeek-V3.1")
        .with_limits(131072, 8192)
        .with_pricing(Pricing::micro_usd(270000, 1000000, 0, 0))
        .with_reasoning(true)
        .with_input_image(false)
        .with_compat("{\"supportsDeveloperRole\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("deepseek-ai/DeepSeek-V3.2", "DeepSeek-V3.2")
        .with_limits(163840, 65536)
        .with_pricing(Pricing::micro_usd(280000, 400000, 0, 0))
        .with_reasoning(true)
        .with_input_image(false)
        .with_compat("{\"supportsDeveloperRole\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("deepseek-ai/DeepSeek-V4-Flash", "DeepSeek V4 Flash")
        .with_limits(1048576, 384000)
        .with_pricing(Pricing::micro_usd(140000, 280000, 0, 0))
        .with_reasoning(true)
        .with_input_image(false)
        .with_compat("{\"supportsDeveloperRole\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new(
        "deepseek-ai/DeepSeek-V4-Flash-0731",
        "DeepSeek V4 Flash 0731",
    )
    .with_limits(1048576, 384000)
    .with_pricing(Pricing::micro_usd(140000, 280000, 0, 0))
    .with_reasoning(true)
    .with_input_image(false)
    .with_thinking_level_map(&[
        (ThinkingLevel::Off, None),
        (ThinkingLevel::Minimal, None),
        (ThinkingLevel::Low, None),
        (ThinkingLevel::Medium, None),
        (ThinkingLevel::High, Some("high")),
        (ThinkingLevel::Xhigh, None),
        (ThinkingLevel::Max, Some("max")),
    ])
    .with_compat("{\"supportsDeveloperRole\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new(
        "deepseek-ai/DeepSeek-V4-Flash-Vision-Exp",
        "DeepSeek V4 Flash Vision Exp",
    )
    .with_limits(1048576, 384000)
    .with_pricing(Pricing::micro_usd(440000, 1320000, 0, 0))
    .with_reasoning(true)
    .with_input_image(true)
    .with_thinking_level_map(&[
        (ThinkingLevel::Off, None),
        (ThinkingLevel::Minimal, None),
        (ThinkingLevel::Low, Some("low")),
        (ThinkingLevel::Medium, None),
        (ThinkingLevel::High, Some("high")),
        (ThinkingLevel::Xhigh, None),
        (ThinkingLevel::Max, Some("max")),
    ])
    .with_compat("{\"supportsDeveloperRole\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("deepseek-ai/DeepSeek-V4-Pro", "DeepSeek V4 Pro")
        .with_limits(1048576, 393216)
        .with_pricing(Pricing::micro_usd(435000, 870000, 3625, 0))
        .with_reasoning(true)
        .with_input_image(false)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, None),
            (ThinkingLevel::Minimal, None),
            (ThinkingLevel::Low, None),
            (ThinkingLevel::Medium, None),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, None),
            (ThinkingLevel::Max, None),
        ])
        .with_compat("{\"supportsDeveloperRole\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("deepseek-ai/DeepSeek-V4-Pro-0813", "DeepSeek V4 Pro 0813")
        .with_limits(1000000, 384000)
        .with_pricing(Pricing::micro_usd(1320000, 3960000, 0, 0))
        .with_reasoning(true)
        .with_input_image(false)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, None),
            (ThinkingLevel::Minimal, None),
            (ThinkingLevel::Low, Some("low")),
            (ThinkingLevel::Medium, None),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, None),
            (ThinkingLevel::Max, Some("max")),
        ])
        .with_compat("{\"supportsDeveloperRole\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("deepseek-ai/DeepSeek-V4.1-Flash", "DeepSeek V4.1 Flash")
        .with_limits(1048576, 384000)
        .with_pricing(Pricing::micro_usd(300000, 1200000, 0, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, Some("none")),
            (ThinkingLevel::Minimal, None),
            (ThinkingLevel::Low, Some("low")),
            (ThinkingLevel::Medium, None),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, Some("xhigh")),
            (ThinkingLevel::Max, Some("max")),
        ])
        .with_compat("{\"supportsDeveloperRole\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("google/gemma-3-12b-it", "Gemma 3 12B IT")
        .with_limits(131072, 131072)
        .with_pricing(Pricing::micro_usd(50000, 150000, 0, 0))
        .with_reasoning(false)
        .with_input_image(true)
        .with_compat("{\"supportsDeveloperRole\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("google/gemma-3-27b-it", "Gemma 3 27B IT")
        .with_limits(131072, 131072)
        .with_pricing(Pricing::micro_usd(80000, 160000, 0, 0))
        .with_reasoning(false)
        .with_input_image(true)
        .with_compat("{\"supportsDeveloperRole\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("google/gemma-3-4b-it", "Gemma 3 4B IT")
        .with_limits(131072, 131072)
        .with_pricing(Pricing::micro_usd(50000, 100000, 0, 0))
        .with_reasoning(false)
        .with_input_image(true)
        .with_compat("{\"supportsDeveloperRole\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("google/gemma-4-26B-A4B-it", "Gemma 4 26B A4B IT")
        .with_limits(262144, 32768)
        .with_pricing(Pricing::micro_usd(130000, 400000, 0, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_compat("{\"supportsDeveloperRole\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("google/gemma-4-31B-it", "Gemma 4 31B IT")
        .with_limits(262144, 32768)
        .with_pricing(Pricing::micro_usd(140000, 400000, 0, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_compat("{\"supportsDeveloperRole\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("meta-llama/Llama-3.1-8B-Instruct", "Llama-3.1-8B-Instruct")
        .with_limits(131072, 4096)
        .with_pricing(Pricing::micro_usd(60000, 60000, 0, 0))
        .with_reasoning(false)
        .with_input_image(false)
        .with_compat("{\"supportsDeveloperRole\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new(
        "meta-llama/Llama-3.3-70B-Instruct",
        "Llama-3.3-70B-Instruct",
    )
    .with_limits(131072, 4096)
    .with_pricing(Pricing::micro_usd(590000, 790000, 0, 0))
    .with_reasoning(false)
    .with_input_image(false)
    .with_compat("{\"supportsDeveloperRole\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("moonshotai/Kimi-K2-Instruct", "Kimi-K2-Instruct")
        .with_limits(131072, 16384)
        .with_pricing(Pricing::micro_usd(1000000, 3000000, 0, 0))
        .with_reasoning(false)
        .with_input_image(false)
        .with_compat("{\"supportsDeveloperRole\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("moonshotai/Kimi-K2-Instruct-0905", "Kimi-K2-Instruct-0905")
        .with_limits(262144, 16384)
        .with_pricing(Pricing::micro_usd(1000000, 3000000, 0, 0))
        .with_reasoning(false)
        .with_input_image(false)
        .with_compat("{\"supportsDeveloperRole\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("moonshotai/Kimi-K2-Thinking", "Kimi-K2-Thinking")
        .with_limits(262144, 262144)
        .with_pricing(Pricing::micro_usd(600000, 2500000, 150000, 0))
        .with_reasoning(true)
        .with_input_image(false)
        .with_compat("{\"supportsDeveloperRole\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("moonshotai/Kimi-K2.5", "Kimi-K2.5")
        .with_limits(262144, 262144)
        .with_pricing(Pricing::micro_usd(600000, 3000000, 100000, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_compat("{\"supportsDeveloperRole\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("moonshotai/Kimi-K2.6", "Kimi-K2.6")
        .with_limits(262144, 262144)
        .with_pricing(Pricing::micro_usd(950000, 4000000, 160000, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_compat("{\"supportsDeveloperRole\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("moonshotai/Kimi-K2.7-Code", "Kimi K2.7 Code")
        .with_limits(262144, 262144)
        .with_pricing(Pricing::micro_usd(950000, 4000000, 0, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_compat("{\"supportsDeveloperRole\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("moonshotai/Kimi-K3", "Kimi K3")
        .with_limits(1000000, 131072)
        .with_pricing(Pricing::micro_usd(3000000, 15000000, 0, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, None),
            (ThinkingLevel::Minimal, None),
            (ThinkingLevel::Low, Some("low")),
            (ThinkingLevel::Medium, None),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, None),
            (ThinkingLevel::Max, Some("max")),
        ])
        .with_compat("{\"supportsDeveloperRole\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("openai/gpt-oss-120b", "GPT OSS 120B")
        .with_limits(131072, 32768)
        .with_pricing(Pricing::micro_usd(250000, 690000, 0, 0))
        .with_reasoning(true)
        .with_input_image(false)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, None),
            (ThinkingLevel::Minimal, None),
            (ThinkingLevel::Low, Some("low")),
            (ThinkingLevel::Medium, Some("medium")),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, None),
            (ThinkingLevel::Max, None),
        ])
        .with_compat("{\"supportsDeveloperRole\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("openai/gpt-oss-20b", "GPT OSS 20B")
        .with_limits(131072, 32768)
        .with_pricing(Pricing::micro_usd(100000, 500000, 0, 0))
        .with_reasoning(true)
        .with_input_image(false)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, None),
            (ThinkingLevel::Minimal, None),
            (ThinkingLevel::Low, Some("low")),
            (ThinkingLevel::Medium, Some("medium")),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, None),
            (ThinkingLevel::Max, None),
        ])
        .with_compat("{\"supportsDeveloperRole\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("stepfun-ai/Step-3.5-Flash", "Step 3.5 Flash")
        .with_limits(262144, 256000)
        .with_pricing(Pricing::micro_usd(100000, 300000, 0, 0))
        .with_reasoning(true)
        .with_input_image(false)
        .with_compat("{\"supportsDeveloperRole\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("stepfun-ai/Step-3.7-Flash", "Step 3.7 Flash")
        .with_limits(262144, 256000)
        .with_pricing(Pricing::micro_usd(200000, 1150000, 0, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, None),
            (ThinkingLevel::Minimal, None),
            (ThinkingLevel::Low, Some("low")),
            (ThinkingLevel::Medium, Some("medium")),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, None),
            (ThinkingLevel::Max, None),
        ])
        .with_compat("{\"supportsDeveloperRole\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("tencent/Hy3", "Hy3")
        .with_limits(262144, 128000)
        .with_pricing(Pricing::micro_usd(140000, 580000, 0, 0))
        .with_reasoning(true)
        .with_input_image(false)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, Some("none")),
            (ThinkingLevel::Minimal, None),
            (ThinkingLevel::Low, Some("low")),
            (ThinkingLevel::Medium, None),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, None),
            (ThinkingLevel::Max, None),
        ])
        .with_compat("{\"supportsDeveloperRole\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("tencent/Hy4-preview", "Hy4 preview")
        .with_limits(1000000, 64000)
        .with_pricing(Pricing::micro_usd(834000, 2501000, 0, 0))
        .with_reasoning(true)
        .with_input_image(false)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, Some("none")),
            (ThinkingLevel::Minimal, None),
            (ThinkingLevel::Low, None),
            (ThinkingLevel::Medium, None),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, None),
            (ThinkingLevel::Max, None),
        ])
        .with_compat("{\"supportsDeveloperRole\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("thinkingmachines/Inkling", "Inkling")
        .with_limits(1048576, 1048576)
        .with_pricing(Pricing::micro_usd(1000000, 4050000, 0, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, None),
            (ThinkingLevel::Minimal, None),
            (ThinkingLevel::Low, Some("low")),
            (ThinkingLevel::Medium, Some("medium")),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, None),
            (ThinkingLevel::Max, None),
        ])
        .with_compat("{\"supportsDeveloperRole\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("thinkingmachines/Inkling-Small", "Inkling Small")
        .with_limits(524288, 1048576)
        .with_pricing(Pricing::micro_usd(500000, 1200000, 0, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_compat("{\"supportsDeveloperRole\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("zai-org/GLM-4.5", "GLM-4.5")
        .with_limits(131072, 98304)
        .with_pricing(Pricing::micro_usd(600000, 2200000, 0, 0))
        .with_reasoning(true)
        .with_input_image(false)
        .with_compat("{\"supportsDeveloperRole\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("zai-org/GLM-4.5-Air", "GLM-4.5-Air")
        .with_limits(131072, 98304)
        .with_pricing(Pricing::micro_usd(130000, 850000, 0, 0))
        .with_reasoning(true)
        .with_input_image(false)
        .with_compat("{\"supportsDeveloperRole\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("zai-org/GLM-4.5V", "GLM-4.5V")
        .with_limits(65536, 16384)
        .with_pricing(Pricing::micro_usd(600000, 1800000, 0, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_compat("{\"supportsDeveloperRole\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("zai-org/GLM-4.6", "GLM-4.6")
        .with_limits(204800, 131072)
        .with_pricing(Pricing::micro_usd(550000, 2200000, 0, 0))
        .with_reasoning(true)
        .with_input_image(false)
        .with_compat("{\"supportsDeveloperRole\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("zai-org/GLM-4.6V-Flash", "GLM-4.6V-Flash")
        .with_limits(131072, 32768)
        .with_pricing(Pricing::micro_usd(300000, 900000, 0, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_compat("{\"supportsDeveloperRole\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("zai-org/GLM-4.7", "GLM-4.7")
        .with_limits(204800, 131072)
        .with_pricing(Pricing::micro_usd(600000, 2200000, 110000, 0))
        .with_reasoning(true)
        .with_input_image(false)
        .with_compat("{\"supportsDeveloperRole\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("zai-org/GLM-4.7-Flash", "GLM-4.7-Flash")
        .with_limits(200000, 128000)
        .with_reasoning(true)
        .with_input_image(false)
        .with_compat("{\"supportsDeveloperRole\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("zai-org/GLM-5", "GLM-5")
        .with_limits(202752, 131072)
        .with_pricing(Pricing::micro_usd(1000000, 3200000, 200000, 0))
        .with_reasoning(true)
        .with_input_image(false)
        .with_compat("{\"supportsDeveloperRole\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("zai-org/GLM-5.1", "GLM-5.1")
        .with_limits(202752, 131072)
        .with_pricing(Pricing::micro_usd(1000000, 3200000, 200000, 0))
        .with_reasoning(true)
        .with_input_image(false)
        .with_compat("{\"supportsDeveloperRole\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("zai-org/GLM-5.2", "GLM-5.2")
        .with_limits(262144, 131072)
        .with_pricing(Pricing::micro_usd(1400000, 4400000, 0, 0))
        .with_reasoning(true)
        .with_input_image(false)
        .with_compat("{\"supportsDeveloperRole\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("zai-org/GLM-5.3", "GLM-5.3")
        .with_limits(1048576, 131072)
        .with_pricing(Pricing::micro_usd(1400000, 4400000, 0, 0))
        .with_reasoning(true)
        .with_input_image(false)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, None),
            (ThinkingLevel::Minimal, None),
            (ThinkingLevel::Low, Some("low")),
            (ThinkingLevel::Medium, None),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, None),
            (ThinkingLevel::Max, Some("max")),
        ])
        .with_compat("{\"supportsDeveloperRole\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("zai-org/GLM-5.3-Flash", "GLM-5.3-Flash")
        .with_limits(1048576, 131072)
        .with_pricing(Pricing::micro_usd(150000, 500000, 0, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, None),
            (ThinkingLevel::Minimal, None),
            (ThinkingLevel::Low, Some("low")),
            (ThinkingLevel::Medium, None),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, None),
            (ThinkingLevel::Max, Some("max")),
        ])
        .with_compat("{\"supportsDeveloperRole\":false,\"supportsStrictMode\":true}"),
];

pub(crate) const KIMI_CODING_MODELS: &[ModelSpec] = &[
    ModelSpec::new("k3", "Kimi K3").with_limits(1048576, 131072).with_pricing(Pricing::micro_usd(3000000, 15000000, 300000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"maxTokensField\":\"max_tokens\",\"requiresReasoningContentOnAssistantMessages\":true,\"supportsDeveloperRole\":false,\"supportsMidConvoSystemMessages\":true,\"supportsMidConvoToolAdditions\":true,\"supportsReasoningEffort\":true,\"supportsStore\":false,\"supportsStrictMode\":false,\"thinkingFormat\":\"openai\"}"),
    ModelSpec::new("k3-256k", "Kimi K3-256K").with_limits(262144, 131072).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"maxTokensField\":\"max_tokens\",\"requiresReasoningContentOnAssistantMessages\":true,\"supportsDeveloperRole\":false,\"supportsMidConvoSystemMessages\":true,\"supportsMidConvoToolAdditions\":true,\"supportsReasoningEffort\":true,\"supportsStore\":false,\"supportsStrictMode\":false,\"thinkingFormat\":\"openai\"}"),
    ModelSpec::new("kimi-for-coding", "kimi-for-coding").with_limits(1048576, 32768).with_pricing(Pricing::micro_usd(950000, 4000000, 190000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"maxTokensField\":\"max_tokens\",\"requiresReasoningContentOnAssistantMessages\":true,\"supportsDeveloperRole\":false,\"supportsMidConvoSystemMessages\":true,\"supportsMidConvoToolAdditions\":true,\"supportsReasoningEffort\":true,\"supportsStore\":false,\"supportsStrictMode\":false,\"thinkingFormat\":\"openai\"}"),
    ModelSpec::new("kimi-for-coding-highspeed", "Kimi For Coding HighSpeed").with_limits(262144, 32768).with_pricing(Pricing::micro_usd(1900000, 8000000, 380000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None)]).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsMidConvoSystemMessages\":true,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":false,\"thinkingFormat\":\"deepseek\"}"),
];

pub(crate) const META_MODELS: &[ModelSpec] = &[
    ModelSpec::new("muse-spark-1.1", "Muse Spark 1.1")
        .with_limits(1048576, 131072)
        .with_pricing(Pricing::micro_usd(1250000, 4250000, 150000, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, None),
            (ThinkingLevel::Minimal, Some("minimal")),
            (ThinkingLevel::Low, Some("low")),
            (ThinkingLevel::Medium, Some("medium")),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, Some("xhigh")),
            (ThinkingLevel::Max, None),
        ]),
    ModelSpec::new("muse-spark-1.2", "Muse Spark 1.2")
        .with_limits(1048576, 131072)
        .with_pricing(Pricing::micro_usd(1250000, 4250000, 150000, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, None),
            (ThinkingLevel::Minimal, Some("minimal")),
            (ThinkingLevel::Low, Some("low")),
            (ThinkingLevel::Medium, Some("medium")),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, Some("xhigh")),
            (ThinkingLevel::Max, None),
        ]),
    ModelSpec::new("muse-spark-1.2-contributor", "Muse Spark 1.2 Contributor")
        .with_limits(1048576, 131072)
        .with_pricing(Pricing::micro_usd(100000, 200000, 2000, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, None),
            (ThinkingLevel::Minimal, Some("minimal")),
            (ThinkingLevel::Low, Some("low")),
            (ThinkingLevel::Medium, Some("medium")),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, Some("xhigh")),
            (ThinkingLevel::Max, None),
        ]),
    ModelSpec::new("muse-spark-1.3", "Muse Spark 1.3")
        .with_limits(1048576, 131072)
        .with_pricing(Pricing::micro_usd(1250000, 4250000, 150000, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, None),
            (ThinkingLevel::Minimal, Some("minimal")),
            (ThinkingLevel::Low, Some("low")),
            (ThinkingLevel::Medium, Some("medium")),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, Some("xhigh")),
            (ThinkingLevel::Max, Some("max")),
        ]),
    ModelSpec::new("muse-spark-1.3-contributor", "Muse Spark 1.3 Contributor")
        .with_limits(1048576, 131072)
        .with_pricing(Pricing::micro_usd(100000, 200000, 2000, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, None),
            (ThinkingLevel::Minimal, Some("minimal")),
            (ThinkingLevel::Low, Some("low")),
            (ThinkingLevel::Medium, Some("medium")),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, Some("xhigh")),
            (ThinkingLevel::Max, None),
        ]),
    ModelSpec::new("muse-wonder-1.0", "Muse Wonder")
        .with_limits(1048576, 131072)
        .with_pricing(Pricing::micro_usd(4000000, 20000000, 200000, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, None),
            (ThinkingLevel::Minimal, Some("minimal")),
            (ThinkingLevel::Low, Some("low")),
            (ThinkingLevel::Medium, Some("medium")),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, Some("xhigh")),
            (ThinkingLevel::Max, Some("max")),
        ]),
];

pub(crate) const MINIMAX_MODELS: &[ModelSpec] = &[
    ModelSpec::new("MiniMax-M2.7", "MiniMax-M2.7")
        .with_limits(204800, 131072)
        .with_pricing(Pricing::micro_usd(300000, 1200000, 60000, 375000))
        .with_reasoning(true)
        .with_input_image(false),
    ModelSpec::new("MiniMax-M2.7-highspeed", "MiniMax-M2.7-highspeed")
        .with_limits(204800, 131072)
        .with_pricing(Pricing::micro_usd(600000, 2400000, 60000, 375000))
        .with_reasoning(true)
        .with_input_image(false),
    ModelSpec::new("MiniMax-M3", "MiniMax-M3")
        .with_limits(1000000, 512000)
        .with_pricing(Pricing::micro_usd(300000, 1200000, 60000, 0))
        .with_reasoning(true)
        .with_input_image(true),
];

pub(crate) const MINIMAX_CN_MODELS: &[ModelSpec] = &[
    ModelSpec::new("MiniMax-M2.7", "MiniMax-M2.7")
        .with_limits(204800, 131072)
        .with_pricing(Pricing::micro_usd(300000, 1200000, 60000, 375000))
        .with_reasoning(true)
        .with_input_image(false),
    ModelSpec::new("MiniMax-M2.7-highspeed", "MiniMax-M2.7-highspeed")
        .with_limits(204800, 131072)
        .with_pricing(Pricing::micro_usd(600000, 2400000, 60000, 375000))
        .with_reasoning(true)
        .with_input_image(false),
    ModelSpec::new("MiniMax-M3", "MiniMax-M3")
        .with_limits(1000000, 512000)
        .with_pricing(Pricing::micro_usd(300000, 1200000, 60000, 0))
        .with_reasoning(true)
        .with_input_image(true),
];

pub(crate) const MISTRAL_MODELS: &[ModelSpec] = &[
    ModelSpec::new("codestral-2508", "Codestral 25.08")
        .with_limits(256000, 8192)
        .with_pricing(Pricing::micro_usd(300000, 900000, 30000, 0))
        .with_reasoning(false)
        .with_input_image(false),
    ModelSpec::new("codestral-latest", "Codestral (latest)")
        .with_limits(256000, 4096)
        .with_pricing(Pricing::micro_usd(300000, 900000, 30000, 0))
        .with_reasoning(false)
        .with_input_image(false),
    ModelSpec::new("devstral-2512", "Devstral 2")
        .with_limits(262144, 262144)
        .with_pricing(Pricing::micro_usd(400000, 2000000, 40000, 0))
        .with_reasoning(false)
        .with_input_image(false),
    ModelSpec::new("devstral-latest", "Devstral 2")
        .with_limits(262144, 262144)
        .with_pricing(Pricing::micro_usd(400000, 2000000, 40000, 0))
        .with_reasoning(false)
        .with_input_image(false),
    ModelSpec::new("devstral-medium-2507", "Devstral Medium")
        .with_limits(128000, 128000)
        .with_pricing(Pricing::micro_usd(400000, 2000000, 40000, 0))
        .with_reasoning(false)
        .with_input_image(false),
    ModelSpec::new("devstral-medium-latest", "Devstral 2 (latest)")
        .with_limits(262144, 262144)
        .with_pricing(Pricing::micro_usd(400000, 2000000, 40000, 0))
        .with_reasoning(false)
        .with_input_image(false),
    ModelSpec::new("devstral-small-2505", "Devstral Small 2505")
        .with_limits(128000, 128000)
        .with_pricing(Pricing::micro_usd(100000, 300000, 10000, 0))
        .with_reasoning(false)
        .with_input_image(false),
    ModelSpec::new("devstral-small-2507", "Devstral Small")
        .with_limits(128000, 128000)
        .with_pricing(Pricing::micro_usd(100000, 300000, 10000, 0))
        .with_reasoning(false)
        .with_input_image(false),
    ModelSpec::new("glm-5-2", "GLM-5.2")
        .with_limits(1048576, 131072)
        .with_pricing(Pricing::micro_usd(1400000, 4400000, 140000, 0))
        .with_reasoning(true)
        .with_input_image(false)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, Some("none")),
            (ThinkingLevel::Minimal, None),
            (ThinkingLevel::Low, None),
            (ThinkingLevel::Medium, None),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, None),
            (ThinkingLevel::Max, Some("max")),
        ]),
    ModelSpec::new("labs-devstral-small-2512", "Devstral Small 2")
        .with_limits(256000, 256000)
        .with_reasoning(false)
        .with_input_image(true),
    ModelSpec::new("labs-leanstral-1-5-1", "Leanstral 1.5")
        .with_limits(262144, 128000)
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, Some("none")),
            (ThinkingLevel::Minimal, None),
            (ThinkingLevel::Low, None),
            (ThinkingLevel::Medium, None),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, None),
            (ThinkingLevel::Max, None),
        ]),
    ModelSpec::new("magistral-medium-latest", "Magistral Medium (latest)")
        .with_limits(262144, 16384)
        .with_pricing(Pricing::micro_usd(2000000, 5000000, 200000, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, Some("none")),
            (ThinkingLevel::Minimal, None),
            (ThinkingLevel::Low, None),
            (ThinkingLevel::Medium, None),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, None),
            (ThinkingLevel::Max, None),
        ]),
    ModelSpec::new("ministral-14b-2512", "Ministral 3 14B")
        .with_limits(262144, 262144)
        .with_pricing(Pricing::micro_usd(200000, 200000, 20000, 0))
        .with_reasoning(false)
        .with_input_image(true),
    ModelSpec::new("ministral-3b-2512", "Ministral 3 3B")
        .with_limits(131072, 262144)
        .with_pricing(Pricing::micro_usd(100000, 100000, 10000, 0))
        .with_reasoning(false)
        .with_input_image(true),
    ModelSpec::new("ministral-3b-latest", "Ministral 3B (latest)")
        .with_limits(131072, 128000)
        .with_pricing(Pricing::micro_usd(40000, 40000, 4000, 0))
        .with_reasoning(false)
        .with_input_image(true),
    ModelSpec::new("ministral-8b-2512", "Ministral 3 8B")
        .with_limits(262144, 262144)
        .with_pricing(Pricing::micro_usd(150000, 150000, 15000, 0))
        .with_reasoning(false)
        .with_input_image(true),
    ModelSpec::new("ministral-8b-latest", "Ministral 8B (latest)")
        .with_limits(262144, 128000)
        .with_pricing(Pricing::micro_usd(100000, 100000, 10000, 0))
        .with_reasoning(false)
        .with_input_image(true),
    ModelSpec::new("mistral-large-2411", "Mistral Large 2.1")
        .with_limits(131072, 16384)
        .with_pricing(Pricing::micro_usd(2000000, 6000000, 200000, 0))
        .with_reasoning(false)
        .with_input_image(false),
    ModelSpec::new("mistral-large-2512", "Mistral Large 3")
        .with_limits(262144, 262144)
        .with_pricing(Pricing::micro_usd(500000, 1500000, 50000, 0))
        .with_reasoning(false)
        .with_input_image(true),
    ModelSpec::new("mistral-large-4", "Mistral Large 4")
        .with_limits(1048576, 262144)
        .with_pricing(Pricing::micro_usd(680000, 2090000, 70000, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, Some("none")),
            (ThinkingLevel::Minimal, None),
            (ThinkingLevel::Low, None),
            (ThinkingLevel::Medium, None),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, None),
            (ThinkingLevel::Max, None),
        ]),
    ModelSpec::new("mistral-large-latest", "Mistral Large (latest)")
        .with_limits(262144, 262144)
        .with_pricing(Pricing::micro_usd(500000, 1500000, 50000, 0))
        .with_reasoning(false)
        .with_input_image(true),
    ModelSpec::new("mistral-medium-2505", "Mistral Medium 3")
        .with_limits(131072, 131072)
        .with_pricing(Pricing::micro_usd(400000, 2000000, 40000, 0))
        .with_reasoning(false)
        .with_input_image(true),
    ModelSpec::new("mistral-medium-2508", "Mistral Medium 3.1")
        .with_limits(262144, 262144)
        .with_pricing(Pricing::micro_usd(400000, 2000000, 40000, 0))
        .with_reasoning(false)
        .with_input_image(true),
    ModelSpec::new("mistral-medium-2604", "Mistral Medium 3.5")
        .with_limits(262144, 262144)
        .with_pricing(Pricing::micro_usd(1500000, 7500000, 150000, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, Some("none")),
            (ThinkingLevel::Minimal, None),
            (ThinkingLevel::Low, None),
            (ThinkingLevel::Medium, None),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, None),
            (ThinkingLevel::Max, None),
        ]),
    ModelSpec::new("mistral-medium-3.5", "Mistral Medium 3.5")
        .with_limits(262144, 262144)
        .with_pricing(Pricing::micro_usd(1500000, 7500000, 0, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, Some("none")),
            (ThinkingLevel::Minimal, None),
            (ThinkingLevel::Low, None),
            (ThinkingLevel::Medium, None),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, None),
            (ThinkingLevel::Max, None),
        ]),
    ModelSpec::new("mistral-medium-latest", "Mistral Medium (latest)")
        .with_limits(262144, 262144)
        .with_pricing(Pricing::micro_usd(1500000, 7500000, 150000, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, Some("none")),
            (ThinkingLevel::Minimal, None),
            (ThinkingLevel::Low, None),
            (ThinkingLevel::Medium, None),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, None),
            (ThinkingLevel::Max, None),
        ]),
    ModelSpec::new("mistral-nemo", "Mistral Nemo")
        .with_limits(128000, 128000)
        .with_pricing(Pricing::micro_usd(150000, 150000, 15000, 0))
        .with_reasoning(false)
        .with_input_image(false),
    ModelSpec::new("mistral-small-2506", "Mistral Small 3.2")
        .with_limits(128000, 16384)
        .with_pricing(Pricing::micro_usd(100000, 300000, 10000, 0))
        .with_reasoning(false)
        .with_input_image(true),
    ModelSpec::new("mistral-small-2603", "Mistral Small 4")
        .with_limits(262144, 256000)
        .with_pricing(Pricing::micro_usd(150000, 600000, 15000, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, Some("none")),
            (ThinkingLevel::Minimal, None),
            (ThinkingLevel::Low, None),
            (ThinkingLevel::Medium, None),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, None),
            (ThinkingLevel::Max, None),
        ]),
    ModelSpec::new("mistral-small-latest", "Mistral Small (latest)")
        .with_limits(262144, 256000)
        .with_pricing(Pricing::micro_usd(150000, 600000, 15000, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, Some("none")),
            (ThinkingLevel::Minimal, None),
            (ThinkingLevel::Low, None),
            (ThinkingLevel::Medium, None),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, None),
            (ThinkingLevel::Max, None),
        ]),
    ModelSpec::new("open-mistral-7b", "Mistral 7B")
        .with_limits(8000, 8000)
        .with_pricing(Pricing::micro_usd(250000, 250000, 25000, 0))
        .with_reasoning(false)
        .with_input_image(false),
    ModelSpec::new("open-mistral-nemo", "Open Mistral Nemo")
        .with_limits(128000, 128000)
        .with_pricing(Pricing::micro_usd(150000, 150000, 15000, 0))
        .with_reasoning(false)
        .with_input_image(false),
    ModelSpec::new("open-mixtral-8x22b", "Mixtral 8x22B")
        .with_limits(64000, 64000)
        .with_pricing(Pricing::micro_usd(2000000, 6000000, 200000, 0))
        .with_reasoning(false)
        .with_input_image(false),
    ModelSpec::new("open-mixtral-8x7b", "Mixtral 8x7B")
        .with_limits(32000, 32000)
        .with_pricing(Pricing::micro_usd(700000, 700000, 70000, 0))
        .with_reasoning(false)
        .with_input_image(false),
    ModelSpec::new("pixtral-12b", "Pixtral 12B")
        .with_limits(128000, 128000)
        .with_pricing(Pricing::micro_usd(150000, 150000, 15000, 0))
        .with_reasoning(false)
        .with_input_image(true),
    ModelSpec::new("pixtral-large-latest", "Pixtral Large (latest)")
        .with_limits(128000, 128000)
        .with_pricing(Pricing::micro_usd(2000000, 6000000, 200000, 0))
        .with_reasoning(false)
        .with_input_image(true),
    ModelSpec::new("voxtral-small-2507", "Voxtral Small")
        .with_limits(32768, 32000)
        .with_pricing(Pricing::micro_usd(100000, 400000, 10000, 0))
        .with_reasoning(false)
        .with_input_image(false),
    ModelSpec::new("voxtral-small-latest", "Voxtral Small (latest)")
        .with_limits(32768, 32000)
        .with_pricing(Pricing::micro_usd(100000, 300000, 10000, 0))
        .with_reasoning(false)
        .with_input_image(false),
    ModelSpec::new("zai-glm-5-2", "GLM-5.2")
        .with_limits(1048576, 131072)
        .with_pricing(Pricing::micro_usd(1400000, 4400000, 140000, 0))
        .with_reasoning(true)
        .with_input_image(false)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, Some("none")),
            (ThinkingLevel::Minimal, None),
            (ThinkingLevel::Low, None),
            (ThinkingLevel::Medium, None),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, None),
            (ThinkingLevel::Max, Some("max")),
        ]),
    ModelSpec::new("zai-glm-5-3", "GLM-5.3")
        .with_limits(1048576, 131072)
        .with_pricing(Pricing::micro_usd(1400000, 4400000, 140000, 0))
        .with_reasoning(true)
        .with_input_image(false)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, None),
            (ThinkingLevel::Minimal, None),
            (ThinkingLevel::Low, Some("low")),
            (ThinkingLevel::Medium, None),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, None),
            (ThinkingLevel::Max, Some("max")),
        ]),
];

pub(crate) const MOONSHOTAI_MODELS: &[ModelSpec] = &[
    ModelSpec::new("kimi-k2.6", "Kimi K2.6").with_limits(262144, 262144).with_pricing(Pricing::micro_usd(950000, 4000000, 160000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsMidConvoSystemMessages\":true,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":false,\"thinkingFormat\":\"deepseek\"}"),
    ModelSpec::new("kimi-k2.7-code", "Kimi K2.7 Code").with_limits(262144, 262144).with_pricing(Pricing::micro_usd(950000, 4000000, 190000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None)]).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsMidConvoSystemMessages\":true,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":false,\"thinkingFormat\":\"deepseek\"}"),
    ModelSpec::new("kimi-k2.7-code-highspeed", "Kimi K2.7 Code HighSpeed").with_limits(262144, 262144).with_pricing(Pricing::micro_usd(1900000, 8000000, 380000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None)]).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsMidConvoSystemMessages\":true,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":false,\"thinkingFormat\":\"deepseek\"}"),
    ModelSpec::new("kimi-k3", "Kimi K3").with_limits(1048576, 1048576).with_pricing(Pricing::micro_usd(3000000, 15000000, 300000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"maxTokensField\":\"max_tokens\",\"requiresReasoningContentOnAssistantMessages\":true,\"supportsDeveloperRole\":false,\"supportsMidConvoSystemMessages\":true,\"supportsMidConvoToolAdditions\":true,\"supportsReasoningEffort\":true,\"supportsStore\":false,\"supportsStrictMode\":false,\"thinkingFormat\":\"openai\"}"),
];

pub(crate) const MOONSHOTAI_CN_MODELS: &[ModelSpec] = &[
    ModelSpec::new("kimi-k2.6", "Kimi K2.6").with_limits(262144, 262144).with_pricing(Pricing::micro_usd(950000, 4000000, 160000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsMidConvoSystemMessages\":true,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":false,\"thinkingFormat\":\"deepseek\"}"),
    ModelSpec::new("kimi-k2.7-code", "Kimi K2.7 Code").with_limits(262144, 262144).with_pricing(Pricing::micro_usd(950000, 4000000, 190000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None)]).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsMidConvoSystemMessages\":true,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":false,\"thinkingFormat\":\"deepseek\"}"),
    ModelSpec::new("kimi-k2.7-code-highspeed", "Kimi K2.7 Code HighSpeed").with_limits(262144, 262144).with_pricing(Pricing::micro_usd(1900000, 8000000, 380000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None)]).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsMidConvoSystemMessages\":true,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":false,\"thinkingFormat\":\"deepseek\"}"),
    ModelSpec::new("kimi-k3", "Kimi K3").with_limits(1048576, 1048576).with_pricing(Pricing::micro_usd(3000000, 15000000, 300000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"maxTokensField\":\"max_tokens\",\"requiresReasoningContentOnAssistantMessages\":true,\"supportsDeveloperRole\":false,\"supportsMidConvoSystemMessages\":true,\"supportsMidConvoToolAdditions\":true,\"supportsReasoningEffort\":true,\"supportsStore\":false,\"supportsStrictMode\":false,\"thinkingFormat\":\"openai\"}"),
];

pub(crate) const NVIDIA_MODELS: &[ModelSpec] = &[
    ModelSpec::new("deepseek-ai/deepseek-v4.1-flash", "DeepSeek V4.1 Flash").with_limits(1000000, 384000).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"maxTokensField\":\"max_tokens\",\"requiresReasoningContentOnAssistantMessages\":true,\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":false,\"thinkingFormat\":\"deepseek\"}"),
    ModelSpec::new("google/diffusiongemma-26b-a4b-it", "DiffusionGemma 26B A4B IT").with_limits(250000, 32768).with_reasoning(true).with_input_image(true).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":false}"),
    ModelSpec::new("google/gemma-3-12b-it", "Gemma 3 12B IT").with_limits(131072, 16384).with_reasoning(false).with_input_image(true).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":false}"),
    ModelSpec::new("google/gemma-3-4b-it", "Gemma 3 4B IT").with_limits(131072, 16384).with_reasoning(false).with_input_image(true).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":false}"),
    ModelSpec::new("meta/llama-3.2-11b-vision-instruct", "Llama 3.2 11b Vision Instruct").with_limits(128000, 4096).with_reasoning(false).with_input_image(true).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":false}"),
    ModelSpec::new("meta/llama-3.2-90b-vision-instruct", "Llama-3.2-90B-Vision-Instruct").with_limits(128000, 8192).with_reasoning(false).with_input_image(true).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":false}"),
    ModelSpec::new("meta/muse-glimmer-30b", "Muse Glimmer 30B").with_limits(131072, 131072).with_reasoning(true).with_input_image(true).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":false}"),
    ModelSpec::new("mistralai/mistral-7b-instruct-v0.3", "Mistral-7B-Instruct-v0.3").with_limits(65536, 65536).with_reasoning(false).with_input_image(false).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":false}"),
    ModelSpec::new("moonshotai/kimi-k2.6", "Kimi K2.6").with_limits(262144, 262144).with_reasoning(true).with_input_image(true).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":false}"),
    ModelSpec::new("nvidia/cosmos-reason2-8b", "Cosmos Reason2 8B").with_limits(131072, 16384).with_reasoning(true).with_input_image(true).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":false}"),
    ModelSpec::new("nvidia/llama-3.1-nemotron-70b-instruct", "Llama 3.1 Nemotron 70B Instruct").with_limits(128000, 8192).with_reasoning(false).with_input_image(false).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":false}"),
    ModelSpec::new("nvidia/llama-3.1-nemotron-ultra-253b-v1", "Llama 3.1 Nemotron Ultra 253B").with_limits(128000, 16384).with_reasoning(true).with_input_image(false).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":false}"),
    ModelSpec::new("nvidia/nemotron-3-nano-omni-30b-a3b-reasoning", "Nemotron 3 Nano Omni").with_limits(256000, 65536).with_reasoning(true).with_input_image(true).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":false}"),
    ModelSpec::new("nvidia/nemotron-3-ultra-550b-a55b", "Nemotron 3 Ultra 550B A55B").with_limits(1000000, 65536).with_pricing(Pricing::micro_usd(500000, 2500000, 150000, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":false}"),
    ModelSpec::new("nvidia/nemotron-3.5-lightning-30b-a3b", "Nemotron 3.5 Lightning 30B A3B").with_limits(262144, 262144).with_reasoning(true).with_input_image(false).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":false}"),
    ModelSpec::new("nvidia/nemotron-3.5-super-vl-120b-a12b", "Nemotron 3.5 Super VL 120B A12B").with_limits(1048576, 8192).with_reasoning(true).with_input_image(true).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":false}"),
    ModelSpec::new("openai/gpt-oss-20b", "GPT OSS 20B").with_limits(131072, 32768).with_reasoning(true).with_input_image(false).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":false}"),
    ModelSpec::new("poolside/laguna-xs-2.1", "Laguna XS 2.1").with_limits(262144, 16384).with_reasoning(true).with_input_image(false).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":false}"),
    ModelSpec::new("z-ai/glm-5.3", "GLM-5.3").with_limits(1000000, 131072).with_reasoning(true).with_input_image(false).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":false}"),
    ModelSpec::new("z-ai/glm-5.3-flash", "GLM-5.3-Flash").with_limits(1000000, 131072).with_reasoning(true).with_input_image(true).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":false}"),
];

pub(crate) const OPENAI_MODELS: &[ModelSpec] = &[
    ModelSpec::new("gpt-4", "GPT-4").with_limits(8192, 8192).with_pricing(Pricing::micro_usd(30000000, 60000000, 0, 0)).with_reasoning(false).with_input_image(false).with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("gpt-4-turbo", "GPT-4 Turbo").with_limits(128000, 4096).with_pricing(Pricing::micro_usd(10000000, 30000000, 0, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("gpt-4.1", "GPT-4.1").with_limits(1047576, 32768).with_pricing(Pricing::micro_usd(2000000, 8000000, 500000, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("gpt-4.1-mini", "GPT-4.1 mini").with_limits(1047576, 32768).with_pricing(Pricing::micro_usd(400000, 1600000, 100000, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("gpt-4.1-nano", "GPT-4.1 nano").with_limits(1047576, 32768).with_pricing(Pricing::micro_usd(100000, 400000, 25000, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("gpt-4o", "GPT-4o").with_limits(128000, 16384).with_pricing(Pricing::micro_usd(2500000, 10000000, 1250000, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("gpt-4o-2024-05-13", "GPT-4o (2024-05-13)").with_limits(128000, 4096).with_pricing(Pricing::micro_usd(5000000, 15000000, 0, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("gpt-4o-2024-08-06", "GPT-4o (2024-08-06)").with_limits(128000, 16384).with_pricing(Pricing::micro_usd(2500000, 10000000, 1250000, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("gpt-4o-2024-11-20", "GPT-4o (2024-11-20)").with_limits(128000, 16384).with_pricing(Pricing::micro_usd(2500000, 10000000, 1250000, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("gpt-4o-mini", "GPT-4o mini").with_limits(128000, 16384).with_pricing(Pricing::micro_usd(150000, 600000, 75000, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("gpt-5", "GPT-5").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(1250000, 10000000, 125000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, Some("minimal")), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"supportsOpenAIGrammarTools\":true,\"supportsStrictMode\":true}"),
    ModelSpec::new("gpt-5-chat-latest", "GPT-5 Chat Latest").with_limits(128000, 16384).with_pricing(Pricing::micro_usd(1250000, 10000000, 125000, 0)).with_reasoning(false).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None)]).with_compat("{\"supportsOpenAIGrammarTools\":true,\"supportsStrictMode\":true}"),
    ModelSpec::new("gpt-5-mini", "GPT-5 Mini").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(250000, 2000000, 25000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, Some("minimal")), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"supportsOpenAIGrammarTools\":true,\"supportsStrictMode\":true}"),
    ModelSpec::new("gpt-5-nano", "GPT-5 Nano").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(50000, 400000, 5000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, Some("minimal")), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"supportsOpenAIGrammarTools\":true,\"supportsStrictMode\":true}"),
    ModelSpec::new("gpt-5-pro", "GPT-5 Pro").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(15000000, 120000000, 0, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"supportsOpenAIGrammarTools\":true,\"supportsStrictMode\":true}"),
    ModelSpec::new("gpt-5.1", "GPT-5.1").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(1250000, 10000000, 125000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"supportsOpenAIGrammarTools\":true,\"supportsStrictMode\":true}"),
    ModelSpec::new("gpt-5.2", "GPT-5.2").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(1750000, 14000000, 175000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"supportsOpenAIGrammarTools\":true,\"supportsStrictMode\":true}"),
    ModelSpec::new("gpt-5.2-chat-latest", "GPT-5.2 Chat").with_limits(128000, 16384).with_pricing(Pricing::micro_usd(1750000, 14000000, 175000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, None), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"supportsOpenAIGrammarTools\":true,\"supportsStrictMode\":true}"),
    ModelSpec::new("gpt-5.2-pro", "GPT-5.2 Pro").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(21000000, 168000000, 0, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"supportsOpenAIGrammarTools\":true,\"supportsStrictMode\":true}"),
    ModelSpec::new("gpt-5.3-chat-latest", "GPT-5.3 Chat (latest)").with_limits(128000, 16384).with_pricing(Pricing::micro_usd(1750000, 14000000, 175000, 0)).with_reasoning(false).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Xhigh, Some("xhigh"))]).with_compat("{\"supportsOpenAIGrammarTools\":true,\"supportsStrictMode\":true}"),
    ModelSpec::new("gpt-5.3-codex", "GPT-5.3 Codex").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(1750000, 14000000, 175000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"supportsOpenAIGrammarTools\":true,\"supportsStrictMode\":true}"),
    ModelSpec::new("gpt-5.3-codex-spark", "GPT-5.3 Codex Spark").with_limits(128000, 32000).with_pricing(Pricing::micro_usd(1750000, 14000000, 175000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"supportsOpenAIGrammarTools\":true,\"supportsStrictMode\":true}"),
    ModelSpec::new("gpt-5.4", "GPT-5.4").with_limits(272000, 128000).with_pricing(Pricing::micro_usd(2500000, 15000000, 250000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"supportsAdditionalTools\":true,\"supportsMidConvoSystemMessages\":true,\"supportsOpenAIGrammarTools\":true,\"supportsStrictMode\":true,\"supportsToolSearch\":true}"),
    ModelSpec::new("gpt-5.4-mini", "GPT-5.4 mini").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(750000, 4500000, 75000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"supportsAdditionalTools\":true,\"supportsMidConvoSystemMessages\":true,\"supportsOpenAIGrammarTools\":true,\"supportsStrictMode\":true,\"supportsToolSearch\":true}"),
    ModelSpec::new("gpt-5.4-nano", "GPT-5.4 nano").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(200000, 1250000, 20000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"supportsOpenAIGrammarTools\":true,\"supportsStrictMode\":true}"),
    ModelSpec::new("gpt-5.4-pro", "GPT-5.4 Pro").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(30000000, 180000000, 0, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"supportsAdditionalTools\":true,\"supportsMidConvoSystemMessages\":true,\"supportsOpenAIGrammarTools\":true,\"supportsStrictMode\":true,\"supportsToolSearch\":true}"),
    ModelSpec::new("gpt-5.5", "GPT-5.5").with_limits(272000, 128000).with_pricing(Pricing::micro_usd(5000000, 30000000, 500000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"supportsAdditionalTools\":true,\"supportsMidConvoSystemMessages\":true,\"supportsOpenAIGrammarTools\":true,\"supportsStrictMode\":true,\"supportsToolSearch\":true}"),
    ModelSpec::new("gpt-5.5-pro", "GPT-5.5 Pro").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(30000000, 180000000, 0, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"supportsOpenAIGrammarTools\":true,\"supportsStrictMode\":true}"),
    ModelSpec::new("gpt-5.6-luna", "GPT-5.6 Luna").with_limits(272000, 128000).with_pricing(Pricing::micro_usd(200000, 1200000, 20000, 250000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"supportsAdditionalTools\":true,\"supportsExplicitPromptCacheMode\":true,\"supportsMidConvoSystemMessages\":true,\"supportsOpenAIGrammarTools\":true,\"supportsStrictMode\":true,\"supportsToolSearch\":true}"),
    ModelSpec::new("gpt-5.6-sol", "GPT-5.6 Sol").with_limits(272000, 128000).with_pricing(Pricing::micro_usd(4000000, 20000000, 400000, 5000000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"supportsAdditionalTools\":true,\"supportsExplicitPromptCacheMode\":true,\"supportsMidConvoSystemMessages\":true,\"supportsOpenAIGrammarTools\":true,\"supportsStrictMode\":true,\"supportsToolSearch\":true}"),
    ModelSpec::new("gpt-5.6-terra", "GPT-5.6 Terra").with_limits(272000, 128000).with_pricing(Pricing::micro_usd(2000000, 12000000, 200000, 2500000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"supportsAdditionalTools\":true,\"supportsExplicitPromptCacheMode\":true,\"supportsMidConvoSystemMessages\":true,\"supportsOpenAIGrammarTools\":true,\"supportsStrictMode\":true,\"supportsToolSearch\":true}"),
    ModelSpec::new("gpt-6-astra", "GPT-6 Astra").with_limits(272000, 128000).with_pricing(Pricing::micro_usd(10000000, 50000000, 1000000, 12500000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"supportsAdditionalTools\":true,\"supportsExplicitPromptCacheMode\":true,\"supportsMidConvoEffort\":true,\"supportsMidConvoSystemMessages\":true,\"supportsOpenAIGrammarTools\":true,\"supportsStrictMode\":true,\"supportsToolSearch\":true}"),
    ModelSpec::new("gpt-6-luna", "GPT-6 Luna").with_limits(272000, 128000).with_pricing(Pricing::micro_usd(100000, 500000, 10000, 125000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"supportsAdditionalTools\":true,\"supportsExplicitPromptCacheMode\":true,\"supportsMidConvoEffort\":true,\"supportsMidConvoSystemMessages\":true,\"supportsOpenAIGrammarTools\":true,\"supportsStrictMode\":true,\"supportsToolSearch\":true}"),
    ModelSpec::new("gpt-6-sol", "GPT-6 Sol").with_limits(272000, 128000).with_pricing(Pricing::micro_usd(2000000, 10000000, 200000, 2500000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"supportsAdditionalTools\":true,\"supportsExplicitPromptCacheMode\":true,\"supportsMidConvoEffort\":true,\"supportsMidConvoSystemMessages\":true,\"supportsOpenAIGrammarTools\":true,\"supportsStrictMode\":true,\"supportsToolSearch\":true}"),
    ModelSpec::new("gpt-6.1-sol", "GPT-6.1 Sol").with_limits(272000, 128000).with_pricing(Pricing::micro_usd(2000000, 10000000, 100000, 2500000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"supportsAdditionalTools\":true,\"supportsExplicitPromptCacheMode\":true,\"supportsMidConvoEffort\":true,\"supportsMidConvoSystemMessages\":true,\"supportsOpenAIGrammarTools\":true,\"supportsStrictMode\":true,\"supportsToolSearch\":true}"),
    ModelSpec::new("gpt-daybreak-blue-latest", "Daybreak Blue").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(4000000, 20000000, 400000, 5000000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"supportsExplicitPromptCacheMode\":true,\"supportsStrictMode\":true}"),
    ModelSpec::new("gpt-daybreak-red-latest", "Daybreak Red").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(12500000, 75000000, 1250000, 15625000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"supportsExplicitPromptCacheMode\":true,\"supportsStrictMode\":true}"),
    ModelSpec::new("gpt-realtime-2.1", "GPT-Realtime-2.1").with_limits(128000, 32000).with_pricing(Pricing::micro_usd(4000000, 24000000, 400000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, Some("minimal")), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("o1", "o1").with_limits(200000, 100000).with_pricing(Pricing::micro_usd(15000000, 60000000, 7500000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("o1-pro", "o1-pro").with_limits(200000, 100000).with_pricing(Pricing::micro_usd(150000000, 600000000, 0, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("o3", "o3").with_limits(200000, 100000).with_pricing(Pricing::micro_usd(2000000, 8000000, 500000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("o3-mini", "o3-mini").with_limits(200000, 100000).with_pricing(Pricing::micro_usd(1100000, 4400000, 550000, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("o3-pro", "o3-pro").with_limits(200000, 100000).with_pricing(Pricing::micro_usd(20000000, 80000000, 0, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"supportsStrictMode\":true}"),
    ModelSpec::new("o4-mini", "o4-mini").with_limits(200000, 100000).with_pricing(Pricing::micro_usd(1100000, 4400000, 275000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"supportsStrictMode\":true}"),
];

pub(crate) const OPENAI_CODEX_MODELS: &[ModelSpec] = &[
    ModelSpec::new("gpt-5.3-codex-spark", "GPT-5.3 Codex Spark").with_limits(128000, 128000).with_pricing(Pricing::micro_usd(1750000, 14000000, 175000, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Minimal, Some("low"))]).with_compat("{\"supportsOpenAIGrammarTools\":true}"),
    ModelSpec::new("gpt-5.5", "GPT-5.5").with_limits(272000, 128000).with_pricing(Pricing::micro_usd(5000000, 30000000, 500000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Minimal, Some("low"))]).with_compat("{\"supportsMidConvoSystemMessages\":true,\"supportsOpenAIGrammarTools\":true,\"supportsToolSearch\":true}"),
    ModelSpec::new("gpt-5.6-luna", "GPT-5.6 Luna").with_limits(272000, 128000).with_pricing(Pricing::micro_usd(200000, 1200000, 20000, 250000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max")), (ThinkingLevel::Minimal, Some("low"))]).with_compat("{\"supportsAdditionalTools\":true,\"supportsMidConvoSystemMessages\":true,\"supportsOpenAIGrammarTools\":true,\"supportsToolSearch\":true}"),
    ModelSpec::new("gpt-5.6-sol", "GPT-5.6 Sol").with_limits(272000, 128000).with_pricing(Pricing::micro_usd(4000000, 20000000, 400000, 5000000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max")), (ThinkingLevel::Minimal, Some("low"))]).with_compat("{\"supportsAdditionalTools\":true,\"supportsMidConvoSystemMessages\":true,\"supportsOpenAIGrammarTools\":true,\"supportsToolSearch\":true}"),
    ModelSpec::new("gpt-5.6-terra", "GPT-5.6 Terra").with_limits(272000, 128000).with_pricing(Pricing::micro_usd(2000000, 12000000, 200000, 2500000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max")), (ThinkingLevel::Minimal, Some("low"))]).with_compat("{\"supportsAdditionalTools\":true,\"supportsMidConvoSystemMessages\":true,\"supportsOpenAIGrammarTools\":true,\"supportsToolSearch\":true}"),
    ModelSpec::new("gpt-6-astra", "GPT-6 Astra").with_limits(272000, 128000).with_pricing(Pricing::micro_usd(10000000, 50000000, 1000000, 12500000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, Some("low")), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"supportsAdditionalTools\":true,\"supportsMidConvoSystemMessages\":true,\"supportsOpenAIGrammarTools\":true,\"supportsToolSearch\":true}"),
    ModelSpec::new("gpt-6-luna", "GPT-6 Luna").with_limits(272000, 128000).with_pricing(Pricing::micro_usd(100000, 500000, 10000, 125000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, Some("low")), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"supportsAdditionalTools\":true,\"supportsMidConvoSystemMessages\":true,\"supportsOpenAIGrammarTools\":true,\"supportsToolSearch\":true}"),
    ModelSpec::new("gpt-6-sol", "GPT-6 Sol").with_limits(272000, 128000).with_pricing(Pricing::micro_usd(2000000, 10000000, 200000, 2500000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, Some("low")), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"supportsAdditionalTools\":true,\"supportsMidConvoSystemMessages\":true,\"supportsOpenAIGrammarTools\":true,\"supportsToolSearch\":true}"),
    ModelSpec::new("gpt-6.1-sol", "GPT-6.1 Sol").with_limits(500000, 128000).with_pricing(Pricing::micro_usd(2000000, 10000000, 100000, 2500000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, Some("low")), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"supportsAdditionalTools\":true,\"supportsMidConvoSystemMessages\":true,\"supportsOpenAIGrammarTools\":true,\"supportsToolSearch\":true}"),
];

// MULTI-API: upstream routes `opencode` across anthropic-messages, google-generative-ai, openai-completions, openai-responses; rows carry their own family via `.with_api(...)`.
pub(crate) const OPENCODE_MODELS: &[ModelSpec] = &[
    ModelSpec::new("big-pickle", "Big Pickle").with_limits(200000, 32000).with_reasoning(true).with_input_image(false).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsStore\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("cat-jam-free", "Cat Jam Free").with_limits(262144, 131072).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsStore\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("claude-fable-5", "Claude Fable 5").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(10000000, 50000000, 1000000, 12500000)).with_reasoning(true).with_api(Api::AnthropicMessages).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"forceAdaptiveThinking\":true,\"supportsMidConvoSystemMessages\":true}"),
    ModelSpec::new("claude-fable-5-1", "Claude Fable 5.1").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(10000000, 50000000, 250000, 12500000)).with_reasoning(true).with_api(Api::AnthropicMessages).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"forceAdaptiveThinking\":true,\"supportsMidConvoSystemMessages\":true}"),
    ModelSpec::new("claude-haiku-4-5", "Claude Haiku 4.5").with_limits(200000, 64000).with_pricing(Pricing::micro_usd(1000000, 5000000, 100000, 1250000)).with_reasoning(true).with_api(Api::AnthropicMessages).with_input_image(true),
    ModelSpec::new("claude-haiku-5-5", "Claude Haiku 5.5").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(100000, 500000, 10000, 125000)).with_reasoning(true).with_api(Api::AnthropicMessages).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"forceAdaptiveThinking\":true,\"supportsMidConvoSystemMessages\":true,\"supportsTemperature\":false}"),
    ModelSpec::new("claude-opus-4-5", "Claude Opus 4.5").with_limits(200000, 64000).with_pricing(Pricing::micro_usd(5000000, 25000000, 500000, 6250000)).with_reasoning(true).with_api(Api::AnthropicMessages).with_input_image(true),
    ModelSpec::new("claude-opus-4-6", "Claude Opus 4.6").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(5000000, 25000000, 500000, 6250000)).with_reasoning(true).with_api(Api::AnthropicMessages).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Max, Some("max"))]).with_compat("{\"forceAdaptiveThinking\":true}"),
    ModelSpec::new("claude-opus-4-7", "Claude Opus 4.7").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(5000000, 25000000, 500000, 6250000)).with_reasoning(true).with_api(Api::AnthropicMessages).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"forceAdaptiveThinking\":true,\"supportsTemperature\":false}"),
    ModelSpec::new("claude-opus-4-8", "Claude Opus 4.8").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(5000000, 25000000, 500000, 6250000)).with_reasoning(true).with_api(Api::AnthropicMessages).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"forceAdaptiveThinking\":true,\"supportsMidConvoSystemMessages\":true,\"supportsTemperature\":false}"),
    ModelSpec::new("claude-opus-5", "Claude Opus 5").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(5000000, 25000000, 500000, 6250000)).with_reasoning(true).with_api(Api::AnthropicMessages).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"forceAdaptiveThinking\":true,\"supportsMidConvoSystemMessages\":true,\"supportsTemperature\":false}"),
    ModelSpec::new("claude-opus-5-5", "Claude Opus 5.5").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(4000000, 20000000, 200000, 5000000)).with_reasoning(true).with_api(Api::AnthropicMessages).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"forceAdaptiveThinking\":true,\"supportsMidConvoSystemMessages\":true,\"supportsTemperature\":false}"),
    ModelSpec::new("claude-sonnet-4", "Claude Sonnet 4").with_limits(200000, 64000).with_pricing(Pricing::micro_usd(3000000, 15000000, 300000, 3750000)).with_reasoning(true).with_api(Api::AnthropicMessages).with_input_image(true),
    ModelSpec::new("claude-sonnet-4-5", "Claude Sonnet 4.5").with_limits(200000, 64000).with_pricing(Pricing::micro_usd(3000000, 15000000, 300000, 3750000)).with_reasoning(true).with_api(Api::AnthropicMessages).with_input_image(true),
    ModelSpec::new("claude-sonnet-4-6", "Claude Sonnet 4.6").with_limits(1000000, 64000).with_pricing(Pricing::micro_usd(3000000, 15000000, 300000, 3750000)).with_reasoning(true).with_api(Api::AnthropicMessages).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Max, Some("max"))]).with_compat("{\"forceAdaptiveThinking\":true}"),
    ModelSpec::new("claude-sonnet-5", "Claude Sonnet 5").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(2000000, 10000000, 200000, 2500000)).with_reasoning(true).with_api(Api::AnthropicMessages).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"forceAdaptiveThinking\":true}"),
    ModelSpec::new("claude-sonnet-5-5", "Claude Sonnet 5.5").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(2000000, 10000000, 200000, 2500000)).with_reasoning(true).with_api(Api::AnthropicMessages).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"forceAdaptiveThinking\":true,\"supportsMidConvoSystemMessages\":true,\"supportsTemperature\":false}"),
    ModelSpec::new("deepseek-v4-flash", "DeepSeek V4 Flash").with_limits(1000000, 384000).with_pricing(Pricing::micro_usd(140000, 280000, 28000, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"maxTokensField\":\"max_tokens\",\"requiresReasoningContentOnAssistantMessages\":true,\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsStore\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("deepseek-v4-flash-vision-exp", "DeepSeek V4 Flash Vision Exp").with_limits(1000000, 384000).with_pricing(Pricing::micro_usd(140000, 280000, 28000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"maxTokensField\":\"max_tokens\",\"requiresReasoningContentOnAssistantMessages\":true,\"supportsDeveloperRole\":false,\"supportsStore\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("deepseek-v4-pro", "DeepSeek V4 Pro").with_limits(1000000, 384000).with_pricing(Pricing::micro_usd(1740000, 3840000, 145000, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"maxTokensField\":\"max_tokens\",\"requiresReasoningContentOnAssistantMessages\":true,\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsStore\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("deepseek-v4.1-flash", "DeepSeek V4.1 Flash").with_limits(1000000, 384000).with_pricing(Pricing::micro_usd(300000, 1200000, 6000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"maxTokensField\":\"max_tokens\",\"requiresReasoningContentOnAssistantMessages\":true,\"supportsDeveloperRole\":false,\"supportsStore\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("deepseek-v4.1-flash-free", "DeepSeek V4.1 Flash Free").with_limits(200000, 32000).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"maxTokensField\":\"max_tokens\",\"requiresReasoningContentOnAssistantMessages\":true,\"supportsDeveloperRole\":false,\"supportsStore\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("gemini-3-flash", "Gemini 3 Flash").with_limits(1048576, 65536).with_pricing(Pricing::micro_usd(500000, 3000000, 50000, 0)).with_reasoning(true).with_api(Api::GoogleGenerativeAi).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, Some("minimal")), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]),
    ModelSpec::new("gemini-3.1-pro", "Gemini 3.1 Pro Preview").with_limits(1048576, 65536).with_pricing(Pricing::micro_usd(2000000, 12000000, 200000, 0)).with_reasoning(true).with_api(Api::GoogleGenerativeAi).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]),
    ModelSpec::new("gemini-3.5-flash", "Gemini 3.5 Flash").with_limits(1048576, 65536).with_pricing(Pricing::micro_usd(1500000, 9000000, 150000, 0)).with_reasoning(true).with_api(Api::GoogleGenerativeAi).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, Some("minimal")), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]),
    ModelSpec::new("gemini-3.5-flash-lite", "Gemini 3.5 Flash Lite").with_limits(1048576, 65536).with_pricing(Pricing::micro_usd(300000, 2500000, 30000, 0)).with_reasoning(true).with_api(Api::GoogleGenerativeAi).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, Some("minimal")), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]),
    ModelSpec::new("gemini-3.6-flash", "Gemini 3.6 Flash").with_limits(1048576, 65536).with_pricing(Pricing::micro_usd(1500000, 7500000, 150000, 0)).with_reasoning(true).with_api(Api::GoogleGenerativeAi).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, Some("minimal")), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]),
    ModelSpec::new("gemini-3.7-flash", "Gemini 3.7 Flash").with_limits(1048576, 65536).with_pricing(Pricing::micro_usd(1500000, 7500000, 150000, 0)).with_reasoning(true).with_api(Api::GoogleGenerativeAi).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]),
    ModelSpec::new("gemini-3.8-flash", "Gemini 3.8 Flash").with_limits(1048576, 65536).with_pricing(Pricing::micro_usd(1500000, 7500000, 150000, 0)).with_reasoning(true).with_api(Api::GoogleGenerativeAi).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]),
    ModelSpec::new("gemini-4-argon", "Gemini 4 Argon").with_limits(1048576, 65536).with_pricing(Pricing::micro_usd(2000000, 10000000, 100000, 0)).with_reasoning(true).with_api(Api::GoogleGenerativeAi).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]),
    ModelSpec::new("glm-5", "GLM-5").with_limits(204800, 131072).with_pricing(Pricing::micro_usd(1000000, 3200000, 200000, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsStore\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("glm-5.1", "GLM-5.1").with_limits(204800, 131072).with_pricing(Pricing::micro_usd(1400000, 4400000, 260000, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsStore\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("glm-5.2", "GLM-5.2").with_limits(1000000, 131072).with_pricing(Pricing::micro_usd(1400000, 4400000, 260000, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsStore\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("glm-5.3", "GLM-5.3").with_limits(1000000, 131072).with_pricing(Pricing::micro_usd(1400000, 4400000, 260000, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsStore\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("glm-5.3-flash", "GLM-5.3-Flash").with_limits(1000000, 131072).with_pricing(Pricing::micro_usd(150000, 500000, 30000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsStore\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("gpt-5", "GPT-5").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(1070000, 8500000, 107000, 0)).with_reasoning(true).with_api(Api::OpenAiResponses).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, Some("minimal")), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sessionAffinityFormat\":\"openai-nosession\",\"supportsOpenAIGrammarTools\":true}"),
    ModelSpec::new("gpt-5-codex", "GPT-5 Codex").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(1070000, 8500000, 107000, 0)).with_reasoning(true).with_api(Api::OpenAiResponses).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sessionAffinityFormat\":\"openai-nosession\",\"supportsOpenAIGrammarTools\":true}"),
    ModelSpec::new("gpt-5-nano", "GPT-5 Nano").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(50000, 400000, 5000, 0)).with_reasoning(true).with_api(Api::OpenAiResponses).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, Some("minimal")), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sessionAffinityFormat\":\"openai-nosession\",\"supportsOpenAIGrammarTools\":true}"),
    ModelSpec::new("gpt-5.1", "GPT-5.1").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(1070000, 8500000, 107000, 0)).with_reasoning(true).with_api(Api::OpenAiResponses).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sessionAffinityFormat\":\"openai-nosession\",\"supportsOpenAIGrammarTools\":true}"),
    ModelSpec::new("gpt-5.1-codex", "GPT-5.1 Codex").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(1070000, 8500000, 107000, 0)).with_reasoning(true).with_api(Api::OpenAiResponses).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sessionAffinityFormat\":\"openai-nosession\",\"supportsOpenAIGrammarTools\":true}"),
    ModelSpec::new("gpt-5.1-codex-max", "GPT-5.1 Codex Max").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(1250000, 10000000, 125000, 0)).with_reasoning(true).with_api(Api::OpenAiResponses).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"sessionAffinityFormat\":\"openai-nosession\",\"supportsOpenAIGrammarTools\":true}"),
    ModelSpec::new("gpt-5.1-codex-mini", "GPT-5.1 Codex Mini").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(250000, 2000000, 25000, 0)).with_reasoning(true).with_api(Api::OpenAiResponses).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sessionAffinityFormat\":\"openai-nosession\",\"supportsOpenAIGrammarTools\":true}"),
    ModelSpec::new("gpt-5.2", "GPT-5.2").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(1750000, 14000000, 175000, 0)).with_reasoning(true).with_api(Api::OpenAiResponses).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"sessionAffinityFormat\":\"openai-nosession\",\"supportsOpenAIGrammarTools\":true}"),
    ModelSpec::new("gpt-5.2-codex", "GPT-5.2 Codex").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(1750000, 14000000, 175000, 0)).with_reasoning(true).with_api(Api::OpenAiResponses).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"sessionAffinityFormat\":\"openai-nosession\",\"supportsOpenAIGrammarTools\":true}"),
    ModelSpec::new("gpt-5.3-codex", "GPT-5.3 Codex").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(1750000, 14000000, 175000, 0)).with_reasoning(true).with_api(Api::OpenAiResponses).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"sessionAffinityFormat\":\"openai-nosession\",\"supportsOpenAIGrammarTools\":true}"),
    ModelSpec::new("gpt-5.4", "GPT-5.4").with_limits(272000, 128000).with_pricing(Pricing::micro_usd(2500000, 15000000, 250000, 0)).with_reasoning(true).with_api(Api::OpenAiResponses).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"sessionAffinityFormat\":\"openai-nosession\",\"supportsAdditionalTools\":true,\"supportsMidConvoSystemMessages\":true,\"supportsOpenAIGrammarTools\":true}"),
    ModelSpec::new("gpt-5.4-mini", "GPT-5.4 Mini").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(750000, 4500000, 75000, 0)).with_reasoning(true).with_api(Api::OpenAiResponses).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"sessionAffinityFormat\":\"openai-nosession\",\"supportsAdditionalTools\":true,\"supportsMidConvoSystemMessages\":true,\"supportsOpenAIGrammarTools\":true}"),
    ModelSpec::new("gpt-5.4-nano", "GPT-5.4 Nano").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(200000, 1250000, 20000, 0)).with_reasoning(true).with_api(Api::OpenAiResponses).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"sessionAffinityFormat\":\"openai-nosession\",\"supportsOpenAIGrammarTools\":true}"),
    ModelSpec::new("gpt-5.4-pro", "GPT-5.4 Pro").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(30000000, 180000000, 30000000, 0)).with_reasoning(true).with_api(Api::OpenAiResponses).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"sessionAffinityFormat\":\"openai-nosession\",\"supportsAdditionalTools\":true,\"supportsMidConvoSystemMessages\":true,\"supportsOpenAIGrammarTools\":true}"),
    ModelSpec::new("gpt-5.5", "GPT-5.5").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(5000000, 30000000, 500000, 0)).with_reasoning(true).with_api(Api::OpenAiResponses).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"sessionAffinityFormat\":\"openai-nosession\",\"supportsAdditionalTools\":true,\"supportsMidConvoSystemMessages\":true,\"supportsOpenAIGrammarTools\":true}"),
    ModelSpec::new("gpt-5.5-pro", "GPT-5.5 Pro").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(30000000, 180000000, 30000000, 0)).with_reasoning(true).with_api(Api::OpenAiResponses).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"sessionAffinityFormat\":\"openai-nosession\",\"supportsOpenAIGrammarTools\":true}"),
    ModelSpec::new("gpt-5.6-luna", "GPT-5.6 Luna").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(200000, 1200000, 20000, 250000)).with_reasoning(true).with_api(Api::OpenAiResponses).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"sessionAffinityFormat\":\"openai-nosession\",\"supportsAdditionalTools\":true,\"supportsMidConvoSystemMessages\":true,\"supportsOpenAIGrammarTools\":true}"),
    ModelSpec::new("gpt-5.6-sol", "GPT-5.6 Sol").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(4000000, 20000000, 400000, 5000000)).with_reasoning(true).with_api(Api::OpenAiResponses).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"sessionAffinityFormat\":\"openai-nosession\",\"supportsAdditionalTools\":true,\"supportsMidConvoSystemMessages\":true,\"supportsOpenAIGrammarTools\":true}"),
    ModelSpec::new("gpt-5.6-terra", "GPT-5.6 Terra").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(2500000, 15000000, 250000, 3125000)).with_reasoning(true).with_api(Api::OpenAiResponses).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"sessionAffinityFormat\":\"openai-nosession\",\"supportsAdditionalTools\":true,\"supportsMidConvoSystemMessages\":true,\"supportsOpenAIGrammarTools\":true}"),
    ModelSpec::new("gpt-6-astra", "GPT-6 Astra").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(10000000, 50000000, 1000000, 12500000)).with_reasoning(true).with_api(Api::OpenAiResponses).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"sessionAffinityFormat\":\"openai-nosession\",\"supportsAdditionalTools\":true,\"supportsMidConvoSystemMessages\":true,\"supportsOpenAIGrammarTools\":true}"),
    ModelSpec::new("gpt-6-luna", "GPT-6 Luna").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(100000, 500000, 10000, 125000)).with_reasoning(true).with_api(Api::OpenAiResponses).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"sessionAffinityFormat\":\"openai-nosession\",\"supportsAdditionalTools\":true,\"supportsMidConvoSystemMessages\":true,\"supportsOpenAIGrammarTools\":true}"),
    ModelSpec::new("gpt-6-sol", "GPT-6 Sol").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(2000000, 10000000, 200000, 2500000)).with_reasoning(true).with_api(Api::OpenAiResponses).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"sessionAffinityFormat\":\"openai-nosession\",\"supportsAdditionalTools\":true,\"supportsMidConvoSystemMessages\":true,\"supportsOpenAIGrammarTools\":true}"),
    ModelSpec::new("gpt-6.1-sol", "GPT-6.1 Sol").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(2000000, 10000000, 100000, 2500000)).with_reasoning(true).with_api(Api::OpenAiResponses).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"sessionAffinityFormat\":\"openai-nosession\",\"supportsAdditionalTools\":true,\"supportsMidConvoSystemMessages\":true,\"supportsOpenAIGrammarTools\":true}"),
    ModelSpec::new("grok-4.5", "Grok 4.5").with_limits(500000, 500000).with_pricing(Pricing::micro_usd(2000000, 6000000, 300000, 0)).with_reasoning(true).with_api(Api::OpenAiResponses).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sessionAffinityFormat\":\"openai-nosession\"}"),
    ModelSpec::new("grok-4.6", "Grok 4.6").with_limits(500000, 500000).with_pricing(Pricing::micro_usd(2000000, 6000000, 500000, 0)).with_reasoning(true).with_api(Api::OpenAiResponses).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"sessionAffinityFormat\":\"openai-nosession\"}"),
    ModelSpec::new("grok-4.7", "Grok 4.7").with_limits(500000, 500000).with_pricing(Pricing::micro_usd(2000000, 6000000, 500000, 0)).with_reasoning(true).with_api(Api::OpenAiResponses).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"sessionAffinityFormat\":\"openai-nosession\"}"),
    ModelSpec::new("grok-build-0.1", "Grok Build 0.1").with_limits(256000, 256000).with_pricing(Pricing::micro_usd(1000000, 2000000, 200000, 0)).with_reasoning(true).with_api(Api::OpenAiResponses).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None)]).with_compat("{\"sessionAffinityFormat\":\"openai-nosession\",\"supportsReasoningEffort\":false}"),
    ModelSpec::new("kimi-k2.5", "Kimi K2.5").with_limits(262144, 65536).with_pricing(Pricing::micro_usd(600000, 3000000, 80000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsStore\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("kimi-k2.6", "Kimi K2.6").with_limits(262144, 65536).with_pricing(Pricing::micro_usd(950000, 4000000, 160000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"deepseek\"}"),
    ModelSpec::new("kimi-k2.7-code", "Kimi K2.7 Code").with_limits(262144, 262144).with_pricing(Pricing::micro_usd(950000, 4000000, 190000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsStore\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("kimi-k3", "Kimi K3").with_limits(1048576, 131072).with_pricing(Pricing::micro_usd(3000000, 15000000, 300000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, None), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsMidConvoSystemMessages\":true,\"supportsMidConvoToolAdditions\":true,\"supportsStore\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("longcat-2.5-preview-free", "LongCat 2.5 Preview Free").with_limits(1000000, 131072).with_reasoning(true).with_input_image(true).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsStore\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("mimo-v2.6-flash-free", "MiMo-V2.6-Flash Free").with_limits(200000, 32000).with_reasoning(true).with_input_image(true).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsStore\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("minimax-m2.5", "MiniMax-M2.5").with_limits(204800, 131072).with_pricing(Pricing::micro_usd(300000, 1200000, 60000, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsStore\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("minimax-m2.7", "MiniMax-M2.7").with_limits(204800, 131072).with_pricing(Pricing::micro_usd(300000, 1200000, 60000, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsStore\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("minimax-m3", "MiniMax-M3").with_limits(512000, 128000).with_pricing(Pricing::micro_usd(300000, 1200000, 60000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsStore\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("mistral-large-4", "Mistral Large 4").with_limits(524288, 262144).with_pricing(Pricing::micro_usd(680000, 2090000, 70000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsStore\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("muse-spark-1.2", "Muse Spark 1.2").with_limits(1048576, 131072).with_pricing(Pricing::micro_usd(1250000, 4250000, 150000, 0)).with_reasoning(true).with_api(Api::OpenAiResponses).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, Some("minimal")), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"sessionAffinityFormat\":\"openai-nosession\"}"),
    ModelSpec::new("muse-spark-1.3", "Muse Spark 1.3").with_limits(1048576, 131072).with_pricing(Pricing::micro_usd(1250000, 4250000, 150000, 0)).with_reasoning(true).with_api(Api::OpenAiResponses).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, Some("minimal")), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"sessionAffinityFormat\":\"openai-nosession\"}"),
    ModelSpec::new("muse-spark-1.3-contributor-free", "Muse Spark 1.3 Free").with_limits(1048576, 131072).with_reasoning(true).with_api(Api::OpenAiResponses).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, Some("minimal")), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"sessionAffinityFormat\":\"openai-nosession\"}"),
    ModelSpec::new("nemotron-3-ultra-free", "Nemotron 3 Ultra Free").with_limits(1000000, 128000).with_reasoning(true).with_input_image(false).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsStore\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("nemotron-3.5-lightning-free", "Nemotron 3.5 Lightning Free").with_limits(262144, 262144).with_reasoning(true).with_input_image(false).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsStore\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("nemotron-3.5-super-vl-free", "Nemotron 3.5 Super VL Free").with_limits(1048576, 131072).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, Some("minimal")), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsStore\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("qwen3.5-plus", "Qwen3.5 Plus").with_limits(262144, 65536).with_pricing(Pricing::micro_usd(200000, 1200000, 20000, 250000)).with_reasoning(true).with_api(Api::AnthropicMessages).with_input_image(true),
    ModelSpec::new("qwen3.6-plus", "Qwen3.6 Plus").with_limits(262144, 65536).with_pricing(Pricing::micro_usd(500000, 3000000, 50000, 625000)).with_reasoning(true).with_api(Api::AnthropicMessages).with_input_image(true),
    ModelSpec::new("qwen3.8-flash", "Qwen3.8 Flash").with_limits(1000000, 131072).with_pricing(Pricing::micro_usd(150000, 470000, 16000, 200000)).with_reasoning(true).with_api(Api::AnthropicMessages).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("qwen3.8-max", "Qwen3.8 Max").with_limits(262144, 131072).with_pricing(Pricing::micro_usd(2000000, 6000000, 250000, 2500000)).with_reasoning(true).with_input_image(true).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsStore\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("space-bunny-free", "Space Bunny Free").with_limits(1048576, 524288).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsStore\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("step-5-preview-free", "Step 5 Preview Free").with_limits(1000000, 65536).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsStore\":false,\"supportsStrictMode\":true}"),
];

// MULTI-API: upstream routes `opencode-go` across anthropic-messages, google-generative-ai, openai-completions, openai-responses; rows carry their own family via `.with_api(...)`.
pub(crate) const OPENCODE_GO_MODELS: &[ModelSpec] = &[
    ModelSpec::new("cat-jam-free", "Cat Jam Free").with_limits(262144, 131072).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsStore\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("claude-haiku-5-5", "Claude Haiku 5.5").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(100000, 500000, 10000, 125000)).with_reasoning(true).with_api(Api::AnthropicMessages).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"forceAdaptiveThinking\":true,\"supportsTemperature\":false}"),
    ModelSpec::new("deepseek-v4-pro", "DeepSeek V4 Pro (New)").with_limits(1000000, 384000).with_pricing(Pricing::micro_usd(660000, 1980000, 22000, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"maxTokensField\":\"max_tokens\",\"requiresReasoningContentOnAssistantMessages\":true,\"supportsDeveloperRole\":false,\"supportsStore\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"deepseek\"}"),
    ModelSpec::new("deepseek-v4.1-flash", "DeepSeek V4.1 Flash").with_limits(1000000, 384000).with_pricing(Pricing::micro_usd(150000, 600000, 3000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"maxTokensField\":\"max_tokens\",\"requiresReasoningContentOnAssistantMessages\":true,\"supportsDeveloperRole\":false,\"supportsStore\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"deepseek\"}"),
    ModelSpec::new("gemini-4-argon-contributor", "Gemini 4 Argon Contributor").with_limits(1048576, 65536).with_pricing(Pricing::micro_usd(4000000, 20000000, 200000, 0)).with_reasoning(true).with_api(Api::GoogleGenerativeAi).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]),
    ModelSpec::new("glm-5.2", "GLM-5.2").with_limits(1000000, 131072).with_pricing(Pricing::micro_usd(1400000, 4400000, 260000, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsStore\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("glm-5.3", "GLM-5.3").with_limits(1000000, 131072).with_pricing(Pricing::micro_usd(1400000, 4400000, 260000, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsStore\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("glm-5.3-flash", "GLM-5.3-Flash").with_limits(1000000, 131072).with_pricing(Pricing::micro_usd(150000, 500000, 30000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsStore\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("gpt-5.6-luna", "GPT-5.6 Luna").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(200000, 1200000, 20000, 250000)).with_reasoning(true).with_api(Api::OpenAiResponses).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"sessionAffinityFormat\":\"openai-nosession\",\"supportsAdditionalTools\":true,\"supportsMidConvoSystemMessages\":true}"),
    ModelSpec::new("gpt-6-luna", "GPT-6 Luna").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(100000, 500000, 10000, 125000)).with_reasoning(true).with_api(Api::OpenAiResponses).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"sessionAffinityFormat\":\"openai-nosession\",\"supportsAdditionalTools\":true,\"supportsMidConvoSystemMessages\":true}"),
    ModelSpec::new("grok-4.7", "Grok 4.7").with_limits(500000, 500000).with_pricing(Pricing::micro_usd(2000000, 6000000, 500000, 0)).with_reasoning(true).with_api(Api::OpenAiResponses).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"sessionAffinityFormat\":\"openai-nosession\"}"),
    ModelSpec::new("hy3", "Hy3").with_limits(256000, 128000).with_pricing(Pricing::micro_usd(140000, 580000, 35000, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsStore\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("hy4-preview", "Hy4 preview").with_limits(1024000, 64000).with_pricing(Pricing::micro_usd(834000, 2501000, 42000, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsStore\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("kimi-k2.7-code", "Kimi K2.7 Code").with_limits(262144, 262144).with_pricing(Pricing::micro_usd(950000, 4000000, 190000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsStore\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("kimi-k3", "Kimi K3").with_limits(1048576, 131072).with_pricing(Pricing::micro_usd(3000000, 15000000, 300000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, None), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsMidConvoSystemMessages\":true,\"supportsMidConvoToolAdditions\":true,\"supportsStore\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("longcat-2.0", "LongCat-2.0").with_limits(1000000, 131072).with_pricing(Pricing::micro_usd(300000, 1200000, 6000, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsStore\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("longcat-2.5-preview-free", "LongCat 2.5 Preview Free").with_limits(1000000, 131072).with_reasoning(true).with_input_image(true).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsStore\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("mimo-v2.5", "MiMo V2.5").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(140000, 280000, 2800, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsStore\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("mimo-v2.5-pro", "MiMo V2.5 Pro").with_limits(1048576, 128000).with_pricing(Pricing::micro_usd(435000, 870000, 3625, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsStore\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("mimo-v2.6-flash", "MiMo-V2.6-Flash").with_limits(1048576, 131072).with_pricing(Pricing::micro_usd(140000, 280000, 2800, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsStore\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("mimo-v2.6-pro", "MiMo-V2.6-Pro").with_limits(1048576, 131072).with_pricing(Pricing::micro_usd(435000, 870000, 3625, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsStore\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("minimax-m3", "MiniMax-M3").with_limits(1000000, 131072).with_pricing(Pricing::micro_usd(300000, 1200000, 60000, 0)).with_reasoning(true).with_api(Api::AnthropicMessages).with_input_image(true),
    ModelSpec::new("muse-spark-1.2-contributor", "Muse Spark 1.2 Contributor").with_limits(1048576, 131072).with_pricing(Pricing::micro_usd(100000, 200000, 2000, 0)).with_reasoning(true).with_api(Api::OpenAiResponses).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, Some("minimal")), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"sessionAffinityFormat\":\"openai-nosession\"}"),
    ModelSpec::new("muse-spark-1.3-contributor", "Muse Spark 1.3 Contributor").with_limits(1048576, 131072).with_pricing(Pricing::micro_usd(100000, 200000, 2000, 0)).with_reasoning(true).with_api(Api::OpenAiResponses).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, Some("minimal")), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"sessionAffinityFormat\":\"openai-nosession\"}"),
    ModelSpec::new("qwen3.7-plus", "Qwen3.7 Plus").with_limits(1000000, 65536).with_pricing(Pricing::micro_usd(400000, 1600000, 40000, 500000)).with_reasoning(true).with_api(Api::AnthropicMessages).with_input_image(true),
    ModelSpec::new("qwen3.8-flash", "Qwen3.8 Flash").with_limits(1000000, 131072).with_pricing(Pricing::micro_usd(150000, 470000, 16000, 200000)).with_reasoning(true).with_api(Api::AnthropicMessages).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("qwen3.8-max", "Qwen3.8 Max").with_limits(1000000, 131072).with_pricing(Pricing::micro_usd(2000000, 6000000, 250000, 2500000)).with_reasoning(true).with_api(Api::AnthropicMessages).with_input_image(true),
    ModelSpec::new("space-bunny", "Space Bunny").with_limits(1048576, 524288).with_pricing(Pricing::micro_usd(150000, 600000, 30000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsStore\":false,\"supportsStrictMode\":true}"),
    ModelSpec::new("step-5-preview-free", "Step 5 Preview Free").with_limits(1000000, 65536).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsStore\":false,\"supportsStrictMode\":true}"),
];

// MULTI-API: upstream routes `openrouter` across anthropic-messages, openai-completions; rows carry their own family via `.with_api(...)`.
pub(crate) const OPENROUTER_MODELS: &[ModelSpec] = &[
    ModelSpec::new("aion-labs/aion-2.0", "AionLabs: Aion-2.0").with_limits(131072, 32768).with_pricing(Pricing::micro_usd(800000, 1600000, 200000, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("aion-labs/aion-3.0", "AionLabs: Aion-3.0").with_limits(131072, 32768).with_pricing(Pricing::micro_usd(3000000, 6000000, 750000, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("aion-labs/aion-3.0-mini", "AionLabs: Aion-3.0-Mini").with_limits(131072, 32768).with_pricing(Pricing::micro_usd(700000, 1400000, 180000, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("aion-labs/aion-3.5", "AionLabs: Aion 3.5").with_limits(262144, 32768).with_pricing(Pricing::micro_usd(3000000, 6000000, 750000, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("aion-labs/aion-3.5-mini", "AionLabs: Aion 3.5 Mini").with_limits(262144, 32768).with_pricing(Pricing::micro_usd(700000, 1400000, 180000, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("amazon/nova-2-lite-v1", "Amazon: Nova 2 Lite").with_limits(1000000, 65535).with_pricing(Pricing::micro_usd(300000, 2500000, 0, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("amazon/nova-lite-v1", "Amazon: Nova Lite 1.0").with_limits(300000, 5120).with_pricing(Pricing::micro_usd(60000, 240000, 0, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("amazon/nova-micro-v1", "Amazon: Nova Micro 1.0").with_limits(128000, 5120).with_pricing(Pricing::micro_usd(35000, 140000, 0, 0)).with_reasoning(false).with_input_image(false).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("amazon/nova-premier-v1", "Amazon: Nova Premier 1.0").with_limits(1000000, 32000).with_pricing(Pricing::micro_usd(2500000, 12500000, 625000, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("amazon/nova-pro-v1", "Amazon: Nova Pro 1.0").with_limits(300000, 5120).with_pricing(Pricing::micro_usd(800000, 3200000, 0, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("anthropic/claude-fable-5", "Anthropic: Claude Fable 5").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(10000000, 50000000, 1000000, 12500000)).with_reasoning(true).with_api(Api::AnthropicMessages).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"forceAdaptiveThinking\":true}"),
    ModelSpec::new("anthropic/claude-fable-5.1", "Anthropic: Claude Fable 5.1").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(10000000, 50000000, 250000, 12500000)).with_reasoning(true).with_api(Api::AnthropicMessages).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"forceAdaptiveThinking\":true,\"supportsMidConvoEffort\":true}"),
    ModelSpec::new("anthropic/claude-fable-5.1:batch", "Anthropic: Claude Fable 5.1 (batch)").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(5000000, 25000000, 125000, 6250000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"cacheControlFormat\":\"anthropic\",\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("anthropic/claude-fable-5:batch", "Anthropic: Claude Fable 5 (batch)").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(5000000, 25000000, 500000, 6250000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"cacheControlFormat\":\"anthropic\",\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("anthropic/claude-haiku-4.5", "Anthropic: Claude Haiku 4.5").with_limits(200000, 64000).with_pricing(Pricing::micro_usd(1000000, 5000000, 100000, 1250000)).with_reasoning(true).with_api(Api::AnthropicMessages).with_input_image(true),
    ModelSpec::new("anthropic/claude-haiku-4.5:batch", "Anthropic: Claude Haiku 4.5 (batch)").with_limits(200000, 64000).with_pricing(Pricing::micro_usd(500000, 2500000, 50000, 625000)).with_reasoning(true).with_input_image(true).with_compat("{\"cacheControlFormat\":\"anthropic\",\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("anthropic/claude-haiku-5.5", "Anthropic: Claude Haiku 5.5").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(100000, 500000, 10000, 125000)).with_reasoning(true).with_api(Api::AnthropicMessages).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"forceAdaptiveThinking\":true,\"supportsMidConvoEffort\":true,\"supportsTemperature\":false}"),
    ModelSpec::new("anthropic/claude-haiku-5.5:batch", "Anthropic: Claude Haiku 5.5 (batch)").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(50000, 250000, 5000, 62500)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"cacheControlFormat\":\"anthropic\",\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("anthropic/claude-opus-4.1", "Anthropic: Claude Opus 4.1").with_limits(200000, 32000).with_pricing(Pricing::micro_usd(15000000, 75000000, 1500000, 18750000)).with_reasoning(true).with_api(Api::AnthropicMessages).with_input_image(true),
    ModelSpec::new("anthropic/claude-opus-4.1:batch", "Anthropic: Claude Opus 4.1 (batch)").with_limits(200000, 32000).with_pricing(Pricing::micro_usd(7500000, 37500000, 750000, 9375000)).with_reasoning(true).with_input_image(true).with_compat("{\"cacheControlFormat\":\"anthropic\",\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("anthropic/claude-opus-4.5", "Anthropic: Claude Opus 4.5").with_limits(200000, 64000).with_pricing(Pricing::micro_usd(5000000, 25000000, 500000, 6250000)).with_reasoning(true).with_api(Api::AnthropicMessages).with_input_image(true),
    ModelSpec::new("anthropic/claude-opus-4.5:batch", "Anthropic: Claude Opus 4.5 (batch)").with_limits(200000, 64000).with_pricing(Pricing::micro_usd(2500000, 12500000, 250000, 3125000)).with_reasoning(true).with_input_image(true).with_compat("{\"cacheControlFormat\":\"anthropic\",\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("anthropic/claude-opus-4.6", "Anthropic: Claude Opus 4.6").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(5000000, 25000000, 500000, 6250000)).with_reasoning(true).with_api(Api::AnthropicMessages).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"forceAdaptiveThinking\":true}"),
    ModelSpec::new("anthropic/claude-opus-4.6:batch", "Anthropic: Claude Opus 4.6 (batch)").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(2500000, 12500000, 250000, 3125000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"cacheControlFormat\":\"anthropic\",\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("anthropic/claude-opus-4.7", "Anthropic: Claude Opus 4.7").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(5000000, 25000000, 500000, 6250000)).with_reasoning(true).with_api(Api::AnthropicMessages).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"forceAdaptiveThinking\":true,\"supportsTemperature\":false}"),
    ModelSpec::new("anthropic/claude-opus-4.7:batch", "Anthropic: Claude Opus 4.7 (batch)").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(2500000, 12500000, 250000, 3125000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"cacheControlFormat\":\"anthropic\",\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("anthropic/claude-opus-4.8", "Anthropic: Claude Opus 4.8").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(5000000, 25000000, 500000, 6250000)).with_reasoning(true).with_api(Api::AnthropicMessages).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"forceAdaptiveThinking\":true,\"supportsTemperature\":false}"),
    ModelSpec::new("anthropic/claude-opus-4.8:batch", "Anthropic: Claude Opus 4.8 (batch)").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(2500000, 12500000, 250000, 3125000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"cacheControlFormat\":\"anthropic\",\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("anthropic/claude-opus-5", "Anthropic: Claude Opus 5").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(5000000, 25000000, 500000, 6250000)).with_reasoning(true).with_api(Api::AnthropicMessages).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"forceAdaptiveThinking\":true,\"supportsTemperature\":false}"),
    ModelSpec::new("anthropic/claude-opus-5.5", "Anthropic: Claude Opus 5.5").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(4000000, 20000000, 200000, 5000000)).with_reasoning(true).with_api(Api::AnthropicMessages).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"forceAdaptiveThinking\":true,\"supportsMidConvoEffort\":true,\"supportsTemperature\":false}"),
    ModelSpec::new("anthropic/claude-opus-5.5:batch", "Anthropic: Claude Opus 5.5 (batch)").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(2000000, 10000000, 100000, 2500000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"cacheControlFormat\":\"anthropic\",\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("anthropic/claude-opus-5:batch", "Anthropic: Claude Opus 5 (batch)").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(2500000, 12500000, 250000, 3125000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"cacheControlFormat\":\"anthropic\",\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("anthropic/claude-sonnet-4.5", "Anthropic: Claude Sonnet 4.5").with_limits(1000000, 64000).with_pricing(Pricing::micro_usd(3000000, 15000000, 300000, 3750000)).with_reasoning(true).with_api(Api::AnthropicMessages).with_input_image(true),
    ModelSpec::new("anthropic/claude-sonnet-4.5:batch", "Anthropic: Claude Sonnet 4.5 (batch)").with_limits(1000000, 64000).with_pricing(Pricing::micro_usd(1500000, 7500000, 150000, 1875000)).with_reasoning(true).with_input_image(true).with_compat("{\"cacheControlFormat\":\"anthropic\",\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("anthropic/claude-sonnet-4.6", "Anthropic: Claude Sonnet 4.6").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(3000000, 15000000, 300000, 3750000)).with_reasoning(true).with_api(Api::AnthropicMessages).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"forceAdaptiveThinking\":true}"),
    ModelSpec::new("anthropic/claude-sonnet-4.6:batch", "Anthropic: Claude Sonnet 4.6 (batch)").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(1500000, 7500000, 150000, 1875000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"cacheControlFormat\":\"anthropic\",\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("anthropic/claude-sonnet-5", "Anthropic: Claude Sonnet 5").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(2000000, 10000000, 200000, 2500000)).with_reasoning(true).with_api(Api::AnthropicMessages).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"forceAdaptiveThinking\":true}"),
    ModelSpec::new("anthropic/claude-sonnet-5.5", "Anthropic: Claude Sonnet 5.5").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(2000000, 10000000, 100000, 2500000)).with_reasoning(true).with_api(Api::AnthropicMessages).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"forceAdaptiveThinking\":true,\"supportsMidConvoEffort\":true,\"supportsTemperature\":false}"),
    ModelSpec::new("anthropic/claude-sonnet-5.5:batch", "Anthropic: Claude Sonnet 5.5 (batch)").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(1000000, 5000000, 50000, 1250000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"cacheControlFormat\":\"anthropic\",\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("anthropic/claude-sonnet-5:batch", "Anthropic: Claude Sonnet 5 (batch)").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(1000000, 5000000, 100000, 1250000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"cacheControlFormat\":\"anthropic\",\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("arcee-ai/trinity-large-thinking", "Arcee AI: Trinity Large Thinking").with_limits(262144, 80000).with_pricing(Pricing::micro_usd(250000, 800000, 60000, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("auto", "Auto").with_limits(2000000, 30000).with_reasoning(true).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("bytedance-seed/seed-1.6", "ByteDance Seed: Seed 1.6").with_limits(262144, 32768).with_pricing(Pricing::micro_usd(250000, 2000000, 0, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("bytedance-seed/seed-1.6-flash", "ByteDance Seed: Seed 1.6 Flash").with_limits(262144, 32768).with_pricing(Pricing::micro_usd(75000, 300000, 0, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("bytedance-seed/seed-2-1-turbo", "ByteDance Seed: Seed 2.1 Turbo").with_limits(262144, 235929).with_pricing(Pricing::micro_usd(500000, 2500000, 0, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("bytedance-seed/seed-2.0-code", "ByteDance Seed: Seed-2.0-Code").with_limits(262144, 131072).with_pricing(Pricing::micro_usd(500000, 3000000, 0, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("bytedance-seed/seed-2.0-lite", "ByteDance Seed: Seed-2.0-Lite").with_limits(262144, 131072).with_pricing(Pricing::micro_usd(250000, 2000000, 0, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, Some("minimal")), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("bytedance-seed/seed-2.0-mini", "ByteDance Seed: Seed-2.0-Mini").with_limits(262144, 131072).with_pricing(Pricing::micro_usd(100000, 400000, 0, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, Some("minimal")), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("cohere/command-a-plus", "Cohere: Command A+").with_limits(192000, 64000).with_pricing(Pricing::micro_usd(300000, 1500000, 150000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("cohere/command-r-08-2024", "Cohere: Command R (08-2024)").with_limits(128000, 4000).with_pricing(Pricing::micro_usd(150000, 600000, 0, 0)).with_reasoning(false).with_input_image(false).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("cohere/command-r-plus-08-2024", "Cohere: Command R+ (08-2024)").with_limits(128000, 4000).with_pricing(Pricing::micro_usd(2500000, 10000000, 0, 0)).with_reasoning(false).with_input_image(false).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("cohere/north-mini-code:free", "Cohere: North Mini Code (free)").with_limits(256000, 64000).with_reasoning(true).with_input_image(false).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("deepseek/deepseek-chat", "DeepSeek: DeepSeek V3").with_limits(163840, 16384).with_pricing(Pricing::micro_usd(320000, 890000, 0, 0)).with_reasoning(false).with_input_image(false).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("deepseek/deepseek-chat-v3-0324", "DeepSeek: DeepSeek V3 0324").with_limits(128000, 115200).with_pricing(Pricing::micro_usd(290000, 1140000, 110000, 0)).with_reasoning(false).with_input_image(false).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("deepseek/deepseek-chat-v3.1", "DeepSeek: DeepSeek V3.1").with_limits(163840, 32768).with_pricing(Pricing::micro_usd(250000, 950000, 130000, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("deepseek/deepseek-r1", "DeepSeek: R1").with_limits(64000, 16000).with_pricing(Pricing::micro_usd(700000, 2500000, 0, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("deepseek/deepseek-r1-0528", "DeepSeek: R1 0528").with_limits(163840, 32768).with_pricing(Pricing::micro_usd(500000, 2150000, 350000, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("deepseek/deepseek-v3.1-terminus", "DeepSeek: DeepSeek V3.1 Terminus").with_limits(163840, 147456).with_pricing(Pricing::micro_usd(270000, 1000000, 0, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("deepseek/deepseek-v3.2", "DeepSeek: DeepSeek V3.2").with_limits(163840, 147456).with_pricing(Pricing::micro_usd(259000, 800000, 140000, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("deepseek/deepseek-v3.2-exp", "DeepSeek: DeepSeek V3.2 Exp").with_limits(163840, 147456).with_pricing(Pricing::micro_usd(270000, 410000, 0, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("deepseek/deepseek-v4-flash", "DeepSeek: DeepSeek V4 Flash 0423").with_limits(1048575, 943717).with_pricing(Pricing::micro_usd(91000, 182000, 18200, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"requiresReasoningContentOnAssistantMessages\":true,\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("deepseek/deepseek-v4-flash-0731", "DeepSeek: DeepSeek V4 Flash 0731").with_limits(1048576, 943718).with_pricing(Pricing::micro_usd(16000, 640000, 16000, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"requiresReasoningContentOnAssistantMessages\":true,\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("deepseek/deepseek-v4-flash-vision-exp", "DeepSeek: DeepSeek V4 Flash Vision Exp").with_limits(1048576, 262144).with_pricing(Pricing::micro_usd(215600, 646800, 6860, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"requiresReasoningContentOnAssistantMessages\":true,\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("deepseek/deepseek-v4-pro", "DeepSeek: DeepSeek V4 Pro 0423").with_limits(1024000, 384000).with_pricing(Pricing::micro_usd(392022, 784044, 32668, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"requiresReasoningContentOnAssistantMessages\":true,\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("deepseek/deepseek-v4-pro-0813", "DeepSeek: DeepSeek V4 Pro 0813").with_limits(1048576, 393216).with_pricing(Pricing::micro_usd(660000, 1980000, 22000, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"requiresReasoningContentOnAssistantMessages\":true,\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("deepseek/deepseek-v4.1-flash", "DeepSeek: DeepSeek V4.1 Flash").with_limits(1048576, 943718).with_pricing(Pricing::micro_usd(5760, 720000, 5400, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"requiresReasoningContentOnAssistantMessages\":true,\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("deepseek/deepseek-v4.1-flash:batch", "DeepSeek: DeepSeek V4.1 Flash (batch)").with_limits(1048576, 131072).with_pricing(Pricing::micro_usd(112000, 336000, 3360, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"requiresReasoningContentOnAssistantMessages\":true,\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("dots-studio/dots-3-note-preview:free", "Dots Studio: Dots3-Note Preview (free)").with_limits(512000, 460800).with_reasoning(true).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("fireworks/ember-1", "Fireworks: Ember-1").with_limits(1048576, 943718).with_pricing(Pricing::micro_usd(3000000, 15000000, 300000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("google/gemini-2.5-flash", "Google: Gemini 2.5 Flash").with_limits(1048576, 65535).with_pricing(Pricing::micro_usd(300000, 2500000, 30000, 83333)).with_reasoning(true).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("google/gemini-2.5-flash-lite", "Google: Gemini 2.5 Flash Lite").with_limits(1048576, 65535).with_pricing(Pricing::micro_usd(100000, 400000, 10000, 83333)).with_reasoning(true).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("google/gemini-2.5-flash-lite:batch", "Google: Gemini 2.5 Flash Lite (batch)").with_limits(1048576, 65535).with_pricing(Pricing::micro_usd(50000, 200000, 10000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("google/gemini-2.5-flash:batch", "Google: Gemini 2.5 Flash (batch)").with_limits(1048576, 65535).with_pricing(Pricing::micro_usd(150000, 1250000, 30000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("google/gemini-2.5-pro", "Google: Gemini 2.5 Pro").with_limits(1048576, 65536).with_pricing(Pricing::micro_usd(1250000, 10000000, 125000, 375000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("google/gemini-2.5-pro-preview", "Google: Gemini 2.5 Pro Preview 06-05").with_limits(1048576, 65536).with_pricing(Pricing::micro_usd(1250000, 10000000, 125000, 375000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("google/gemini-2.5-pro:batch", "Google: Gemini 2.5 Pro (batch)").with_limits(1048576, 65536).with_pricing(Pricing::micro_usd(625000, 5000000, 125000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("google/gemini-3-flash-preview", "Google: Gemini 3 Flash Preview").with_limits(1048576, 65536).with_pricing(Pricing::micro_usd(500000, 3000000, 50000, 83333)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, Some("minimal")), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("google/gemini-3-flash-preview:batch", "Google: Gemini 3 Flash Preview (batch)").with_limits(1048576, 65536).with_pricing(Pricing::micro_usd(250000, 1500000, 0, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, Some("minimal")), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("google/gemini-3-pro-image", "Google: Nano Banana Pro (Gemini 3 Pro Image)").with_limits(65536, 32768).with_pricing(Pricing::micro_usd(2000000, 12000000, 200000, 375000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("google/gemini-3.1-flash-lite", "Google: Gemini 3.1 Flash Lite").with_limits(1048576, 65536).with_pricing(Pricing::micro_usd(250000, 1500000, 25000, 83333)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, Some("minimal")), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("google/gemini-3.1-flash-lite-preview", "Google: Gemini 3.1 Flash Lite Preview").with_limits(1048576, 65536).with_pricing(Pricing::micro_usd(250000, 1500000, 25000, 83333)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, Some("minimal")), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("google/gemini-3.1-flash-lite:batch", "Google: Gemini 3.1 Flash Lite (batch)").with_limits(1048576, 65536).with_pricing(Pricing::micro_usd(125000, 750000, 12500, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, Some("minimal")), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("google/gemini-3.1-pro-preview", "Google: Gemini 3.1 Pro Preview").with_limits(1048576, 65536).with_pricing(Pricing::micro_usd(2000000, 12000000, 200000, 375000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("google/gemini-3.1-pro-preview-customtools", "Google: Gemini 3.1 Pro Preview Custom Tools").with_limits(1048576, 65536).with_pricing(Pricing::micro_usd(2000000, 12000000, 200000, 375000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("google/gemini-3.1-pro-preview:batch", "Google: Gemini 3.1 Pro Preview (batch)").with_limits(1048576, 65536).with_pricing(Pricing::micro_usd(1000000, 6000000, 0, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("google/gemini-3.5-flash", "Google: Gemini 3.5 Flash").with_limits(1048576, 65536).with_pricing(Pricing::micro_usd(1500000, 9000000, 150000, 83333)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, Some("minimal")), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("google/gemini-3.5-flash-lite", "Google: Gemini 3.5 Flash Lite").with_limits(1048576, 65536).with_pricing(Pricing::micro_usd(300000, 2500000, 30000, 83333)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, Some("minimal")), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("google/gemini-3.5-flash-lite:batch", "Google: Gemini 3.5 Flash Lite (batch)").with_limits(1048576, 65536).with_pricing(Pricing::micro_usd(150000, 1250000, 15000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, Some("minimal")), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("google/gemini-3.5-flash:batch", "Google: Gemini 3.5 Flash (batch)").with_limits(1048576, 65536).with_pricing(Pricing::micro_usd(750000, 4500000, 75000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, Some("minimal")), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("google/gemini-3.6-flash", "Google: Gemini 3.6 Flash").with_limits(1048576, 65536).with_pricing(Pricing::micro_usd(750000, 3750000, 75000, 41667)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, Some("minimal")), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("google/gemini-3.6-flash:batch", "Google: Gemini 3.6 Flash (batch)").with_limits(1048576, 65536).with_pricing(Pricing::micro_usd(375000, 1875000, 37500, 41667)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, Some("minimal")), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("google/gemini-3.7-flash", "Google: Gemini 3.7 Flash").with_limits(1048576, 65536).with_pricing(Pricing::micro_usd(750000, 3750000, 75000, 41667)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("google/gemini-3.7-flash:batch", "Google: Gemini 3.7 Flash (batch)").with_limits(1048576, 65536).with_pricing(Pricing::micro_usd(375000, 1875000, 37500, 41667)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("google/gemini-3.8-flash", "Google: Gemini 3.8 Flash").with_limits(1048576, 65536).with_pricing(Pricing::micro_usd(750000, 3750000, 75000, 41667)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("google/gemini-3.8-flash:batch", "Google: Gemini 3.8 Flash (batch)").with_limits(1048576, 65536).with_pricing(Pricing::micro_usd(375000, 1875000, 37500, 41667)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("google/gemini-4-argon", "Google: Gemini 4 Argon").with_limits(1048576, 65536).with_pricing(Pricing::micro_usd(2000000, 10000000, 100000, 187500)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("google/gemini-4-argon:batch", "Google: Gemini 4 Argon (batch)").with_limits(1048576, 943718).with_pricing(Pricing::micro_usd(1000000, 5000000, 50000, 187500)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("google/gemini-nano-banana-2.1", "Google: Nano Banana 2.1").with_limits(65536, 58982).with_pricing(Pricing::micro_usd(1500000, 7500000, 0, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, Some("minimal")), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("google/gemma-3-12b-it", "Google: Gemma 3 12B").with_limits(131072, 16384).with_pricing(Pricing::micro_usd(50000, 150000, 0, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("google/gemma-3-27b-it", "Google: Gemma 3 27B").with_limits(131072, 117964).with_pricing(Pricing::micro_usd(80000, 450000, 40000, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("google/gemma-4-26b-a4b-it", "Google: Gemma 4 26B A4B ").with_limits(262144, 235929).with_pricing(Pricing::micro_usd(90000, 300000, 50000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("google/gemma-4-26b-a4b-it:free", "Google: Gemma 4 26B A4B  (free)").with_limits(262144, 32768).with_reasoning(true).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("google/gemma-4-31b-it", "Google: Gemma 4 31B").with_limits(262144, 16384).with_pricing(Pricing::micro_usd(200000, 400000, 0, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("google/gemma-4-31b-it:free", "Google: Gemma 4 31B (free)").with_limits(262144, 32768).with_reasoning(true).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("ibm-granite/granite-4.2-8b", "IBM: Granite 4.2 8B").with_limits(131072, 117964).with_pricing(Pricing::micro_usd(60000, 250000, 15000, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("inception/mercury-2", "Inception: Mercury 2").with_limits(128000, 50000).with_pricing(Pricing::micro_usd(250000, 750000, 25000, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("inception/mercury-2.5", "Inception: Mercury 2.5").with_limits(260000, 65536).with_pricing(Pricing::micro_usd(40000, 150000, 4000, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("inclusionai/ling-3.0-flash", "inclusionAI: Ling 3.0 Flash").with_limits(262144, 32768).with_pricing(Pricing::micro_usd(21000, 63000, 4200, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("inclusionai/ling-3.0-flash-vl", "inclusionAI: Ling 3.0 Flash VL").with_limits(131072, 32768).with_pricing(Pricing::micro_usd(60000, 180000, 12000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("inclusionai/ling-3.1-flash", "inclusionAI: Ling 3.1 Flash").with_limits(262144, 235929).with_pricing(Pricing::micro_usd(75000, 225000, 15000, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("liquid/lfm-2.5-2.6b:free", "LiquidAI: LFM2.5-2.6B (free)").with_limits(65536, 8192).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("liquid/lfm-2.5-24b-a2b", "LiquidAI: LFM2.5-24B-A2B").with_limits(128000, 8192).with_pricing(Pricing::micro_usd(50000, 700000, 25000, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("meituan/longcat-2.0", "Meituan: LongCat 2.0").with_limits(1048756, 262144).with_pricing(Pricing::micro_usd(300000, 1200000, 6000, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("meta-llama/llama-3.1-70b-instruct", "Meta: Llama 3.1 70B Instruct").with_limits(131072, 16384).with_pricing(Pricing::micro_usd(400000, 400000, 0, 0)).with_reasoning(false).with_input_image(false).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("meta-llama/llama-3.1-8b-instruct", "Meta: Llama 3.1 8B Instruct").with_limits(131072, 117964).with_pricing(Pricing::micro_usd(50000, 80000, 25000, 0)).with_reasoning(false).with_input_image(false).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("meta-llama/llama-3.3-70b-instruct", "Meta: Llama 3.3 70B Instruct").with_limits(131072, 32768).with_pricing(Pricing::micro_usd(590000, 790000, 295000, 0)).with_reasoning(false).with_input_image(false).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("meta-llama/llama-4-maverick", "Meta: Llama 4 Maverick").with_limits(128000, 16384).with_pricing(Pricing::micro_usd(187500, 652500, 50000, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("meta-llama/llama-4-scout", "Meta: Llama 4 Scout").with_limits(131072, 117964).with_pricing(Pricing::micro_usd(180000, 590000, 0, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("meta/muse-glimmer-30b", "Meta: Muse Glimmer 30B").with_limits(131072, 16384).with_pricing(Pricing::micro_usd(300000, 1200000, 40000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("meta/muse-spark-1.1", "Meta: Muse Spark 1.1").with_limits(1048576, 943718).with_pricing(Pricing::micro_usd(1250000, 4250000, 150000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, Some("minimal")), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("meta/muse-spark-1.2", "Meta: Muse Spark 1.2").with_limits(1048576, 943718).with_pricing(Pricing::micro_usd(1250000, 4250000, 150000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, Some("minimal")), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("meta/muse-spark-1.2-contributor", "Meta: Muse Spark 1.2 Contributor").with_limits(1048576, 943718).with_pricing(Pricing::micro_usd(100000, 200000, 2000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, Some("minimal")), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("meta/muse-spark-1.3", "Meta: Muse Spark 1.3").with_limits(1048576, 943718).with_pricing(Pricing::micro_usd(1250000, 4250000, 150000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, Some("minimal")), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("meta/muse-spark-1.3-contributor", "Meta: Muse Spark 1.3 Contributor").with_limits(1048576, 943718).with_pricing(Pricing::micro_usd(100000, 200000, 2000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, Some("minimal")), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("meta/muse-spark-open", "Meta: Muse Spark Open").with_limits(1048576, 943718).with_pricing(Pricing::micro_usd(1250000, 4250000, 150000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("meta/muse-wonder", "Meta: Muse Wonder").with_limits(1048576, 943718).with_pricing(Pricing::micro_usd(4000000, 20000000, 200000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, Some("minimal")), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("minimax/minimax-m1", "MiniMax: MiniMax M1").with_limits(1000000, 40000).with_pricing(Pricing::micro_usd(550000, 2200000, 0, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("minimax/minimax-m2", "MiniMax: MiniMax M2").with_limits(204800, 131072).with_pricing(Pricing::micro_usd(255000, 1020000, 0, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("minimax/minimax-m2.1", "MiniMax: MiniMax M2.1").with_limits(204800, 131072).with_pricing(Pricing::micro_usd(300000, 1200000, 30000, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("minimax/minimax-m2.5", "MiniMax: MiniMax M2.5").with_limits(198000, 32768).with_pricing(Pricing::micro_usd(270000, 950000, 30000, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("minimax/minimax-m2.7", "MiniMax: MiniMax M2.7").with_limits(204800, 131072).with_pricing(Pricing::micro_usd(300000, 1200000, 60000, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("minimax/minimax-m3", "MiniMax: MiniMax M3").with_limits(524288, 512000).with_pricing(Pricing::micro_usd(300000, 1200000, 60000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("mistralai/codestral-2508", "Mistral: Codestral 2508").with_limits(256000, 204800).with_pricing(Pricing::micro_usd(300000, 900000, 30000, 0)).with_reasoning(false).with_input_image(false).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("mistralai/codestral-2508:batch", "Mistral: Codestral 2508 (batch)").with_limits(256000, 204800).with_pricing(Pricing::micro_usd(150000, 450000, 15000, 0)).with_reasoning(false).with_input_image(false).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("mistralai/devstral-2512", "Mistral: Devstral 2 2512").with_limits(262144, 209715).with_pricing(Pricing::micro_usd(400000, 2000000, 40000, 0)).with_reasoning(false).with_input_image(false).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("mistralai/ministral-14b-2512", "Mistral: Ministral 3 14B 2512").with_limits(262144, 209715).with_pricing(Pricing::micro_usd(200000, 200000, 20000, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("mistralai/ministral-3b-2512", "Mistral: Ministral 3 3B 2512").with_limits(131072, 104857).with_pricing(Pricing::micro_usd(100000, 100000, 10000, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("mistralai/ministral-8b-2512", "Mistral: Ministral 3 8B 2512").with_limits(262144, 209715).with_pricing(Pricing::micro_usd(150000, 150000, 15000, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("mistralai/ministral-8b-2512:batch", "Mistral: Ministral 3 8B 2512 (batch)").with_limits(262144, 209715).with_pricing(Pricing::micro_usd(75000, 75000, 7500, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("mistralai/mistral-large", "Mistral Large").with_limits(128000, 102400).with_pricing(Pricing::micro_usd(2000000, 6000000, 200000, 0)).with_reasoning(false).with_input_image(false).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("mistralai/mistral-large-2407", "Mistral Large 2407").with_limits(131072, 104857).with_pricing(Pricing::micro_usd(2000000, 6000000, 200000, 0)).with_reasoning(false).with_input_image(false).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("mistralai/mistral-large-2512", "Mistral: Mistral Large 3 2512").with_limits(262144, 209715).with_pricing(Pricing::micro_usd(500000, 1500000, 50000, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("mistralai/mistral-large-2512:batch", "Mistral: Mistral Large 3 2512 (batch)").with_limits(262144, 209715).with_pricing(Pricing::micro_usd(250000, 750000, 25000, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("mistralai/mistral-large-4-0", "Mistral: Mistral Large 4").with_limits(1048576, 262144).with_pricing(Pricing::micro_usd(680000, 2090000, 70000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("mistralai/mistral-medium-3", "Mistral: Mistral Medium 3").with_limits(131072, 104857).with_pricing(Pricing::micro_usd(400000, 2000000, 40000, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("mistralai/mistral-medium-3-5", "Mistral: Mistral Medium 3.5").with_limits(262144, 209715).with_pricing(Pricing::micro_usd(1500000, 7500000, 0, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("mistralai/mistral-medium-3-5:batch", "Mistral: Mistral Medium 3.5 (batch)").with_limits(262144, 209715).with_pricing(Pricing::micro_usd(750000, 3750000, 0, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("mistralai/mistral-medium-3.1", "Mistral: Mistral Medium 3.1").with_limits(131072, 104857).with_pricing(Pricing::micro_usd(400000, 2000000, 40000, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("mistralai/mistral-medium-3.1:batch", "Mistral: Mistral Medium 3.1 (batch)").with_limits(131072, 104857).with_pricing(Pricing::micro_usd(200000, 1000000, 20000, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("mistralai/mistral-nemo", "Mistral: Mistral Nemo").with_limits(131072, 16384).with_pricing(Pricing::micro_usd(29000, 30000, 0, 0)).with_reasoning(false).with_input_image(false).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("mistralai/mistral-saba", "Mistral: Saba").with_limits(32768, 26214).with_pricing(Pricing::micro_usd(200000, 600000, 20000, 0)).with_reasoning(false).with_input_image(false).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("mistralai/mistral-small-2603", "Mistral: Mistral Small 4").with_limits(262144, 209715).with_pricing(Pricing::micro_usd(150000, 600000, 15000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("mistralai/mistral-small-2603:batch", "Mistral: Mistral Small 4 (batch)").with_limits(262144, 209715).with_pricing(Pricing::micro_usd(75000, 300000, 7500, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("mistralai/mistral-small-3.1-24b-instruct", "Mistral: Mistral Small 3.1 24B").with_limits(128000, 102400).with_pricing(Pricing::micro_usd(351000, 555000, 0, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("mistralai/mistral-small-3.2-24b-instruct", "Mistral: Mistral Small 3.2 24B").with_limits(256000, 16384).with_pricing(Pricing::micro_usd(93750, 250000, 0, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("mistralai/mixtral-8x22b-instruct", "Mistral: Mixtral 8x22B Instruct").with_limits(65536, 52428).with_pricing(Pricing::micro_usd(2000000, 6000000, 200000, 0)).with_reasoning(false).with_input_image(false).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("mistralai/voxtral-small-24b-2507", "Mistral: Voxtral Small 24B 2507").with_limits(32768, 26214).with_pricing(Pricing::micro_usd(100000, 300000, 10000, 0)).with_reasoning(false).with_input_image(false).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("moonshotai/kimi-k2", "MoonshotAI: Kimi K2 0711").with_limits(131072, 98304).with_pricing(Pricing::micro_usd(570000, 2300000, 0, 0)).with_reasoning(false).with_input_image(false).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("moonshotai/kimi-k2-0905", "MoonshotAI: Kimi K2 0905").with_limits(262144, 98304).with_pricing(Pricing::micro_usd(600000, 2500000, 0, 0)).with_reasoning(false).with_input_image(false).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("moonshotai/kimi-k2-thinking", "MoonshotAI: Kimi K2 Thinking").with_limits(262144, 98304).with_pricing(Pricing::micro_usd(600000, 2500000, 150000, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("moonshotai/kimi-k2.5", "MoonshotAI: Kimi K2.5").with_limits(262144, 4096).with_pricing(Pricing::micro_usd(410000, 2060000, 70000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("moonshotai/kimi-k2.6", "MoonshotAI: Kimi K2.6").with_limits(262144, 235929).with_pricing(Pricing::micro_usd(650000, 3410000, 150000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"requiresReasoningContentOnAssistantMessages\":true,\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("moonshotai/kimi-k2.7-code", "MoonshotAI: Kimi K2.7 Code").with_limits(262144, 235929).with_pricing(Pricing::micro_usd(671200, 3350000, 180000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("moonshotai/kimi-k3", "MoonshotAI: Kimi K3").with_limits(1048576, 131072).with_pricing(Pricing::micro_usd(405000, 15000000, 280000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("moonshotai/kimi-k3:batch", "MoonshotAI: Kimi K3 (batch)").with_limits(1048576, 16384).with_pricing(Pricing::micro_usd(2280000, 11400000, 228000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("nex-agi/nex-n2.5-pro", "Nex AGI: Nex-N2.5-Pro").with_limits(262144, 235929).with_pricing(Pricing::micro_usd(75000, 250000, 15000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("nvidia/nemotron-3-nano-30b-a3b", "NVIDIA: Nemotron 3 Nano 30B A3B").with_limits(262144, 235929).with_pricing(Pricing::micro_usd(60000, 240000, 0, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("nvidia/nemotron-3-nano-omni-30b-a3b-reasoning:free", "NVIDIA: Nemotron 3 Nano Omni (free)").with_limits(256000, 65536).with_reasoning(true).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("nvidia/nemotron-3-super-120b-a12b", "NVIDIA: Nemotron 3 Super").with_limits(262144, 235929).with_pricing(Pricing::micro_usd(80000, 450000, 0, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, None), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("nvidia/nemotron-3-super-120b-a12b:free", "NVIDIA: Nemotron 3 Super (free)").with_limits(262144, 235929).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, None), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("nvidia/nemotron-3-ultra-550b-a55b", "NVIDIA: Nemotron 3 Ultra").with_limits(202800, 182520).with_pricing(Pricing::micro_usd(600000, 2400000, 120000, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("nvidia/nemotron-3-ultra-550b-a55b:free", "NVIDIA: Nemotron 3 Ultra (free)").with_limits(1000000, 65536).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("nvidia/nemotron-3.5-lightning", "NVIDIA: Nemotron 3.5 Lightning").with_limits(262144, 235929).with_pricing(Pricing::micro_usd(70000, 200000, 40000, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("nvidia/nemotron-3.5-lightning:free", "NVIDIA: Nemotron 3.5 Lightning (free)").with_limits(1000000, 65536).with_reasoning(true).with_input_image(false).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("nvidia/nemotron-3.5-super-vl", "NVIDIA: Nemotron 3.5 Super VL").with_limits(262144, 235929).with_pricing(Pricing::micro_usd(150000, 500000, 20000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("nvidia/nemotron-3.5-super-vl:free", "NVIDIA: Nemotron 3.5 Super VL (free)").with_limits(1000000, 131072).with_reasoning(true).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-3.5-turbo", "OpenAI: GPT-3.5 Turbo").with_limits(16385, 4096).with_pricing(Pricing::micro_usd(500000, 1500000, 0, 0)).with_reasoning(false).with_input_image(false).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-3.5-turbo-0613", "OpenAI: GPT-3.5 Turbo (older v0613)").with_limits(4095, 3685).with_pricing(Pricing::micro_usd(1000000, 2000000, 0, 0)).with_reasoning(false).with_input_image(false).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-3.5-turbo-16k", "OpenAI: GPT-3.5 Turbo 16k").with_limits(16385, 4096).with_pricing(Pricing::micro_usd(3000000, 4000000, 0, 0)).with_reasoning(false).with_input_image(false).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-3.5-turbo:batch", "OpenAI: GPT-3.5 Turbo (batch)").with_limits(16385, 4096).with_pricing(Pricing::micro_usd(250000, 750000, 0, 0)).with_reasoning(false).with_input_image(false).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-4", "OpenAI: GPT-4").with_limits(8191, 4096).with_pricing(Pricing::micro_usd(30000000, 60000000, 0, 0)).with_reasoning(false).with_input_image(false).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-4-turbo", "OpenAI: GPT-4 Turbo").with_limits(128000, 4096).with_pricing(Pricing::micro_usd(10000000, 30000000, 0, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-4-turbo:batch", "OpenAI: GPT-4 Turbo (batch)").with_limits(128000, 4096).with_pricing(Pricing::micro_usd(5000000, 15000000, 0, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-4.1", "OpenAI: GPT-4.1").with_limits(1047576, 32768).with_pricing(Pricing::micro_usd(2000000, 8000000, 500000, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-4.1-mini", "OpenAI: GPT-4.1 Mini").with_limits(1047576, 32768).with_pricing(Pricing::micro_usd(400000, 1600000, 100000, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-4.1-mini:batch", "OpenAI: GPT-4.1 Mini (batch)").with_limits(1047576, 32768).with_pricing(Pricing::micro_usd(200000, 800000, 50000, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-4.1-nano", "OpenAI: GPT-4.1 Nano").with_limits(1047576, 32768).with_pricing(Pricing::micro_usd(100000, 400000, 25000, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-4.1-nano:batch", "OpenAI: GPT-4.1 Nano (batch)").with_limits(1047576, 32768).with_pricing(Pricing::micro_usd(50000, 200000, 12500, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-4.1:batch", "OpenAI: GPT-4.1 (batch)").with_limits(1047576, 32768).with_pricing(Pricing::micro_usd(1000000, 4000000, 250000, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-4o", "OpenAI: GPT-4o").with_limits(128000, 16384).with_pricing(Pricing::micro_usd(2500000, 10000000, 1250000, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-4o-2024-05-13", "OpenAI: GPT-4o (2024-05-13)").with_limits(128000, 4096).with_pricing(Pricing::micro_usd(5000000, 15000000, 0, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-4o-2024-08-06", "OpenAI: GPT-4o (2024-08-06)").with_limits(128000, 16384).with_pricing(Pricing::micro_usd(2500000, 10000000, 1250000, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-4o-2024-11-20", "OpenAI: GPT-4o (2024-11-20)").with_limits(128000, 16384).with_pricing(Pricing::micro_usd(2500000, 10000000, 1250000, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-4o-mini", "OpenAI: GPT-4o-mini").with_limits(128000, 16384).with_pricing(Pricing::micro_usd(150000, 600000, 75000, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-4o-mini-2024-07-18", "OpenAI: GPT-4o-mini (2024-07-18)").with_limits(128000, 16384).with_pricing(Pricing::micro_usd(150000, 600000, 75000, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-4o-mini:batch", "OpenAI: GPT-4o-mini (batch)").with_limits(128000, 16384).with_pricing(Pricing::micro_usd(75000, 300000, 37500, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-4o:batch", "OpenAI: GPT-4o (batch)").with_limits(128000, 16384).with_pricing(Pricing::micro_usd(1250000, 5000000, 625000, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-5", "OpenAI: GPT-5").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(1250000, 10000000, 125000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, Some("minimal")), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-5-mini", "OpenAI: GPT-5 Mini").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(250000, 2000000, 25000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, Some("minimal")), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-5-mini:batch", "OpenAI: GPT-5 Mini (batch)").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(125000, 1000000, 12500, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, Some("minimal")), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-5-nano", "OpenAI: GPT-5 Nano").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(50000, 400000, 5000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, Some("minimal")), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-5-nano:batch", "OpenAI: GPT-5 Nano (batch)").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(25000, 200000, 2500, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, Some("minimal")), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-5-pro", "OpenAI: GPT-5 Pro").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(15000000, 120000000, 0, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-5-pro:batch", "OpenAI: GPT-5 Pro (batch)").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(7500000, 60000000, 0, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-5.1", "OpenAI: GPT-5.1").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(1250000, 10000000, 125000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-5.1-codex", "OpenAI: GPT-5.1-Codex").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(1250000, 10000000, 130000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-5.1-codex-max", "OpenAI: GPT-5.1-Codex-Max").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(1250000, 10000000, 125000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-5.1-codex-mini", "OpenAI: GPT-5.1-Codex-Mini").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(250000, 2000000, 30000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-5.1:batch", "OpenAI: GPT-5.1 (batch)").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(625000, 5000000, 62500, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-5.2", "OpenAI: GPT-5.2").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(1750000, 14000000, 175000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-5.2-chat", "OpenAI: GPT-5.2 Chat").with_limits(128000, 32000).with_pricing(Pricing::micro_usd(1750000, 14000000, 175000, 0)).with_reasoning(false).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh"))]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-5.2-codex", "OpenAI: GPT-5.2-Codex").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(1750000, 14000000, 175000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-5.2-pro", "OpenAI: GPT-5.2 Pro").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(21000000, 168000000, 0, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-5.2-pro:batch", "OpenAI: GPT-5.2 Pro (batch)").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(10500000, 84000000, 0, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-5.2:batch", "OpenAI: GPT-5.2 (batch)").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(875000, 7000000, 87500, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-5.3-codex", "OpenAI: GPT-5.3-Codex").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(1750000, 14000000, 175000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-5.4", "OpenAI: GPT-5.4").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(2500000, 15000000, 250000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsMidConvoSystemMessages\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-5.4-mini", "OpenAI: GPT-5.4 Mini").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(750000, 4500000, 75000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsMidConvoSystemMessages\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-5.4-mini:batch", "OpenAI: GPT-5.4 Mini (batch)").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(375000, 2250000, 37500, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-5.4-nano", "OpenAI: GPT-5.4 Nano").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(200000, 1250000, 20000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-5.4-nano:batch", "OpenAI: GPT-5.4 Nano (batch)").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(100000, 625000, 10000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-5.4-pro", "OpenAI: GPT-5.4 Pro").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(30000000, 180000000, 0, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsMidConvoSystemMessages\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-5.4-pro:batch", "OpenAI: GPT-5.4 Pro (batch)").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(15000000, 90000000, 0, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-5.4:batch", "OpenAI: GPT-5.4 (batch)").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(1250000, 7500000, 125000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-5.5", "OpenAI: GPT-5.5").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(5000000, 30000000, 500000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsMidConvoSystemMessages\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-5.5-pro", "OpenAI: GPT-5.5 Pro").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(30000000, 180000000, 0, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-5.5-pro:batch", "OpenAI: GPT-5.5 Pro (batch)").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(15000000, 90000000, 0, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-5.5:batch", "OpenAI: GPT-5.5 (batch)").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(2500000, 15000000, 250000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-5.6-luna", "OpenAI: GPT-5.6 Luna").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(200000, 1200000, 20000, 250000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsMidConvoSystemMessages\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-5.6-luna-pro", "OpenAI: GPT-5.6 Luna Pro").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(200000, 1200000, 20000, 250000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-5.6-luna-pro:batch", "OpenAI: GPT-5.6 Luna Pro (batch)").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(100000, 600000, 10000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-5.6-luna:batch", "OpenAI: GPT-5.6 Luna (batch)").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(100000, 600000, 10000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-5.6-sol", "OpenAI: GPT-5.6 Sol").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(4000000, 20000000, 400000, 5000000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsMidConvoSystemMessages\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-5.6-sol-pro", "OpenAI: GPT-5.6 Sol Pro").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(4000000, 20000000, 400000, 5000000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-5.6-sol-pro:batch", "OpenAI: GPT-5.6 Sol Pro (batch)").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(2000000, 10000000, 200000, 2500000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-5.6-sol:batch", "OpenAI: GPT-5.6 Sol (batch)").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(2000000, 10000000, 200000, 2500000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-5.6-terra", "OpenAI: GPT-5.6 Terra").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(2000000, 12000000, 200000, 2500000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsMidConvoSystemMessages\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-5.6-terra-pro", "OpenAI: GPT-5.6 Terra Pro").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(2000000, 12000000, 200000, 2500000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-5.6-terra-pro:batch", "OpenAI: GPT-5.6 Terra Pro (batch)").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(1000000, 6000000, 100000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-5.6-terra:batch", "OpenAI: GPT-5.6 Terra (batch)").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(1000000, 6000000, 100000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-5:batch", "OpenAI: GPT-5 (batch)").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(625000, 5000000, 62500, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, Some("minimal")), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-6-astra", "OpenAI: GPT-6 Astra").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(10000000, 50000000, 1000000, 12500000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsMidConvoSystemMessages\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-6-astra-pro", "OpenAI: GPT-6 Astra Pro").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(10000000, 50000000, 1000000, 12500000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-6-astra-pro:batch", "OpenAI: GPT-6 Astra Pro (batch)").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(5000000, 25000000, 500000, 6250000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-6-astra:batch", "OpenAI: GPT-6 Astra (batch)").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(5000000, 25000000, 500000, 6250000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-6-luna", "OpenAI: GPT-6 Luna").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(100000, 500000, 10000, 125000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsMidConvoSystemMessages\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-6-luna-pro", "OpenAI: GPT-6 Luna Pro").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(100000, 500000, 10000, 125000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-6-luna-pro:batch", "OpenAI: GPT-6 Luna Pro (batch)").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(50000, 250000, 5000, 62500)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-6-luna:batch", "OpenAI: GPT-6 Luna (batch)").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(50000, 250000, 5000, 62500)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-6-sol", "OpenAI: GPT-6 Sol").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(2000000, 10000000, 200000, 2500000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsMidConvoSystemMessages\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-6-sol-pro", "OpenAI: GPT-6 Sol Pro").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(2000000, 10000000, 200000, 2500000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-6-sol-pro:batch", "OpenAI: GPT-6 Sol Pro (batch)").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(1000000, 5000000, 100000, 1250000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-6-sol:batch", "OpenAI: GPT-6 Sol (batch)").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(1000000, 5000000, 100000, 1250000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-6.1-sol", "OpenAI: GPT-6.1 Sol").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(2000000, 10000000, 100000, 2500000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsMidConvoSystemMessages\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-6.1-sol-pro", "OpenAI: GPT-6.1 Sol Pro").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(2000000, 10000000, 100000, 2500000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-6.1-sol-pro:batch", "OpenAI: GPT-6.1 Sol Pro (batch)").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(1000000, 5000000, 50000, 1250000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-6.1-sol:batch", "OpenAI: GPT-6.1 Sol (batch)").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(1000000, 5000000, 50000, 1250000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-audio", "OpenAI: GPT Audio").with_limits(128000, 16384).with_pricing(Pricing::micro_usd(2500000, 10000000, 0, 0)).with_reasoning(false).with_input_image(false).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-audio-mini", "OpenAI: GPT Audio Mini").with_limits(128000, 16384).with_pricing(Pricing::micro_usd(600000, 2400000, 0, 0)).with_reasoning(false).with_input_image(false).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-chat-latest", "OpenAI: GPT Chat Latest").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(5000000, 30000000, 500000, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-oss-120b", "OpenAI: gpt-oss-120b").with_limits(131072, 65536).with_pricing(Pricing::micro_usd(150000, 600000, 75000, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-oss-120b:batch", "OpenAI: gpt-oss-120b (batch)").with_limits(131072, 117964).with_pricing(Pricing::micro_usd(29600, 136000, 0, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-oss-20b", "OpenAI: gpt-oss-20b").with_limits(131072, 32768).with_pricing(Pricing::micro_usd(18000, 90000, 9000, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-oss-20b:batch", "OpenAI: gpt-oss-20b (batch)").with_limits(131072, 117964).with_pricing(Pricing::micro_usd(24000, 112000, 0, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/gpt-oss-safeguard-20b", "OpenAI: gpt-oss-safeguard-20b").with_limits(131072, 65536).with_pricing(Pricing::micro_usd(75000, 300000, 37500, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/o1", "OpenAI: o1").with_limits(200000, 100000).with_pricing(Pricing::micro_usd(15000000, 60000000, 7500000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/o3", "OpenAI: o3").with_limits(200000, 100000).with_pricing(Pricing::micro_usd(2000000, 8000000, 500000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/o3-mini", "OpenAI: o3 Mini").with_limits(200000, 100000).with_pricing(Pricing::micro_usd(1100000, 4400000, 550000, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/o3-mini-high", "OpenAI: o3 Mini High").with_limits(200000, 100000).with_pricing(Pricing::micro_usd(1100000, 4400000, 550000, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/o3-mini:batch", "OpenAI: o3 Mini (batch)").with_limits(200000, 100000).with_pricing(Pricing::micro_usd(550000, 2200000, 275000, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/o3-pro", "OpenAI: o3 Pro").with_limits(200000, 100000).with_pricing(Pricing::micro_usd(20000000, 80000000, 0, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/o3:batch", "OpenAI: o3 (batch)").with_limits(200000, 100000).with_pricing(Pricing::micro_usd(1000000, 4000000, 250000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/o4-mini", "OpenAI: o4 Mini").with_limits(200000, 100000).with_pricing(Pricing::micro_usd(1100000, 4400000, 275000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/o4-mini-high", "OpenAI: o4 Mini High").with_limits(200000, 100000).with_pricing(Pricing::micro_usd(1100000, 4400000, 275000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openai/o4-mini:batch", "OpenAI: o4 Mini (batch)").with_limits(200000, 100000).with_pricing(Pricing::micro_usd(550000, 2200000, 137500, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openrouter/auto", "Auto Router").with_limits(2000000, 4096).with_reasoning(true).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openrouter/auto-beta", "Auto Router (Beta)").with_limits(2000000, 4096).with_reasoning(true).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openrouter/free", "Free Models Router").with_limits(200000, 4096).with_reasoning(true).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openrouter/fusion", "OpenRouter: Fusion").with_limits(1000000, 30000).with_reasoning(true).with_input_image(false).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("openrouter/pareto-code", "Pareto Code Router").with_limits(2000000, 4096).with_reasoning(true).with_input_image(false).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("perceptron/perceptron-mk1.5", "Perceptron: Perceptron Mk1.5").with_limits(36864, 8192).with_pricing(Pricing::micro_usd(150000, 1500000, 0, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, Some("minimal")), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("poolside/laguna-s-2.1", "Poolside: Laguna S 2.1").with_limits(1048576, 131072).with_pricing(Pricing::micro_usd(90000, 180000, 9000, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("poolside/laguna-s-2.1:free", "Poolside: Laguna S 2.1 (free)").with_limits(262144, 32768).with_reasoning(true).with_input_image(false).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("poolside/laguna-xs-2.1", "Poolside: Laguna XS 2.1").with_limits(262144, 32768).with_pricing(Pricing::micro_usd(60000, 120000, 30000, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("poolside/laguna-xs-2.1:free", "Poolside: Laguna XS 2.1 (free)").with_limits(262144, 32768).with_reasoning(true).with_input_image(false).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("prism-ml/ternary-bonsai-2-27b", "PrismML: Ternary Bonsai 2 27B").with_limits(262144, 32768).with_pricing(Pricing::micro_usd(75000, 500000, 37500, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, None), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("qwen/qwen-2.5-72b-instruct", "Qwen2.5 72B Instruct").with_limits(32768, 16384).with_pricing(Pricing::micro_usd(360000, 400000, 0, 0)).with_reasoning(false).with_input_image(false).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("qwen/qwen-2.5-7b-instruct", "Qwen: Qwen2.5 7B Instruct").with_limits(32768, 29491).with_pricing(Pricing::micro_usd(100000, 200000, 0, 0)).with_reasoning(false).with_input_image(false).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("qwen/qwen-plus", "Qwen: Qwen-Plus").with_limits(1000000, 32768).with_pricing(Pricing::micro_usd(260000, 780000, 52000, 325000)).with_reasoning(false).with_input_image(false).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("qwen/qwen3-14b", "Qwen: Qwen3 14B").with_limits(40960, 16384).with_pricing(Pricing::micro_usd(120000, 240000, 0, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("qwen/qwen3-235b-a22b-2507", "Qwen: Qwen3 235B A22B Instruct 2507").with_limits(262144, 16384).with_pricing(Pricing::micro_usd(90000, 550000, 0, 0)).with_reasoning(false).with_input_image(false).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("qwen/qwen3-235b-a22b-thinking-2507", "Qwen: Qwen3 235B A22B Thinking 2507").with_limits(128000, 16384).with_pricing(Pricing::micro_usd(450000, 3500000, 0, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("qwen/qwen3-30b-a3b", "Qwen: Qwen3 30B A3B").with_limits(40960, 16384).with_pricing(Pricing::micro_usd(120000, 500000, 0, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("qwen/qwen3-30b-a3b-instruct-2507", "Qwen: Qwen3 30B A3B Instruct 2507").with_limits(262144, 235929).with_pricing(Pricing::micro_usd(100000, 300000, 0, 0)).with_reasoning(false).with_input_image(false).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("qwen/qwen3-32b", "Qwen: Qwen3 32B").with_limits(40960, 16384).with_pricing(Pricing::micro_usd(80000, 280000, 0, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("qwen/qwen3-coder", "Qwen: Qwen3 Coder 480B A35B").with_limits(262144, 65536).with_pricing(Pricing::micro_usd(300000, 1000000, 100000, 0)).with_reasoning(false).with_input_image(false).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("qwen/qwen3-coder-30b-a3b-instruct", "Qwen: Qwen3 Coder 30B A3B Instruct").with_limits(262144, 235929).with_pricing(Pricing::micro_usd(70000, 280000, 0, 0)).with_reasoning(false).with_input_image(false).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("qwen/qwen3-coder-flash", "Qwen: Qwen3 Coder Flash").with_limits(1000000, 65536).with_pricing(Pricing::micro_usd(195000, 975000, 39000, 243750)).with_reasoning(false).with_input_image(false).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("qwen/qwen3-coder-next", "Qwen: Qwen3 Coder Next").with_limits(262144, 235929).with_pricing(Pricing::micro_usd(120000, 800000, 70000, 0)).with_reasoning(false).with_input_image(false).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("qwen/qwen3-next-80b-a3b-instruct", "Qwen: Qwen3 Next 80B A3B Instruct").with_limits(262144, 235929).with_pricing(Pricing::micro_usd(100000, 1100000, 70000, 0)).with_reasoning(false).with_input_image(false).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("qwen/qwen3-next-80b-a3b-thinking", "Qwen: Qwen3 Next 80B A3B Thinking").with_limits(262144, 235929).with_pricing(Pricing::micro_usd(150000, 1200000, 0, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("qwen/qwen3-vl-235b-a22b-instruct", "Qwen: Qwen3 VL 235B A22B Instruct").with_limits(131072, 32768).with_pricing(Pricing::micro_usd(210000, 1900000, 100000, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("qwen/qwen3-vl-30b-a3b-instruct", "Qwen: Qwen3 VL 30B A3B Instruct").with_limits(262144, 16384).with_pricing(Pricing::micro_usd(150000, 600000, 0, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("qwen/qwen3-vl-30b-a3b-thinking", "Qwen: Qwen3 VL 30B A3B Thinking").with_limits(262144, 235929).with_pricing(Pricing::micro_usd(290000, 1000000, 0, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("qwen/qwen3-vl-8b-instruct", "Qwen: Qwen3 VL 8B Instruct").with_limits(262144, 235929).with_pricing(Pricing::micro_usd(250000, 750000, 120000, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("qwen/qwen3.5-122b-a10b", "Qwen: Qwen3.5-122B-A10B").with_limits(262144, 65536).with_pricing(Pricing::micro_usd(260000, 2080000, 0, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("qwen/qwen3.5-27b", "Qwen: Qwen3.5-27B").with_limits(262144, 81920).with_pricing(Pricing::micro_usd(260000, 2600000, 0, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("qwen/qwen3.5-35b-a3b", "Qwen: Qwen3.5-35B-A3B").with_limits(256000, 16384).with_pricing(Pricing::micro_usd(150000, 1000000, 50000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("qwen/qwen3.5-397b-a17b", "Qwen: Qwen3.5 397B A17B").with_limits(262144, 235929).with_pricing(Pricing::micro_usd(500000, 3600000, 300000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("qwen/qwen3.5-9b", "Qwen: Qwen3.5-9B").with_limits(256000, 32768).with_pricing(Pricing::micro_usd(100000, 150000, 0, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("qwen/qwen3.5-flash-02-23", "Qwen: Qwen3.5-Flash").with_limits(1000000, 65536).with_pricing(Pricing::micro_usd(65000, 260000, 0, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("qwen/qwen3.5-plus-02-15", "Qwen: Qwen3.5 Plus 2026-02-15").with_limits(1000000, 65536).with_pricing(Pricing::micro_usd(260000, 1560000, 0, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("qwen/qwen3.5-plus-20260420", "Qwen: Qwen3.5 Plus 2026-04-20").with_limits(1000000, 65536).with_pricing(Pricing::micro_usd(300000, 1800000, 0, 375000)).with_reasoning(true).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("qwen/qwen3.6-27b", "Qwen: Qwen3.6 27B").with_limits(262144, 65536).with_pricing(Pricing::micro_usd(250000, 2000000, 25000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("qwen/qwen3.6-35b-a3b", "Qwen: Qwen3.6 35B A3B").with_limits(262144, 235929).with_pricing(Pricing::micro_usd(150000, 1000000, 50000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("qwen/qwen3.6-flash", "Qwen: Qwen3.6 Flash").with_limits(1000000, 65536).with_pricing(Pricing::micro_usd(187500, 1125000, 0, 234375)).with_reasoning(true).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("qwen/qwen3.6-plus", "Qwen: Qwen3.6 Plus").with_limits(1000000, 65536).with_pricing(Pricing::micro_usd(325000, 1950000, 0, 406250)).with_reasoning(true).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("qwen/qwen3.7-flash", "Qwen: Qwen3.7 Flash").with_limits(1000000, 65536).with_pricing(Pricing::micro_usd(30000, 130000, 6000, 38000)).with_reasoning(true).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("qwen/qwen3.7-max", "Qwen: Qwen3.7 Max").with_limits(1000000, 131072).with_pricing(Pricing::micro_usd(1475000, 4425000, 295000, 1843750)).with_reasoning(true).with_input_image(false).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("qwen/qwen3.7-plus", "Qwen: Qwen3.7 Plus").with_limits(1000000, 131072).with_pricing(Pricing::micro_usd(320000, 1280000, 64000, 400000)).with_reasoning(true).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("qwen/qwen3.8-2.4t-a95b", "Qwen: Qwen3.8 2.4T A95B").with_limits(1000000, 131072).with_pricing(Pricing::micro_usd(2000000, 6000000, 250000, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, None), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("qwen/qwen3.8-27b", "Qwen: Qwen3.8 27B").with_limits(262144, 235929).with_pricing(Pricing::micro_usd(240000, 2200000, 50000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, None), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("qwen/qwen3.8-flash", "Qwen: Qwen3.8 Flash").with_limits(1000000, 131072).with_pricing(Pricing::micro_usd(150000, 470000, 16000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("qwen/qwen3.8-max-0902", "Qwen: Qwen3.8 Max (0902)").with_limits(1000000, 131072).with_pricing(Pricing::micro_usd(2000000, 6000000, 250000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, Some("minimal")), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("qwen/qwen3.8-max-prime", "Qwen: Qwen3.8 Max Prime").with_limits(1000000, 131072).with_pricing(Pricing::micro_usd(4000000, 12000000, 500000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, Some("minimal")), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("qwen/qwen3.8-omni-flash", "Qwen: Qwen3.8 Omni Flash").with_limits(1000000, 131072).with_pricing(Pricing::micro_usd(150000, 470000, 16000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("rekaai/reka-edge", "Reka Edge").with_limits(16384, 14745).with_pricing(Pricing::micro_usd(100000, 100000, 0, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("relace/relace-search", "Relace: Relace Search").with_limits(256000, 128000).with_pricing(Pricing::micro_usd(1000000, 3000000, 0, 0)).with_reasoning(false).with_input_image(false).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("sakana/fugu-max", "Sakana: Fugu Max").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(2000000, 6000000, 250000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("sakana/fugu-ultra", "Sakana: Fugu Ultra").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(5000000, 30000000, 500000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("sakana/fugu-ultra-v2", "Sakana: Fugu Ultra v2").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(5000000, 30000000, 500000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("sakana/sakana-namazu", "Sakana: Sakana Namazu").with_limits(262144, 65536).with_pricing(Pricing::micro_usd(950000, 4000000, 150000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("stepfun/step-3.5-flash", "StepFun: Step 3.5 Flash").with_limits(262144, 65536).with_pricing(Pricing::micro_usd(100000, 300000, 0, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("stepfun/step-3.7-flash", "StepFun: Step 3.7 Flash").with_limits(256000, 230400).with_pricing(Pricing::micro_usd(200000, 1150000, 40000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("stepfun/step-5-preview", "StepFun: Step 5 Preview").with_limits(1000000, 64000).with_pricing(Pricing::micro_usd(1000000, 2700000, 50000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("tencent/hy3", "Tencent: Hy3").with_limits(262144, 128000).with_pricing(Pricing::micro_usd(82500, 330000, 20625, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("tencent/hy3-preview", "Tencent: Hy3 preview").with_limits(262144, 235929).with_pricing(Pricing::micro_usd(180000, 600000, 60000, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("tencent/hy4-preview", "Tencent: Hy4 preview").with_limits(1048576, 64000).with_pricing(Pricing::micro_usd(750600, 2250900, 37800, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("thinkingmachines/inkling", "Thinking Machines: Inkling").with_limits(524288, 471859).with_pricing(Pricing::micro_usd(1000000, 4050000, 170000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, Some("minimal")), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("thinkingmachines/inkling-small", "Thinking Machines: Inkling Small").with_limits(524288, 262144).with_pricing(Pricing::micro_usd(450000, 1200000, 100000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, Some("minimal")), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("thinkingmachines/inkling-small:free", "Thinking Machines: Inkling Small (free)").with_limits(1048576, 262144).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, Some("minimal")), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("thinkingmachines/inkling:free", "Thinking Machines: Inkling (free)").with_limits(1048576, 262144).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, Some("minimal")), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("typesafe/jev-router", "TypeSafe: Jev Router").with_limits(1000000, 4096).with_reasoning(true).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("unbiased/pareto-26.9", "Pareto 26.9").with_limits(262144, 131072).with_pricing(Pricing::micro_usd(2500000, 7500000, 250000, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("upstage/solar-mini4", "Upstage: Solar Mini 4").with_limits(524288, 131072).with_pricing(Pricing::micro_usd(50000, 200000, 5000, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, Some("minimal")), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("upstage/solar-pro-3", "Upstage: Solar Pro 3").with_limits(131072, 117964).with_pricing(Pricing::micro_usd(150000, 600000, 15000, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, Some("minimal")), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("upstage/solar-pro4", "Upstage: Solar Pro 4").with_limits(524288, 131072).with_pricing(Pricing::micro_usd(90000, 360000, 18000, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, Some("minimal")), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("x-ai/grok-4.20", "SpaceXAI: Grok 4.20").with_limits(2000000, 1800000).with_pricing(Pricing::micro_usd(1250000, 2500000, 200000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("x-ai/grok-4.3", "SpaceXAI: Grok 4.3").with_limits(1000000, 900000).with_pricing(Pricing::micro_usd(1250000, 2500000, 200000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("x-ai/grok-4.3:batch", "SpaceXAI: Grok 4.3 (batch)").with_limits(1000000, 900000).with_pricing(Pricing::micro_usd(1000000, 2000000, 160000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("x-ai/grok-4.5", "SpaceXAI: Grok 4.5").with_limits(500000, 450000).with_pricing(Pricing::micro_usd(2000000, 6000000, 300000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("x-ai/grok-4.6", "SpaceXAI: Grok 4.6").with_limits(500000, 450000).with_pricing(Pricing::micro_usd(2000000, 6000000, 500000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("x-ai/grok-4.7", "SpaceXAI: Grok 4.7").with_limits(500000, 450000).with_pricing(Pricing::micro_usd(2000000, 6000000, 500000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("x-ai/grok-build-0.1", "SpaceXAI: Grok Build 0.1").with_limits(256000, 230400).with_pricing(Pricing::micro_usd(1000000, 2000000, 200000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("xiaomi/mimo-v2.5", "Xiaomi: MiMo-V2.5").with_limits(1048576, 131072).with_pricing(Pricing::micro_usd(140000, 280000, 2800, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("xiaomi/mimo-v2.5-pro", "Xiaomi: MiMo-V2.5-Pro").with_limits(1048576, 131072).with_pricing(Pricing::micro_usd(435000, 870000, 3600, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("xiaomi/mimo-v2.6-flash", "Xiaomi: MiMo-V2.6-Flash").with_limits(1048576, 131072).with_pricing(Pricing::micro_usd(140000, 280000, 2800, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("xiaomi/mimo-v2.6-pro", "Xiaomi: MiMo-V2.6-Pro").with_limits(1048576, 131072).with_pricing(Pricing::micro_usd(435000, 870000, 3600, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("xiaomi/mimo-v2.6-pro-ultraspeed", "Xiaomi: MiMo-V2.6-Pro-UltraSpeed").with_limits(1048576, 131072).with_pricing(Pricing::micro_usd(4350000, 8700000, 36000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("z-ai/glm-4.5", "Z.ai: GLM 4.5").with_limits(131072, 98304).with_pricing(Pricing::micro_usd(600000, 2200000, 110000, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("z-ai/glm-4.5-air", "Z.ai: GLM 4.5 Air").with_limits(131072, 98304).with_pricing(Pricing::micro_usd(130000, 850000, 25000, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("z-ai/glm-4.5v", "Z.ai: GLM 4.5V").with_limits(65536, 16384).with_pricing(Pricing::micro_usd(600000, 1800000, 110000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("z-ai/glm-4.6", "Z.ai: GLM 4.6").with_limits(202752, 131072).with_pricing(Pricing::micro_usd(500000, 2000000, 100000, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("z-ai/glm-4.6v", "Z.ai: GLM 4.6V").with_limits(131072, 32768).with_pricing(Pricing::micro_usd(300000, 900000, 55000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("z-ai/glm-4.7", "Z.ai: GLM 4.7").with_limits(202752, 131072).with_pricing(Pricing::micro_usd(600000, 2200000, 110000, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("z-ai/glm-4.7-flash", "Z.ai: GLM 4.7 Flash").with_limits(131072, 117964).with_pricing(Pricing::micro_usd(60500, 400000, 0, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("z-ai/glm-5", "Z.ai: GLM 5").with_limits(202752, 131072).with_pricing(Pricing::micro_usd(600000, 1900000, 119000, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("z-ai/glm-5-turbo", "Z.ai: GLM 5 Turbo").with_limits(202752, 131072).with_pricing(Pricing::micro_usd(1200000, 4000000, 240000, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("z-ai/glm-5.1", "Z.ai: GLM 5.1").with_limits(200000, 128000).with_pricing(Pricing::micro_usd(966000, 3036000, 179400, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("z-ai/glm-5.2", "Z.ai: GLM 5.2").with_limits(1048576, 943718).with_pricing(Pricing::micro_usd(650000, 10000000, 649000, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("z-ai/glm-5.3", "Z.ai: GLM 5.3").with_limits(1048576, 943718).with_pricing(Pricing::micro_usd(110000, 6000000, 109000, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("z-ai/glm-5.3-flash", "Z.ai: GLM 5.3 Flash").with_limits(1048575, 943717).with_pricing(Pricing::micro_usd(150000, 500000, 30000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("z-ai/glm-5.3-flash:batch", "Z.ai: GLM 5.3 Flash (batch)").with_limits(1048576, 131072).with_pricing(Pricing::micro_usd(60000, 200000, 12000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("z-ai/glm-5.3-flashx", "Z.ai: GLM 5.3 FlashX").with_limits(1048576, 131072).with_pricing(Pricing::micro_usd(370000, 1250000, 90000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("z-ai/glm-5.3-prime", "Z.ai: GLM 5.3 Prime").with_limits(1000000, 131072).with_pricing(Pricing::micro_usd(2800000, 8800000, 560000, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("z-ai/glm-5.3:batch", "Z.ai: GLM 5.3 (batch)").with_limits(1048576, 131072).with_pricing(Pricing::micro_usd(450000, 2000000, 100000, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("z-ai/glm-5v-turbo", "Z.ai: GLM 5V Turbo").with_limits(202752, 131072).with_pricing(Pricing::micro_usd(1200000, 4000000, 240000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("~anthropic/claude-fable-latest", "Anthropic: Claude Fable Latest").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(10000000, 50000000, 250000, 12500000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"cacheControlFormat\":\"anthropic\",\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("~anthropic/claude-haiku-latest", "Anthropic: Claude Haiku Latest").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(100000, 500000, 10000, 125000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"cacheControlFormat\":\"anthropic\",\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("~anthropic/claude-opus-latest", "Anthropic: Claude Opus Latest").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(4000000, 20000000, 200000, 5000000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"cacheControlFormat\":\"anthropic\",\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("~anthropic/claude-sonnet-latest", "Anthropic: Claude Sonnet Latest").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(2000000, 10000000, 100000, 2500000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"cacheControlFormat\":\"anthropic\",\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("~deepseek/deepseek-flash-latest", "DeepSeek: DeepSeek Flash Latest").with_limits(1048576, 943718).with_pricing(Pricing::micro_usd(5760, 720000, 5400, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("~deepseek/deepseek-pro-latest", "DeepSeek: DeepSeek Pro Latest").with_limits(1048576, 393216).with_pricing(Pricing::micro_usd(130700, 8000000, 130000, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("~deepseek/deepseek-v4-flash-latest", "DeepSeek: DeepSeek V4 Flash Latest").with_limits(1048576, 943718).with_pricing(Pricing::micro_usd(14400, 576000, 10800, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"requiresReasoningContentOnAssistantMessages\":true,\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("~google/gemini-flash-latest", "Google: Gemini Flash Latest").with_limits(1048576, 65536).with_pricing(Pricing::micro_usd(750000, 3750000, 75000, 41667)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("~google/gemini-pro-latest", "Google: Gemini Pro Latest").with_limits(1048576, 65536).with_pricing(Pricing::micro_usd(2000000, 10000000, 100000, 187500)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("~moonshotai/kimi-latest", "MoonshotAI: Kimi Latest").with_limits(1048576, 131072).with_pricing(Pricing::micro_usd(400000, 14000000, 300000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("~openai/gpt-astra-latest", "OpenAI: GPT Astra Latest").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(10000000, 50000000, 1000000, 12500000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("~openai/gpt-luna-latest", "OpenAI: GPT Luna Latest").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(100000, 500000, 10000, 125000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("~openai/gpt-mini-latest", "OpenAI: GPT Mini Latest").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(750000, 4500000, 75000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("~openai/gpt-sol-latest", "OpenAI: GPT Sol Latest").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(2000000, 10000000, 100000, 2500000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("~openai/gpt-terra-latest", "OpenAI: GPT Terra Latest").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(2000000, 12000000, 200000, 2500000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("~unbiased/pareto-latest", "Pareto Latest").with_limits(262144, 131072).with_pricing(Pricing::micro_usd(2500000, 7500000, 250000, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("~x-ai/grok-latest", "xAI: Grok Latest").with_limits(500000, 450000).with_pricing(Pricing::micro_usd(2000000, 6000000, 500000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("~z-ai/glm-flash-latest", "Z.ai: GLM Flash Latest").with_limits(1048576, 943718).with_pricing(Pricing::micro_usd(36000, 900000, 11250, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
    ModelSpec::new("~z-ai/glm-latest", "Z.ai: GLM Latest").with_limits(1048576, 131072).with_pricing(Pricing::micro_usd(60800, 4400000, 56500, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"sendSessionAffinityHeaders\":true,\"supportsDeveloperRole\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"openrouter\"}"),
];

pub(crate) const QWEN_TOKEN_PLAN_MODELS: &[ModelSpec] = &[
    ModelSpec::new("MiniMax-M2.5", "MiniMax-M2.5").with_limits(196608, 32768).with_reasoning(true).with_input_image(false).with_compat("{\"supportsDeveloperRole\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"qwen\"}"),
    ModelSpec::new("deepseek-v3.2", "DeepSeek V3.2").with_limits(131072, 65536).with_reasoning(true).with_input_image(false).with_compat("{\"supportsDeveloperRole\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"qwen\"}"),
    ModelSpec::new("deepseek-v4-flash", "DeepSeek V4 Flash").with_limits(1000000, 384000).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"supportsDeveloperRole\":false,\"supportsReasoningEffort\":true,\"supportsStore\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"qwen\"}"),
    ModelSpec::new("deepseek-v4-flash-0731", "DeepSeek V4 Flash 0731").with_limits(1000000, 384000).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"supportsDeveloperRole\":false,\"supportsReasoningEffort\":true,\"supportsStore\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"qwen\"}"),
    ModelSpec::new("deepseek-v4-pro", "DeepSeek V4 Pro").with_limits(1000000, 384000).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"supportsDeveloperRole\":false,\"supportsReasoningEffort\":true,\"supportsStore\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"qwen\"}"),
    ModelSpec::new("deepseek-v4-pro-0813", "DeepSeek V4 Pro 0813").with_limits(1000000, 384000).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"supportsDeveloperRole\":false,\"supportsReasoningEffort\":true,\"supportsStore\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"qwen\"}"),
    ModelSpec::new("deepseek-v4.1-flash", "DeepSeek V4.1 Flash").with_limits(1000000, 384000).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"supportsDeveloperRole\":false,\"supportsReasoningEffort\":true,\"supportsStore\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"qwen\"}"),
    ModelSpec::new("glm-5", "GLM-5").with_limits(202752, 16384).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"supportsDeveloperRole\":false,\"supportsReasoningEffort\":true,\"supportsStore\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"qwen\"}"),
    ModelSpec::new("glm-5.1", "GLM-5.1").with_limits(202752, 128000).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"supportsDeveloperRole\":false,\"supportsReasoningEffort\":true,\"supportsStore\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"qwen\"}"),
    ModelSpec::new("glm-5.2", "GLM-5.2").with_limits(1000000, 131072).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"supportsDeveloperRole\":false,\"supportsReasoningEffort\":true,\"supportsStore\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"qwen\"}"),
    ModelSpec::new("glm-5.3", "GLM-5.3").with_limits(1000000, 131072).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"supportsDeveloperRole\":false,\"supportsReasoningEffort\":true,\"supportsStore\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"qwen\"}"),
    ModelSpec::new("kimi-k2.5", "Kimi K2.5").with_limits(262144, 98304).with_reasoning(true).with_input_image(true).with_compat("{\"supportsDeveloperRole\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"qwen\"}"),
    ModelSpec::new("kimi-k2.6", "Kimi K2.6").with_limits(262144, 262144).with_reasoning(true).with_input_image(true).with_compat("{\"supportsDeveloperRole\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"qwen\"}"),
    ModelSpec::new("kimi-k2.7-code", "Kimi K2.7 Code").with_limits(262144, 262144).with_reasoning(true).with_input_image(true).with_compat("{\"supportsDeveloperRole\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"qwen\"}"),
    ModelSpec::new("qwen3.6-flash", "Qwen3.6 Flash").with_limits(1000000, 65536).with_reasoning(true).with_input_image(true).with_compat("{\"supportsDeveloperRole\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"qwen\"}"),
    ModelSpec::new("qwen3.6-plus", "Qwen3.6 Plus").with_limits(1000000, 65536).with_reasoning(true).with_input_image(true).with_compat("{\"supportsDeveloperRole\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"qwen\"}"),
    ModelSpec::new("qwen3.7-max", "Qwen3.7 Max").with_limits(1000000, 131072).with_reasoning(true).with_input_image(false).with_compat("{\"supportsDeveloperRole\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"qwen\"}"),
    ModelSpec::new("qwen3.7-plus", "Qwen3.7 Plus").with_limits(1000000, 65536).with_reasoning(true).with_input_image(true).with_compat("{\"supportsDeveloperRole\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"qwen\"}"),
    ModelSpec::new("qwen3.8-flash", "Qwen3.8 Flash").with_limits(1000000, 131072).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, None), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"supportsDeveloperRole\":false,\"supportsReasoningEffort\":true,\"supportsStore\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"qwen\"}"),
    ModelSpec::new("qwen3.8-max", "Qwen3.8 Max").with_limits(1000000, 131072).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, None), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"supportsDeveloperRole\":false,\"supportsReasoningEffort\":true,\"supportsStore\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"qwen\"}"),
];

pub(crate) const QWEN_TOKEN_PLAN_CN_MODELS: &[ModelSpec] = &[
    ModelSpec::new("MiniMax-M2.5", "MiniMax-M2.5").with_limits(196608, 32768).with_reasoning(true).with_input_image(false).with_compat("{\"supportsDeveloperRole\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"qwen\"}"),
    ModelSpec::new("deepseek-v3.2", "DeepSeek V3.2").with_limits(131072, 65536).with_reasoning(true).with_input_image(false).with_compat("{\"supportsDeveloperRole\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"qwen\"}"),
    ModelSpec::new("deepseek-v4-flash", "DeepSeek V4 Flash").with_limits(1000000, 384000).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"supportsDeveloperRole\":false,\"supportsReasoningEffort\":true,\"supportsStore\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"qwen\"}"),
    ModelSpec::new("deepseek-v4-flash-0731", "DeepSeek V4 Flash 0731").with_limits(1000000, 384000).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"supportsDeveloperRole\":false,\"supportsReasoningEffort\":true,\"supportsStore\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"qwen\"}"),
    ModelSpec::new("deepseek-v4-pro", "DeepSeek V4 Pro").with_limits(1000000, 384000).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"supportsDeveloperRole\":false,\"supportsReasoningEffort\":true,\"supportsStore\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"qwen\"}"),
    ModelSpec::new("deepseek-v4-pro-0813", "DeepSeek V4 Pro 0813").with_limits(1000000, 384000).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"supportsDeveloperRole\":false,\"supportsReasoningEffort\":true,\"supportsStore\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"qwen\"}"),
    ModelSpec::new("deepseek-v4.1-flash", "DeepSeek V4.1 Flash").with_limits(1000000, 384000).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"supportsDeveloperRole\":false,\"supportsReasoningEffort\":true,\"supportsStore\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"qwen\"}"),
    ModelSpec::new("glm-5", "GLM-5").with_limits(202752, 16384).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"supportsDeveloperRole\":false,\"supportsReasoningEffort\":true,\"supportsStore\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"qwen\"}"),
    ModelSpec::new("glm-5.1", "GLM-5.1").with_limits(202752, 128000).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"supportsDeveloperRole\":false,\"supportsReasoningEffort\":true,\"supportsStore\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"qwen\"}"),
    ModelSpec::new("glm-5.2", "GLM-5.2").with_limits(1000000, 131072).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"supportsDeveloperRole\":false,\"supportsReasoningEffort\":true,\"supportsStore\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"qwen\"}"),
    ModelSpec::new("glm-5.3", "GLM-5.3").with_limits(1000000, 131072).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"supportsDeveloperRole\":false,\"supportsReasoningEffort\":true,\"supportsStore\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"qwen\"}"),
    ModelSpec::new("kimi-k2.5", "Kimi K2.5").with_limits(262144, 98304).with_reasoning(true).with_input_image(true).with_compat("{\"supportsDeveloperRole\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"qwen\"}"),
    ModelSpec::new("kimi-k2.6", "Kimi K2.6").with_limits(262144, 262144).with_reasoning(true).with_input_image(true).with_compat("{\"supportsDeveloperRole\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"qwen\"}"),
    ModelSpec::new("kimi-k2.7-code", "Kimi K2.7 Code").with_limits(262144, 262144).with_reasoning(true).with_input_image(true).with_compat("{\"supportsDeveloperRole\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"qwen\"}"),
    ModelSpec::new("qwen3.6-flash", "Qwen3.6 Flash").with_limits(1000000, 65536).with_reasoning(true).with_input_image(true).with_compat("{\"supportsDeveloperRole\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"qwen\"}"),
    ModelSpec::new("qwen3.6-plus", "Qwen3.6 Plus").with_limits(1000000, 65536).with_reasoning(true).with_input_image(true).with_compat("{\"supportsDeveloperRole\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"qwen\"}"),
    ModelSpec::new("qwen3.7-max", "Qwen3.7 Max").with_limits(1000000, 131072).with_reasoning(true).with_input_image(false).with_compat("{\"supportsDeveloperRole\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"qwen\"}"),
    ModelSpec::new("qwen3.7-plus", "Qwen3.7 Plus").with_limits(1000000, 65536).with_reasoning(true).with_input_image(true).with_compat("{\"supportsDeveloperRole\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"qwen\"}"),
    ModelSpec::new("qwen3.8-flash", "Qwen3.8 Flash").with_limits(1000000, 131072).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, None), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"supportsDeveloperRole\":false,\"supportsReasoningEffort\":true,\"supportsStore\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"qwen\"}"),
    ModelSpec::new("qwen3.8-max", "Qwen3.8 Max").with_limits(1000000, 131072).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, None), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"supportsDeveloperRole\":false,\"supportsReasoningEffort\":true,\"supportsStore\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"qwen\"}"),
];

pub(crate) const QWEN_TOKEN_PLAN_INDIVIDUAL_MODELS: &[ModelSpec] = &[
    ModelSpec::new("deepseek-v4-flash-0731", "DeepSeek V4 Flash 0731").with_limits(1000000, 384000).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"supportsDeveloperRole\":false,\"supportsReasoningEffort\":true,\"supportsStore\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"qwen\"}"),
    ModelSpec::new("deepseek-v4-pro", "DeepSeek V4 Pro").with_limits(1000000, 384000).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"supportsDeveloperRole\":false,\"supportsReasoningEffort\":true,\"supportsStore\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"qwen\"}"),
    ModelSpec::new("deepseek-v4-pro-0813", "DeepSeek V4 Pro 0813").with_limits(1000000, 384000).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"supportsDeveloperRole\":false,\"supportsReasoningEffort\":true,\"supportsStore\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"qwen\"}"),
    ModelSpec::new("glm-5.2", "GLM-5.2").with_limits(1000000, 131072).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"supportsDeveloperRole\":false,\"supportsReasoningEffort\":true,\"supportsStore\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"qwen\"}"),
    ModelSpec::new("qwen3.6-flash", "Qwen3.6 Flash").with_limits(1000000, 65536).with_reasoning(true).with_input_image(true).with_compat("{\"supportsDeveloperRole\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"qwen\"}"),
    ModelSpec::new("qwen3.7-max", "Qwen3.7 Max").with_limits(1000000, 131072).with_reasoning(true).with_input_image(false).with_compat("{\"supportsDeveloperRole\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"qwen\"}"),
    ModelSpec::new("qwen3.7-plus", "Qwen3.7 Plus").with_limits(1000000, 65536).with_reasoning(true).with_input_image(true).with_compat("{\"supportsDeveloperRole\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"qwen\"}"),
    ModelSpec::new("qwen3.8-flash", "Qwen3.8 Flash").with_limits(1000000, 131072).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, None), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"supportsDeveloperRole\":false,\"supportsReasoningEffort\":true,\"supportsStore\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"qwen\"}"),
    ModelSpec::new("qwen3.8-max", "Qwen3.8 Max").with_limits(1000000, 131072).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, None), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, None)]).with_compat("{\"supportsDeveloperRole\":false,\"supportsReasoningEffort\":true,\"supportsStore\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"qwen\"}"),
];

pub(crate) const RADIUS_MODELS: &[ModelSpec] = &[
    ModelSpec::new("balanced", "Balanced")
        .with_limits(1048576, 131072)
        .with_pricing(Pricing::micro_usd(3000000, 15000000, 300000, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, None),
            (ThinkingLevel::Minimal, None),
            (ThinkingLevel::Low, Some("low")),
            (ThinkingLevel::Medium, None),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, None),
            (ThinkingLevel::Max, Some("max")),
        ]),
    ModelSpec::new("cheap", "Cheap")
        .with_limits(1000000, 32768)
        .with_pricing(Pricing::micro_usd(300000, 1200000, 6000, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, Some("none")),
            (ThinkingLevel::Minimal, None),
            (ThinkingLevel::Low, Some("low")),
            (ThinkingLevel::Medium, None),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, None),
            (ThinkingLevel::Max, Some("max")),
        ]),
    ModelSpec::new("claude-fable-5", "Claude Fable 5")
        .with_limits(1000000, 128000)
        .with_pricing(Pricing::micro_usd(10000000, 50000000, 1000000, 12500000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, None),
            (ThinkingLevel::Xhigh, Some("xhigh")),
            (ThinkingLevel::Max, Some("max")),
        ]),
    ModelSpec::new("claude-fable-5-1", "Claude Fable 5.1")
        .with_limits(1000000, 128000)
        .with_pricing(Pricing::micro_usd(10000000, 50000000, 250000, 12500000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, None),
            (ThinkingLevel::Xhigh, Some("xhigh")),
            (ThinkingLevel::Max, Some("max")),
        ]),
    ModelSpec::new("claude-haiku-4-5", "Claude Haiku 4.5")
        .with_limits(200000, 64000)
        .with_pricing(Pricing::micro_usd(1000000, 5000000, 100000, 1250000))
        .with_reasoning(true)
        .with_input_image(true),
    ModelSpec::new("claude-haiku-5-5", "Claude Haiku 5.5")
        .with_limits(1000000, 128000)
        .with_pricing(Pricing::micro_usd(100000, 500000, 10000, 125000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, None),
            (ThinkingLevel::Minimal, None),
            (ThinkingLevel::Low, Some("low")),
            (ThinkingLevel::Medium, Some("medium")),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, Some("xhigh")),
            (ThinkingLevel::Max, Some("max")),
        ]),
    ModelSpec::new("claude-opus-4-5", "Claude Opus 4.5")
        .with_limits(200000, 64000)
        .with_pricing(Pricing::micro_usd(5000000, 25000000, 500000, 6250000))
        .with_reasoning(true)
        .with_input_image(true),
    ModelSpec::new("claude-opus-4-8", "Claude Opus 4.8")
        .with_limits(1000000, 128000)
        .with_pricing(Pricing::micro_usd(5000000, 25000000, 500000, 6250000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Xhigh, Some("xhigh")),
            (ThinkingLevel::Max, Some("max")),
        ]),
    ModelSpec::new("claude-opus-5", "Claude Opus 5")
        .with_limits(1000000, 128000)
        .with_pricing(Pricing::micro_usd(5000000, 25000000, 500000, 6250000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, None),
            (ThinkingLevel::Xhigh, Some("xhigh")),
            (ThinkingLevel::Max, Some("max")),
        ]),
    ModelSpec::new("claude-opus-5-5", "Claude Opus 5.5")
        .with_limits(1000000, 128000)
        .with_pricing(Pricing::micro_usd(4000000, 20000000, 200000, 5000000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, None),
            (ThinkingLevel::Minimal, None),
            (ThinkingLevel::Low, Some("low")),
            (ThinkingLevel::Medium, Some("medium")),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, Some("xhigh")),
            (ThinkingLevel::Max, Some("max")),
        ]),
    ModelSpec::new("claude-sonnet-4-5", "Claude Sonnet 4.5")
        .with_limits(200000, 64000)
        .with_pricing(Pricing::micro_usd(3000000, 15000000, 300000, 3750000))
        .with_reasoning(true)
        .with_input_image(true),
    ModelSpec::new("claude-sonnet-5", "Claude Sonnet 5")
        .with_limits(1000000, 128000)
        .with_pricing(Pricing::micro_usd(2000000, 10000000, 200000, 2500000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Xhigh, Some("xhigh")),
            (ThinkingLevel::Max, Some("max")),
        ]),
    ModelSpec::new("claude-sonnet-5-5", "Claude Sonnet 5.5")
        .with_limits(1000000, 128000)
        .with_pricing(Pricing::micro_usd(2000000, 10000000, 200000, 2500000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, None),
            (ThinkingLevel::Minimal, None),
            (ThinkingLevel::Low, Some("low")),
            (ThinkingLevel::Medium, Some("medium")),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, Some("xhigh")),
            (ThinkingLevel::Max, Some("max")),
        ]),
    ModelSpec::new("deepseek-v4.1-flash", "DeepSeek V4.1 Flash")
        .with_limits(1000000, 32768)
        .with_pricing(Pricing::micro_usd(300000, 1200000, 6000, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, Some("none")),
            (ThinkingLevel::Minimal, None),
            (ThinkingLevel::Low, Some("low")),
            (ThinkingLevel::Medium, None),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, None),
            (ThinkingLevel::Max, Some("max")),
        ]),
    ModelSpec::new("glm-5.3", "GLM-5.3")
        .with_limits(1000000, 131072)
        .with_pricing(Pricing::micro_usd(1400000, 4400000, 260000, 0))
        .with_reasoning(true)
        .with_input_image(false)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, None),
            (ThinkingLevel::Minimal, Some("minimal")),
            (ThinkingLevel::Low, Some("low")),
            (ThinkingLevel::Medium, Some("medium")),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, Some("xhigh")),
            (ThinkingLevel::Max, Some("xhigh")),
        ]),
    ModelSpec::new("glm-5.3-flash", "GLM-5.3 Flash")
        .with_limits(1000000, 131072)
        .with_pricing(Pricing::micro_usd(150000, 500000, 30000, 0))
        .with_reasoning(true)
        .with_input_image(false)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, None),
            (ThinkingLevel::Minimal, None),
            (ThinkingLevel::Low, Some("low")),
            (ThinkingLevel::Medium, None),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, None),
            (ThinkingLevel::Max, Some("max")),
        ]),
    ModelSpec::new("gpt-5.3-codex", "GPT 5.3 Codex")
        .with_limits(400000, 128000)
        .with_pricing(Pricing::micro_usd(1750000, 14000000, 175000, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, Some("none")),
            (ThinkingLevel::Minimal, None),
            (ThinkingLevel::Low, Some("low")),
            (ThinkingLevel::Medium, Some("medium")),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, Some("xhigh")),
            (ThinkingLevel::Max, None),
        ]),
    ModelSpec::new("gpt-5.4", "GPT 5.4")
        .with_limits(272000, 128000)
        .with_pricing(Pricing::micro_usd(2500000, 15000000, 250000, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, Some("none")),
            (ThinkingLevel::Minimal, None),
            (ThinkingLevel::Low, Some("low")),
            (ThinkingLevel::Medium, Some("medium")),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, Some("xhigh")),
            (ThinkingLevel::Max, None),
        ]),
    ModelSpec::new("gpt-5.4-mini", "GPT 5.4 Mini")
        .with_limits(400000, 128000)
        .with_pricing(Pricing::micro_usd(750000, 4500000, 75000, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, Some("none")),
            (ThinkingLevel::Minimal, None),
            (ThinkingLevel::Low, Some("low")),
            (ThinkingLevel::Medium, Some("medium")),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, Some("xhigh")),
            (ThinkingLevel::Max, None),
        ]),
    ModelSpec::new("gpt-5.5", "GPT 5.5")
        .with_limits(272000, 128000)
        .with_pricing(Pricing::micro_usd(5000000, 30000000, 500000, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, Some("none")),
            (ThinkingLevel::Minimal, None),
            (ThinkingLevel::Low, Some("low")),
            (ThinkingLevel::Medium, Some("medium")),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, Some("xhigh")),
            (ThinkingLevel::Max, None),
        ]),
    ModelSpec::new("gpt-5.6-luna", "GPT 5.6 Luna")
        .with_limits(272000, 128000)
        .with_pricing(Pricing::micro_usd(200000, 1200000, 20000, 250000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, Some("none")),
            (ThinkingLevel::Minimal, None),
            (ThinkingLevel::Low, Some("low")),
            (ThinkingLevel::Medium, Some("medium")),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, Some("xhigh")),
            (ThinkingLevel::Max, Some("max")),
        ]),
    ModelSpec::new("gpt-5.6-sol", "GPT 5.6 Sol")
        .with_limits(272000, 128000)
        .with_pricing(Pricing::micro_usd(4000000, 20000000, 400000, 5000000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, Some("none")),
            (ThinkingLevel::Minimal, None),
            (ThinkingLevel::Low, Some("low")),
            (ThinkingLevel::Medium, Some("medium")),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, Some("xhigh")),
            (ThinkingLevel::Max, Some("max")),
        ]),
    ModelSpec::new("gpt-5.6-terra", "GPT 5.6 Terra")
        .with_limits(272000, 128000)
        .with_pricing(Pricing::micro_usd(2000000, 12000000, 200000, 2500000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, Some("none")),
            (ThinkingLevel::Minimal, None),
            (ThinkingLevel::Low, Some("low")),
            (ThinkingLevel::Medium, Some("medium")),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, Some("xhigh")),
            (ThinkingLevel::Max, Some("max")),
        ]),
    ModelSpec::new("gpt-6-astra", "GPT 6 Astra")
        .with_limits(272000, 128000)
        .with_pricing(Pricing::micro_usd(10000000, 50000000, 1000000, 12500000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, None),
            (ThinkingLevel::Minimal, None),
            (ThinkingLevel::Low, Some("low")),
            (ThinkingLevel::Medium, Some("medium")),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, Some("xhigh")),
            (ThinkingLevel::Max, Some("max")),
        ]),
    ModelSpec::new("gpt-6-luna", "GPT 6 Luna")
        .with_limits(1050000, 128000)
        .with_pricing(Pricing::micro_usd(100000, 500000, 10000, 125000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, Some("none")),
            (ThinkingLevel::Minimal, None),
            (ThinkingLevel::Low, Some("low")),
            (ThinkingLevel::Medium, Some("medium")),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, Some("xhigh")),
            (ThinkingLevel::Max, Some("max")),
        ]),
    ModelSpec::new("gpt-6-sol", "GPT 6 Sol")
        .with_limits(1050000, 128000)
        .with_pricing(Pricing::micro_usd(2000000, 10000000, 200000, 2500000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, Some("none")),
            (ThinkingLevel::Minimal, None),
            (ThinkingLevel::Low, Some("low")),
            (ThinkingLevel::Medium, Some("medium")),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, Some("xhigh")),
            (ThinkingLevel::Max, Some("max")),
        ]),
    ModelSpec::new("grok-4.7", "Grok 4.7")
        .with_limits(500000, 500000)
        .with_pricing(Pricing::micro_usd(2000000, 6000000, 500000, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, None),
            (ThinkingLevel::Minimal, None),
            (ThinkingLevel::Low, Some("low")),
            (ThinkingLevel::Medium, Some("medium")),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, Some("xhigh")),
            (ThinkingLevel::Max, None),
        ]),
    ModelSpec::new("kimi-k3", "Kimi K3")
        .with_limits(1048576, 131072)
        .with_pricing(Pricing::micro_usd(3000000, 15000000, 300000, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, None),
            (ThinkingLevel::Minimal, None),
            (ThinkingLevel::Low, Some("low")),
            (ThinkingLevel::Medium, None),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, None),
            (ThinkingLevel::Max, Some("max")),
        ]),
    ModelSpec::new("precise", "Precise")
        .with_limits(272000, 128000)
        .with_pricing(Pricing::micro_usd(4000000, 20000000, 400000, 5000000))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, Some("none")),
            (ThinkingLevel::Minimal, None),
            (ThinkingLevel::Low, Some("low")),
            (ThinkingLevel::Medium, Some("medium")),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, Some("xhigh")),
            (ThinkingLevel::Max, Some("max")),
        ]),
];

pub(crate) const TOGETHER_MODELS: &[ModelSpec] = &[
    ModelSpec::new("MiniMaxAI/MiniMax-M2.7", "MiniMax-M2.7").with_limits(196608, 131072).with_pricing(Pricing::micro_usd(300000, 1200000, 60000, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None)]).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":false}"),
    ModelSpec::new("MiniMaxAI/MiniMax-M3", "MiniMax-M3").with_limits(524288, 250000).with_pricing(Pricing::micro_usd(300000, 1200000, 60000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None)]).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":false,\"thinkingFormat\":\"together\"}"),
    ModelSpec::new("Qwen/Qwen2.5-7B-Instruct-Turbo", "Qwen 2.5 7B Instruct Turbo").with_limits(32768, 32768).with_pricing(Pricing::micro_usd(300000, 300000, 0, 0)).with_reasoning(false).with_input_image(false).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":false,\"thinkingFormat\":\"together\"}"),
    ModelSpec::new("Qwen/Qwen3.5-9B", "Qwen3.5 9B").with_limits(262144, 65536).with_pricing(Pricing::micro_usd(170000, 250000, 0, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None)]).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":false,\"thinkingFormat\":\"together\"}"),
    ModelSpec::new("Qwen/Qwen3.6-Plus", "Qwen3.6 Plus").with_limits(1000000, 500000).with_pricing(Pricing::micro_usd(500000, 3000000, 0, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None)]).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":false,\"thinkingFormat\":\"together\"}"),
    ModelSpec::new("Qwen/Qwen3.7-Max", "Qwen3.7 Max").with_limits(1000000, 500000).with_pricing(Pricing::micro_usd(1250000, 3750000, 125000, 0)).with_reasoning(false).with_input_image(false).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":false,\"thinkingFormat\":\"together\"}"),
    ModelSpec::new("deepseek-ai/DeepSeek-V4-Flash-0731", "DeepSeek V4 Flash 0731").with_limits(1048576, 384000).with_pricing(Pricing::micro_usd(140000, 280000, 30000, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None)]).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":false,\"thinkingFormat\":\"together\"}"),
    ModelSpec::new("deepseek-ai/DeepSeek-V4-Pro-0813", "DeepSeek V4 Pro 0813").with_limits(1048576, 384000).with_pricing(Pricing::micro_usd(1320000, 3960000, 130000, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None)]).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":true,\"supportsStore\":false,\"supportsStrictMode\":false,\"thinkingFormat\":\"together\"}"),
    ModelSpec::new("deepseek-ai/DeepSeek-V4.1-Flash", "DeepSeek V4.1 Flash").with_limits(1048576, 384000).with_pricing(Pricing::micro_usd(300000, 1200000, 6000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None)]).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":false,\"thinkingFormat\":\"together\"}"),
    ModelSpec::new("meta-llama/Llama-3.3-70B-Instruct-Turbo", "Llama 3.3 70B").with_limits(131072, 131072).with_pricing(Pricing::micro_usd(1040000, 1040000, 0, 0)).with_reasoning(false).with_input_image(false).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":false,\"thinkingFormat\":\"together\"}"),
    ModelSpec::new("moonshotai/Kimi-K3", "Kimi K3").with_limits(1048576, 131072).with_pricing(Pricing::micro_usd(3000000, 15000000, 300000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None)]).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":false,\"thinkingFormat\":\"together\"}"),
    ModelSpec::new("nvidia/nemotron-3-ultra-550b-a55b", "Nemotron 3 Ultra 550B A55B").with_limits(512300, 512300).with_pricing(Pricing::micro_usd(600000, 3600000, 200000, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None)]).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":false,\"thinkingFormat\":\"together\"}"),
    ModelSpec::new("openai/gpt-oss-120b", "GPT OSS 120B").with_limits(131072, 131072).with_pricing(Pricing::micro_usd(150000, 600000, 0, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, Some("medium")), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":true,\"supportsStore\":false,\"supportsStrictMode\":false,\"thinkingFormat\":\"openai\"}"),
    ModelSpec::new("thinkingmachines/Inkling", "Inkling").with_limits(524288, 131072).with_pricing(Pricing::micro_usd(1000000, 4050000, 170000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None)]).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":false,\"thinkingFormat\":\"together\"}"),
    ModelSpec::new("zai-org/GLM-5.2", "GLM-5.2").with_limits(1048575, 164000).with_pricing(Pricing::micro_usd(1400000, 4400000, 260000, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None)]).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":false,\"thinkingFormat\":\"together\"}"),
    ModelSpec::new("zai-org/GLM-5.3", "GLM-5.3").with_limits(1048576, 262144).with_pricing(Pricing::micro_usd(1400000, 4400000, 260000, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None)]).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":false,\"thinkingFormat\":\"together\"}"),
    ModelSpec::new("zai-org/GLM-5.3-Flash", "GLM-5.3-Flash").with_limits(1048575, 400000).with_pricing(Pricing::micro_usd(150000, 500000, 30000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None)]).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsLongCacheRetention\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":false,\"thinkingFormat\":\"together\"}"),
];

pub(crate) const VERCEL_AI_GATEWAY_MODELS: &[ModelSpec] = &[
    ModelSpec::new("alibaba/qwen-3-14b", "Qwen3-14B").with_limits(40960, 16384).with_pricing(Pricing::micro_usd(120000, 240000, 0, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("alibaba/qwen-3-235b", "Qwen3 235B A22B").with_limits(262144, 16384).with_pricing(Pricing::micro_usd(220000, 880000, 0, 0)).with_reasoning(false).with_input_image(false).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("alibaba/qwen-3-30b", "Qwen3-30B-A3B").with_limits(40960, 16384).with_pricing(Pricing::micro_usd(120000, 500000, 0, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("alibaba/qwen-3-32b", "Qwen 3 32B").with_limits(128000, 8192).with_pricing(Pricing::micro_usd(150000, 600000, 0, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("alibaba/qwen3-coder", "Qwen3 Coder 480B A35B Instruct").with_limits(262144, 32768).with_pricing(Pricing::micro_usd(220000, 1800000, 22000, 0)).with_reasoning(false).with_input_image(false).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("alibaba/qwen3-coder-30b-a3b", "Qwen 3 Coder 30B A3B Instruct").with_limits(262144, 8192).with_pricing(Pricing::micro_usd(150000, 600000, 0, 0)).with_reasoning(false).with_input_image(false).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("alibaba/qwen3-coder-next", "Qwen3 Coder Next").with_limits(256000, 256000).with_pricing(Pricing::micro_usd(500000, 1200000, 0, 0)).with_reasoning(false).with_input_image(false).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("alibaba/qwen3-max-thinking", "Qwen 3 Max Thinking").with_limits(256000, 65536).with_pricing(Pricing::micro_usd(1200000, 6000000, 240000, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("alibaba/qwen3-next-80b-a3b-instruct", "Qwen3 Next 80B A3B Instruct").with_limits(262114, 262114).with_pricing(Pricing::micro_usd(150000, 1200000, 0, 0)).with_reasoning(false).with_input_image(false).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("alibaba/qwen3-next-80b-a3b-thinking", "Qwen3 Next 80B A3B Thinking").with_limits(262144, 262144).with_pricing(Pricing::micro_usd(150000, 1200000, 0, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("alibaba/qwen3-vl-instruct", "Qwen3 VL 235B A22B Instruct").with_limits(262144, 262144).with_pricing(Pricing::micro_usd(200000, 880000, 110000, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("alibaba/qwen3.5-flash", "Qwen 3.5 Flash").with_limits(1000000, 64000).with_pricing(Pricing::micro_usd(100000, 400000, 10000, 125000)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("alibaba/qwen3.5-plus", "Qwen 3.5 Plus").with_limits(1000000, 64000).with_pricing(Pricing::micro_usd(400000, 2400000, 40000, 500000)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("alibaba/qwen3.6-27b", "Qwen 3.6 27B").with_limits(256000, 256000).with_pricing(Pricing::micro_usd(600000, 3600000, 0, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("alibaba/qwen3.6-plus", "Qwen 3.6 Plus").with_limits(1000000, 64000).with_pricing(Pricing::micro_usd(500000, 3000000, 50000, 625000)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("alibaba/qwen3.7-flash", "Qwen 3.7 Flash").with_limits(991000, 64000).with_pricing(Pricing::micro_usd(30000, 130000, 6000, 38000)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("alibaba/qwen3.7-max", "Qwen 3.7 Max").with_limits(991000, 64000).with_pricing(Pricing::micro_usd(2500000, 7500000, 500000, 3125000)).with_reasoning(true).with_input_image(false).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("alibaba/qwen3.7-plus", "Qwen 3.7 Plus").with_limits(1000000, 64000).with_pricing(Pricing::micro_usd(400000, 1600000, 80000, 500000)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("alibaba/qwen3.8-2.4t-a95b", "Qwen3.8 2.4T A95B").with_limits(262144, 128000).with_pricing(Pricing::micro_usd(2000000, 6000000, 250000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("alibaba/qwen3.8-27b", "Qwen3.8 27B").with_limits(1000000, 131072).with_pricing(Pricing::micro_usd(500000, 3000000, 100000, 625000)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("alibaba/qwen3.8-flash", "Qwen 3.8 Flash").with_limits(991000, 128000).with_pricing(Pricing::micro_usd(150000, 470000, 16000, 200000)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("alibaba/qwen3.8-max", "Qwen 3.8 Max").with_limits(262144, 128000).with_pricing(Pricing::micro_usd(2000000, 6000000, 250000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("alibaba/qwen3.8-max-0902", "Qwen3.8 Max 0902").with_limits(991000, 128000).with_pricing(Pricing::micro_usd(2000000, 6000000, 250000, 2500000)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("alibaba/qwen3.8-max-prime", "Qwen 3.8 Max Prime").with_limits(1000000, 131072).with_pricing(Pricing::micro_usd(4000000, 12000000, 500000, 5000000)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("alibaba/qwen3.8-omni-flash", "Qwen 3.8 Omni Flash").with_limits(1000000, 131072).with_pricing(Pricing::micro_usd(150000, 470000, 16000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("amazon/nova-2-lite", "Nova 2 Lite").with_limits(1000000, 1000000).with_pricing(Pricing::micro_usd(300000, 2500000, 75000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("amazon/nova-lite", "Nova Lite").with_limits(300000, 8192).with_pricing(Pricing::micro_usd(60000, 240000, 0, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("amazon/nova-micro", "Nova Micro").with_limits(128000, 8192).with_pricing(Pricing::micro_usd(35000, 140000, 0, 0)).with_reasoning(false).with_input_image(false).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("amazon/nova-pro", "Nova Pro").with_limits(300000, 8192).with_pricing(Pricing::micro_usd(800000, 3200000, 0, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("anthropic/claude-fable-5", "Claude Fable 5").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(10000000, 50000000, 1000000, 12500000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"allowEmptySignature\":true,\"forceAdaptiveThinking\":true}"),
    ModelSpec::new("anthropic/claude-fable-5-batch", "Claude Fable 5 (Batch)").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(5000000, 25000000, 500000, 6250000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"allowEmptySignature\":true,\"forceAdaptiveThinking\":true}"),
    ModelSpec::new("anthropic/claude-fable-5.1", "Claude Fable 5.1").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(10000000, 50000000, 250000, 12500000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"allowEmptySignature\":true,\"forceAdaptiveThinking\":true}"),
    ModelSpec::new("anthropic/claude-fable-5.1-batch", "Claude Fable 5.1 (Batch)").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(5000000, 25000000, 125000, 6250000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"allowEmptySignature\":true,\"forceAdaptiveThinking\":true}"),
    ModelSpec::new("anthropic/claude-haiku-4.5", "Claude Haiku 4.5").with_limits(200000, 64000).with_pricing(Pricing::micro_usd(1000000, 5000000, 100000, 1250000)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("anthropic/claude-haiku-4.5-batch", "Claude Haiku 4.5 (Batch)").with_limits(200000, 64000).with_pricing(Pricing::micro_usd(500000, 2500000, 50000, 625000)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("anthropic/claude-haiku-5.5", "Claude Haiku 5.5").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(100000, 500000, 10000, 125000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"allowEmptySignature\":true,\"forceAdaptiveThinking\":true,\"supportsTemperature\":false}"),
    ModelSpec::new("anthropic/claude-haiku-5.5-batch", "Claude Haiku 5.5 (Batch)").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(50000, 250000, 5000, 62500)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"allowEmptySignature\":true,\"forceAdaptiveThinking\":true,\"supportsTemperature\":false}"),
    ModelSpec::new("anthropic/claude-opus-4.5", "Claude Opus 4.5").with_limits(200000, 64000).with_pricing(Pricing::micro_usd(5000000, 25000000, 500000, 6250000)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("anthropic/claude-opus-4.5-batch", "Claude Opus 4.5 (Batch)").with_limits(200000, 64000).with_pricing(Pricing::micro_usd(2500000, 12500000, 250000, 3125000)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("anthropic/claude-opus-4.6", "Claude Opus 4.6").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(5000000, 25000000, 500000, 6250000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Max, Some("max"))]).with_compat("{\"allowEmptySignature\":true,\"forceAdaptiveThinking\":true}"),
    ModelSpec::new("anthropic/claude-opus-4.6-batch", "Claude Opus 4.6 (Batch)").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(2500000, 12500000, 250000, 3125000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Max, Some("max"))]).with_compat("{\"allowEmptySignature\":true,\"forceAdaptiveThinking\":true}"),
    ModelSpec::new("anthropic/claude-opus-4.7", "Claude Opus 4.7").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(5000000, 25000000, 500000, 6250000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"allowEmptySignature\":true,\"forceAdaptiveThinking\":true,\"supportsTemperature\":false}"),
    ModelSpec::new("anthropic/claude-opus-4.7-batch", "Claude Opus 4.7 (Batch)").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(2500000, 12500000, 250000, 3125000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"allowEmptySignature\":true,\"forceAdaptiveThinking\":true,\"supportsTemperature\":false}"),
    ModelSpec::new("anthropic/claude-opus-4.8", "Claude Opus 4.8").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(5000000, 25000000, 500000, 6250000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"allowEmptySignature\":true,\"forceAdaptiveThinking\":true,\"supportsTemperature\":false}"),
    ModelSpec::new("anthropic/claude-opus-4.8-batch", "Claude Opus 4.8 (Batch)").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(2500000, 12500000, 250000, 3125000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"allowEmptySignature\":true,\"forceAdaptiveThinking\":true,\"supportsTemperature\":false}"),
    ModelSpec::new("anthropic/claude-opus-4.8-fast", "Claude Opus 4.8 (Fast)").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(10000000, 50000000, 1000000, 12500000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"allowEmptySignature\":true,\"forceAdaptiveThinking\":true,\"supportsTemperature\":false}"),
    ModelSpec::new("anthropic/claude-opus-5", "Claude Opus 5").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(5000000, 25000000, 500000, 6250000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"allowEmptySignature\":true,\"forceAdaptiveThinking\":true,\"supportsTemperature\":false}"),
    ModelSpec::new("anthropic/claude-opus-5-batch", "Claude Opus 5 (Batch)").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(2500000, 12500000, 250000, 3125000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"allowEmptySignature\":true,\"forceAdaptiveThinking\":true,\"supportsTemperature\":false}"),
    ModelSpec::new("anthropic/claude-opus-5-fast", "Claude Opus 5 (Fast)").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(10000000, 50000000, 1000000, 12500000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"allowEmptySignature\":true,\"forceAdaptiveThinking\":true,\"supportsTemperature\":false}"),
    ModelSpec::new("anthropic/claude-opus-5.5", "Claude Opus 5.5").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(4000000, 20000000, 200000, 5000000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"allowEmptySignature\":true,\"forceAdaptiveThinking\":true,\"supportsTemperature\":false}"),
    ModelSpec::new("anthropic/claude-opus-5.5-batch", "Claude Opus 5.5 (Batch)").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(2000000, 10000000, 100000, 2500000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"allowEmptySignature\":true,\"forceAdaptiveThinking\":true,\"supportsTemperature\":false}"),
    ModelSpec::new("anthropic/claude-opus-5.5-fast", "Claude Opus 5.5 (Fast)").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(8000000, 40000000, 400000, 10000000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"allowEmptySignature\":true,\"forceAdaptiveThinking\":true,\"supportsTemperature\":false}"),
    ModelSpec::new("anthropic/claude-sonnet-4", "Claude Sonnet 4").with_limits(1000000, 64000).with_pricing(Pricing::micro_usd(3000000, 15000000, 300000, 3750000)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("anthropic/claude-sonnet-4.5", "Claude Sonnet 4.5").with_limits(1000000, 64000).with_pricing(Pricing::micro_usd(3000000, 15000000, 300000, 3750000)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("anthropic/claude-sonnet-4.5-batch", "Claude Sonnet 4.5 (Batch)").with_limits(1000000, 64000).with_pricing(Pricing::micro_usd(1500000, 7500000, 150000, 1875000)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("anthropic/claude-sonnet-4.6", "Claude Sonnet 4.6").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(3000000, 15000000, 300000, 3750000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Max, Some("max"))]).with_compat("{\"allowEmptySignature\":true,\"forceAdaptiveThinking\":true}"),
    ModelSpec::new("anthropic/claude-sonnet-4.6-batch", "Claude Sonnet 4.6 (Batch)").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(1500000, 7500000, 150000, 1875000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Max, Some("max"))]).with_compat("{\"allowEmptySignature\":true,\"forceAdaptiveThinking\":true}"),
    ModelSpec::new("anthropic/claude-sonnet-5", "Claude Sonnet 5").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(2000000, 10000000, 200000, 2500000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"allowEmptySignature\":true,\"forceAdaptiveThinking\":true}"),
    ModelSpec::new("anthropic/claude-sonnet-5-batch", "Claude Sonnet 5 (Batch)").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(1000000, 5000000, 100000, 1250000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"allowEmptySignature\":true,\"forceAdaptiveThinking\":true}"),
    ModelSpec::new("anthropic/claude-sonnet-5.5", "Claude Sonnet 5.5").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(2000000, 10000000, 100000, 2500000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"allowEmptySignature\":true,\"forceAdaptiveThinking\":true,\"supportsTemperature\":false}"),
    ModelSpec::new("anthropic/claude-sonnet-5.5-batch", "Claude Sonnet 5.5 (Batch)").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(1000000, 5000000, 50000, 1250000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"allowEmptySignature\":true,\"forceAdaptiveThinking\":true,\"supportsTemperature\":false}"),
    ModelSpec::new("arcee-ai/trinity-large-thinking", "Trinity Large Thinking").with_limits(262100, 80000).with_pricing(Pricing::micro_usd(250000, 800000, 0, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("bytedance/seed-1.6", "Seed 1.6").with_limits(256000, 32000).with_pricing(Pricing::micro_usd(250000, 2000000, 50000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("bytedance/seed-1.8", "Bytedance Seed 1.8").with_limits(256000, 64000).with_pricing(Pricing::micro_usd(250000, 2000000, 50000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("bytedance/seed-2.1-turbo", "Seed 2.1 Turbo").with_limits(262144, 262144).with_pricing(Pricing::micro_usd(500000, 2500000, 100000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("callstack/apex", "Apex").with_limits(262144, 131072).with_pricing(Pricing::micro_usd(500000, 3000000, 200000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("cohere/command-a", "Command A").with_limits(256000, 8000).with_pricing(Pricing::micro_usd(2500000, 10000000, 0, 0)).with_reasoning(false).with_input_image(false).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("deepseek/deepseek-r1", "DeepSeek-R1").with_limits(128000, 8192).with_pricing(Pricing::micro_usd(1350000, 5400000, 0, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("deepseek/deepseek-v3.1", "DeepSeek V3.1").with_limits(163840, 128000).with_pricing(Pricing::micro_usd(250000, 950000, 130000, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("deepseek/deepseek-v3.2", "DeepSeek V3.2").with_limits(128000, 8000).with_pricing(Pricing::micro_usd(620000, 1850000, 0, 0)).with_reasoning(false).with_input_image(false).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("deepseek/deepseek-v3.2-thinking", "DeepSeek V3.2 Thinking").with_limits(128000, 8000).with_pricing(Pricing::micro_usd(620000, 1850000, 0, 0)).with_reasoning(false).with_input_image(false).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("deepseek/deepseek-v4-flash", "DeepSeek V4 Flash").with_limits(1000000, 384000).with_pricing(Pricing::micro_usd(130000, 260000, 28000, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("deepseek/deepseek-v4-flash-0731", "DeepSeek V4 Flash 0731").with_limits(1000000, 384000).with_pricing(Pricing::micro_usd(76000, 153000, 14000, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("deepseek/deepseek-v4-flash-vision-exp", "DeepSeek V4 Flash Vision Exp").with_limits(1048576, 1048576).with_pricing(Pricing::micro_usd(215600, 646800, 6800, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("deepseek/deepseek-v4-pro", "DeepSeek V4 Pro").with_limits(1000000, 384000).with_pricing(Pricing::micro_usd(660000, 1980000, 22000, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("deepseek/deepseek-v4-pro-0813", "DeepSeek V4 Pro 0813").with_limits(1000000, 384000).with_pricing(Pricing::micro_usd(660000, 1980000, 66000, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("deepseek/deepseek-v4.1-flash", "DeepSeek V4.1 Flash").with_limits(1048576, 32768).with_pricing(Pricing::micro_usd(300000, 1200000, 7000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("deepseek/deepseek-v4.1-flash-fast", "DeepSeek V4.1 Flash Fast").with_limits(1048576, 32768).with_pricing(Pricing::micro_usd(600000, 2400000, 14000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("fireworks/ember-1", "Ember-1").with_limits(1048576, 1048576).with_pricing(Pricing::micro_usd(3000000, 15000000, 300000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("google/gemini-2.5-flash", "Gemini 2.5 Flash").with_limits(1000000, 65535).with_pricing(Pricing::micro_usd(300000, 2500000, 30000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("google/gemini-2.5-flash-batch", "Gemini 2.5 Flash (Batch)").with_limits(1000000, 64000).with_pricing(Pricing::micro_usd(150000, 1250000, 30000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("google/gemini-2.5-flash-lite", "Gemini 2.5 Flash Lite").with_limits(1048576, 65535).with_pricing(Pricing::micro_usd(100000, 400000, 10000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("google/gemini-2.5-flash-lite-batch", "Gemini 2.5 Flash Lite (Batch)").with_limits(1048576, 65535).with_pricing(Pricing::micro_usd(50000, 200000, 10000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("google/gemini-2.5-pro", "Gemini 2.5 Pro").with_limits(1048576, 65535).with_pricing(Pricing::micro_usd(1250000, 10000000, 125000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("google/gemini-2.5-pro-batch", "Gemini 2.5 Pro (Batch)").with_limits(1048576, 65535).with_pricing(Pricing::micro_usd(625000, 5000000, 125000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("google/gemini-3-flash", "Gemini 3 Flash").with_limits(1000000, 65000).with_pricing(Pricing::micro_usd(500000, 3000000, 50000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("google/gemini-3-flash-batch", "Gemini 3 Flash (Batch)").with_limits(1000000, 64000).with_pricing(Pricing::micro_usd(250000, 1500000, 50000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("google/gemini-3.1-flash-lite", "Gemini 3.1 Flash Lite").with_limits(1000000, 65000).with_pricing(Pricing::micro_usd(250000, 1500000, 30000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("google/gemini-3.1-flash-lite-batch", "Gemini 3.1 Flash Lite (Batch)").with_limits(1000000, 65000).with_pricing(Pricing::micro_usd(125000, 750000, 15000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("google/gemini-3.1-pro-preview", "Gemini 3.1 Pro Preview").with_limits(1000000, 64000).with_pricing(Pricing::micro_usd(2000000, 12000000, 200000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("google/gemini-3.1-pro-preview-batch", "Gemini 3.1 Pro Preview (Batch)").with_limits(1000000, 64000).with_pricing(Pricing::micro_usd(1000000, 6000000, 200000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("google/gemini-3.5-flash", "Gemini 3.5 Flash").with_limits(1000000, 64000).with_pricing(Pricing::micro_usd(1500000, 9000000, 150000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("google/gemini-3.5-flash-batch", "Gemini 3.5 Flash (Batch)").with_limits(1000000, 64000).with_pricing(Pricing::micro_usd(750000, 4500000, 75000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("google/gemini-3.5-flash-lite", "Gemini 3.5 Flash Lite").with_limits(1000000, 65000).with_pricing(Pricing::micro_usd(300000, 2500000, 30000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("google/gemini-3.5-flash-lite-batch", "Gemini 3.5 Flash Lite (Batch)").with_limits(1000000, 65000).with_pricing(Pricing::micro_usd(150000, 1250000, 15000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("google/gemini-3.6-flash", "Gemini 3.6 Flash").with_limits(1000000, 64000).with_pricing(Pricing::micro_usd(750000, 3750000, 75000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("google/gemini-3.6-flash-batch", "Gemini 3.6 Flash (Batch)").with_limits(1000000, 64000).with_pricing(Pricing::micro_usd(375000, 1875000, 37500, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("google/gemini-3.7-flash", "Gemini 3.7 Flash").with_limits(1000000, 65535).with_pricing(Pricing::micro_usd(750000, 3750000, 75000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("google/gemini-3.7-flash-batch", "Gemini 3.7 Flash (Batch)").with_limits(1000000, 65535).with_pricing(Pricing::micro_usd(375000, 1875000, 37500, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("google/gemini-3.8-flash", "Gemini 3.8 Flash").with_limits(1000000, 65535).with_pricing(Pricing::micro_usd(750000, 3750000, 75000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("google/gemini-4-argon", "Gemini 4 Argon").with_limits(1000000, 1000000).with_pricing(Pricing::micro_usd(2000000, 10000000, 100000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("google/gemma-4-26b-a4b-it", "Google Gemma 4 26B A4B").with_limits(262144, 131072).with_pricing(Pricing::micro_usd(150000, 600000, 15000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("google/gemma-4-31b-it", "Gemma 4 31B IT").with_limits(262144, 131072).with_pricing(Pricing::micro_usd(140000, 400000, 0, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("inception/mercury-2", "Mercury 2").with_limits(128000, 128000).with_pricing(Pricing::micro_usd(250000, 750000, 25000, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("inception/mercury-2.5", "Mercury 2.5").with_limits(260000, 65536).with_pricing(Pricing::micro_usd(40000, 150000, 4000, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("inception/mercury-coder-small", "Mercury Coder Small Beta").with_limits(32000, 16384).with_pricing(Pricing::micro_usd(250000, 1000000, 0, 0)).with_reasoning(false).with_input_image(false).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("inclusionai/ling-3.0-flash", "Ling 3.0 Flash").with_limits(256000, 32000).with_pricing(Pricing::micro_usd(21000, 63000, 4200, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("inclusionai/ling-3.0-flash-fin", "Ling 3.0 Flash Fin").with_limits(256000, 32000).with_pricing(Pricing::micro_usd(75000, 220000, 15000, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("inclusionai/ling-3.0-flash-sante", "Ling 3.0 Flash Sante").with_limits(256000, 32000).with_pricing(Pricing::micro_usd(75000, 220000, 15000, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("inclusionai/ling-3.0-flash-vl", "Ling 3.0 Flash VL").with_limits(256000, 32000).with_pricing(Pricing::micro_usd(75000, 220000, 15000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("inclusionai/ling-3.1-flash", "Ling 3.1 Flash").with_limits(262144, 32768).with_pricing(Pricing::micro_usd(300000, 900000, 60000, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("interfaze/interfaze-beta", "Interfaze Beta").with_limits(1000000, 32000).with_pricing(Pricing::micro_usd(1500000, 3500000, 0, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("liquid/lfm2.5-24b-a2b", "LFM2.5-24B-A2B").with_limits(128000, 8200).with_pricing(Pricing::micro_usd(50000, 700000, 25000, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("meituan/longcat-2.5-preview", "LongCat 2.5 Preview").with_limits(1048576, 131072).with_pricing(Pricing::micro_usd(300000, 1200000, 6000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("meta/llama-3.1-70b", "Llama 3.1 70B Instruct").with_limits(128000, 8192).with_pricing(Pricing::micro_usd(720000, 720000, 0, 0)).with_reasoning(false).with_input_image(false).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("meta/llama-3.1-8b", "Llama 3.1 8B Instruct").with_limits(128000, 8192).with_pricing(Pricing::micro_usd(220000, 220000, 0, 0)).with_reasoning(false).with_input_image(false).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("meta/llama-3.3-70b", "Llama 3.3 70B Instruct").with_limits(128000, 8192).with_pricing(Pricing::micro_usd(720000, 720000, 0, 0)).with_reasoning(false).with_input_image(false).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("meta/llama-4-maverick", "Llama 4 Maverick 17B Instruct").with_limits(128000, 8192).with_pricing(Pricing::micro_usd(240000, 970000, 0, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("meta/llama-4-scout", "Llama 4 Scout 17B Instruct").with_limits(128000, 8192).with_pricing(Pricing::micro_usd(170000, 660000, 0, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("meta/muse-glimmer-30b", "Muse Glimmer 30B").with_limits(131072, 131072).with_pricing(Pricing::micro_usd(350000, 1500000, 40000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("meta/muse-spark-1.1", "Muse Spark 1.1").with_limits(1048576, 1048576).with_pricing(Pricing::micro_usd(1250000, 4250000, 150000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("meta/muse-spark-1.2", "Muse Spark 1.2").with_limits(1048576, 1048576).with_pricing(Pricing::micro_usd(1250000, 4250000, 150000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("meta/muse-spark-1.2-contributor", "Muse Spark 1.2 Contributor").with_limits(1048576, 1048576).with_pricing(Pricing::micro_usd(100000, 200000, 2000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("meta/muse-spark-1.3", "Muse Spark 1.3").with_limits(1048576, 1048576).with_pricing(Pricing::micro_usd(1250000, 4250000, 150000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("meta/muse-spark-1.3-contributor", "Muse Spark 1.3 Contributor").with_limits(1048576, 1048576).with_pricing(Pricing::micro_usd(100000, 200000, 2000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("meta/muse-spark-open", "Muse Spark Open").with_limits(1048576, 1048576).with_pricing(Pricing::micro_usd(1250000, 4250000, 150000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("meta/muse-wonder-1.0", "Muse Wonder").with_limits(1048576, 1048576).with_pricing(Pricing::micro_usd(4000000, 20000000, 200000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("minimax/minimax-m2", "MiniMax M2").with_limits(205000, 205000).with_pricing(Pricing::micro_usd(300000, 1200000, 30000, 375000)).with_reasoning(true).with_input_image(false).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("minimax/minimax-m2.1", "MiniMax M2.1").with_limits(204800, 131072).with_pricing(Pricing::micro_usd(300000, 1200000, 30000, 375000)).with_reasoning(true).with_input_image(false).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("minimax/minimax-m2.1-lightning", "MiniMax M2.1 Lightning").with_limits(204800, 131072).with_pricing(Pricing::micro_usd(300000, 2400000, 30000, 375000)).with_reasoning(true).with_input_image(false).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("minimax/minimax-m2.5", "MiniMax M2.5").with_limits(204800, 131000).with_pricing(Pricing::micro_usd(300000, 1200000, 30000, 375000)).with_reasoning(true).with_input_image(false).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("minimax/minimax-m2.5-highspeed", "MiniMax M2.5 High Speed").with_limits(204800, 131000).with_pricing(Pricing::micro_usd(600000, 2400000, 30000, 375000)).with_reasoning(true).with_input_image(false).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("minimax/minimax-m2.7", "MiniMax M2.7").with_limits(204800, 131000).with_pricing(Pricing::micro_usd(300000, 1200000, 60000, 375000)).with_reasoning(true).with_input_image(false).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("minimax/minimax-m2.7-highspeed", "MiniMax M2.7 High Speed").with_limits(204800, 131100).with_pricing(Pricing::micro_usd(600000, 2400000, 60000, 375000)).with_reasoning(true).with_input_image(false).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("minimax/minimax-m3", "MiniMax M3").with_limits(512000, 512000).with_pricing(Pricing::micro_usd(300000, 1200000, 60000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("mistral/codestral", "Mistral Codestral").with_limits(128000, 4000).with_pricing(Pricing::micro_usd(300000, 900000, 30000, 0)).with_reasoning(false).with_input_image(false).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("mistral/ministral-14b", "Ministral 14B").with_limits(262144, 256000).with_pricing(Pricing::micro_usd(200000, 200000, 20000, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("mistral/ministral-3b", "Ministral 3B").with_limits(131072, 4000).with_pricing(Pricing::micro_usd(100000, 100000, 10000, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("mistral/ministral-8b", "Ministral 8B").with_limits(262144, 4000).with_pricing(Pricing::micro_usd(150000, 150000, 15000, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("mistral/mistral-large-3", "Mistral Large 3").with_limits(262144, 256000).with_pricing(Pricing::micro_usd(500000, 1500000, 50000, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("mistral/mistral-large-4", "Mistral Large 4").with_limits(524288, 262144).with_pricing(Pricing::micro_usd(680000, 2090000, 70000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("mistral/mistral-medium-3.5", "Mistral Medium Latest").with_limits(262144, 256000).with_pricing(Pricing::micro_usd(1500000, 7500000, 150000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("mistral/mistral-nemo", "Mistral Nemo 12B").with_limits(131072, 131072).with_pricing(Pricing::micro_usd(29000, 30000, 0, 0)).with_reasoning(false).with_input_image(false).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("mistral/mistral-small", "Mistral Small").with_limits(262144, 4000).with_pricing(Pricing::micro_usd(150000, 600000, 15000, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("mixedbread/toast-1", "Toast 1").with_limits(131000, 4000).with_pricing(Pricing::micro_usd(300000, 720000, 36000, 0)).with_reasoning(false).with_input_image(false).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("moonshotai/kimi-k2", "Kimi K2 Instruct").with_limits(131072, 131072).with_pricing(Pricing::micro_usd(570000, 2300000, 0, 0)).with_reasoning(false).with_input_image(false).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("moonshotai/kimi-k2.5", "Kimi K2.5").with_limits(256000, 256000).with_pricing(Pricing::micro_usd(600000, 3000000, 0, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("moonshotai/kimi-k2.6", "Kimi K2.6").with_limits(262000, 262000).with_pricing(Pricing::micro_usd(950000, 4000000, 160000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("moonshotai/kimi-k2.7-code", "Kimi K2.7 Code").with_limits(256000, 32768).with_pricing(Pricing::micro_usd(950000, 4000000, 190000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("moonshotai/kimi-k2.7-code-highspeed", "Kimi K2.7 Code High Speed").with_limits(262144, 32768).with_pricing(Pricing::micro_usd(1900000, 8000000, 380000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("moonshotai/kimi-k3", "Kimi K3").with_limits(1000000, 131072).with_pricing(Pricing::micro_usd(3000000, 15000000, 300000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("moonshotai/kimi-k3-fast", "Kimi K3 Fast").with_limits(1000000, 131072).with_pricing(Pricing::micro_usd(4500000, 22500000, 450000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("nvidia/nemotron-3-nano-30b-a3b", "Nemotron 3 Nano 30B A3B").with_limits(262144, 262144).with_pricing(Pricing::micro_usd(50000, 200000, 25000, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("nvidia/nemotron-3-super-120b-a12b", "NVIDIA Nemotron 3 Super 120B A12B").with_limits(256000, 32000).with_pricing(Pricing::micro_usd(150000, 650000, 0, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("nvidia/nemotron-3-ultra-550b-a55b", "Nemotron 3 Ultra").with_limits(1000000, 65000).with_pricing(Pricing::micro_usd(600000, 2400000, 120000, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("nvidia/nemotron-3.5-lightning", "Nemotron 3.5 Lightning 30B").with_limits(262144, 131072).with_pricing(Pricing::micro_usd(50000, 200000, 10000, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("nvidia/nemotron-3.5-lightning-free", "Nemotron 3.5 Lightning Free").with_limits(1000000, 65000).with_reasoning(true).with_input_image(false).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("nvidia/nemotron-3.5-super-vl", "NVIDIA Nemotron 3.5 Super VL").with_limits(1048576, 1048576).with_pricing(Pricing::micro_usd(200000, 500000, 40000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("nvidia/nemotron-nano-12b-v2-vl", "Nvidia Nemotron Nano 12B V2 VL").with_limits(131072, 131072).with_pricing(Pricing::micro_usd(200000, 600000, 0, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("nvidia/nemotron-nano-9b-v2", "Nvidia Nemotron Nano 9B V2").with_limits(131072, 131072).with_pricing(Pricing::micro_usd(60000, 230000, 0, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-3.5-turbo", "GPT-3.5 Turbo").with_limits(16385, 4096).with_pricing(Pricing::micro_usd(500000, 1500000, 0, 0)).with_reasoning(false).with_input_image(false).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-4-turbo", "GPT-4 Turbo").with_limits(128000, 4096).with_pricing(Pricing::micro_usd(10000000, 30000000, 0, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-4.1", "GPT-4.1").with_limits(1047576, 32768).with_pricing(Pricing::micro_usd(2000000, 8000000, 500000, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-4.1-batch", "GPT-4.1 (Batch)").with_limits(1047576, 32768).with_pricing(Pricing::micro_usd(1000000, 4000000, 250000, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-4.1-fast", "GPT-4.1 (Fast)").with_limits(1047576, 32768).with_pricing(Pricing::micro_usd(3500000, 14000000, 875000, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-4.1-mini", "GPT-4.1 mini").with_limits(1047576, 32768).with_pricing(Pricing::micro_usd(400000, 1600000, 100000, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-4.1-mini-batch", "GPT-4.1 mini (Batch)").with_limits(1047576, 32768).with_pricing(Pricing::micro_usd(200000, 800000, 50000, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-4.1-mini-fast", "GPT-4.1 mini (Fast)").with_limits(1047576, 32768).with_pricing(Pricing::micro_usd(700000, 2800000, 175000, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-4.1-nano", "GPT-4.1 nano").with_limits(1047576, 32768).with_pricing(Pricing::micro_usd(100000, 400000, 25000, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-4.1-nano-batch", "GPT-4.1 nano (Batch)").with_limits(1047576, 32768).with_pricing(Pricing::micro_usd(50000, 200000, 12500, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-4.1-nano-fast", "GPT-4.1 nano (Fast)").with_limits(1047576, 32768).with_pricing(Pricing::micro_usd(200000, 800000, 50000, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-4o", "GPT-4o").with_limits(128000, 16384).with_pricing(Pricing::micro_usd(2500000, 10000000, 1250000, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-4o-batch", "GPT-4o (Batch)").with_limits(128000, 16384).with_pricing(Pricing::micro_usd(1250000, 5000000, 625000, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-4o-fast", "GPT-4o (Fast)").with_limits(128000, 16384).with_pricing(Pricing::micro_usd(4250000, 17000000, 2125000, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-4o-mini", "GPT-4o mini").with_limits(128000, 16384).with_pricing(Pricing::micro_usd(150000, 600000, 75000, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-4o-mini-batch", "GPT-4o mini (Batch)").with_limits(128000, 16384).with_pricing(Pricing::micro_usd(75000, 300000, 37500, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-4o-mini-fast", "GPT-4o mini (Fast)").with_limits(128000, 16384).with_pricing(Pricing::micro_usd(250000, 1000000, 125000, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-5", "GPT-5").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(1250000, 10000000, 125000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-5-batch", "GPT-5 (Batch)").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(625000, 5000000, 62500, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-5-codex", "GPT-5-Codex").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(1250000, 10000000, 130000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-5-fast", "GPT-5 (Fast)").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(2500000, 20000000, 250000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-5-mini", "GPT-5 mini").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(250000, 2000000, 25000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-5-mini-batch", "GPT-5 mini (Batch)").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(125000, 1000000, 12500, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-5-mini-fast", "GPT-5 mini (Fast)").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(450000, 3600000, 45000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-5-nano", "GPT-5 nano").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(50000, 400000, 5000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-5-nano-batch", "GPT-5 nano (Batch)").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(25000, 200000, 2500, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-5-pro", "GPT-5 pro").with_limits(400000, 272000).with_pricing(Pricing::micro_usd(15000000, 120000000, 0, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-5-pro-batch", "GPT-5 pro (Batch)").with_limits(400000, 272000).with_pricing(Pricing::micro_usd(7500000, 60000000, 0, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-5.1-codex", "GPT-5.1-Codex").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(1250000, 10000000, 130000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-5.1-codex-max", "GPT 5.1 Codex Max").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(1250000, 10000000, 125000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-5.1-codex-mini", "GPT 5.1 Codex Mini").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(250000, 2000000, 30000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-5.1-thinking", "GPT 5.1 Thinking").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(1250000, 10000000, 125000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-5.1-thinking-fast", "GPT 5.1 Thinking (Fast)").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(2500000, 20000000, 250000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-5.2", "GPT 5.2").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(1750000, 14000000, 175000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh"))]).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-5.2-batch", "GPT 5.2 (Batch)").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(875000, 7000000, 87500, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh"))]).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-5.2-codex", "GPT 5.2 Codex").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(1750000, 14000000, 175000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh"))]).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-5.2-fast", "GPT 5.2 (Fast)").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(3500000, 28000000, 350000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh"))]).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-5.2-pro", "GPT 5.2 ").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(21000000, 168000000, 0, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh"))]).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-5.3-codex", "GPT 5.3 Codex").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(1750000, 14000000, 175000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh"))]).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-5.3-codex-fast", "GPT 5.3 Codex (Fast)").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(3500000, 28000000, 350000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh"))]).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-5.4", "GPT 5.4").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(2500000, 15000000, 250000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh"))]).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-5.4-batch", "GPT 5.4 (Batch)").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(1250000, 7500000, 125000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh"))]).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-5.4-fast", "GPT 5.4 (Fast)").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(5000000, 30000000, 500000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh"))]).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-5.4-mini", "GPT 5.4 Mini").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(750000, 4500000, 75000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh"))]).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-5.4-mini-batch", "GPT 5.4 Mini (Batch)").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(375000, 2250000, 37500, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh"))]).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-5.4-mini-fast", "GPT 5.4 Mini (Fast)").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(1500000, 9000000, 150000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh"))]).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-5.4-nano", "GPT 5.4 Nano").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(200000, 1250000, 20000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh"))]).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-5.4-nano-batch", "GPT 5.4 Nano (Batch)").with_limits(400000, 128000).with_pricing(Pricing::micro_usd(100000, 625000, 10000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh"))]).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-5.4-pro", "GPT 5.4 Pro").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(30000000, 180000000, 0, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh"))]).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-5.5", "GPT 5.5").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(5000000, 30000000, 500000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh"))]).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-5.5-batch", "GPT 5.5 (Batch)").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(2500000, 15000000, 250000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh"))]).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-5.5-fast", "GPT 5.5 (Fast)").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(12500000, 75000000, 1250000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh"))]).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-5.5-pro", "GPT 5.5 Pro").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(30000000, 180000000, 0, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh")), (ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None)]).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-5.5-pro-batch", "GPT 5.5 Pro (Batch)").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(15000000, 90000000, 0, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh"))]).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-5.6-luna", "GPT 5.6 Luna").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(200000, 1200000, 20000, 250000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh"))]).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-5.6-luna-batch", "GPT 5.6 Luna (Batch)").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(100000, 600000, 10000, 125000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh"))]).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-5.6-luna-fast", "GPT 5.6 Luna (Fast)").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(400000, 2400000, 40000, 500000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh"))]).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-5.6-sol", "GPT 5.6 Sol").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(4000000, 20000000, 400000, 5000000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh"))]).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-5.6-sol-batch", "GPT 5.6 Sol (Batch)").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(2000000, 10000000, 200000, 2500000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh"))]).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-5.6-sol-fast", "GPT 5.6 Sol (Fast)").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(8000000, 40000000, 800000, 10000000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh"))]).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-5.6-terra", "GPT 5.6 Terra").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(2000000, 12000000, 200000, 2500000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh"))]).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-5.6-terra-batch", "GPT 5.6 Terra (Batch)").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(1000000, 6000000, 100000, 1250000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh"))]).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-5.6-terra-fast", "GPT 5.6 Terra (Fast)").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(4000000, 24000000, 400000, 5000000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh"))]).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-6-astra", "GPT-6 Astra").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(10000000, 50000000, 1000000, 12500000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh"))]).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-6-astra-batch", "GPT-6 Astra (Batch)").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(5000000, 25000000, 500000, 6250000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh"))]).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-6-astra-fast", "GPT-6 Astra (Fast)").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(20000000, 100000000, 2000000, 25000000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh"))]).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-6-luna", "GPT-6 Luna").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(100000, 500000, 10000, 125000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh"))]).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-6-luna-batch", "GPT-6 Luna (Batch)").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(50000, 250000, 5000, 62500)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh"))]).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-6-luna-fast", "GPT-6 Luna (Fast)").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(200000, 1000000, 20000, 250000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh"))]).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-6-sol", "GPT-6 Sol").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(2000000, 10000000, 200000, 2500000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh"))]).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-6-sol-batch", "GPT-6 Sol (Batch)").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(1000000, 5000000, 100000, 1250000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh"))]).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-6-sol-fast", "GPT-6 Sol (Fast)").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(4000000, 20000000, 400000, 5000000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh"))]).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-6.1-sol", "GPT-6.1 Sol").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(2000000, 10000000, 100000, 2500000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh"))]).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-6.1-sol-batch", "GPT-6.1 Sol (Batch)").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(1000000, 5000000, 50000, 1250000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh"))]).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-6.1-sol-fast", "GPT-6.1 Sol (Fast)").with_limits(1050000, 128000).with_pricing(Pricing::micro_usd(4000000, 20000000, 200000, 5000000)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Xhigh, Some("xhigh"))]).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-oss-120b", "GPT OSS 120B").with_limits(131072, 131072).with_pricing(Pricing::micro_usd(100000, 500000, 100000, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-oss-20b", "GPT OSS 20B").with_limits(131072, 8192).with_pricing(Pricing::micro_usd(30000, 140000, 0, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-oss-safeguard-120b", "GPT OSS Safeguard 120B").with_limits(128000, 16000).with_pricing(Pricing::micro_usd(150000, 600000, 0, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/gpt-oss-safeguard-20b", "GPT OSS Safeguard 20B").with_limits(128000, 16000).with_pricing(Pricing::micro_usd(70000, 200000, 0, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/o1", "o1").with_limits(200000, 100000).with_pricing(Pricing::micro_usd(15000000, 60000000, 7500000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/o3", "o3").with_limits(200000, 100000).with_pricing(Pricing::micro_usd(2000000, 8000000, 500000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/o3-fast", "o3 (Fast)").with_limits(200000, 100000).with_pricing(Pricing::micro_usd(3500000, 14000000, 875000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/o3-mini", "o3-mini").with_limits(200000, 100000).with_pricing(Pricing::micro_usd(1100000, 4400000, 550000, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/o3-pro", "o3 Pro").with_limits(200000, 100000).with_pricing(Pricing::micro_usd(20000000, 80000000, 0, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/o4-mini", "o4-mini").with_limits(200000, 100000).with_pricing(Pricing::micro_usd(1100000, 4400000, 275000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("openai/o4-mini-fast", "o4-mini (Fast)").with_limits(200000, 100000).with_pricing(Pricing::micro_usd(2000000, 8000000, 500000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("poolside/laguna-s-2.1", "Laguna S 2.1").with_limits(1000000, 131072).with_pricing(Pricing::micro_usd(90000, 180000, 9000, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("poolside/laguna-s-2.1-free", "Laguna S 2.1 Free").with_limits(256000, 32768).with_reasoning(true).with_input_image(false).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("quiverai/arrow-2", "Arrow 2").with_limits(131072, 131072).with_pricing(Pricing::micro_usd(4000000, 20000000, 400000, 5000000)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("quiverai/arrow-2-telos", "Arrow 2 Telos").with_limits(131072, 131072).with_pricing(Pricing::micro_usd(6000000, 30000000, 600000, 7500000)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("sakana/fugu-max", "Fugu Max").with_limits(1000000, 1000000).with_pricing(Pricing::micro_usd(2000000, 6000000, 250000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("sakana/fugu-ultra", "Fugu Ultra").with_limits(1000000, 1000000).with_pricing(Pricing::micro_usd(5000000, 30000000, 500000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("sakana/fugu-ultra-v2", "Fugu Ultra v2").with_limits(1000000, 1000000).with_pricing(Pricing::micro_usd(5000000, 30000000, 500000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("sakana/namazu", "Sakana Namazu").with_limits(256000, 256000).with_pricing(Pricing::micro_usd(950000, 4000000, 150000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("spacexai/grok-4.1-fast-non-reasoning", "Grok 4.1 Fast Non-Reasoning").with_limits(1000000, 1000000).with_pricing(Pricing::micro_usd(200000, 500000, 50000, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("spacexai/grok-4.1-fast-reasoning", "Grok 4.1 Fast Reasoning").with_limits(1000000, 1000000).with_pricing(Pricing::micro_usd(200000, 500000, 50000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("spacexai/grok-4.20-multi-agent", "Grok 4.20 Multi-Agent").with_limits(2000000, 2000000).with_pricing(Pricing::micro_usd(1250000, 2500000, 200000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("spacexai/grok-4.20-multi-agent-batch", "Grok 4.20 Multi-Agent (Batch)").with_limits(2000000, 2000000).with_pricing(Pricing::micro_usd(1000000, 2000000, 160000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("spacexai/grok-4.20-multi-agent-beta", "Grok 4.20 Multi Agent Beta").with_limits(2000000, 2000000).with_pricing(Pricing::micro_usd(1250000, 2500000, 200000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("spacexai/grok-4.20-non-reasoning", "Grok 4.20 Non-Reasoning").with_limits(2000000, 2000000).with_pricing(Pricing::micro_usd(1250000, 2500000, 200000, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("spacexai/grok-4.20-non-reasoning-batch", "Grok 4.20 Non-Reasoning (Batch)").with_limits(2000000, 2000000).with_pricing(Pricing::micro_usd(1000000, 2000000, 160000, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("spacexai/grok-4.20-non-reasoning-beta", "Grok 4.20 Beta Non-Reasoning").with_limits(2000000, 2000000).with_pricing(Pricing::micro_usd(1250000, 2500000, 200000, 0)).with_reasoning(false).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("spacexai/grok-4.20-reasoning", "Grok 4.20 Reasoning").with_limits(2000000, 2000000).with_pricing(Pricing::micro_usd(1250000, 2500000, 200000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("spacexai/grok-4.20-reasoning-batch", "Grok 4.20 Reasoning (Batch)").with_limits(2000000, 2000000).with_pricing(Pricing::micro_usd(1000000, 2000000, 160000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("spacexai/grok-4.20-reasoning-beta", "Grok 4.20 Beta Reasoning").with_limits(2000000, 2000000).with_pricing(Pricing::micro_usd(1250000, 2500000, 200000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("spacexai/grok-4.3", "Grok 4.3").with_limits(1000000, 1000000).with_pricing(Pricing::micro_usd(1250000, 2500000, 200000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("spacexai/grok-4.3-batch", "Grok 4.3 (Batch)").with_limits(1000000, 1000000).with_pricing(Pricing::micro_usd(1000000, 2000000, 160000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("spacexai/grok-4.5", "Grok 4.5").with_limits(500000, 500000).with_pricing(Pricing::micro_usd(2000000, 6000000, 300000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("spacexai/grok-4.6", "Grok 4.6").with_limits(500000, 500000).with_pricing(Pricing::micro_usd(2000000, 6000000, 500000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("spacexai/grok-4.7", "Grok 4.7").with_limits(500000, 500000).with_pricing(Pricing::micro_usd(2000000, 6000000, 500000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("spacexai/grok-build-0.1", "Grok Build 0.1").with_limits(256000, 256000).with_pricing(Pricing::micro_usd(1000000, 2000000, 200000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("stealth/cat-jam", "Cat Jam").with_limits(1048576, 131072).with_reasoning(true).with_input_image(false).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("stealth/glyph-cluster", "Glyph Cluster").with_limits(256000, 256000).with_reasoning(true).with_input_image(false).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("stepfun/step-3.7-flash", "Step 3.7 Flash").with_limits(256000, 256000).with_pricing(Pricing::micro_usd(200000, 1150000, 40000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("stepfun/step-5-preview", "Step 5 Preview").with_limits(1048576, 1048576).with_pricing(Pricing::micro_usd(1000000, 2700000, 50000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("tencent/hy3", "Hy3").with_limits(262144, 262144).with_pricing(Pricing::micro_usd(140000, 580000, 35000, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("tencent/hy4-preview", "Tencent Hy4 Preview").with_limits(1024000, 64000).with_pricing(Pricing::micro_usd(834000, 2501000, 42000, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("thinkingmachines/inkling", "Inkling").with_limits(256000, 256000).with_pricing(Pricing::micro_usd(1000000, 4050000, 170000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("thinkingmachines/inkling-small", "Inkling Small").with_limits(1000000, 1000000).with_pricing(Pricing::micro_usd(450000, 1200000, 100000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("xiaomi/mimo-v2.5", "MiMo M2.5").with_limits(1050000, 131100).with_pricing(Pricing::micro_usd(140000, 280000, 2800, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("xiaomi/mimo-v2.5-pro", "MiMo V2.5 Pro").with_limits(1050000, 131000).with_pricing(Pricing::micro_usd(304500, 609000, 2800, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("xiaomi/mimo-v2.6-flash", "MiMo V2.6 Flash").with_limits(1048576, 131072).with_pricing(Pricing::micro_usd(140000, 280000, 2800, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("xiaomi/mimo-v2.6-pro", "MiMo V2.6 Pro").with_limits(1048576, 131072).with_pricing(Pricing::micro_usd(435000, 870000, 3600, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("xiaomi/mimo-v2.6-pro-ultraspeed", "MiMo V2.6 Pro UltraSpeed").with_limits(1048576, 131072).with_pricing(Pricing::micro_usd(4350000, 8700000, 36000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("zai/glm-4.5", "GLM 4.5").with_limits(128000, 96000).with_pricing(Pricing::micro_usd(600000, 2200000, 110000, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("zai/glm-4.5-air", "GLM 4.5 Air").with_limits(128000, 96000).with_pricing(Pricing::micro_usd(200000, 1100000, 30000, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("zai/glm-4.5v", "GLM 4.5V").with_limits(66000, 16000).with_pricing(Pricing::micro_usd(600000, 1800000, 110000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("zai/glm-4.6", "GLM 4.6").with_limits(200000, 96000).with_pricing(Pricing::micro_usd(600000, 2200000, 110000, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("zai/glm-4.7", "GLM 4.7").with_limits(200000, 120000).with_pricing(Pricing::micro_usd(600000, 2200000, 0, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("zai/glm-4.7-flash", "GLM 4.7 Flash").with_limits(200000, 131000).with_pricing(Pricing::micro_usd(70000, 400000, 0, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("zai/glm-4.7-flashx", "GLM 4.7 FlashX").with_limits(200000, 128000).with_pricing(Pricing::micro_usd(60000, 400000, 10000, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("zai/glm-5", "GLM 5").with_limits(202800, 131100).with_pricing(Pricing::micro_usd(1000000, 3200000, 0, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("zai/glm-5-turbo", "GLM 5 Turbo").with_limits(202800, 131100).with_pricing(Pricing::micro_usd(1200000, 4000000, 240000, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("zai/glm-5.1", "GLM 5.1").with_limits(202800, 64000).with_pricing(Pricing::micro_usd(1400000, 4400000, 260000, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("zai/glm-5.2", "GLM 5.2").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(800000, 2550000, 160000, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("zai/glm-5.2-fast", "GLM 5.2 Fast").with_limits(1000000, 128000).with_pricing(Pricing::micro_usd(2800000, 8800000, 560000, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("zai/glm-5.3", "GLM 5.3").with_limits(1000000, 1000000).with_pricing(Pricing::micro_usd(1400000, 4400000, 140000, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("zai/glm-5.3-fast", "GLM 5.3 Fast").with_limits(1048576, 262144).with_pricing(Pricing::micro_usd(2100000, 6600000, 210000, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("zai/glm-5.3-flash", "GLM 5.3 Flash").with_limits(1000000, 131000).with_pricing(Pricing::micro_usd(150000, 500000, 30000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("zai/glm-5.3-flashx", "GLM 5.3 FlashX").with_limits(1000000, 131072).with_pricing(Pricing::micro_usd(370000, 1250000, 75000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
    ModelSpec::new("zai/glm-5v-turbo", "GLM 5V Turbo").with_limits(200000, 128000).with_pricing(Pricing::micro_usd(1200000, 4000000, 240000, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"allowEmptySignature\":true}"),
];

pub(crate) const XAI_MODELS: &[ModelSpec] = &[
    ModelSpec::new("grok-4.3", "Grok 4.3")
        .with_limits(1000000, 30000)
        .with_pricing(Pricing::micro_usd(1250000, 2500000, 200000, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, Some("none")),
            (ThinkingLevel::Minimal, None),
            (ThinkingLevel::Low, Some("low")),
            (ThinkingLevel::Medium, Some("medium")),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, None),
            (ThinkingLevel::Max, None),
        ])
        .with_compat("{\"supportsLongCacheRetention\":false}"),
    ModelSpec::new("grok-4.5", "Grok 4.5")
        .with_limits(500000, 500000)
        .with_pricing(Pricing::micro_usd(2000000, 6000000, 300000, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, None),
            (ThinkingLevel::Minimal, None),
            (ThinkingLevel::Low, Some("low")),
            (ThinkingLevel::Medium, Some("medium")),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, None),
            (ThinkingLevel::Max, None),
        ])
        .with_compat("{\"supportsLongCacheRetention\":false}"),
    ModelSpec::new("grok-4.6", "Grok 4.6")
        .with_limits(500000, 500000)
        .with_pricing(Pricing::micro_usd(2000000, 6000000, 500000, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, None),
            (ThinkingLevel::Minimal, None),
            (ThinkingLevel::Low, Some("low")),
            (ThinkingLevel::Medium, Some("medium")),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, Some("xhigh")),
            (ThinkingLevel::Max, None),
        ])
        .with_compat("{\"supportsLongCacheRetention\":false}"),
    ModelSpec::new("grok-4.7", "Grok 4.7")
        .with_limits(500000, 500000)
        .with_pricing(Pricing::micro_usd(2000000, 6000000, 500000, 0))
        .with_reasoning(true)
        .with_input_image(true)
        .with_thinking_level_map(&[
            (ThinkingLevel::Off, None),
            (ThinkingLevel::Minimal, None),
            (ThinkingLevel::Low, Some("low")),
            (ThinkingLevel::Medium, Some("medium")),
            (ThinkingLevel::High, Some("high")),
            (ThinkingLevel::Xhigh, Some("xhigh")),
            (ThinkingLevel::Max, None),
        ])
        .with_compat("{\"supportsLongCacheRetention\":false}"),
];

pub(crate) const XIAOMI_MODELS: &[ModelSpec] = &[
    ModelSpec::new("mimo-v2.5", "MiMo-V2.5").with_limits(1048576, 131072).with_pricing(Pricing::micro_usd(140000, 280000, 2800, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("off")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"requiresReasoningContentOnAssistantMessages\":true,\"supportsReasoningEffort\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"deepseek\"}"),
    ModelSpec::new("mimo-v2.5-pro", "MiMo-V2.5-Pro").with_limits(1048576, 131072).with_pricing(Pricing::micro_usd(435000, 870000, 3600, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, Some("off")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"requiresReasoningContentOnAssistantMessages\":true,\"supportsReasoningEffort\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"deepseek\"}"),
    ModelSpec::new("mimo-v2.5-pro-ultraspeed", "MiMo-V2.5-Pro-UltraSpeed").with_limits(1048576, 131072).with_pricing(Pricing::micro_usd(1305000, 2610000, 10800, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, Some("off")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"requiresReasoningContentOnAssistantMessages\":true,\"supportsReasoningEffort\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"deepseek\"}"),
    ModelSpec::new("mimo-v2.6-flash", "MiMo-V2.6-Flash").with_limits(1048576, 131072).with_pricing(Pricing::micro_usd(140000, 280000, 2800, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("off")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"requiresReasoningContentOnAssistantMessages\":true,\"supportsReasoningEffort\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"deepseek\"}"),
    ModelSpec::new("mimo-v2.6-pro", "MiMo-V2.6-Pro").with_limits(1048576, 131072).with_pricing(Pricing::micro_usd(435000, 870000, 3600, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("off")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"requiresReasoningContentOnAssistantMessages\":true,\"supportsReasoningEffort\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"deepseek\"}"),
    ModelSpec::new("mimo-v2.6-pro-ultraspeed", "MiMo-V2.6-Pro-UltraSpeed").with_limits(1048576, 131072).with_pricing(Pricing::micro_usd(4350000, 8700000, 36000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("off")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"requiresReasoningContentOnAssistantMessages\":true,\"supportsReasoningEffort\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"deepseek\"}"),
];

pub(crate) const XIAOMI_TOKEN_PLAN_AMS_MODELS: &[ModelSpec] = &[
    ModelSpec::new("mimo-v2.5", "MiMo-V2.5").with_limits(1048576, 131072).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("off")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"requiresReasoningContentOnAssistantMessages\":true,\"supportsReasoningEffort\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"deepseek\"}"),
    ModelSpec::new("mimo-v2.5-pro", "MiMo-V2.5-Pro").with_limits(1048576, 131072).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, Some("off")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"requiresReasoningContentOnAssistantMessages\":true,\"supportsReasoningEffort\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"deepseek\"}"),
    ModelSpec::new("mimo-v2.6-flash", "MiMo-V2.6-Flash").with_limits(1048576, 131072).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("off")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"requiresReasoningContentOnAssistantMessages\":true,\"supportsReasoningEffort\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"deepseek\"}"),
    ModelSpec::new("mimo-v2.6-pro", "MiMo-V2.6-Pro").with_limits(1048576, 131072).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("off")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"requiresReasoningContentOnAssistantMessages\":true,\"supportsReasoningEffort\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"deepseek\"}"),
];

pub(crate) const XIAOMI_TOKEN_PLAN_CN_MODELS: &[ModelSpec] = &[
    ModelSpec::new("mimo-v2.5", "MiMo-V2.5").with_limits(1048576, 131072).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("off")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"requiresReasoningContentOnAssistantMessages\":true,\"supportsReasoningEffort\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"deepseek\"}"),
    ModelSpec::new("mimo-v2.5-pro", "MiMo-V2.5-Pro").with_limits(1048576, 131072).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, Some("off")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"requiresReasoningContentOnAssistantMessages\":true,\"supportsReasoningEffort\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"deepseek\"}"),
    ModelSpec::new("mimo-v2.6-flash", "MiMo-V2.6-Flash").with_limits(1048576, 131072).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("off")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"requiresReasoningContentOnAssistantMessages\":true,\"supportsReasoningEffort\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"deepseek\"}"),
    ModelSpec::new("mimo-v2.6-pro", "MiMo-V2.6-Pro").with_limits(1048576, 131072).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("off")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"requiresReasoningContentOnAssistantMessages\":true,\"supportsReasoningEffort\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"deepseek\"}"),
];

pub(crate) const XIAOMI_TOKEN_PLAN_SGP_MODELS: &[ModelSpec] = &[
    ModelSpec::new("mimo-v2.5", "MiMo-V2.5").with_limits(1048576, 131072).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("off")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"requiresReasoningContentOnAssistantMessages\":true,\"supportsReasoningEffort\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"deepseek\"}"),
    ModelSpec::new("mimo-v2.5-pro", "MiMo-V2.5-Pro").with_limits(1048576, 131072).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, Some("off")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"requiresReasoningContentOnAssistantMessages\":true,\"supportsReasoningEffort\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"deepseek\"}"),
    ModelSpec::new("mimo-v2.6-flash", "MiMo-V2.6-Flash").with_limits(1048576, 131072).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("off")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"requiresReasoningContentOnAssistantMessages\":true,\"supportsReasoningEffort\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"deepseek\"}"),
    ModelSpec::new("mimo-v2.6-pro", "MiMo-V2.6-Pro").with_limits(1048576, 131072).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, Some("off")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, None)]).with_compat("{\"requiresReasoningContentOnAssistantMessages\":true,\"supportsReasoningEffort\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"deepseek\"}"),
];

pub(crate) const ZAI_MODELS: &[ModelSpec] = &[
    ModelSpec::new("glm-4.7", "GLM-4.7").with_limits(204800, 131072).with_pricing(Pricing::micro_usd(600000, 2200000, 110000, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"zai\",\"zaiToolStream\":true}"),
    ModelSpec::new("glm-5-turbo", "GLM-5-Turbo").with_limits(200000, 131072).with_pricing(Pricing::micro_usd(1200000, 4000000, 240000, 0)).with_reasoning(true).with_input_image(false).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"zai\",\"zaiToolStream\":true}"),
    ModelSpec::new("glm-5.2", "GLM-5.2").with_limits(1000000, 131072).with_pricing(Pricing::micro_usd(1400000, 4400000, 260000, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsReasoningEffort\":true,\"supportsStore\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"zai\",\"zaiToolStream\":true}"),
    ModelSpec::new("glm-5.2-highspeed", "GLM-5.2 Highspeed").with_limits(1000000, 131072).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, Some("none")), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, None), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsReasoningEffort\":true,\"supportsStore\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"zai\",\"zaiToolStream\":true}"),
    ModelSpec::new("glm-5.3", "GLM-5.3").with_limits(1000000, 131072).with_pricing(Pricing::micro_usd(1400000, 4400000, 260000, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsReasoningEffort\":true,\"supportsStore\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"zai\",\"zaiToolStream\":true}"),
    ModelSpec::new("glm-5.3-flash", "GLM-5.3-Flash").with_limits(1000000, 131072).with_pricing(Pricing::micro_usd(150000, 500000, 30000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsReasoningEffort\":true,\"supportsStore\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"zai\",\"zaiToolStream\":true}"),
    ModelSpec::new("glm-5.3-highspeed", "GLM-5.3 Highspeed").with_limits(1000000, 131072).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsReasoningEffort\":true,\"supportsStore\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"zai\",\"zaiToolStream\":true}"),
];

pub(crate) const ZAI_CODING_CN_MODELS: &[ModelSpec] = &[
    ModelSpec::new("glm-4.6v", "GLM-4.6V").with_limits(128000, 32768).with_pricing(Pricing::micro_usd(300000, 900000, 0, 0)).with_reasoning(true).with_input_image(true).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsReasoningEffort\":false,\"supportsStore\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"zai\",\"zaiToolStream\":true}"),
    ModelSpec::new("glm-5.3", "GLM-5.3").with_limits(1000000, 131072).with_pricing(Pricing::micro_usd(1400000, 4400000, 260000, 0)).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsReasoningEffort\":true,\"supportsStore\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"zai\",\"zaiToolStream\":true}"),
    ModelSpec::new("glm-5.3-flash", "GLM-5.3-Flash").with_limits(1000000, 131072).with_pricing(Pricing::micro_usd(150000, 500000, 30000, 0)).with_reasoning(true).with_input_image(true).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsReasoningEffort\":true,\"supportsStore\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"zai\",\"zaiToolStream\":true}"),
    ModelSpec::new("glm-5.3-highspeed", "GLM-5.3 Highspeed").with_limits(1000000, 131072).with_reasoning(true).with_input_image(false).with_thinking_level_map(&[(ThinkingLevel::Off, None), (ThinkingLevel::Minimal, None), (ThinkingLevel::Low, Some("low")), (ThinkingLevel::Medium, None), (ThinkingLevel::High, Some("high")), (ThinkingLevel::Xhigh, None), (ThinkingLevel::Max, Some("max"))]).with_compat("{\"maxTokensField\":\"max_tokens\",\"supportsDeveloperRole\":false,\"supportsReasoningEffort\":true,\"supportsStore\":false,\"supportsStrictMode\":true,\"thinkingFormat\":\"zai\",\"zaiToolStream\":true}"),
];
