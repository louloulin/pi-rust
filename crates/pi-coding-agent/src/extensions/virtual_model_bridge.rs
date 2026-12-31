//! `pi.registerVirtualModel` bridge: extension registrations into the core registry.
//!
//! The extension host records each registration (provider, id, name, limits) and keeps the
//! `route(request, ctx)` function in its JS shim. [`sync_virtual_models`] copies the records into
//! a [`VirtualModelRegistry`], where each model's router is an [`ExtensionVirtualRouter`] that
//! calls back into the shim ([`JsExtensionHost::route_virtual_model`]). Upstream does the same
//! thing in `ExtensionRunner` -> `ModelRuntime.registerVirtualModel`.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use parking_lot::RwLock;
use pi_extensions::{BuiltinModelCatalog, JsExtensionHost};

use crate::virtual_models::{
    ModelRoute, ModelRouteRequest, VirtualModelDefinition, VirtualModelRegistry, VirtualModelRouter,
};

/// Router that asks the extension which registered a virtual model.
pub struct ExtensionVirtualRouter {
    host: JsExtensionHost,
}

impl ExtensionVirtualRouter {
    /// A router over `host`.
    pub fn new(host: JsExtensionHost) -> Self {
        Self { host }
    }
}

impl VirtualModelRouter for ExtensionVirtualRouter {
    fn route<'a>(
        &'a self,
        provider: &'a str,
        id: &'a str,
        request: &'a ModelRouteRequest,
    ) -> Pin<Box<dyn Future<Output = Result<ModelRoute, String>> + Send + 'a>> {
        Box::pin(async move {
            let request = serde_json::to_value(request).map_err(|error| error.to_string())?;
            let route = self
                .host
                .route_virtual_model(provider, id, &request)
                .await?;
            serde_json::from_value::<ModelRoute>(route).map_err(|error| {
                format!("Virtual model {provider}/{id} returned a malformed route: {error}")
            })
        })
    }
}

/// Replace the contents of `registry` with the virtual models `host` has registered.
///
/// A registration the registry rejects (an id that is already a physical model of the provider, an
/// unknown thinking level) is skipped and reported in the returned problems, like a rejected MCP
/// server. `catalog` answers the physical-model check for built-in providers.
pub async fn sync_virtual_models(
    host: &JsExtensionHost,
    registry: &RwLock<VirtualModelRegistry>,
    catalog: &dyn BuiltinModelCatalog,
) -> Vec<String> {
    let registered = host.registered_virtual_models().await;
    let router: Arc<dyn VirtualModelRouter> = Arc::new(ExtensionVirtualRouter::new(host.clone()));
    let mut problems = Vec::new();
    let mut registry = registry.write();
    registry.clear();
    for model in &registered {
        let is_physical = |provider: &str, id: &str| {
            catalog.models(provider).is_some_and(|models| {
                models.iter().any(|candidate| {
                    candidate.get("id").and_then(|value| value.as_str()) == Some(id)
                })
            })
        };
        if let Err(problem) = registry.register(
            VirtualModelDefinition::from(model),
            &model.extension_path,
            router.clone(),
            is_physical,
        ) {
            problems.push(format!(
                "virtual model {}/{} (extension \"{}\"): {problem}",
                model.provider, model.id, model.extension_path
            ));
        }
    }
    problems
}
