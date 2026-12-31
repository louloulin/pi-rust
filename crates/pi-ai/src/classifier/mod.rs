//! Structured classification — the Rust port of the classifier slice of
//! `packages/ai/src/models.ts` (`Models.classify`, `createProvider({
//! classifiers })`), `types.ts`, `utils/model-operations.ts`, the
//! `api/*-system-one.ts` / `api/openai-decisions.ts` modules and the
//! `typesafe` provider.
//!
//! A classifier model answers named questions about a JSON state with
//! probabilities instead of generating text:
//!
//! ```no_run
//! use pi_ai::classifier::{
//!     classify, get_classifier_model, ClassifierContext, ClassifierOptions,
//! };
//!
//! # async fn example() {
//! let model = get_classifier_model("typesafe", "jev-latest").expect("catalogued");
//! let context = ClassifierContext::default();
//! let options = ClassifierOptions::default(); // key from TYPESAFE_API_KEY
//! let result = classify(model, &context, &options).await;
//! # let _ = result;
//! # }
//! ```
//!
//! # Port status
//!
//! Adapters: `typesafe-system-one`, `cloudflare-workers-ai-system-one`,
//! `openai-decisions` and `llama-cpp-classify` (a multi-endpoint logprob
//! readout against llama-server, no API key required).

pub mod catalog;
mod generated_catalog;
pub mod llama_cpp;
pub mod openai_decisions;
pub mod registry;
mod shared;
pub mod system_one;
pub mod types;

pub use catalog::{
    classifier_api_key_env_vars, classifier_providers, find_classifier_provider,
    get_classifier_model, ClassifierModelSpec, ClassifierProviderSpec, ClassifierTierSpec,
    CLASSIFIER_MODELS,
};
pub use llama_cpp::LlamaCppClassifier;
pub use openai_decisions::OpenAiDecisionsClassifier;
pub use registry::{
    classifier_for_api, find_classifier_model, provider_classifier_models,
    register_classifier_api, set_provider_classifier_models,
};
pub use shared::calculate_classifier_cost;
pub use system_one::{CloudflareWorkersAiSystemOneClassifier, TypesafeSystemOneClassifier};
pub use types::{
    ClassifierAnswer, ClassifierApi, ClassifierBoolAnswer, ClassifierBoolCriteria,
    ClassifierBoolQuestion, ClassifierChoiceAnswer, ClassifierChoiceQuestion, ClassifierContext,
    ClassifierCost, ClassifierCostRates, ClassifierCostTier, ClassifierModel, ClassifierOptions,
    ClassifierPayloadHook, ClassifierQuestion, ClassifierResponseHook, ClassifierResponseInfo,
    ClassifierResult, ClassifierScoreAnswer, ClassifierScoreQuestion, ClassifierStopReason,
    KnownClassifierApi, ProviderClassifier,
};

use crate::utils::provider_env::get_provider_env_value;

/// Substitute `{NAME}` segments of a base URL from the provider-scoped env,
/// then the process environment (Cloudflare's account id, for one). A
/// placeholder with no value is left verbatim so the failure names it.
fn expand_base_url(template: &str, options: &ClassifierOptions) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find('{') {
        out.push_str(&rest[..start]);
        let Some(end) = rest[start..].find('}') else {
            break;
        };
        let name = &rest[start + 1..start + end];
        match get_provider_env_value(name, options.env.as_ref()) {
            Some(value) => out.push_str(&value),
            None => out.push_str(&rest[start..start + end + 1]),
        }
        rest = &rest[start + end + 1..];
    }
    out.push_str(rest);
    out
}

/// The API key for `model`'s provider: the explicit option, else the first
/// configured credential env var.
fn resolve_api_key(model: &ClassifierModel, options: &ClassifierOptions) -> Option<String> {
    if let Some(key) = options.api_key.as_ref().filter(|key| !key.is_empty()) {
        return Some(key.clone());
    }
    classifier_api_key_env_vars(&model.provider.0)
        .iter()
        .find_map(|name| get_provider_env_value(name, options.env.as_ref()))
}

/// Upstream `Models.classify`: classify `context` with `model` through the
/// adapter registered for `model.api`. Never fails; every problem (an image on
/// a text-only model, a missing adapter, a transport error) comes back as a
/// [`ClassifierResult`] with a non-`stop` reason.
pub async fn classify(
    model: &ClassifierModel,
    context: &ClassifierContext,
    options: &ClassifierOptions,
) -> ClassifierResult {
    // Upstream `assertClassifierInputSupported`.
    if !context.images.is_empty() && !model.accepts_images() {
        return ClassifierResult::failure(
            model,
            format!(
                "Model {}/{} does not accept image input",
                model.provider, model.id
            ),
            false,
        );
    }
    let Some(adapter) = classifier_for_api(&model.api) else {
        return ClassifierResult::failure(
            model,
            format!(
                "Provider {} has no classifier implementation for \"{}\"",
                model.provider, model.api
            ),
            false,
        );
    };
    let mut model = model.clone();
    model.base_url = expand_base_url(&model.base_url, options);
    let mut options = options.clone();
    options.api_key = resolve_api_key(&model, &options);
    adapter.classify(&model, context, &options).await
}

