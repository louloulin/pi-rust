//! Virtual models: catalog entries that route each request to a physical model.
//!
//! Port of `packages/coding-agent/src/core/virtual-models.ts`. The selection (a `model_change`
//! entry, the agent's current model, `ctx.model`) may name a virtual model. Everything below the
//! routing step only sees physical models: providers stream them and assistant messages record
//! them. A virtual model never reaches a provider.
//!
//! Virtual models belong to a provider id but are not provider models. [`VirtualModelRegistry`]
//! keeps them separately and [`with_virtual_models`] adds them to a provider's catalog, so any
//! provider, including one with physical models, can list several virtual models.
//!
//! Models and messages stay `serde_json::Value`s in upstream's JSON shapes: that is the shape
//! `pi.registerVirtualModel` routers receive and return, and the shape session entries have on
//! disk, so nothing here converts between a second set of types.
//!
//! What is ported and what is not
//! ------------------------------
//!
//! Ported: the constants, the pure helpers ([`is_virtual_model`], [`find_latest_response`],
//! [`get_branch_selection`], [`get_virtual_model_state`], [`create_virtual_model`],
//! [`with_virtual_models`]) and the registry with the validation upstream's `ModelRuntime` does
//! at registration. The extension bridge ([`crate::extensions::virtual_model_bridge`]) feeds the
//! registry from `pi.registerVirtualModel` and calls the extension's `route`.
//!
//! Not ported: `unroutedStream` / the `Provider` wrapper. The Rust catalog is not a `Provider`
//! object graph; a request for a model whose `api` is [`VIRTUAL_MODEL_API`] has to be routed
//! first by the caller ([`VirtualModelRegistry::route`]), and [`unrouted_error`] is the error to
//! fail with when nothing routed it. Hooking the per-request routing into the agent loop belongs
//! to the loop owner; this module is the registry and routing seam it calls.

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};

use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// API id of virtual catalog entries. Requests for it fail unless routed first.
pub const VIRTUAL_MODEL_API: &str = "pi-virtual";

/// Custom entry type that stores router state on the session branch.
pub const VIRTUAL_MODEL_STATE_ENTRY: &str = "pi.virtual-model-state";

/// Thinking levels, in upstream's order (`THINKING_LEVELS`).
pub const THINKING_LEVELS: [&str; 7] = ["off", "minimal", "low", "medium", "high", "xhigh", "max"];

/// Why a request is being routed (`ModelRouteReason`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ModelRouteReason {
    /// First request after a message the user wrote (prompt, steering, or follow-up).
    User,
    /// Any other request in the agent loop, e.g. after tool results or extension messages.
    Continuation,
    /// Automatic retry after a failed request, including after compaction for a context overflow.
    Retry,
    /// A request outside the agent loop, e.g. a compaction summary or an extension call.
    Direct,
}

/// Physical model and thinking level of an earlier response (`previous` / `failed`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RoutedResponse {
    /// The physical model, in upstream's `Model` JSON shape.
    pub model: Value,
    /// Thinking level the response used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_level: Option<String>,
    /// For `failed`: the failed assistant message, with its `stopReason` and `errorMessage`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<Value>,
}

/// One routing request (`ModelRouteRequest`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelRouteRequest {
    /// The selected virtual model.
    pub model: Value,
    /// The selected thinking level. Its meaning is up to the router.
    pub thinking_level: String,
    /// Why the request is routed.
    pub reason: ModelRouteReason,
    /// Physical model and thinking level of the latest successful response in `messages`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous: Option<RoutedResponse>,
    /// For `retry`: the failed request, which `messages` no longer contains.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed: Option<RoutedResponse>,
    /// Router state last returned on this session branch. Absent before the first state and for
    /// `direct` requests.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<Value>,
    /// Conversation for this request, including system messages.
    #[serde(default)]
    pub messages: Vec<Value>,
}

/// Physical model and thinking level for one request (`ModelRoute`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelRoute {
    /// The physical model, in upstream's `Model` JSON shape.
    pub model: Value,
    /// Thinking level to request.
    pub thinking_level: String,
    /// New router state, stored on the session branch unless it equals the request's state.
    /// Ignored for `direct` requests.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<Value>,
}

/// Data of a `pi.virtual-model-state` custom entry (`VirtualModelStateData`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VirtualModelStateData {
    /// Provider of the virtual model.
    pub provider: String,
    /// Id of the virtual model.
    pub model_id: String,
    /// The router state.
    pub state: Value,
}

/// A virtual model without its router (`VirtualModelDefinition` minus `route`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VirtualModelDefinition {
    /// Provider the virtual model is listed under. May be a provider with physical models.
    pub provider: String,
    /// Model id. Must not be the id of a physical model of `provider`.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Thinking levels offered for selection. Defaults to `["off"]`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_levels: Option<Vec<String>>,
    /// Limit shown before the first response; afterwards the answering model's limit is used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    /// Output limit shown before the first response.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u64>,
    /// Input types accepted for selection. Defaults to text and images.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<Vec<String>>,
}

impl From<&pi_extensions::RegisteredVirtualModel> for VirtualModelDefinition {
    fn from(model: &pi_extensions::RegisteredVirtualModel) -> Self {
        Self {
            provider: model.provider.clone(),
            id: model.id.clone(),
            name: if model.name.is_empty() {
                model.id.clone()
            } else {
                model.name.clone()
            },
            thinking_levels: model.thinking_levels.clone(),
            context_window: model.context_window,
            max_tokens: model.max_tokens,
            input: model.input.clone(),
        }
    }
}

/// Whether a model or message names a virtual model. Failed routing leaves the virtual model on
/// its message.
pub fn is_virtual_model(model: &Value) -> bool {
    model.get("api").and_then(Value::as_str) == Some(VIRTUAL_MODEL_API)
}

/// Latest successful response. Its model is physical: failed or aborted requests, including failed
/// routing, are skipped.
pub fn find_latest_response(messages: &[Value]) -> Option<&Value> {
    messages.iter().rev().find(|message| {
        message.get("role").and_then(Value::as_str) == Some("assistant")
            && !matches!(
                message.get("stopReason").and_then(Value::as_str),
                Some("error" | "aborted")
            )
    })
}

/// A `(provider, modelId)` selection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelSelection {
    /// Provider id.
    pub provider: String,
    /// Model id.
    pub model_id: String,
}

fn model_change_of(entry: &Value) -> Option<ModelSelection> {
    if entry.get("type").and_then(Value::as_str) != Some("model_change") {
        return None;
    }
    Some(ModelSelection {
        provider: entry.get("provider")?.as_str()?.to_string(),
        model_id: entry.get("modelId")?.as_str()?.to_string(),
    })
}

/// The model selection a session branch records (`getBranchSelection`). A virtual `model_change`
/// holds until the next `model_change`, because responses name the physical models it routed to.
/// Otherwise the latest physical response wins, as in sessions without virtual models. A virtual
/// model that is no longer registered does not hold, so the selection falls back to the physical
/// model that answered last.
///
/// `branch` holds session entries in their JSON shape. Only the last `model_change` can hold, so
/// `get_model` is called at most once.
pub fn get_branch_selection(
    branch: &[Value],
    get_model: impl Fn(&str, &str) -> Option<Value>,
) -> Option<ModelSelection> {
    for index in (0..branch.len()).rev() {
        let entry = &branch[index];
        if let Some(change) = model_change_of(entry) {
            return Some(change);
        }
        if entry.get("type").and_then(Value::as_str) != Some("message") {
            continue;
        }
        let Some(message) = entry.get("message") else {
            continue;
        };
        if message.get("role").and_then(Value::as_str) != Some("assistant")
            || is_virtual_model(message)
        {
            continue;
        }
        let response = ModelSelection {
            provider: message.get("provider")?.as_str()?.to_string(),
            model_id: message.get("model")?.as_str()?.to_string(),
        };
        let change = branch[..index].iter().rev().find_map(model_change_of);
        return Some(match change {
            Some(change)
                if get_model(&change.provider, &change.model_id)
                    .is_some_and(|model| is_virtual_model(&model)) =>
            {
                change
            }
            _ => response,
        });
    }
    None
}

/// Latest router state a session branch stores for a virtual model (`getVirtualModelState`).
pub fn get_virtual_model_state(branch: &[Value], provider: &str, model_id: &str) -> Option<Value> {
    for entry in branch.iter().rev() {
        if entry.get("type").and_then(Value::as_str) != Some("custom")
            || entry.get("customType").and_then(Value::as_str) != Some(VIRTUAL_MODEL_STATE_ENTRY)
        {
            continue;
        }
        let Some(data) = entry.get("data") else {
            continue;
        };
        if data.get("provider").and_then(Value::as_str) == Some(provider)
            && data.get("modelId").and_then(Value::as_str) == Some(model_id)
        {
            return data.get("state").cloned();
        }
    }
    None
}

/// Build the catalog entry of a virtual model (`createVirtualModel`), in upstream's `Model` JSON
/// shape.
pub fn create_virtual_model(definition: &VirtualModelDefinition) -> Value {
    let levels: Vec<&str> = definition
        .thinking_levels
        .as_ref()
        .map(|levels| levels.iter().map(String::as_str).collect())
        .unwrap_or_else(|| vec!["off"]);
    let mut thinking_level_map = serde_json::Map::new();
    for level in THINKING_LEVELS {
        thinking_level_map.insert(
            level.to_string(),
            if levels.contains(&level) {
                Value::String(level.to_string())
            } else {
                Value::Null
            },
        );
    }
    json!({
        "id": definition.id,
        "name": definition.name,
        "api": VIRTUAL_MODEL_API,
        "provider": definition.provider,
        "baseUrl": "",
        "reasoning": levels.iter().any(|level| *level != "off"),
        "thinkingLevelMap": Value::Object(thinking_level_map),
        "input": definition.input.clone().unwrap_or_else(|| vec!["text".to_string(), "image".to_string()]),
        "cost": { "input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0 },
        "contextWindow": definition.context_window.unwrap_or(0),
        "maxTokens": definition.max_tokens.unwrap_or(0),
    })
}

/// Add virtual models to a provider's catalog (`withVirtualModels`). A virtual model hides a
/// physical chat model with the same id, which a catalog refresh can add after registration. Models
/// that are already virtual are replaced by `virtual_models`.
pub fn with_virtual_models(physical: Vec<Value>, virtual_models: &[Value]) -> Vec<Value> {
    let ids: Vec<&str> = virtual_models
        .iter()
        .filter_map(|model| model.get("id").and_then(Value::as_str))
        .collect();
    let is_chat = |model: &Value| {
        matches!(
            model.get("type").and_then(Value::as_str),
            None | Some("chat")
        )
    };
    let mut out: Vec<Value> = physical
        .into_iter()
        .filter(|model| {
            !is_virtual_model(model)
                && !(is_chat(model)
                    && model
                        .get("id")
                        .and_then(Value::as_str)
                        .is_some_and(|id| ids.contains(&id)))
        })
        .collect();
    out.extend(virtual_models.iter().cloned());
    out
}

/// The error a request for an unrouted virtual model fails with.
pub fn unrouted_error(provider: &str, model_id: &str) -> String {
    format!("Virtual model {provider}/{model_id} must be routed before streaming")
}

/// Routes one request of a virtual model, wherever its router lives (an extension, usually).
pub trait VirtualModelRouter: Send + Sync {
    /// Route `request` for the virtual model `provider/id`. An `Err` is a failed routing: upstream
    /// leaves the virtual model on the failed message and reports the text.
    fn route<'a>(
        &'a self,
        provider: &'a str,
        id: &'a str,
        request: &'a ModelRouteRequest,
    ) -> Pin<Box<dyn Future<Output = Result<ModelRoute, String>> + Send + 'a>>;
}

struct Entry {
    definition: VirtualModelDefinition,
    extension_path: String,
    router: Arc<dyn VirtualModelRouter>,
}

/// The virtual models of one runtime (upstream keeps them in `ModelRuntime`).
///
/// Registration order is kept, so the catalog lists virtual models in the order extensions
/// registered them.
#[derive(Default)]
pub struct VirtualModelRegistry {
    entries: Vec<Entry>,
}

impl std::fmt::Debug for VirtualModelRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list()
            .entries(
                self.entries
                    .iter()
                    .map(|entry| format!("{}/{}", entry.definition.provider, entry.definition.id)),
            )
            .finish()
    }
}

impl VirtualModelRegistry {
    /// Register or replace the virtual model `provider/id`.
    ///
    /// `is_physical` answers whether `provider` already has a physical model with that id:
    /// upstream rejects such a registration, because the selection could not tell them apart.
    pub fn register(
        &mut self,
        definition: VirtualModelDefinition,
        extension_path: &str,
        router: Arc<dyn VirtualModelRouter>,
        is_physical: impl Fn(&str, &str) -> bool,
    ) -> Result<(), String> {
        if definition.provider.is_empty() || definition.id.is_empty() {
            return Err("virtual model provider and id are required".to_string());
        }
        if let Some(level) = definition
            .thinking_levels
            .iter()
            .flatten()
            .find(|level| !THINKING_LEVELS.contains(&level.as_str()))
        {
            return Err(format!("unknown thinking level \"{level}\""));
        }
        if is_physical(&definition.provider, &definition.id) {
            return Err(format!(
                "Virtual model id {} is already the id of a model of provider {}",
                definition.id, definition.provider
            ));
        }
        self.entries.retain(|entry| {
            !(entry.definition.provider == definition.provider
                && entry.definition.id == definition.id)
        });
        self.entries.push(Entry {
            definition,
            extension_path: extension_path.to_string(),
            router,
        });
        Ok(())
    }

    /// Remove the virtual model `provider/id`. Returns whether it was registered.
    pub fn unregister(&mut self, provider: &str, id: &str) -> bool {
        let before = self.entries.len();
        self.entries
            .retain(|entry| !(entry.definition.provider == provider && entry.definition.id == id));
        self.entries.len() != before
    }

    /// Remove every virtual model (a `/reload` rebuilds the set from the extensions).
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// The registered definitions, in registration order.
    pub fn definitions(&self) -> Vec<VirtualModelDefinition> {
        self.entries
            .iter()
            .map(|entry| entry.definition.clone())
            .collect()
    }

    /// Path of the extension that registered `provider/id`.
    pub fn extension_path(&self, provider: &str, id: &str) -> Option<String> {
        self.entries
            .iter()
            .find(|entry| entry.definition.provider == provider && entry.definition.id == id)
            .map(|entry| entry.extension_path.clone())
    }

    /// Catalog entries of the virtual models listed under `provider`.
    pub fn models_for_provider(&self, provider: &str) -> Vec<Value> {
        self.entries
            .iter()
            .filter(|entry| entry.definition.provider == provider)
            .map(|entry| create_virtual_model(&entry.definition))
            .collect()
    }

    /// Catalog entries of every virtual model, grouped by provider id.
    pub fn models_by_provider(&self) -> BTreeMap<String, Vec<Value>> {
        let mut out: BTreeMap<String, Vec<Value>> = BTreeMap::new();
        for entry in &self.entries {
            out.entry(entry.definition.provider.clone())
                .or_default()
                .push(create_virtual_model(&entry.definition));
        }
        out
    }

    /// The catalog entry of `provider/id`, when it is a registered virtual model.
    pub fn find(&self, provider: &str, id: &str) -> Option<Value> {
        self.entries
            .iter()
            .find(|entry| entry.definition.provider == provider && entry.definition.id == id)
            .map(|entry| create_virtual_model(&entry.definition))
    }

    /// The router of `provider/id`, cloned out so the registry is not borrowed while it runs.
    pub fn router_for(&self, provider: &str, id: &str) -> Option<Arc<dyn VirtualModelRouter>> {
        self.entries
            .iter()
            .find(|entry| entry.definition.provider == provider && entry.definition.id == id)
            .map(|entry| entry.router.clone())
    }

    /// Route `request` for `provider/id`. `Err` is a failed routing, including an unregistered
    /// model and a route that is itself virtual.
    pub async fn route(
        registry: &RwLock<VirtualModelRegistry>,
        provider: &str,
        id: &str,
        request: &ModelRouteRequest,
    ) -> Result<ModelRoute, String> {
        let router = registry
            .read()
            .router_for(provider, id)
            .ok_or_else(|| format!("Virtual model {provider}/{id} is not registered"))?;
        let route = router.route(provider, id, request).await?;
        if is_virtual_model(&route.model) {
            return Err(format!(
                "Virtual model {provider}/{id} routed to another virtual model; routes must name physical models"
            ));
        }
        if !THINKING_LEVELS.contains(&route.thinking_level.as_str()) {
            return Err(format!(
                "Virtual model {provider}/{id} routed to unknown thinking level \"{}\"",
                route.thinking_level
            ));
        }
        Ok(route)
    }
}

/// The process-wide registry, like [`crate::mcp::current`] for MCP: the extension loader fills it
/// and the model catalog / agent loop read it.
pub fn global() -> &'static RwLock<VirtualModelRegistry> {
    static REGISTRY: OnceLock<RwLock<VirtualModelRegistry>> = OnceLock::new();
    REGISTRY.get_or_init(|| RwLock::new(VirtualModelRegistry::default()))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FixedRouter(Result<ModelRoute, String>);

    impl VirtualModelRouter for FixedRouter {
        fn route<'a>(
            &'a self,
            _provider: &'a str,
            _id: &'a str,
            _request: &'a ModelRouteRequest,
        ) -> Pin<Box<dyn Future<Output = Result<ModelRoute, String>> + Send + 'a>> {
            let answer = self.0.clone();
            Box::pin(async move { answer })
        }
    }

    fn definition(provider: &str, id: &str) -> VirtualModelDefinition {
        VirtualModelDefinition {
            provider: provider.to_string(),
            id: id.to_string(),
            name: id.to_string(),
            thinking_levels: Some(vec!["off".to_string(), "high".to_string()]),
            context_window: None,
            max_tokens: None,
            input: None,
        }
    }

    fn route_to(model: Value) -> ModelRoute {
        ModelRoute {
            model,
            thinking_level: "high".to_string(),
            state: None,
        }
    }

    fn request(model: Value) -> ModelRouteRequest {
        ModelRouteRequest {
            model,
            thinking_level: "off".to_string(),
            reason: ModelRouteReason::User,
            previous: None,
            failed: None,
            state: None,
            messages: Vec::new(),
        }
    }

    #[test]
    fn create_virtual_model_maps_thinking_levels_and_defaults() {
        let model = create_virtual_model(&definition("p", "auto"));
        assert_eq!(model["api"], VIRTUAL_MODEL_API);
        assert_eq!(model["reasoning"], true);
        assert_eq!(model["thinkingLevelMap"]["high"], "high");
        assert_eq!(model["thinkingLevelMap"]["low"], Value::Null);
        assert_eq!(model["input"], json!(["text", "image"]));
        assert_eq!(model["contextWindow"], 0);

        let mut off_only = definition("p", "plain");
        off_only.thinking_levels = None;
        assert_eq!(create_virtual_model(&off_only)["reasoning"], false);
    }

    #[test]
    fn latest_response_skips_failed_and_aborted_messages() {
        let messages = vec![
            json!({"role": "assistant", "model": "a", "stopReason": "stop"}),
            json!({"role": "user"}),
            json!({"role": "assistant", "model": "b", "stopReason": "error"}),
            json!({"role": "assistant", "model": "c", "stopReason": "aborted"}),
        ];
        assert_eq!(find_latest_response(&messages).unwrap()["model"], "a");
    }

    #[test]
    fn branch_selection_holds_a_virtual_change_over_physical_responses() {
        let branch = vec![
            json!({"type": "model_change", "provider": "p", "modelId": "auto"}),
            json!({"type": "message", "message": {"role": "assistant", "provider": "anthropic", "model": "claude", "api": "anthropic-messages"}}),
        ];
        let lookup = |provider: &str, id: &str| {
            (provider == "p" && id == "auto")
                .then(|| create_virtual_model(&definition("p", "auto")))
        };
        assert_eq!(
            get_branch_selection(&branch, lookup),
            Some(ModelSelection {
                provider: "p".into(),
                model_id: "auto".into()
            })
        );
        // Unregistered: falls back to the physical model that answered last.
        assert_eq!(
            get_branch_selection(&branch, |_, _| None),
            Some(ModelSelection {
                provider: "anthropic".into(),
                model_id: "claude".into()
            })
        );
    }

    #[test]
    fn branch_selection_prefers_a_later_model_change() {
        let branch = vec![
            json!({"type": "message", "message": {"role": "assistant", "provider": "a", "model": "m"}}),
            json!({"type": "model_change", "provider": "b", "modelId": "n"}),
        ];
        assert_eq!(
            get_branch_selection(&branch, |_, _| None).unwrap().model_id,
            "n"
        );
        assert_eq!(get_branch_selection(&[], |_, _| None), None);
    }

    #[test]
    fn state_is_the_latest_entry_for_the_model() {
        let entry = |model: &str, state: i64| {
            json!({"type": "custom", "customType": VIRTUAL_MODEL_STATE_ENTRY,
                   "data": {"provider": "p", "modelId": model, "state": state}})
        };
        let branch = vec![entry("auto", 1), entry("other", 5), entry("auto", 2)];
        assert_eq!(
            get_virtual_model_state(&branch, "p", "auto"),
            Some(json!(2))
        );
        assert_eq!(get_virtual_model_state(&branch, "p", "none"), None);
    }

    #[test]
    fn virtual_models_hide_a_physical_chat_model_with_the_same_id() {
        let physical = vec![
            json!({"id": "auto", "provider": "p", "api": "openai-completions"}),
            json!({"id": "img", "provider": "p", "type": "image", "api": "x"}),
            json!({"id": "keep", "provider": "p", "api": "openai-completions"}),
        ];
        let merged =
            with_virtual_models(physical, &[create_virtual_model(&definition("p", "auto"))]);
        let ids: Vec<&str> = merged.iter().map(|m| m["id"].as_str().unwrap()).collect();
        assert_eq!(ids, ["img", "keep", "auto"]);
        assert!(is_virtual_model(&merged[2]));
    }

    #[test]
    fn register_rejects_physical_ids_and_unknown_levels_and_replaces_duplicates() {
        let router: Arc<dyn VirtualModelRouter> =
            Arc::new(FixedRouter(Ok(route_to(json!({"api": "x"})))));
        let mut registry = VirtualModelRegistry::default();
        assert!(registry
            .register(definition("p", "auto"), "ext", router.clone(), |_, id| id
                == "auto")
            .unwrap_err()
            .contains("already the id"));
        let mut bad = definition("p", "x");
        bad.thinking_levels = Some(vec!["extreme".into()]);
        assert!(registry
            .register(bad, "ext", router.clone(), |_, _| false)
            .is_err());
        registry
            .register(definition("p", "auto"), "ext", router.clone(), |_, _| false)
            .unwrap();
        let mut renamed = definition("p", "auto");
        renamed.name = "Renamed".into();
        registry
            .register(renamed, "ext2", router, |_, _| false)
            .unwrap();
        assert_eq!(registry.definitions().len(), 1);
        assert_eq!(registry.definitions()[0].name, "Renamed");
        assert_eq!(
            registry.extension_path("p", "auto").as_deref(),
            Some("ext2")
        );
        assert_eq!(registry.models_for_provider("p").len(), 1);
        assert!(registry.unregister("p", "auto"));
        assert!(!registry.unregister("p", "auto"));
    }

    #[tokio::test]
    async fn route_validates_the_answer() {
        let lock = RwLock::new(VirtualModelRegistry::default());
        let physical =
            json!({"id": "claude", "provider": "anthropic", "api": "anthropic-messages"});
        lock.write()
            .register(
                definition("p", "auto"),
                "ext",
                Arc::new(FixedRouter(Ok(route_to(physical.clone())))),
                |_, _| false,
            )
            .unwrap();
        let virtual_model = create_virtual_model(&definition("p", "auto"));
        let routed =
            VirtualModelRegistry::route(&lock, "p", "auto", &request(virtual_model.clone()))
                .await
                .unwrap();
        assert_eq!(routed.model, physical);

        lock.write()
            .register(
                definition("p", "loop"),
                "ext",
                Arc::new(FixedRouter(Ok(route_to(virtual_model.clone())))),
                |_, _| false,
            )
            .unwrap();
        let error =
            VirtualModelRegistry::route(&lock, "p", "loop", &request(virtual_model.clone()))
                .await
                .unwrap_err();
        assert!(error.contains("another virtual model"), "{error}");

        let error = VirtualModelRegistry::route(&lock, "p", "missing", &request(virtual_model))
            .await
            .unwrap_err();
        assert!(error.contains("not registered"), "{error}");
    }
}
