//! Refresh of the per-provider pi.dev model catalogs (`models-store.json`), as upstream's
//! `withRemoteCatalog` does through `ModelRuntime.refresh`: at startup of the RPC and
//! interactive modes (non-forced, so the 4 hour window applies) and for `pi update-models`
//! (forced).

use std::time::Duration;

use pi_ai::providers::discovered::{api_from_wire_name, DiscoveredCatalog};
use pi_ai::providers::registry::BUILTIN_PROVIDERS;
use pi_ai::{RemoteCatalogsRefresh, DEFAULT_CATALOG_BASE_URL};
use pi_protocol::{Api, Model, ProviderId};

/// Upstream bounds one catalog refresh to 15 seconds (`main.ts`, `package-manager-cli.ts`).
const REFRESH_TIMEOUT: Duration = Duration::from_secs(15);

const USER_AGENT: &str = concat!("pi-rust/", env!("CARGO_PKG_VERSION"));

/// The built-in providers that have a remote catalog. Radius has its own model source.
pub fn remote_catalog_providers() -> Vec<String> {
    BUILTIN_PROVIDERS
        .iter()
        .filter(|spec| spec.id != "radius")
        .map(|spec| spec.id.to_string())
        .collect()
}

/// Refresh every provider's catalog into `~/.pi/agent/models-store.json`, waiting for the
/// answer. `force` ignores the freshness window.
pub fn refresh_blocking(force: bool) -> Result<RemoteCatalogsRefresh, String> {
    let agent_dir = crate::paths::agent_dir().ok_or("no agent directory")?;
    pi_ai::refresh_remote_catalogs_blocking(
        &agent_dir.join("models-store.json"),
        DEFAULT_CATALOG_BASE_URL,
        &remote_catalog_providers(),
        force,
        USER_AGENT,
        REFRESH_TIMEOUT,
    )
}

/// Refresh the catalogs in the background, unless offline. Failures are ignored, as upstream
/// does (`.catch(() => {})`): the stored catalogs stay as they were.
pub fn spawn_startup_refresh() {
    if crate::process_env::offline_mode() {
        return;
    }
    std::thread::spawn(|| {
        let _ = refresh_blocking(false);
    });
}

/// Whether a stored catalog is newer than the built-in model data (upstream `isNewer`): an
/// unknown built-in timestamp lets every catalog through, otherwise `Last-Modified` must be later.
fn is_newer(last_modified: Option<i64>, local_generated_at: Option<i64>) -> bool {
    match local_generated_at {
        None => true,
        Some(local) => last_modified.is_some_and(|modified| modified > local),
    }
}

/// The models of a built-in provider after its stored pi.dev catalog is applied (upstream
/// `withRemoteCatalog`, `withPersonalizedCatalog`). `None` leaves `existing` untouched.
///
/// - A catalog newer than `local_generated_at` overlays the built-ins by model id: stored
///   entries replace the built-in of the same id and add the ones the build lacks; nothing is
///   removed.
/// - OpenRouter is personalized upstream: a saved entry without `lastModified` is the list of
///   models the user's key may use and replaces the catalog, whatever its age.
///
/// A stored entry whose wire family the provider does not serve already (no built-in model uses
/// it) is skipped, since no adapter is registered for it.
pub fn apply_store_catalog(
    existing: &[Model],
    provider: &ProviderId,
    catalog: &DiscoveredCatalog,
    local_generated_at: Option<i64>,
) -> Option<Vec<Model>> {
    let personalized = provider.0 == "openrouter" && catalog.last_modified.is_none();
    if !personalized && !is_newer(catalog.last_modified, local_generated_at) {
        return None;
    }
    let served: Vec<Api> = existing.iter().map(|model| model.api).collect();
    let fallback_api = served.first().copied();
    let incoming: Vec<Model> = catalog
        .models
        .iter()
        .filter_map(|entry| {
            let known = existing.iter().find(|model| model.id == entry.id);
            let api = match entry.api.as_deref() {
                Some(name) => api_from_wire_name(name)?,
                None => known.map(|model| model.api).or(fallback_api)?,
            };
            if !served.is_empty() && !served.contains(&api) {
                return None;
            }
            Some(Model {
                provider: provider.clone(),
                id: entry.id.clone(),
                api,
                label: entry
                    .name
                    .clone()
                    .or_else(|| known.and_then(|m| m.label.clone())),
                context_window: entry
                    .context_window
                    .or_else(|| known.map(|m| m.context_window))
                    .unwrap_or(0),
                max_output_tokens: entry
                    .max_output_tokens
                    .or_else(|| known.map(|m| m.max_output_tokens))
                    .unwrap_or(0),
            })
        })
        .collect();
    if incoming.is_empty() {
        return None;
    }
    if personalized {
        return Some(incoming);
    }
    let mut merged = existing.to_vec();
    for model in incoming {
        match merged.iter().position(|current| current.id == model.id) {
            Some(index) => merged[index] = model,
            None => merged.push(model),
        }
    }
    Some(merged)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pi_ai::providers::discovered::DiscoveredModel;

    fn model(id: &str, api: Api, window: u32) -> Model {
        Model {
            provider: ProviderId::new("p"),
            id: id.into(),
            api,
            label: Some(id.into()),
            context_window: window,
            max_output_tokens: 10,
        }
    }

    fn entry(id: &str, api: Option<&str>, window: u32) -> DiscoveredModel {
        DiscoveredModel {
            id: id.into(),
            name: Some(format!("{id} remote")),
            api: api.map(String::from),
            context_window: Some(window),
            ..Default::default()
        }
    }

    fn catalog(
        provider: &str,
        last_modified: Option<i64>,
        models: Vec<DiscoveredModel>,
    ) -> DiscoveredCatalog {
        DiscoveredCatalog {
            provider_id: provider.into(),
            models,
            checked_at: None,
            etag: None,
            last_modified,
        }
    }

    #[test]
    fn newer_catalog_overrides_by_id_and_adds_without_removing() {
        let existing = vec![
            model("a", Api::OpenAiChatCompletions, 1),
            model("b", Api::OpenAiChatCompletions, 2),
        ];
        let remote = catalog(
            "p",
            Some(2_000),
            vec![
                entry("b", Some("openai-completions"), 99),
                entry("c", None, 3),
                entry("d", Some("anthropic-messages"), 4),
            ],
        );
        let merged =
            apply_store_catalog(&existing, &ProviderId::new("p"), &remote, Some(1_000)).unwrap();
        let ids: Vec<_> = merged.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["a", "b", "c"], "unserved api `d` skipped, `a` kept");
        assert_eq!(merged[1].context_window, 99);
        assert_eq!(merged[1].label.as_deref(), Some("b remote"));
        assert_eq!(merged[2].api, Api::OpenAiChatCompletions);
    }

    #[test]
    fn older_or_undated_catalog_is_ignored_unless_builtin_age_is_unknown() {
        let existing = vec![model("a", Api::OpenAiChatCompletions, 1)];
        let models = vec![entry("a", None, 50)];
        let id = ProviderId::new("p");
        assert!(apply_store_catalog(
            &existing,
            &id,
            &catalog("p", Some(1_000), models.clone()),
            Some(1_000)
        )
        .is_none());
        assert!(apply_store_catalog(
            &existing,
            &id,
            &catalog("p", None, models.clone()),
            Some(1_000)
        )
        .is_none());
        assert!(apply_store_catalog(&existing, &id, &catalog("p", None, models), None).is_some());
    }

    #[test]
    fn personalized_openrouter_entry_replaces_the_catalog() {
        let id = ProviderId::new("openrouter");
        let existing = vec![
            model("x", Api::OpenAiChatCompletions, 1),
            model("y", Api::OpenAiChatCompletions, 2),
        ];
        let saved = catalog("openrouter", None, vec![entry("y", None, 7)]);
        let merged = apply_store_catalog(&existing, &id, &saved, Some(1_000)).unwrap();
        assert_eq!(merged.len(), 1);
        assert_eq!((merged[0].id.as_str(), merged[0].context_window), ("y", 7));
    }

    #[test]
    fn built_in_data_is_dated() {
        assert!(pi_ai::BUILTIN_MODEL_DATA_GENERATED_AT_MS.is_some_and(|ms| ms > 1_700_000_000_000));
    }
}
