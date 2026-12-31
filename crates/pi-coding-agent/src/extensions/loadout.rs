//! `ToolDefinition.prepareLoadout` for extension tools.
//!
//! An active tool with a `prepareLoadout` callback may change the model-facing descriptions of
//! the declared tools and hide declarations from requests (upstream
//! `agent-session.ts` `_applyToolLoadout`). Hidden tools stay callable: only the declaration the
//! model sees goes.
//!
//! [`LoadoutExecutor`] sits outermost in the executor chain and applies the changes in
//! [`ToolExecutor::definitions`]. The callback runs in the extension host, which is async, so it
//! is reached through a bounded blocking call (as the autocomplete bridge does); a callback that
//! throws or times out changes nothing. The answer is cached per loadout, so the callback runs
//! again only when the declared or callable tools change.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use pi_agent_core::tools::{ToolExecutor, ToolOrigin, ToolOutcome};
use pi_agent_core::AgentError;
use pi_extensions::JsExtensionHost;
use pi_protocol::{ToolCall, ToolDefinition, ToolExecutionMode, ToolResult};
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use crate::codemode_tool::ReachableTools;
use crate::tool_executor::declared_exposure;

/// Upper bound on one `prepareLoadout` call.
const LOADOUT_TIMEOUT: Duration = Duration::from_secs(1);

/// What the callbacks changed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Changes {
    descriptions: HashMap<String, String>,
    hidden: HashSet<String>,
}

/// Applies the `prepareLoadout` callbacks of active extension tools to the declarations.
pub struct LoadoutExecutor {
    inner: Arc<dyn ToolExecutor>,
    host: JsExtensionHost,
    /// Names of the extension tools that declare `prepareLoadout`.
    hooks: Vec<String>,
    /// Tools that are callable without being declared.
    reachable: Option<Arc<dyn ReachableTools>>,
    cache: parking_lot::Mutex<Option<(String, Changes)>>,
}

impl LoadoutExecutor {
    /// Wrap `inner` when some extension tool declares `prepareLoadout`; `inner` unchanged
    /// otherwise.
    pub fn wrap(
        inner: Arc<dyn ToolExecutor>,
        host: JsExtensionHost,
        registered: &[ToolDefinition],
        reachable: Option<Arc<dyn ReachableTools>>,
    ) -> Arc<dyn ToolExecutor> {
        let hooks: Vec<String> = registered
            .iter()
            .filter(|tool| {
                tool.metadata
                    .as_ref()
                    .and_then(|metadata| metadata.get("prepareLoadout"))
                    .and_then(Value::as_bool)
                    == Some(true)
            })
            .map(|tool| tool.name.clone())
            .collect();
        if hooks.is_empty() {
            return inner;
        }
        Arc::new(Self {
            inner,
            host,
            hooks,
            reachable,
            cache: parking_lot::Mutex::new(None),
        })
    }

    fn call_hook(&self, name: &str, loadout: &str) -> Option<Value> {
        let handle = tokio::runtime::Handle::try_current().ok()?;
        if handle.runtime_flavor() != tokio::runtime::RuntimeFlavor::MultiThread {
            // `block_in_place` is not available; the declarations stay as they are.
            return None;
        }
        let host = self.host.clone();
        let (name, loadout) = (name.to_string(), loadout.to_string());
        let reply = tokio::task::block_in_place(|| {
            handle.block_on(async move {
                tokio::time::timeout(LOADOUT_TIMEOUT, host.prepare_loadout(&name, &loadout))
                    .await
                    .ok()
            })
        })?;
        match reply {
            Ok(changes) => changes,
            Err(error) => {
                tracing::warn!(%error, "prepareLoadout failed");
                None
            }
        }
    }

    fn changes(&self, declared: &[ToolDefinition]) -> Changes {
        let active: Vec<&String> = self
            .hooks
            .iter()
            .filter(|hook| declared.iter().any(|d| &d.name == *hook))
            .collect();
        if active.is_empty() {
            return Changes::default();
        }
        let undeclared: Vec<ToolDefinition> = self
            .reachable
            .as_ref()
            .map(|reachable| reachable.undeclared_tools())
            .unwrap_or_default()
            .iter()
            .filter(|tool| !declared.iter().any(|d| d.name == tool.name()))
            .map(|tool| tool.definition())
            .collect();
        let info = |tool: &ToolDefinition| {
            json!({
                "name": tool.name,
                "label": tool.label,
                "description": tool.description,
                "parameters": tool.parameters,
            })
        };
        let exposure = |tool: &ToolDefinition| -> String {
            match declared_exposure(tool) {
                Some(exposure) => exposure.to_string(),
                None if tool.name == crate::codemode_tool::CODEMODE_TOOL_NAME
                    || tool.name == crate::tool_search::TOOL_SEARCH_TOOL_NAME =>
                {
                    "model-only".to_string()
                }
                None => "direct".to_string(),
            }
        };
        let everything: Vec<&ToolDefinition> = declared.iter().chain(undeclared.iter()).collect();
        let callable: Vec<Value> = everything
            .iter()
            .filter(|tool| exposure(tool) != "model-only")
            .map(|tool| info(tool))
            .collect();
        let loadout = json!({
            "declared": declared.iter().map(info).collect::<Vec<_>>(),
            "callable": callable,
            "registered": everything.iter().map(|tool| info(tool)).collect::<Vec<_>>(),
            "exposures": everything
                .iter()
                .map(|tool| (tool.name.clone(), Value::String(exposure(tool))))
                .collect::<serde_json::Map<_, _>>(),
            "namespaces": everything
                .iter()
                .filter_map(|tool| {
                    let namespace = tool.metadata.as_ref()?.get("namespace")?.clone();
                    Some((tool.name.clone(), namespace))
                })
                .collect::<serde_json::Map<_, _>>(),
            "hooks": active,
        })
        .to_string();
        if let Some((key, changes)) = self.cache.lock().as_ref() {
            if *key == loadout {
                return changes.clone();
            }
        }
        let mut changes = Changes::default();
        for hook in active {
            let Some(reply) = self.call_hook(hook, &loadout) else {
                continue;
            };
            if let Some(descriptions) = reply.get("descriptions").and_then(Value::as_object) {
                for (name, description) in descriptions {
                    if let Some(description) = description.as_str() {
                        changes
                            .descriptions
                            .insert(name.clone(), description.to_string());
                    }
                }
            }
            if let Some(hidden) = reply.get("hiddenDeclarations").and_then(Value::as_array) {
                changes
                    .hidden
                    .extend(hidden.iter().filter_map(Value::as_str).map(str::to_string));
            }
        }
        *self.cache.lock() = Some((loadout, changes.clone()));
        changes
    }
}

impl std::fmt::Debug for LoadoutExecutor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoadoutExecutor")
            .field("hooks", &self.hooks)
            .finish_non_exhaustive()
    }
}

#[async_trait]
impl ToolExecutor for LoadoutExecutor {
    fn definitions(&self) -> Vec<ToolDefinition> {
        let declared = self.inner.definitions();
        let changes = self.changes(&declared);
        declared
            .into_iter()
            .filter(|tool| !changes.hidden.contains(&tool.name))
            .map(|mut tool| {
                if let Some(description) = changes.descriptions.get(&tool.name) {
                    tool.description = description.clone();
                }
                tool
            })
            .collect()
    }

    fn origin_of(&self, name: &str) -> Option<ToolOrigin> {
        self.inner.origin_of(name)
    }

    fn execution_mode(&self, tool_name: &str) -> ToolExecutionMode {
        self.inner.execution_mode(tool_name)
    }

    async fn prepare_arguments(&self, call: &ToolCall) -> Result<Value, String> {
        self.inner.prepare_arguments(call).await
    }

    fn validate_arguments(
        &self,
        definition: &ToolDefinition,
        arguments: &Value,
    ) -> Result<(), String> {
        self.inner.validate_arguments(definition, arguments)
    }

    async fn execute(
        &self,
        call: &ToolCall,
        signal: CancellationToken,
    ) -> Result<ToolResult, AgentError> {
        self.inner.execute(call, signal).await
    }

    async fn execute_with_outcome(
        &self,
        call: &ToolCall,
        signal: CancellationToken,
    ) -> Result<ToolOutcome, AgentError> {
        self.inner.execute_with_outcome(call, signal).await
    }
}
