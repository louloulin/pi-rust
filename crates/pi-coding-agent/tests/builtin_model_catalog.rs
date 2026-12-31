//! Real-runner coverage for `@earendil-works/pi-ai/compat`'s catalog
//! reads (`getModels` / `getModel` / `getProviders`).
//!
//! `pi-extensions` can only prove the seam exists; this test loads an
//! extension through `wiring::load` — the same path `pi --print` takes — so
//! the answer comes from the real `pi-ai` registry rather than a fake.
//!
//! The module under test calls `getModels` at **module scope**, not inside
//! a tool, because that is how the extensions that need it actually use it:
//!
//! ```js
//! // pi-llmgates-provider/dist/catalog.js
//! const BUILTIN_MODELS = new Map(getModels("anthropic").map((m) => [m.id, m]));
//! ```
//!
//! A bridge that only worked from inside `execute` would pass a weaker test
//! and fail in the field, so the extension builds its map at import time
//! and the tool only reads it.
//!
//! The expected values are cross-checked against `BUILTIN_PROVIDERS` in
//! Rust rather than hardcoded, so the test fails if the two sides drift,
//! and the shape assertions are the upstream `Model` field set.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

use pi_ai::providers::registry::BUILTIN_PROVIDERS;
use pi_coding_agent::extensions::js_loader::ExtensionSource;
use pi_coding_agent::extensions::wiring::{self, ExtensionLoadOptions};
use pi_protocol::{Content, ToolCall};
use serde_json::json;
use tokio_util::sync::CancellationToken;

static SCRATCH_COUNTER: AtomicU32 = AtomicU32::new(0);

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build tokio runtime")
}

fn scratch_dir(name: &str) -> PathBuf {
    let unique = SCRATCH_COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "pi_coding_agent_model_catalog/{}-{name}-{unique}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("create scratch dir");
    dir
}

const EXTENSION: &str = r##"
    import { getModel, getModels, getProviders } from "@earendil-works/pi-ai/compat";

    // Module scope, exactly like the gateway providers do it.
    const ANTHROPIC = new Map(getModels("anthropic").map((m) => [m.id, m]));
    const PROVIDERS = getProviders();
    const OPENAI_IDS = getModels("openai").map((m) => m.id);
    // A model that actually carries a published rate, so the cost *unit*
    // is observable: every other model in this test prices at zero, where
    // micro-USD and USD are indistinguishable.
    const GPT4 = getModel("azure-openai-responses", "gpt-4");

    export default function (pi) {
        pi.registerTool({
            name: "catalog_probe",
            label: "Catalog probe",
            description: "Reads the built-in model catalog at module scope.",
            parameters: { type: "object", properties: {} },
            execute: async function () {
                const sonnet = ANTHROPIC.get("claude-sonnet-4-5");
                const missing = ANTHROPIC.get("no-such-model");
                return {
                    content: [{ type: "text", text: "ok" }],
                    details: {
                        sonnet: sonnet ? sonnet : null,
                        missingIsUndefined: missing === undefined,
                        lookup: getModel("anthropic", "claude-opus-4-5"),
                        lookupMissing: getModel("anthropic", "nope") === undefined,
                        priced: GPT4 ? GPT4.cost : null,
                        providerCount: PROVIDERS.length,
                        providersAreCopies:
                            getProviders() !== getProviders(),
                        providersIncludeAnthropic: PROVIDERS.includes("anthropic"),
                        openaiCount: OPENAI_IDS.length,
                        openaiFirst: OPENAI_IDS[0],
                        // Mutating the returned array must not poison the
                        // cache that the next module-scope caller reads.
                        mutationIsIsolated: (() => {
                            const first = getModels("anthropic");
                            first.length = 0;
                            first.push({ id: "injected" });
                            return getModels("anthropic").length;
                        })(),
                    },
                };
            },
        });
    }
"##;

#[test]
fn the_compat_catalog_reads_reach_the_real_registry() {
    let rt = runtime();
    let dir = scratch_dir("real");

    let extension_path = dir.join("probe.mjs");
    std::fs::write(&extension_path, EXTENSION).expect("write extension");

    let mut options = ExtensionLoadOptions::for_mode(None, dir.clone(), "print", false);
    options.explicit = vec![ExtensionSource::loose(extension_path.clone())];
    let loaded = wiring::load(&rt, &options);
    assert!(loaded.errors.is_empty(), "errors: {:?}", loaded.errors);

    let call = ToolCall {
        id: "call-probe".to_string(),
        name: "catalog_probe".to_string(),
        arguments: json!({}),
    };
    let result = rt
        .block_on(loaded.executor.execute(&call, CancellationToken::new()))
        .expect("execute catalog probe");
    assert!(!result.is_error, "{result:?}");
    let Content::Text(_) = &*result.content else {
        panic!("expected a text result, got {:?}", result.content);
    };
    let details = result.details.expect("details");

    // The anthropic spec as the Rust registry holds it.
    let anthropic = BUILTIN_PROVIDERS
        .iter()
        .find(|spec| spec.id == "anthropic")
        .expect("anthropic is built in");
    let sonnet = anthropic
        .models
        .iter()
        .find(|model| model.id == "claude-sonnet-4-5")
        .expect("claude-sonnet-4-5 is in the registry");

    let got = &details["sonnet"];
    assert_eq!(got["id"], json!("claude-sonnet-4-5"));
    assert_eq!(got["name"], json!(sonnet.label));
    assert_eq!(got["api"], json!("anthropic-messages"));
    assert_eq!(got["provider"], json!("anthropic"));
    assert_eq!(got["baseUrl"], json!(anthropic.default_base_url));
    assert_eq!(got["contextWindow"], json!(sonnet.context_window));
    assert_eq!(got["maxTokens"], json!(sonnet.max_output_tokens));
    // The upstream `Model` field set, minus the three the Rust `ModelSpec`
    // provably cannot carry. Their absence is the documented divergence.
    assert!(
        got.get("input").is_none(),
        "`input` modalities are a documented divergence, not a default"
    );
    assert!(got.get("compat").is_none());
    assert!(got.get("thinkingLevelMap").is_none());
    // `cost` is always present, even with no published rate.
    for key in ["input", "output", "cacheRead", "cacheWrite"] {
        assert!(
            got["cost"][key].is_number(),
            "cost.{key} must be a number, got {:?}",
            got["cost"][key]
        );
    }

    // The unit, not just the type. The registry stores micro-USD; upstream
    // `Model.cost` is plain USD per 1M tokens, and an extension that
    // multiplies `cost.input * usage` would be off by 1e6.
    let azure = BUILTIN_PROVIDERS
        .iter()
        .find(|spec| spec.id == "azure-openai-responses")
        .expect("azure-openai-responses is built in");
    let gpt4 = azure
        .models
        .iter()
        .find(|model| model.id == "gpt-4")
        .expect("gpt-4 is in the registry");
    let pricing = gpt4.pricing.expect("gpt-4 has a published rate");
    for (key, micro) in [
        ("input", pricing.input_micro_usd),
        ("output", pricing.output_micro_usd),
        ("cacheRead", pricing.cache_read_micro_usd),
        ("cacheWrite", pricing.cache_write_micro_usd),
    ] {
        // The value crosses QuickJS as a JS number and comes back as
        // whichever `serde_json` variant fits, so compare numerically
        // rather than by `Number`'s integer/float variant.
        assert_eq!(
            details["priced"][key].as_f64(),
            Some(micro as f64 / 1_000_000.0),
            "cost.{key} must be USD per 1M tokens, not micro-USD"
        );
    }

    assert_eq!(details["missingIsUndefined"], json!(true));
    assert_eq!(details["lookup"]["id"], json!("claude-opus-4-5"));
    assert_eq!(details["lookupMissing"], json!(true));

    assert_eq!(details["providerCount"], json!(BUILTIN_PROVIDERS.len()));
    assert_eq!(details["providersAreCopies"], json!(true));
    assert_eq!(details["providersIncludeAnthropic"], json!(true));

    let openai = BUILTIN_PROVIDERS
        .iter()
        .find(|spec| spec.id == "openai")
        .expect("openai is built in");
    assert_eq!(details["openaiCount"], json!(openai.models.len()));
    assert_eq!(details["openaiFirst"], json!(openai.models[0].id));

    // Upstream returns `Object.values(...)`, a fresh array per call. A
    // caller that clears or pushes into the result must not be able to
    // change what the next caller sees.
    assert_eq!(
        details["mutationIsIsolated"],
        json!(anthropic.models.len()),
        "mutating one call's array must not reach the cache"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
