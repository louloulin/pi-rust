//! Classifier adapter registry: `model.api` to implementation, the Rust
//! counterpart of `createProvider({ classifiers: { <api>: ... } })`.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock, RwLock};

use super::catalog::get_classifier_model;
use super::llama_cpp::LlamaCppClassifier;
use super::openai_decisions::OpenAiDecisionsClassifier;
use super::system_one::{CloudflareWorkersAiSystemOneClassifier, TypesafeSystemOneClassifier};
use super::types::{ClassifierApi, ClassifierModel, KnownClassifierApi, ProviderClassifier};

fn custom() -> &'static RwLock<HashMap<String, Arc<dyn ProviderClassifier>>> {
    static CUSTOM: OnceLock<RwLock<HashMap<String, Arc<dyn ProviderClassifier>>>> = OnceLock::new();
    CUSTOM.get_or_init(|| RwLock::new(HashMap::new()))
}

/// Register (or replace) the adapter for `api`. A registration for a known
/// api overrides the built-in adapter, which is how a host swaps in a
/// different implementation (a test double, say).
pub fn register_classifier_api(api: impl Into<String>, adapter: Arc<dyn ProviderClassifier>) {
    match custom().write() {
        Ok(mut map) => map.insert(api.into(), adapter),
        Err(poisoned) => poisoned.into_inner().insert(api.into(), adapter),
    };
}

/// The adapter for `api`: a registered one, else the built-in.
pub fn classifier_for_api(api: &ClassifierApi) -> Option<Arc<dyn ProviderClassifier>> {
    let registered = match custom().read() {
        Ok(map) => map.get(api.as_str()).cloned(),
        Err(poisoned) => poisoned.into_inner().get(api.as_str()).cloned(),
    };
    if registered.is_some() {
        return registered;
    }
    match api {
        ClassifierApi::Known(KnownClassifierApi::TypesafeSystemOne) => {
            Some(Arc::new(TypesafeSystemOneClassifier))
        }
        ClassifierApi::Known(KnownClassifierApi::CloudflareWorkersAiSystemOne) => {
            Some(Arc::new(CloudflareWorkersAiSystemOneClassifier))
        }
        ClassifierApi::Known(KnownClassifierApi::OpenAiDecisions) => {
            Some(Arc::new(OpenAiDecisionsClassifier))
        }
        ClassifierApi::Known(KnownClassifierApi::LlamaCppClassify) => {
            Some(Arc::new(LlamaCppClassifier))
        }
        ClassifierApi::Custom(_) => None,
    }
}

fn provider_models() -> &'static RwLock<HashMap<String, Vec<ClassifierModel>>> {
    static MODELS: OnceLock<RwLock<HashMap<String, Vec<ClassifierModel>>>> = OnceLock::new();
    MODELS.get_or_init(|| RwLock::new(HashMap::new()))
}

/// Publish the classifier models a provider discovered at runtime (a local
/// server's catalog, say), replacing what it published before. An empty list
/// withdraws them. These sit next to the built-in
/// [`CLASSIFIER_MODELS`](super::catalog::CLASSIFIER_MODELS) rather than in it,
/// because that table is generated and immutable.
pub fn set_provider_classifier_models(provider: &str, models: Vec<ClassifierModel>) {
    let mut map = match provider_models().write() {
        Ok(map) => map,
        Err(poisoned) => poisoned.into_inner(),
    };
    if models.is_empty() {
        map.remove(provider);
    } else {
        map.insert(provider.to_string(), models);
    }
}

/// The classifier models published for `provider` with
/// [`set_provider_classifier_models`].
pub fn provider_classifier_models(provider: &str) -> Vec<ClassifierModel> {
    match provider_models().read() {
        Ok(map) => map.get(provider).cloned().unwrap_or_default(),
        Err(poisoned) => poisoned
            .into_inner()
            .get(provider)
            .cloned()
            .unwrap_or_default(),
    }
}

/// `findOfType("classifier", provider, id)`: the built-in catalog first, then
/// what the provider published at runtime.
pub fn find_classifier_model(provider: &str, id: &str) -> Option<ClassifierModel> {
    get_classifier_model(provider, id).cloned().or_else(|| {
        provider_classifier_models(provider)
            .into_iter()
            .find(|m| m.id == id)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::classifier::ClassifierCost;
    use pi_protocol::ProviderId;
    use std::collections::BTreeMap;

    fn model(id: &str) -> ClassifierModel {
        ClassifierModel {
            id: id.into(),
            name: id.into(),
            api: ClassifierApi::Known(KnownClassifierApi::LlamaCppClassify),
            provider: ProviderId::new("registry-test"),
            base_url: "http://h:1".into(),
            input: vec![],
            cost: ClassifierCost::default(),
            headers: BTreeMap::new(),
            context_window: 1,
        }
    }

    #[test]
    fn published_models_are_found_replaced_and_withdrawn() {
        assert!(find_classifier_model("registry-test", "a").is_none());
        set_provider_classifier_models("registry-test", vec![model("a"), model("b")]);
        assert_eq!(find_classifier_model("registry-test", "b").unwrap().id, "b");
        set_provider_classifier_models("registry-test", vec![model("b")]);
        assert!(find_classifier_model("registry-test", "a").is_none());
        assert_eq!(provider_classifier_models("registry-test").len(), 1);
        set_provider_classifier_models("registry-test", vec![]);
        assert!(provider_classifier_models("registry-test").is_empty());
    }
}
