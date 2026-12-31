//! Extension tools that are reachable without being declared to the model.
//!
//! An extension tool registered with `exposure: "codemode"` or `"deferred"` is callable from
//! codemode scripts and `ctx.executeTool()`, and `tool_search` can load it, but the model does
//! not see its declaration until then (upstream `agent-session.ts` `_getCallableTools`,
//! `extensions/codemode`, `extensions/tool-search`). [`ExtensionReach`] is that lane: it lists the
//! tools next to the MCP ones ([`ReachableTools`]), offers them to `tool_search`, and runs them
//! through the extension host that owns them.
//!
//! It also answers `ToolDefinition.reachesTools` for extension tools, so a call waits for the MCP
//! servers whose tools it may reach.

use std::sync::Arc;

use async_trait::async_trait;
use pi_agent_core::tools::{ToolExecutor, ToolOutcome};
use pi_agent_core::AgentError;
use pi_protocol::{ToolCall, ToolDefinition};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::codemode_tool::{definition_tools, ReachableTools};
use crate::tool_executor::{declared_exposure, is_script_only, ExtensionToolExecutor};
use crate::tool_search::SearchCandidate;
use crate::tools::DynAgentTool;

/// The tools a call of a `reachesTools` tool may reach.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reach {
    /// Every tool.
    All,
    /// The words of the input that may name tools or namespaces; a word refers to one whose name
    /// it contains, so words may over-match.
    Words(Vec<String>),
}

impl Reach {
    /// Read the `"all"` / word-list value `reachesTools` returned.
    pub fn from_json(value: &Value) -> Self {
        match value {
            Value::String(text) if text == "all" => Self::All,
            Value::Array(words) => Self::Words(
                words
                    .iter()
                    .filter_map(|word| word.as_str().map(str::to_string))
                    .collect(),
            ),
            _ => Self::Words(Vec::new()),
        }
    }
}

/// Callable-but-undeclared extension tools.
pub struct ExtensionReach {
    executor: Arc<ExtensionToolExecutor>,
}

impl ExtensionReach {
    /// The lane over the executor that runs the extension tools.
    pub fn new(executor: Arc<ExtensionToolExecutor>) -> Self {
        Self { executor }
    }

    /// Whether no extension tool is script-only.
    pub fn is_empty(&self) -> bool {
        self.script_only().next().is_none()
    }

    fn script_only(&self) -> impl Iterator<Item = &ToolDefinition> {
        self.executor
            .extension_tools()
            .iter()
            .filter(|tool| is_script_only(tool))
    }

    /// `tool_search` candidates: script-only tools that are not loaded yet.
    pub fn search_candidates(&self) -> Vec<SearchCandidate> {
        self.script_only()
            .filter(|tool| !self.executor.is_loaded(&tool.name))
            .map(|tool| SearchCandidate {
                name: tool.name.clone(),
                description: tool.description.clone(),
                parameters: tool.parameters.clone(),
                namespace: namespace_text(tool),
            })
            .collect()
    }

    /// Declare tools `tool_search` loaded to the model from the next request on.
    pub fn load(&self, names: &[String]) {
        self.executor.load(names);
    }

    /// What a call of `call.name` may reach, when the tool declares `reachesTools`.
    pub async fn reach_of(&self, call: &ToolCall) -> Option<Reach> {
        let declares = self
            .executor
            .extension_tools()
            .iter()
            .find(|tool| tool.name == call.name)
            .and_then(|tool| tool.metadata.as_ref())
            .and_then(|metadata| metadata.get("reachesTools"))
            .and_then(Value::as_bool)
            == Some(true);
        if !declares {
            return None;
        }
        // Spawned so the host's future is checked for `Send` where it is built, not inside the
        // executor futures that await it.
        let host = self.executor.host().clone();
        let (name, input) = (call.name.clone(), call.arguments.to_string());
        let answer = tokio::spawn(async move { host.tool_reaches(&name, &input).await })
            .await
            .ok()?;
        match answer {
            Ok(Some(reach)) => Some(Reach::from_json(&reach)),
            Ok(None) => None,
            Err(error) => {
                tracing::warn!(tool = %call.name, %error, "reachesTools failed");
                None
            }
        }
    }
}

/// The text `tool_search` ranks a namespace by: its name, description and instructions.
fn namespace_text(tool: &ToolDefinition) -> Option<String> {
    let namespace = tool.metadata.as_ref()?.get("namespace")?;
    let parts: Vec<&str> = match namespace {
        Value::String(name) => vec![name.as_str()],
        Value::Object(map) => ["name", "description", "instructions"]
            .iter()
            .filter_map(|key| map.get(*key).and_then(Value::as_str))
            .collect(),
        _ => return None,
    };
    (!parts.is_empty()).then(|| parts.join(" "))
}

#[async_trait]
impl ReachableTools for ExtensionReach {
    fn undeclared_tools(&self) -> Vec<DynAgentTool> {
        definition_tools(self.script_only().cloned().collect())
    }

    fn servers_section(&self) -> Option<String> {
        None
    }

    /// MCP servers are awaited by their own source; extension tools are registered already.
    async fn wait_for_script(&self, _code: &str) {}

    async fn execute_undeclared(
        &self,
        call: &ToolCall,
        signal: CancellationToken,
    ) -> Option<Result<ToolOutcome, AgentError>> {
        let owned = self
            .script_only()
            .any(|tool| tool.name == call.name && declared_exposure(tool).is_some());
        if !owned {
            return None;
        }
        Some(self.executor.execute_with_outcome(call, signal).await)
    }
}
