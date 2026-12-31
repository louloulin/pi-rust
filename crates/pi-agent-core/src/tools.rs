//! Tool execution abstraction.
//!
//! `pi-agent-core` deliberately does not depend on `pi-coding-agent`: this
//! crate knows *how* to drive the loop, not which concrete tools exist. The
//! host therefore injects a [`ToolExecutor`] through
//! [`AgentConfig`](crate::AgentConfig). The loop uses it for two things:
//!
//! 1. advertising the available tool definitions to the model
//!    (`Context::tools`), and
//! 2. dispatching each `Content::ToolCall` the model emits.
//!
//! A batch of tool calls is dispatched according to [`ToolExecutionMode`],
//! mirroring `executeToolCalls` in `packages/agent/src/agent-loop.ts`: the
//! batch runs sequentially when the loop is configured that way *or* any one
//! of its calls belongs to a `Sequential` tool; otherwise the calls are
//! prepared in source order and executed concurrently, with their results
//! still appended in source order. [`ToolExecutor::execution_mode`] is how a
//! host advertises the per-tool mode.

use async_trait::async_trait;
use pi_protocol::{ToolCall, ToolDefinition, ToolExecutionMode, ToolResult};
use tokio_util::sync::CancellationToken;

use crate::agent_loop::AgentError;

/// Which registry a tool name resolves to.
///
/// Only a layered executor has to answer this: it holds the built-in bundle
/// *and* the tools extensions registered, and a name can be in both. Every
/// other decision that turns on origin — which definition the model is
/// shown, which implementation `execute` reaches — has to agree with this
/// answer, so it is asked once here rather than re-derived per call site.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolOrigin {
    /// Shipped with the binary.
    BuiltIn,
    /// Registered by an extension, and therefore winning the name.
    Extension,
}

/// A finished tool execution: the result plus upstream's result-level
/// `terminate` flag (`AgentToolResult.terminate`, `packages/agent/src/types.ts`).
///
/// `terminate` is a hint that the loop should stop after the current tool
/// batch. It only takes effect when **every** finalized call in the batch
/// requests it (`shouldTerminateToolBatch` in `agent-loop.ts`). It is carried
/// next to the [`ToolResult`] rather than on it because the result type is
/// the provider-facing wire shape, which has no such field upstream either
/// (`ToolResultMessage` drops it).
#[derive(Debug, Clone, PartialEq)]
pub struct ToolOutcome {
    /// The tool result handed back to the model.
    pub result: ToolResult,
    /// Ask the loop to stop after this batch.
    pub terminate: bool,
}

impl From<ToolResult> for ToolOutcome {
    fn from(result: ToolResult) -> Self {
        Self {
            result,
            terminate: false,
        }
    }
}

/// Dispatches the tool calls a provider emits.
///
/// Implementations live in the host crate (`pi-coding-agent` adapts its
/// built-in tool bundle), which keeps the dependency direction acyclic:
/// `pi-agent-core` → `pi-protocol`, and the host → `pi-agent-core`.
///
/// Implementors are stored as `Arc<dyn ToolExecutor>` inside
/// [`AgentConfig`](crate::AgentConfig), so `Send + Sync + 'static` is
/// required.
#[async_trait]
pub trait ToolExecutor: Send + Sync {
    /// Tool definitions the model sees on every turn.
    fn definitions(&self) -> Vec<ToolDefinition>;

    /// Which registry owns `name`, or `None` when the executor has no such
    /// tool. Defaults to `None` for every name: an executor with a single
    /// registry has no layering to describe, and an executor with two has to
    /// say so.
    fn origin_of(&self, _name: &str) -> Option<ToolOrigin> {
        None
    }

    /// Execute a single tool call.
    ///
    /// `signal` is the loop's cooperative cancellation handle; executors
    /// should surface cancellation rather than returning a normal result.
    /// A returned [`Err`] is not fatal to the turn — the loop folds it into
    /// an `is_error: true` tool result so the model can react.
    async fn execute(
        &self,
        call: &ToolCall,
        signal: CancellationToken,
    ) -> Result<ToolResult, AgentError>;

    /// Upstream `AgentTool.prepareArguments`: reshape the raw model arguments
    /// before the loop validates them and runs `before_tool_call`
    /// (`prepareToolCallArguments`, `agent-loop.ts`).
    ///
    /// The returned value is what the loop validates, hands to the
    /// `before_tool_call` hook and finally passes to [`Self::execute`] as
    /// `call.arguments`. An `Err` fails the call with that message as an
    /// `is_error` result, without executing it. The default is the identity.
    async fn prepare_arguments(&self, call: &ToolCall) -> Result<serde_json::Value, String> {
        Ok(call.arguments.clone())
    }

    /// Upstream `validateToolArguments`: check the prepared arguments against
    /// the tool's definition before `before_tool_call` runs. An `Err` fails
    /// the call with that message, without executing it.
    ///
    /// The default is [`validate_tool_arguments`](crate::validate_tool_arguments),
    /// a structural check (object root, required properties present). An
    /// executor that still reshapes arguments inside [`Self::execute`] — and
    /// therefore cannot be validated before that — overrides this to opt out.
    fn validate_arguments(
        &self,
        definition: &ToolDefinition,
        arguments: &serde_json::Value,
    ) -> Result<(), String> {
        crate::tool_call::validate_tool_arguments(definition, arguments)
    }

    /// Execute a call and report upstream's result-level `terminate` flag
    /// alongside the result.
    ///
    /// The loop always dispatches through this method. The default wraps
    /// [`Self::execute`] with `terminate: false`; an executor whose tools can
    /// end the run overrides it.
    async fn execute_with_outcome(
        &self,
        call: &ToolCall,
        signal: CancellationToken,
    ) -> Result<ToolOutcome, AgentError> {
        self.execute(call, signal).await.map(ToolOutcome::from)
    }

    /// Execution mode for the named tool.
    ///
    /// Drives the batch dispatch in
    /// [`AgentLoop::run`](crate::AgentLoop::run): returning
    /// [`ToolExecutionMode::Sequential`] for any call in a batch serializes
    /// the whole batch, exactly like the TypeScript loop's
    /// `hasSequentialToolCall` check. A tool the executor does not know
    /// about cannot force serialization.
    ///
    /// The default is deliberately [`ToolExecutionMode::Sequential`], which
    /// is *not* the TypeScript default: an executor written before this
    /// method existed keeps the one-call-at-a-time behaviour it was tested
    /// against. Executors that can run tools concurrently opt in, which is
    /// what the built-in [`crate::tools`] bundle does (an unset per-tool mode
    /// maps to [`ToolExecutionMode::Parallel`], matching the upstream
    /// `executionMode === undefined` default).
    fn execution_mode(&self, _tool_name: &str) -> ToolExecutionMode {
        ToolExecutionMode::Sequential
    }
}
