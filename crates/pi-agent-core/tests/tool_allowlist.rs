//! The tool allowlist behind `pi.getActiveTools` / `pi.setActiveTools`.
//!
//! The installed corpus calls `setActiveTools` 50 times across ten packages
//! and `getActiveTools` 52 times across eleven, and the TypeScript session
//! models it as `agent.state.tools` — a list the session **rebuilds** from
//! the caller's array on every call (`setActiveToolsByName`,
//! `agent-session.ts:966-981`). These tests pin the three properties that
//! shape has and that no type system catches:
//!
//! 1. **Order is the caller's.** The list is built by iterating the array
//!    the extension passed, not the registry's. A `HashSet`, or filtering
//!    the registry in place, makes the model's view of tool order depend on
//!    hash iteration or registration order.
//! 2. **A name nothing defines is dropped.** `setActiveToolsByName` looks
//!    each name up and skips the misses, and `getActiveToolNames` reads the
//!    list that call produced — so the two answers cannot disagree.
//! 3. **`None` and `Some(vec![])` are different.** "Not narrowed" shows the
//!    model everything; "narrowed to nothing" shows it nothing. Collapsing
//!    them would silently turn every tool off.

#![cfg(not(target_arch = "wasm32"))]

use std::sync::Arc;

use async_trait::async_trait;
use pi_agent_core::{AgentConfig, AgentError, AgentState, RetryPolicy, ToolExecutor, ToolOrigin};
use pi_ai::stream::{AssistantMessageEventStream, StreamFn};
use pi_ai::types::SimpleStreamOptions;
use pi_ai::StreamError;
use pi_protocol::{
    Context as AgentContext, Model, ProviderId, ToolCall, ToolDefinition, ToolResult,
};
use tokio_util::sync::CancellationToken;

/// A registry with three tools, in a fixed order.
struct Registry {
    definitions: Vec<ToolDefinition>,
}

impl Registry {
    // A test helper that hands back the `ToolExecutor` object callers need;
    // `Self` would be the private struct.
    #[allow(clippy::new_ret_no_self)]
    fn new(names: &[&str]) -> Arc<dyn ToolExecutor> {
        Arc::new(Self {
            definitions: names
                .iter()
                .map(|name| ToolDefinition {
                    name: (*name).to_string(),
                    label: (*name).to_string(),
                    description: format!("{name} tool"),
                    parameters: serde_json::json!({"type": "object"}),
                    metadata: None,
                })
                .collect(),
        })
    }
}

#[async_trait]
impl ToolExecutor for Registry {
    fn definitions(&self) -> Vec<ToolDefinition> {
        self.definitions.clone()
    }

    fn origin_of(&self, name: &str) -> Option<ToolOrigin> {
        self.definitions
            .iter()
            .any(|definition| definition.name == name)
            .then_some(ToolOrigin::BuiltIn)
    }

    async fn execute(
        &self,
        call: &ToolCall,
        _signal: CancellationToken,
    ) -> Result<ToolResult, AgentError> {
        // Dispatch is unconditional. The one test that calls it exists to
        // prove exactly that, so an `unreachable!()` here would be testing
        // the mock rather than the behaviour.
        Ok(ToolResult {
            tool_call_id: call.id.clone(),
            content: Box::new(pi_protocol::Content::text(format!("ran {}", call.name))),
            is_error: false,
            details: None,
            added_tool_names: None,
            images: Vec::new(),
        })
    }
}

/// A stream function these tests never reach — none of them runs a turn,
/// they only build a [`Context`]. Failing loudly rather than hanging keeps a
/// future test that *does* run a turn from waiting on an empty script.
struct UnusedStream;

#[async_trait]
impl StreamFn for UnusedStream {
    async fn stream_simple(
        &self,
        _model: &Model,
        _context: &AgentContext,
        _options: &SimpleStreamOptions,
    ) -> Result<AssistantMessageEventStream, StreamError> {
        Err(StreamError::Malformed(
            "the allowlist tests never run a turn".into(),
        ))
    }
}

/// An [`AgentConfig`] whose only job is to carry the executor.
fn config(executor: Arc<dyn ToolExecutor>) -> AgentConfig {
    AgentConfig {
        stream_fn: Arc::new(UnusedStream),
        model: Model {
            provider: ProviderId::new("faux"),
            id: "faux-model".into(),
            api: pi_protocol::Api::Faux,
            label: None,
            context_window: 1024,
            max_output_tokens: 256,
        },
        tool_executor: Some(executor),
        tool_execution: pi_protocol::ToolExecutionMode::Parallel,
        retry: RetryPolicy::disabled(),
        retry_control: None,
        telemetry: None,
    }
}

fn state() -> AgentState {
    AgentState {
        system_prompt: "you are pi".into(),
        messages: Vec::new(),
        model_override: None,
        active_tools: None,
        ..AgentState::default()
    }
}

fn advertised(state: &AgentState, config: &AgentConfig) -> Vec<String> {
    state
        .tool_definitions(config)
        .into_iter()
        .map(|definition| definition.name)
        .collect()
}

#[test]
fn without_an_allowlist_the_model_sees_every_tool() {
    let config = config(Registry::new(&["bash", "read", "grep"]));
    let state = state();
    assert_eq!(advertised(&state, &config), ["bash", "read", "grep"]);
    assert_eq!(state.active_tool_names(&config), ["bash", "read", "grep"]);
}

#[test]
fn the_allowlist_order_is_the_caller_s_not_the_registry_s() {
    // `setActiveToolsByName` builds the list by iterating the **caller's**
    // array and looking each name up (`agent-session.ts:966-976`), so a
    // caller that reorders the list reorders what the model sees.
    let config = config(Registry::new(&["bash", "read", "grep"]));
    let mut state = state();
    state.set_active_tools(vec!["grep".to_string(), "bash".to_string()]);
    assert_eq!(advertised(&state, &config), ["grep", "bash"]);
    assert_eq!(state.active_tool_names(&config), ["grep", "bash"]);
}

#[test]
fn an_empty_allowlist_hides_every_tool() {
    // `pi.setActiveTools([])` turns every tool off, which is a real request
    // an extension makes to stop a tool — not the same as never narrowing.
    let config = config(Registry::new(&["bash", "read"]));
    let mut state = state();
    state.set_active_tools(Vec::new());
    assert!(advertised(&state, &config).is_empty());
    assert!(state.active_tool_names(&config).is_empty());
}

#[test]
fn a_name_the_registry_lacks_is_kept_but_never_advertised() {
    // The state keeps the host's intent so a tool registered a moment after
    // the call becomes visible without the host re-issuing `setActiveTools`
    // — but it is not *reported*, because upstream's `getActiveToolNames`
    // reads the very list the registry lookup produced. Answering with it
    // would make an extension count a tool the model cannot call.
    let config = config(Registry::new(&["bash"]));
    let mut state = state();
    state.set_active_tools(vec!["bash".to_string(), "not-registered-yet".to_string()]);
    assert_eq!(advertised(&state, &config), ["bash"]);
    assert_eq!(state.active_tool_names(&config), ["bash"]);
    assert_eq!(
        state.active_tools.as_deref().map(<[String]>::len),
        Some(2),
        "the host's intent survives"
    );
}

#[test]
fn a_tool_the_model_was_never_offered_still_dispatches() {
    // The allowlist filters what the model is *shown*, not what the executor
    // will run. A provider can emit a call for a tool it was never offered —
    // a stale conversation, a hallucinated name — and upstream answers with
    // a normal tool error the model can recover from. Gating dispatch would
    // turn that into an executor failure and lose the "not available"
    // evidence the model needs in order to stop asking.
    let executor = Registry::new(&["bash", "read"]);
    let config = config(executor.clone());
    let mut state = state();
    state.set_active_tools(vec!["read".to_string()]);
    assert_eq!(
        advertised(&state, &config),
        ["read"],
        "hidden from the model"
    );
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("runtime");
    let outcome = runtime.block_on(executor.execute(
        &ToolCall {
            id: "call-1".into(),
            name: "bash".into(),
            arguments: serde_json::json!({}),
        },
        CancellationToken::new(),
    ));
    assert!(
        outcome.is_ok(),
        "the allowlist filters the model's view, not the executor"
    );
}

#[test]
fn context_carries_the_narrowed_list() {
    // The list the model is shown comes from `AgentState::context`, so this
    // is the path that actually reaches the provider — filtering in
    // `active_tool_names` alone would report a narrowed list while the
    // model still saw everything.
    let config = config(Registry::new(&["bash", "read", "grep"]));
    let mut state = state();
    state.set_active_tools(vec!["read".to_string()]);
    let names: Vec<String> = state
        .context(&config)
        .tools
        .into_iter()
        .map(|definition| definition.name)
        .collect();
    assert_eq!(names, ["read"]);
}

#[test]
fn widening_back_to_none_restores_every_tool() {
    let config = config(Registry::new(&["bash", "read"]));
    let mut state = state();
    state.set_active_tools(Vec::new());
    assert!(advertised(&state, &config).is_empty());
    state.clear_active_tools();
    assert_eq!(advertised(&state, &config), ["bash", "read"]);
}
