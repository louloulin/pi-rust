//! The `ctx.modelRegistry` port, backed by the real catalog and credentials.
//!
//! What this file is for
//! ---------------------
//!
//! [`pi_extensions::model_registry::ModelRegistryHost`] is the port; this is
//! the adapter the CLI injects. It exists because the catalog and the
//! credential store live in `pi-ai` — `Models`, `BUILTIN_PROVIDERS`,
//! `FileCredentialStore`, the provider-auth registry — and `pi-extensions`
//! deliberately does not depend on that crate. The split mirrors
//! `session_bridge.rs`: the port is declared in the crate the JS host runs in,
//! and the crate that owns the data implements it.
//!
//! Why the catalogue is a snapshot and not a live read
//! --------------------------------------------------
//!
//! `getAll()` / `find()` / `getAvailable()` are synchronous upstream, and
//! `pi-background-tasks` calls `getAll()` from inside its own turn to build a
//! context-window index. Locking the session on every such read would put an
//! extension's catalogue walk on the critical path of a live turn, so this
//! adapter holds the [`Models`] the CLI resolved at startup (built-ins merged
//! with `models.json` and the TS-discovered catalogs) and reads it without a
//! lock. `pi.registerProvider` registrations are merged on the host side, in
//! `host_model_registry`, because they live in the host's own state.
//!
//! Credentials are the one part that must not be a snapshot: a `/login` run
//! during the session has to be visible to the next `getApiKeyAndHeaders`, so
//! every credential method goes through the live store the router holds.
//!
//! The shape of `all_models`
//! -------------------------
//!
//! Values are upstream's `Model` JSON. Two fields are reconstructed rather
//! than read, and both are deliberate:
//!
//! * `input` is `["text"]`. Upstream types it as a required array and the
//!   installed corpus reads it (`model.input.includes("text")` in
//!   `pi-web-access`), so omitting it would turn a conservative answer into a
//!   `TypeError`. This build's registry records no modality, so text-only is
//!   the honest value — the same call `BuiltinModelCatalog` makes.
//! * `baseUrl` / `reasoning` / `cost` come from the catalog bridge, which
//!   already mirrors upstream's shape for these fields.

use std::sync::Arc;

use pi_ai::auth::AuthContext;
use pi_extensions::model_registry::{ModelRegistryHost, ResolvedRequestAuth};
use pi_extensions::BuiltinModelCatalog;
use serde_json::{json, Value};

/// Env lookup used to resolve `$VAR` keys and env-based availability.
///
/// Injectable so tests stay hermetic, the same reason
/// [`ProviderRouter::from_env_with`](crate::provider::ProviderRouter::from_env_with)
/// takes one.
pub type EnvLookup = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// The [`ModelRegistryHost`] the CLI injects.
pub struct RuntimeModelRegistry {
    /// The catalogue the session resolved at startup.
    models: pi_ai::Models,
    /// Reader for the upstream `Model` shape of the built-in rows.
    catalog: Arc<dyn BuiltinModelCatalog>,
    /// Live credential store — shared with the router, so a login performed
    /// mid-session is visible here.
    ///
    /// Held concretely rather than as `dyn CredentialStore` for one reason:
    /// `hasConfiguredAuth` / `getProviderAuthStatus` are synchronous upstream
    /// and have to answer from a *stored* credential, and the only
    /// synchronous read of the store is `FileCredentialStore`'s own cached
    /// file parse. Boxing it would leave those two methods answering
    /// `false` for a user who authenticated with `/login`.
    credentials: Arc<pi_ai::FileCredentialStore>,
    /// Ambient auth context (env, files) the resolver consults.
    auth_context: Arc<dyn AuthContext>,
    get_env: EnvLookup,
}

impl std::fmt::Debug for RuntimeModelRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RuntimeModelRegistry")
            .field("providers", &self.catalog.provider_ids().len())
            .finish_non_exhaustive()
    }
}

impl RuntimeModelRegistry {
    /// Build the adapter over the session's catalog and credentials.
    pub fn new(
        models: pi_ai::Models,
        catalog: Arc<dyn BuiltinModelCatalog>,
        credentials: Arc<pi_ai::FileCredentialStore>,
        auth_context: Arc<dyn AuthContext>,
        get_env: impl Fn(&str) -> Option<String> + Send + Sync + 'static,
    ) -> Self {
        Self {
            models,
            catalog,
            credentials,
            auth_context,
            get_env: Arc::new(get_env),
        }
    }

    /// Resolve a `pi.registerProvider` `apiKey` string without going through
    /// the store: a literal is used verbatim, `$VAR` / `${VAR}` is read from
    /// the injected environment, and the `!command` form is refused (this
    /// build never executes a command to obtain a credential — the same rule
    /// [`crate::provider::resolve_extension_api_key`] applies).
    fn registered_key(&self, raw: Option<&str>) -> Option<String> {
        let raw = raw?.trim();
        if raw.is_empty() || raw.starts_with('!') {
            return None;
        }
        let var = if let Some(inner) = raw.strip_prefix("${").and_then(|s| s.strip_suffix('}')) {
            Some(inner)
        } else {
            raw.strip_prefix('$')
        };
        match var {
            None => Some(raw.to_string()),
            Some("") => None,
            Some(name) => (self.get_env)(name).filter(|value| !value.is_empty()),
        }
    }

    /// An ambient credential for `provider`, from the injected environment
    /// first and the process environment's ambient sources second.
    ///
    /// The injected lookup owns the registry's own env vars — that is what
    /// makes this hermetic under test, and what makes it agree with the
    /// router, which resolves through the same closure. `get_env_api_key`
    /// runs after it for the sources that are not a plain variable
    /// (`amazon-bedrock`'s profile / IAM files, the OpenCode session key),
    /// which no `Fn(&str)` can express.
    fn env_key(&self, provider: &str) -> Option<String> {
        pi_ai::providers::registry::api_key_env_vars(provider)
            .iter()
            .find_map(|name| (self.get_env)(name).filter(|value| !value.is_empty()))
            .or_else(|| pi_ai::get_env_api_key(provider, None))
    }

    /// Whether a credential is stored for `provider`, answered from the
    /// store's cached file parse. Synchronous because its two callers are.
    fn stored(&self, provider: &str) -> bool {
        self.credentials.configured_providers().contains(provider)
    }

    /// The key and headers for a built-in classifier / image call: the caller's own
    /// `options.apiKey` / `options.headers` win, the provider's resolved auth fills the rest.
    async fn wire_auth(
        &self,
        provider: &str,
        options: &Value,
    ) -> (
        Option<String>,
        std::collections::BTreeMap<String, Option<String>>,
    ) {
        let mut api_key = options
            .get("apiKey")
            .and_then(Value::as_str)
            .filter(|key| !key.is_empty())
            .map(str::to_string);
        let mut headers: std::collections::BTreeMap<String, Option<String>> = Default::default();
        if api_key.is_none() {
            let resolved = self.api_key_and_headers(provider, None, None).await;
            if resolved.get("ok").and_then(Value::as_bool) == Some(true) {
                api_key = resolved
                    .get("apiKey")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                if let Some(resolved) = resolved.get("headers").and_then(Value::as_object) {
                    for (name, value) in resolved {
                        headers.insert(name.clone(), value.as_str().map(str::to_string));
                    }
                }
            }
        }
        if let Some(own) = options.get("headers").and_then(Value::as_object) {
            for (name, value) in own {
                headers.insert(name.clone(), value.as_str().map(str::to_string));
            }
        }
        (api_key, headers)
    }

    /// One row in the upstream `Model` shape, with the fields this build has
    /// to reconstruct filled in.
    fn enrich(&self, mut value: Value) -> Value {
        if let Some(object) = value.as_object_mut() {
            object
                .entry("input".to_string())
                .or_insert_with(|| json!(["text"]));
        }
        value
    }
}

/// Which spelling [`convert_keys`] produces.
#[derive(Clone, Copy)]
enum KeyCase {
    /// `baseUrl` -> `base_url` (and the image model's `name` -> `label`).
    Snake,
    /// `stop_reason` -> `stopReason`.
    Camel,
}

/// Rename the object keys of `value`, recursively. `pi-ai`'s image types serialize
/// snake_case while upstream's JSON is camelCase. Values of `headers` / `metadata` keep their
/// keys: those are caller data, not field names.
fn convert_keys(value: Value, case: KeyCase) -> Value {
    match value {
        Value::Array(items) => Value::Array(
            items
                .into_iter()
                .map(|item| convert_keys(item, case))
                .collect(),
        ),
        Value::Object(map) => Value::Object(
            map.into_iter()
                .map(|(key, value)| {
                    let verbatim = matches!(key.as_str(), "headers" | "metadata");
                    let renamed = match case {
                        KeyCase::Snake if key == "name" => "label".to_string(),
                        KeyCase::Snake => camel_to_snake(&key),
                        KeyCase::Camel => snake_to_camel(&key),
                    };
                    let value = if verbatim {
                        value
                    } else {
                        convert_keys(value, case)
                    };
                    (renamed, value)
                })
                .collect(),
        ),
        other => other,
    }
}

fn camel_to_snake(key: &str) -> String {
    let mut out = String::with_capacity(key.len() + 2);
    for c in key.chars() {
        if c.is_ascii_uppercase() {
            out.push('_');
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

fn snake_to_camel(key: &str) -> String {
    let mut out = String::with_capacity(key.len());
    let mut upper = false;
    for c in key.chars() {
        if c == '_' {
            upper = true;
        } else if upper {
            out.push(c.to_ascii_uppercase());
            upper = false;
        } else {
            out.push(c);
        }
    }
    out
}

#[async_trait::async_trait]
impl ModelRegistryHost for RuntimeModelRegistry {
    fn all_models(&self) -> Vec<Value> {
        let mut rows: Vec<Value> = Vec::new();
        let mut seen: std::collections::HashSet<(String, String)> =
            std::collections::HashSet::new();
        // The generated catalog first, so a model the two sources share keeps
        // the curated fields (cost, reasoning) rather than the sparse row
        // `models.json` happens to carry.
        for provider in self.catalog.provider_ids() {
            if let Some(models) = self.catalog.models(&provider) {
                for model in models {
                    if let (Some(provider), Some(id)) = (
                        model.get("provider").and_then(Value::as_str),
                        model.get("id").and_then(Value::as_str),
                    ) {
                        seen.insert((provider.to_string(), id.to_string()));
                    }
                    rows.push(self.enrich(model));
                }
            }
        }
        // Then anything the session's catalog holds that the generated table
        // does not: `models.json` overlays and the TS-discovered provider
        // catalogs (`models-store.json`), which is where a user-invented
        // gateway lives.
        for (provider, model) in self.models.iter() {
            if !seen.insert((provider.0.clone(), model.id.clone())) {
                continue;
            }
            let builtin = self
                .catalog
                .models(&provider.0)
                .and_then(|models| {
                    models.into_iter().find(|row| {
                        row.get("id").and_then(Value::as_str) == Some(model.id.as_str())
                    })
                })
                .unwrap_or(Value::Null);
            let base_url = builtin
                .get("baseUrl")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let cost = builtin.get("cost").cloned().unwrap_or_else(
                || json!({"input": 0.0, "output": 0.0, "cacheRead": 0.0, "cacheWrite": 0.0}),
            );
            // Extension-registered models carry their request-shaping fields in
            // the `model_meta` overrides (the catalog entry has no room for them).
            let meta = pi_ai::model_meta::ModelMeta::lookup(&provider.0, &model.id);
            let reasoning = meta
                .reasoning
                .or_else(|| builtin.get("reasoning").and_then(Value::as_bool))
                .unwrap_or(false);
            let mut row = json!({
                "id": model.id,
                "name": model.label.clone().unwrap_or_else(|| model.id.clone()),
                "api": model.api.api_id(),
                "provider": provider.0,
                "baseUrl": base_url,
                "reasoning": reasoning,
                "cost": cost,
                "contextWindow": model.context_window,
                "maxTokens": model.max_output_tokens,
            });
            if meta.input_image == Some(true) {
                row["input"] = json!(["text", "image"]);
            }
            if !meta.compat.is_empty() {
                row["compat"] = Value::Object(meta.compat.clone());
            }
            if !meta.thinking_level_map.is_empty() {
                let mut levels = serde_json::Map::new();
                for level in pi_protocol::ThinkingLevel::ALL {
                    if let Some(entry) = meta.thinking_level_map.entry(level) {
                        levels.insert(level.to_string(), entry.map_or(Value::Null, Value::from));
                    }
                }
                row["thinkingLevelMap"] = Value::Object(levels);
            }
            rows.push(self.enrich(row));
        }
        rows
    }

    fn display_name(&self, provider: &str) -> Option<String> {
        pi_ai::providers::registry::BUILTIN_PROVIDERS
            .iter()
            .find(|spec| spec.id == provider)
            .map(|spec| spec.display_name.to_string())
    }

    fn is_configured(&self, provider: &str, registered_api_key: Option<&str>) -> bool {
        // A provider the extension registered is configured when its own key
        // resolves; the store is not consulted, because the registration is
        // the credential.
        if self.registered_key(registered_api_key).is_some() {
            return true;
        }
        if self.env_key(provider).is_some() {
            return true;
        }
        // A stored credential counts, whether it is an api key or an OAuth
        // token: `pi-subagents` gates its watchdog on this and then resolves
        // the key through `getApiKeyAndHeaders`, so a `false` here for a
        // logged-in user would abort a turn the host could have run.
        self.stored(provider)
    }

    fn provider_auth_status(&self, provider: &str, registered_api_key: Option<&str>) -> Value {
        if registered_api_key.is_some() {
            return if self.registered_key(registered_api_key).is_some() {
                json!({"configured": true, "source": "runtime", "label": registered_api_key})
            } else {
                json!({"configured": false})
            };
        }
        if self.env_key(provider).is_some() {
            return json!({"configured": true, "source": "environment"});
        }
        if self.stored(provider) {
            return json!({"configured": true, "source": "stored"});
        }
        json!({"configured": false})
    }

    async fn api_key_and_headers(
        &self,
        provider: &str,
        registered_api_key: Option<&str>,
        registered_base_url: Option<&str>,
    ) -> Value {
        // A registration's own key wins: upstream's `ProviderConfig.apiKey`
        // is what the provider will authenticate with, and the credential
        // store has no entry for a name only the extension knows.
        if let Some(key) = self.registered_key(registered_api_key) {
            let mut auth = ResolvedRequestAuth::resolved(Some(key));
            if let Some(base_url) = registered_base_url.filter(|url| !url.is_empty()) {
                auth.base_url = Some(base_url.to_string());
            }
            return serde_json::to_value(auth).unwrap_or(Value::Null);
        }
        let Some(provider_auth) = pi_ai::provider_auth_for(provider) else {
            return serde_json::to_value(ResolvedRequestAuth::failure(provider))
                .unwrap_or(Value::Null);
        };
        match pi_ai::resolve_provider_auth(
            provider,
            &provider_auth,
            self.credentials.as_ref() as &dyn pi_ai::CredentialStore,
            self.auth_context.as_ref(),
            None,
        )
        .await
        {
            Ok(Some(resolved)) => {
                let mut auth = ResolvedRequestAuth::resolved(resolved.auth.api_key.clone());
                if let Some(headers) = resolved.auth.headers.as_ref() {
                    let headers: std::collections::BTreeMap<String, String> = headers
                        .iter()
                        .filter_map(|(name, value)| {
                            value.as_ref().map(|value| (name.clone(), value.clone()))
                        })
                        .collect();
                    if !headers.is_empty() {
                        auth.headers = Some(headers);
                    }
                }
                auth.base_url = resolved
                    .auth
                    .base_url
                    .clone()
                    .or_else(|| registered_base_url.map(str::to_string));
                auth.env = resolved.env.clone();
                serde_json::to_value(auth).unwrap_or(Value::Null)
            }
            Ok(None) => {
                serde_json::to_value(ResolvedRequestAuth::failure(provider)).unwrap_or(Value::Null)
            }
            Err(error) => {
                let auth = ResolvedRequestAuth {
                    ok: false,
                    error: Some(error.to_string()),
                    ..ResolvedRequestAuth::default()
                };
                serde_json::to_value(auth).unwrap_or(Value::Null)
            }
        }
    }

    async fn provider_auth(
        &self,
        provider: &str,
        registered_api_key: Option<&str>,
    ) -> Option<Value> {
        if let Some(key) = self.registered_key(registered_api_key) {
            return Some(json!({"auth": {"apiKey": key}}));
        }
        let provider_auth = pi_ai::provider_auth_for(provider)?;
        let resolved = pi_ai::resolve_provider_auth(
            provider,
            &provider_auth,
            self.credentials.as_ref() as &dyn pi_ai::CredentialStore,
            self.auth_context.as_ref(),
            None,
        )
        .await
        .ok()
        .flatten()?;
        let mut auth = serde_json::Map::new();
        if let Some(key) = resolved.auth.api_key.as_ref() {
            auth.insert("apiKey".to_string(), Value::String(key.clone()));
        }
        if let Some(headers) = resolved.auth.headers.as_ref() {
            let headers: serde_json::Map<String, Value> = headers
                .iter()
                .filter_map(|(name, value)| {
                    value
                        .as_ref()
                        .map(|value| (name.clone(), Value::String(value.clone())))
                })
                .collect();
            if !headers.is_empty() {
                auth.insert("headers".to_string(), Value::Object(headers));
            }
        }
        if let Some(base_url) = resolved.auth.base_url.as_ref() {
            auth.insert("baseUrl".to_string(), Value::String(base_url.clone()));
        }
        let mut out = serde_json::Map::new();
        out.insert("auth".to_string(), Value::Object(auth));
        if let Some(env) = resolved.env.as_ref() {
            out.insert("env".to_string(), serde_json::to_value(env).ok()?);
        }
        if let Some(source) = resolved.source.as_ref() {
            out.insert("source".to_string(), Value::String(source.clone()));
        }
        Some(Value::Object(out))
    }

    async fn api_key_for_provider(
        &self,
        provider: &str,
        registered_api_key: Option<&str>,
    ) -> Option<String> {
        if let Some(key) = self.registered_key(registered_api_key) {
            return Some(key);
        }
        pi_ai::resolve_api_key_for_provider(
            provider,
            self.credentials.as_ref() as &dyn pi_ai::CredentialStore,
            self.auth_context.as_ref(),
            None,
        )
        .await
        .ok()
        .flatten()
        .and_then(|credential| credential.key)
    }

    async fn classify(&self, model: Value, context: Value, options: Value) -> Option<Value> {
        let model: pi_ai::classifier::ClassifierModel = serde_json::from_value(model).ok()?;
        pi_ai::classifier::classifier_for_api(&model.api)?;
        let context = match serde_json::from_value::<pi_ai::classifier::ClassifierContext>(context)
        {
            Ok(context) => context,
            Err(error) => {
                let failure = pi_ai::classifier::ClassifierResult::failure(
                    &model,
                    format!("Invalid classifier context: {error}"),
                    false,
                );
                return serde_json::to_value(failure).ok();
            }
        };
        let (api_key, headers) = self.wire_auth(&model.provider.0, &options).await;
        let classifier_options = pi_ai::classifier::ClassifierOptions {
            temperature: options.get("temperature").and_then(Value::as_f64),
            api_key,
            headers,
            timeout_ms: options.get("timeoutMs").and_then(Value::as_u64),
            max_retries: options
                .get("maxRetries")
                .and_then(Value::as_u64)
                .map(|n| n as u32),
            max_retry_delay_ms: options.get("maxRetryDelayMs").and_then(Value::as_u64),
            ..Default::default()
        };
        let result = pi_ai::classifier::classify(&model, &context, &classifier_options).await;
        serde_json::to_value(result).ok()
    }

    async fn generate_images(&self, model: Value, context: Value, options: Value) -> Option<Value> {
        let model: pi_ai::images::ImagesModel =
            serde_json::from_value(convert_keys(model, KeyCase::Snake)).ok()?;
        let context: pi_ai::images::ImagesContext =
            serde_json::from_value(convert_keys(context, KeyCase::Snake)).ok()?;
        let (api_key, headers) = self.wire_auth(&model.provider.0, &options).await;
        let images_options = pi_ai::images::ImagesOptions {
            api_key,
            headers,
            timeout_ms: options.get("timeoutMs").and_then(Value::as_u64),
            max_retries: options
                .get("maxRetries")
                .and_then(Value::as_u64)
                .map(|n| n as u32),
            max_retry_delay_ms: options.get("maxRetryDelayMs").and_then(Value::as_u64),
            metadata: options.get("metadata").cloned(),
            ..Default::default()
        };
        // `Err` is "no adapter for this api": let the shim report it.
        let result = pi_ai::images::generate_images(&model, &context, &images_options)
            .await
            .ok()?;
        Some(convert_keys(
            serde_json::to_value(result).ok()?,
            KeyCase::Camel,
        ))
    }

    async fn refresh(&self, options: Value) -> Value {
        let _ = options;
        // The catalog is resolved once at startup (`build_default_models` +
        // `merge_discovered_catalogs`). A live re-read of `models.json` is the
        // one refresh this build can do synchronously and honestly; anything a
        // provider would have to fetch over the network is left to the CLI's
        // own `--update-models` path rather than faked here.
        let mut errors = serde_json::Map::new();
        if let Some(agent_dir) = crate::paths::agent_dir() {
            let path = agent_dir.join("models.json");
            match pi_ai::Models::load_models_json_with_warnings(&path) {
                Ok(loaded) => {
                    let problems: Vec<String> = loaded
                        .warnings
                        .into_iter()
                        .chain(loaded.provider_errors)
                        .collect();
                    if !problems.is_empty() {
                        errors.insert(
                            "models.json".to_string(),
                            Value::String(problems.join("\n\n")),
                        );
                    }
                }
                Err(pi_ai::LoadModelsError::Io { .. }) => {}
                Err(error) => {
                    errors.insert("models.json".to_string(), Value::String(error.to_string()));
                }
            }
        }
        json!({"aborted": false, "errors": errors})
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn harness(env: &'static [(&'static str, &'static str)]) -> RuntimeModelRegistry {
        RuntimeModelRegistry::new(
            pi_ai::Models::new(),
            crate::extensions::model_catalog::builtin_model_catalog(),
            Arc::new(pi_ai::FileCredentialStore::new(
                std::env::temp_dir().join("pi-model-registry-test-auth.json"),
            )),
            pi_ai::default_provider_auth_context(),
            move |name| {
                env.iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, value)| (*value).to_string())
            },
        )
    }

    #[test]
    fn convert_keys_maps_field_names_but_not_header_names() {
        let model = json!({"baseUrl": "u", "name": "n", "cost": {"cacheRead": 1}, "headers": {"X-Api-Key": "k"}});
        let snake = convert_keys(model, KeyCase::Snake);
        assert_eq!(
            snake,
            json!({"base_url": "u", "label": "n", "cost": {"cache_read": 1}, "headers": {"X-Api-Key": "k"}})
        );
        let camel = convert_keys(
            json!({"stop_reason": "stop", "usage": {"total_tokens": 3}}),
            KeyCase::Camel,
        );
        assert_eq!(
            camel,
            json!({"stopReason": "stop", "usage": {"totalTokens": 3}})
        );
    }

    struct FakeClassifier;

    #[async_trait::async_trait]
    impl pi_ai::classifier::ProviderClassifier for FakeClassifier {
        async fn classify(
            &self,
            model: &pi_ai::classifier::ClassifierModel,
            _context: &pi_ai::classifier::ClassifierContext,
            options: &pi_ai::classifier::ClassifierOptions,
        ) -> pi_ai::classifier::ClassifierResult {
            let mut result = pi_ai::classifier::ClassifierResult::new(model);
            result.error_message = options.api_key.clone();
            result
        }
    }

    #[tokio::test]
    async fn classify_runs_the_built_in_adapter_and_declines_unknown_apis() {
        pi_ai::classifier::register_classifier_api(
            "bridge-test-classifier",
            Arc::new(FakeClassifier),
        );
        let registry = harness(&[]);
        let model = |api: &str| {
            json!({
                "id": "m", "name": "m", "api": api, "provider": "bridge-test",
                "baseUrl": "http://x", "input": ["text"], "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0},
                "contextWindow": 1000,
            })
        };
        let context = json!({"state": {}, "questions": {}});
        let result = registry
            .classify(
                model("bridge-test-classifier"),
                context.clone(),
                json!({"apiKey": "k1"}),
            )
            .await
            .expect("registered api is served");
        assert_eq!(result["stopReason"], "stop");
        assert_eq!(result["errorMessage"], "k1");
        assert!(registry
            .classify(model("no-such-classifier-api"), context, json!({}))
            .await
            .is_none());
        assert!(registry
            .generate_images(
                json!({"id": "m", "name": "m", "api": "no-such-images-api", "provider": "p", "baseUrl": "u"}),
                json!({"input": [{"type": "text", "text": "hi"}]}),
                json!({}),
            )
            .await
            .is_none());
    }

    #[test]
    fn registered_keys_resolve_literals_and_refs_but_never_commands() {
        static ENV: &[(&str, &str)] = &[("ACME_TOKEN", "secret")];
        let registry = harness(ENV);
        assert_eq!(
            registry.registered_key(Some("sk-literal")).as_deref(),
            Some("sk-literal")
        );
        assert_eq!(
            registry.registered_key(Some("$ACME_TOKEN")).as_deref(),
            Some("secret")
        );
        assert_eq!(
            registry.registered_key(Some("${ACME_TOKEN}")).as_deref(),
            Some("secret")
        );
        assert_eq!(registry.registered_key(Some("$MISSING")), None);
        // The `!command` form is rejected rather than executed: this build
        // never runs a command to obtain a credential.
        assert_eq!(
            registry.registered_key(Some("!security find-generic-password")),
            None
        );
        assert_eq!(registry.registered_key(Some("   ")), None);
    }

    #[test]
    fn the_catalogue_is_upstream_shaped_and_input_is_never_missing() {
        let registry = harness(&[]);
        let rows = registry.all_models();
        assert!(!rows.is_empty(), "the built-in registry must be reachable");
        let row = rows
            .iter()
            .find(|row| row["id"] == "gpt-4")
            .expect("gpt-4 is in the built-in table");
        // Cost crosses as USD, not micro-USD, and `input` — which the corpus
        // reads with `.includes("text")` — is always an array.
        assert_eq!(row["cost"]["input"], serde_json::json!(30.0));
        assert_eq!(row["input"], serde_json::json!(["text"]));
        assert!(row["contextWindow"].is_number());
        assert!(row["provider"].is_string());
    }

    #[test]
    fn extension_models_keep_reasoning_compat_and_thinking_level_map() {
        let mut models = pi_ai::Models::new();
        models.set_provider(
            pi_protocol::ProviderId::new("meta-ext"),
            vec![pi_protocol::Model {
                provider: pi_protocol::ProviderId::new("meta-ext"),
                id: "thinker".to_string(),
                api: pi_protocol::Api::OpenAiChatCompletions,
                label: None,
                context_window: 8_000,
                max_output_tokens: 1_000,
            }],
        );
        let mut compat = serde_json::Map::new();
        compat.insert("thinkingFormat".into(), json!("qwen-chat-template"));
        pi_ai::model_meta::register_model_meta(
            "meta-ext",
            "thinker",
            pi_ai::model_meta::ModelMeta {
                reasoning: Some(true),
                input_image: Some(true),
                thinking_level_map: pi_ai::model_meta::ThinkingLevelMap::from_json(
                    &json!({"off": "off", "low": null, "medium": "medium"}),
                ),
                compat,
                ..Default::default()
            },
        );
        let registry = RuntimeModelRegistry::new(
            models,
            crate::extensions::model_catalog::builtin_model_catalog(),
            Arc::new(pi_ai::FileCredentialStore::new(
                std::env::temp_dir().join("pi-model-registry-test-auth-meta.json"),
            )),
            pi_ai::default_provider_auth_context(),
            |_| None,
        );
        let rows = registry.all_models();
        let row = rows
            .iter()
            .find(|row| row["provider"] == "meta-ext")
            .unwrap();
        assert_eq!(row["reasoning"], true);
        assert_eq!(row["input"], json!(["text", "image"]));
        assert_eq!(row["compat"]["thinkingFormat"], "qwen-chat-template");
        assert_eq!(
            row["thinkingLevelMap"],
            json!({"off": "off", "low": null, "medium": "medium"})
        );
    }

    #[test]
    fn a_provider_a_models_json_declared_but_the_table_lacks_still_appears() {
        let mut models = pi_ai::Models::new();
        models.set_provider(
            pi_protocol::ProviderId::new("lumos"),
            vec![pi_protocol::Model {
                provider: pi_protocol::ProviderId::new("lumos"),
                id: "deepseek-v4-flash".to_string(),
                api: pi_protocol::Api::OpenAiChatCompletions,
                label: Some("DeepSeek V4 Flash".to_string()),
                context_window: 128_000,
                max_output_tokens: 8_192,
            }],
        );
        let registry = RuntimeModelRegistry::new(
            models,
            crate::extensions::model_catalog::builtin_model_catalog(),
            Arc::new(pi_ai::FileCredentialStore::new(
                std::env::temp_dir().join("pi-model-registry-test-auth-lumos.json"),
            )),
            pi_ai::default_provider_auth_context(),
            |_| None,
        );
        let rows = registry.all_models();
        let row = rows
            .iter()
            .find(|row| row["provider"] == "lumos")
            .expect("the discovered provider must be visible to getAll()");
        assert_eq!(row["id"], "deepseek-v4-flash");
        assert_eq!(row["api"], "openai-completions");
        assert_eq!(row["contextWindow"], 128_000);
        assert_eq!(row["input"], serde_json::json!(["text"]));
        // No duplicate: the id appears exactly once even though the generated
        // table is walked first.
        let matches = rows
            .iter()
            .filter(|row| row["provider"] == "lumos" && row["id"] == "deepseek-v4-flash")
            .count();
        assert_eq!(matches, 1);
    }

    #[test]
    fn configured_follows_environment_and_registered_keys() {
        static ENV: &[(&str, &str)] = &[("ANTHROPIC_API_KEY", "sk-env")];
        let registry = harness(ENV);
        assert!(registry.is_configured("anthropic", None));
        // A `$VAR` reference that does not resolve is not a credential:
        // upstream's composer leaves the provider unconfigured rather than
        // counting the literal string as a key.
        assert!(!registry.is_configured("gateway", Some("$UNSET_VAR")));
        assert!(registry.is_configured("gateway", Some("sk-gateway")));
        assert!(!registry.is_configured("quiet", None));
    }
}
