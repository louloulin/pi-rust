//! The tool executor the loop dispatches through can be replaced at runtime.
//!
//! `/reload` depends on it: the extension-registered tools live behind the
//! executor, and without a swap a rebuilt extension host would be loaded and
//! then never called — the session would keep running the old tools while
//! reporting that it reloaded.

use std::sync::Arc;

use async_trait::async_trait;
use pi_agent_core::tools::ToolExecutor;
use pi_agent_core::{Agent, AgentError, AgentOptions};
use pi_ai::providers::faux::FauxProvider;
use pi_ai::stream::SharedStreamFn;
use pi_protocol::{
    Api, Model, ProviderId, ToolCall, ToolDefinition, ToolExecutionMode, ToolResult,
};
use tokio_util::sync::CancellationToken;

#[derive(Debug)]
struct Named(&'static str);

#[async_trait]
impl ToolExecutor for Named {
    async fn execute(
        &self,
        _call: &ToolCall,
        _signal: CancellationToken,
    ) -> Result<ToolResult, AgentError> {
        Err(AgentError::Tool {
            tool: self.0.to_string(),
            message: "not executable in this test".to_string(),
        })
    }

    fn execution_mode(&self, _name: &str) -> ToolExecutionMode {
        ToolExecutionMode::Sequential
    }

    fn definitions(&self) -> Vec<ToolDefinition> {
        Vec::new()
    }
}

fn model() -> Model {
    Model {
        provider: ProviderId::new("faux"),
        id: "faux-model".into(),
        api: Api::Faux,
        label: None,
        context_window: 8_192,
        max_output_tokens: 1_024,
    }
}

#[test]
fn the_tool_executor_can_be_replaced_after_construction() {
    let stream: SharedStreamFn = Arc::new(FauxProvider::default());
    let mut agent = Agent::new(AgentOptions::new(model(), stream, "you are pi"));
    assert!(
        agent.tool_executor().is_none(),
        "a fresh agent has no executor until one is set"
    );

    let first: Arc<dyn ToolExecutor> = Arc::new(Named("first"));
    agent.set_tool_executor(first.clone());
    assert!(
        Arc::ptr_eq(agent.tool_executor().expect("set"), &first),
        "the executor must be the one that was set"
    );

    let second: Arc<dyn ToolExecutor> = Arc::new(Named("second"));
    agent.set_tool_executor(second.clone());
    let current = agent.tool_executor().expect("set");
    assert!(
        Arc::ptr_eq(current, &second) && !Arc::ptr_eq(current, &first),
        "a second swap must replace the first"
    );
}
