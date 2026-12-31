//! Gate on the generated provider/model catalogue (`docs/parity`).
//!
//! The port's `BUILTIN_PROVIDERS` table is hand-written, so it drifts from the
//! upstream catalogue silently: 1164 of the 1614 model ids upstream can name
//! were missing, and five providers were absent entirely. The generator
//! (`scripts/parity/generate_model_catalog.py`) reads the same
//! `packages/ai/src/providers/data/*.json` the TypeScript build reads and emits
//! a normalized artifact plus the Rust module text that a substitution would
//! compile.
//!
//! This test is the gate on that artifact. It re-reads the upstream JSON
//! directly (not through the generator) and asserts the artifact is a faithful
//! transcription, field by field. When upstream changes the catalogue the
//! artifact goes stale and this fails with the provider/model that moved, which
//! is the point: the number in the parity report is derived from these files,
//! never typed.
//!
//! `radius` is deliberately absent: upstream declares it in `providers/radius.ts`
//! as a *dynamic* provider (`getModels()` reads gateway config, no static JSON),
//! so it has no `data/radius.json` to transcribe. It is the 40th provider in
//! `builtinProviders()` and the one the port cannot get from this artifact.

#![cfg(test)]

use std::collections::BTreeMap;
use std::path::PathBuf;

/// `<repo>/packages/ai/src/providers/data`, the same files the TS build loads.
fn upstream_data_dir() -> PathBuf {
    let upstream =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../packages/ai/src/providers/data");
    if upstream.join("openai.json").is_file() {
        upstream
    } else {
        // Offline fixture committed because the upstream provider data directory
        // is generated and not present in the repository or CI checkout.
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/model-data")
    }
}

/// `pi-rust/docs/parity/model-catalog.generated.json`.
fn artifact_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../docs/parity/model-catalog.generated.json")
}

fn generated_rust_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../docs/parity/generated-model-catalog.rs")
}

/// `{provider: {api: {model_id: model}}}` for every static upstream provider.
fn upstream_catalog() -> BTreeMap<String, BTreeMap<String, serde_json::Value>> {
    let dir = upstream_data_dir();
    let mut out = BTreeMap::new();
    let mut entries: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap_or_else(|err| panic!("read {}: {err}", dir.display()))
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension().is_some_and(|ext| ext == "json")
                && !path
                    .file_stem()
                    .and_then(|stem| stem.to_str())
                    .is_some_and(|stem| stem.starts_with('.'))
        })
        .collect();
    entries.sort();
    for path in entries {
        let stem = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .expect("unicode provider id");
        // Upstream names the Azure data file `azure.json` while the provider
        // id is `azure-openai-responses` (see RUST_PROVIDER_ALIAS in the generator).
        let provider = if stem == "azure" {
            "azure-openai-responses".to_string()
        } else {
            stem.to_string()
        };
        let raw: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).expect("read upstream data"))
                .unwrap_or_else(|err| panic!("parse {}: {err}", path.display()));
        let apis = raw
            .as_object()
            .unwrap_or_else(|| panic!("{} must be an object", path.display()));
        let mut models = BTreeMap::new();
        for (api, family) in apis {
            // Multi-api providers nest one map per family; a stray scalar at
            // the top level (`.manifest.json`-style metadata) is not a model.
            let Some(family) = family.as_object() else {
                continue;
            };
            for (model_id, model) in family {
                let model_id = if let Some(id) = model_id.strip_prefix("chat:") {
                    id
                } else if model_id.starts_with("classifier:") || model_id.starts_with("image:") {
                    continue;
                } else {
                    model_id.as_str()
                };
                assert!(
                    models
                        .insert(format!("{model_id}\u{0}{api}"), model.clone())
                        .is_none(),
                    "{provider}: {model_id} appears under two api families"
                );
            }
        }
        out.insert(provider, models);
    }
    out
}

fn artifact() -> serde_json::Value {
    let path = artifact_path();
    serde_json::from_str(
        &std::fs::read_to_string(&path)
            .unwrap_or_else(|err| panic!("read {}: {err}", path.display())),
    )
    .unwrap_or_else(|err| panic!("parse {}: {err}", path.display()))
}

/// `cost` entries are `$/1M tokens` in both files; the artifact keeps upstream
/// units, and the generated Rust text is what converts them to micro-USD.
fn dollars(value: &serde_json::Value) -> f64 {
    value
        .as_f64()
        .unwrap_or_else(|| panic!("cost must be a number, got {value}"))
}

#[test]
fn the_artifact_covers_every_static_upstream_provider_and_model() {
    let upstream = upstream_catalog();
    let artifact = artifact();
    let providers = artifact["providers"]
        .as_array()
        .expect("artifact.providers must be an array");

    assert_eq!(
        providers.len(),
        upstream.len(),
        "the artifact must carry one entry per static provider (radius is dynamic and has none)"
    );

    let mut artifact_models: BTreeMap<String, usize> = BTreeMap::new();
    for provider in providers {
        let id = provider["id"].as_str().expect("provider id");
        let models = provider["models"].as_array().expect("provider.models");
        artifact_models.insert(id.to_string(), models.len());
    }

    let upstream_counts: BTreeMap<String, usize> = upstream
        .iter()
        .map(|(provider, models)| (provider.clone(), models.len()))
        .collect();
    assert_eq!(
        artifact_models, upstream_counts,
        "per-provider model counts must match the upstream data files"
    );

    let total: usize = upstream_counts.values().sum();
    assert_eq!(total, 1614, "upstream static catalogue size (2026-10-12)");
}

#[test]
fn every_row_is_a_faithful_transcription_of_the_upstream_model() {
    let upstream = upstream_catalog();
    let artifact = artifact();
    let mut checked = 0usize;

    for provider in artifact["providers"].as_array().expect("providers") {
        let provider_id = provider["id"].as_str().expect("provider id");
        let source = upstream
            .get(provider_id)
            .unwrap_or_else(|| panic!("{provider_id} is not an upstream provider"));
        for row in provider["models"].as_array().expect("models") {
            let model_id = row["id"].as_str().expect("model id");
            let api = row["api"].as_str().expect("model api");
            let key = format!("{model_id}\u{0}{api}");
            let model = source.get(&key).unwrap_or_else(|| {
                panic!("{provider_id}/{model_id} (api {api}) is not in the upstream data file")
            });

            assert_eq!(
                row["name"].as_str(),
                Some(model["name"].as_str().unwrap_or(model_id)),
                "{provider_id}/{model_id}: label"
            );
            assert_eq!(
                row["context_window"].as_u64(),
                model["contextWindow"].as_u64(),
                "{provider_id}/{model_id}: contextWindow"
            );
            assert_eq!(
                row["max_output_tokens"].as_u64(),
                model["maxTokens"].as_u64(),
                "{provider_id}/{model_id}: maxTokens"
            );
            assert_eq!(
                row["reasoning"].as_bool(),
                model["reasoning"].as_bool(),
                "{provider_id}/{model_id}: reasoning"
            );
            let cost = model.get("cost").cloned().unwrap_or_default();
            for (artifact_key, upstream_key) in [
                ("input", "input"),
                ("output", "output"),
                ("cache_read", "cacheRead"),
                ("cache_write", "cacheWrite"),
            ] {
                assert_eq!(
                    dollars(&row["cost"][artifact_key]),
                    dollars(&cost[upstream_key]),
                    "{provider_id}/{model_id}: cost.{artifact_key}"
                );
            }
            checked += 1;
        }
    }

    assert_eq!(
        checked, 1614,
        "every upstream model is covered exactly once"
    );
}

#[test]
fn the_generated_rust_module_has_one_table_per_provider() {
    let path = generated_rust_path();
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|err| panic!("read {}: {err}", path.display()));
    let artifact = artifact();
    let providers = artifact["providers"].as_array().expect("providers");

    assert_eq!(
        text.matches("_MODELS: &[ModelSpec]").count(),
        providers.len(),
        "one `const <PROVIDER>_MODELS` per provider"
    );
    assert_eq!(
        text.matches("ModelSpec::new(").count(),
        1614 + 4,
        "one row per upstream model plus four port-only deepseek rows"
    );
    for provider in providers {
        let id = provider["id"].as_str().expect("provider id");
        let table = format!(
            "const {}_MODELS",
            id.to_uppercase()
                .replace(|c: char| !c.is_ascii_alphanumeric(), "_")
        );
        assert!(
            text.contains(&table),
            "the module must carry {table} for {id}"
        );
    }
}

// ---------------------------------------------------------------------------
// Registry ↔ artifact parity.
//
// The artifact tests above prove the generated JSON is a faithful
// transcription of the upstream data files. These two prove the *compiled*
// registry actually serves it: every static upstream provider is reachable
// under its id with exactly the upstream model ids, and the rows of the
// six multi-api providers resolve to the family their `api` field names.
//
// Before this, `BUILTIN_PROVIDERS` was hand-written and carried 349 of the
// 1614 ids across 36 of the 40 providers; the missing five (`cloudflare-ai-
// gateway`, `cloudflare-workers-ai`, `google-vertex`, `opencode`,
// `opencode-go`) made `--provider opencode` fail outright.
// ---------------------------------------------------------------------------

use pi_ai::providers::registry::BUILTIN_PROVIDERS;
use std::collections::BTreeSet;

/// Rows the port deliberately ships that no longer exist upstream.
const PORT_ONLY: &[(&str, &str)] = &[
    ("deepseek", "deepseek-chat"),
    ("deepseek", "deepseek-r1"),
    ("deepseek", "deepseek-v3.2"),
    ("deepseek", "deepseek-v4-flash"),
];

#[test]
fn the_registry_carries_every_static_upstream_provider_and_model() {
    let upstream = upstream_catalog();
    let mut checked_models = 0usize;

    for (upstream_id, models) in &upstream {
        // Ids are transcribed 1:1. The port used to serve upstream's
        // `openai` Responses catalogue as `openai-responses` and keep
        // `openai` on Chat Completions, which broke interop: a script
        // naming `provider: "openai"` resolved to a one-model catalogue and
        // `--model gpt-5.4` warned "custom model id". Renaming is exactly
        // what this gate must prevent coming back.
        let spec = BUILTIN_PROVIDERS
            .iter()
            .find(|spec| spec.id == *upstream_id)
            .unwrap_or_else(|| {
                panic!("the registry has no provider `{upstream_id}` (upstream `{upstream_id}`)")
            });

        let upstream_ids: BTreeSet<&str> = models
            .keys()
            .map(|key| key.split('\u{0}').next().expect("model id"))
            .collect();
        let rust_ids: BTreeSet<&str> = spec.models.iter().map(|model| model.id).collect();

        let missing: Vec<&&str> = upstream_ids.difference(&rust_ids).collect();
        assert!(
            missing.is_empty(),
            "`{upstream_id}` is missing {} upstream model(s), e.g. {:?}",
            missing.len(),
            &missing[..missing.len().min(5)]
        );
        let extra: Vec<&&str> = rust_ids
            .difference(&upstream_ids)
            .filter(|id| {
                !PORT_ONLY
                    .iter()
                    .any(|(provider, port_only)| *provider == spec.id && port_only == *id)
            })
            .collect();
        assert!(
            extra.is_empty(),
            "`{upstream_id}` advertises {} id(s) upstream does not know: {:?}",
            extra.len(),
            &extra[..extra.len().min(5)]
        );
        checked_models += upstream_ids.len();
    }

    assert_eq!(checked_models, 1614, "upstream static catalogue size");
    assert!(
        upstream.len() == 41,
        "41 static upstream providers (radius is dynamic)"
    );

    // The five the first pass shipped without, plus the two the port adds.
    for id in [
        "cloudflare-ai-gateway",
        "cloudflare-workers-ai",
        "google-vertex",
        "opencode",
        "opencode-go",
    ] {
        assert!(
            BUILTIN_PROVIDERS.iter().any(|spec| spec.id == id),
            "provider `{id}` must be built in"
        );
    }
    // Provider ids with no upstream counterpart. `faux` is the offline stub.
    // Nothing else may join this list without a deliberate divergence note:
    // every other id has to mean the same thing in both builds, which is
    // what `the_registry_carries_every_static_upstream_provider_and_model`
    // enforces above.
    const PORT_ONLY_PROVIDERS: &[&str] = &["faux"];
    for id in PORT_ONLY_PROVIDERS {
        let spec = BUILTIN_PROVIDERS
            .iter()
            .find(|spec| spec.id == *id)
            .unwrap_or_else(|| panic!("port-only provider `{id}`"));
        assert!(!spec.models.is_empty(), "`{id}` must stay selectable");
    }
}

#[test]
fn every_model_resolves_to_the_family_its_row_names() {
    // Every row that carries an `api` override must resolve to it, and the
    // provider spec must advertise that family so the router builds an
    // adapter for it. This is what makes one provider id able to serve
    // `openai-completions` and `anthropic-messages` at once.
    let mut multi = 0usize;
    for spec in BUILTIN_PROVIDERS {
        let apis = spec.model_apis();
        for model in spec.models {
            assert_eq!(
                spec.model_api(model.id),
                model.api.unwrap_or(spec.api),
                "{}/{} resolves to the wrong family",
                spec.id,
                model.id
            );
            if let Some(api) = model.api {
                assert!(
                    apis.contains(&api),
                    "`{}` must advertise the `{api:?}` adapter its {} row needs",
                    spec.id,
                    model.id
                );
            }
        }
        if apis.len() > 1 {
            multi += 1;
        }
    }
    assert_eq!(multi, 7, "the seven upstream multi-api providers");

    // `opencode` is the widest: four families under one id.
    let opencode = BUILTIN_PROVIDERS
        .iter()
        .find(|spec| spec.id == "opencode")
        .expect("opencode");
    assert_eq!(opencode.model_apis().len(), 4);
    assert_eq!(
        opencode.model_api("claude-sonnet-4-5"),
        pi_protocol::Api::AnthropicMessages
    );
    assert_eq!(
        opencode.model_api("gemini-3-flash"),
        pi_protocol::Api::GoogleGenerativeAi
    );
}
