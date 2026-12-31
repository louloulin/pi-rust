//! The permission gate stops a gated tool before the executor runs.
//!
//! `tool_permission.rs` unit-tests the gate's decision table against a fake
//! bridge. These tests close the loop the other way: they wire a real
//! [`PermissionGate`] into a real [`Agent`], drive a scripted provider that
//! asks for a tool, and assert what the executor saw. That is the claim the
//! product actually makes — "the model cannot touch the filesystem until the
//! user says so" — and it can only be checked end to end.
//!
//! The bridge is scripted rather than a TUI modal: the render loop is not
//! the thing under test here, and `interactive/permission_prompt.rs` covers
//! the modal itself.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures::stream;
use pi_agent_core::tools::ToolExecutor;
use pi_agent_core::{Agent, AgentError, AgentOptions};
use pi_ai::stream::{AssistantMessageEventStream, SharedStreamFn, StreamFn};
use pi_ai::types::SimpleStreamOptions;
use pi_ai::StreamError;
use pi_coding_agent::tool_permission::{
    PermissionAnswer, PermissionBridge, PermissionGate, PermissionMode,
};
use pi_protocol::{
    Api, AssistantMessageEvent, Content, Context as AgentContext, Model, ProviderId, StopReason,
    ToolCall, ToolDefinition, ToolExecutionMode, ToolResult, Usage,
};
use tokio_util::sync::CancellationToken;

// ---------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------

fn faux_model() -> Model {
    Model {
        provider: ProviderId::new("faux"),
        id: "faux-model".into(),
        api: Api::Faux,
        label: None,
        context_window: 1024,
        max_output_tokens: 256,
    }
}

/// Streams `tool_turns` tool calls, then a text answer.
///
/// The counter is per instance, not a `static`: these tests share a process
/// and run in parallel, so process-wide turn state would make "which turn am
/// I on" depend on the scheduler. `tool_turns` is what lets one test drive
/// two calls (the `AllowSession` case) and the rest drive one.
struct CallsToolThenAnswers {
    tool: &'static str,
    tool_turns: u32,
    turn: AtomicU32,
}

#[async_trait]
impl StreamFn for CallsToolThenAnswers {
    async fn stream_simple(
        &self,
        _model: &Model,
        _ctx: &AgentContext,
        _options: &SimpleStreamOptions,
    ) -> Result<AssistantMessageEventStream, StreamError> {
        let turn = self.turn.fetch_add(1, Ordering::SeqCst);
        let events: Vec<AssistantMessageEvent> = if turn < self.tool_turns {
            vec![
                AssistantMessageEvent::Start {
                    model: "faux-model".into(),
                },
                AssistantMessageEvent::ToolCallDelta {
                    index: 0,
                    id: Some(format!("call-{turn}")),
                    name: Some(self.tool.into()),
                    arguments_delta: Some("{}".into()),
                },
                AssistantMessageEvent::Done {
                    content: vec![Content::ToolCall(ToolCall {
                        id: format!("call-{turn}"),
                        name: self.tool.into(),
                        arguments: serde_json::json!({"command": "echo hi"}),
                    })],
                    stop_reason: StopReason::ToolUse,
                    usage: Usage::default(),
                },
            ]
        } else {
            let text = "done";
            vec![
                AssistantMessageEvent::Start {
                    model: "faux-model".into(),
                },
                AssistantMessageEvent::TextDelta {
                    delta: text.to_string(),
                },
                AssistantMessageEvent::Done {
                    content: vec![Content::text(text)],
                    stop_reason: StopReason::Stop,
                    usage: Usage::default(),
                },
            ]
        };
        Ok(Box::pin(stream::iter(events.into_iter().map(Ok))))
    }
}

/// Executor that records what it was asked to run.
#[derive(Default)]
struct RecordingExecutor {
    ran: Mutex<Vec<String>>,
}

impl RecordingExecutor {
    fn ran(&self) -> Vec<String> {
        self.ran.lock().expect("ran calls").clone()
    }
}

#[async_trait]
impl ToolExecutor for RecordingExecutor {
    fn definitions(&self) -> Vec<ToolDefinition> {
        ["bash", "read"]
            .iter()
            .map(|name| ToolDefinition {
                name: (*name).to_string(),
                label: (*name).to_string(),
                description: format!("{name} test tool"),
                parameters: serde_json::json!({"type": "object"}),
                metadata: None,
            })
            .collect()
    }

    fn execution_mode(&self, _tool_name: &str) -> ToolExecutionMode {
        ToolExecutionMode::Parallel
    }

    async fn execute(
        &self,
        call: &ToolCall,
        _signal: CancellationToken,
    ) -> Result<ToolResult, AgentError> {
        self.ran.lock().expect("ran calls").push(call.name.clone());
        Ok(ToolResult {
            tool_call_id: call.id.clone(),
            content: Box::new(Content::text(format!("ran {}", call.name))),
            is_error: false,
            details: None,
            added_tool_names: None,
            images: Vec::new(),
        })
    }
}

/// A bridge that answers from a fixed script, recording what it was asked.
struct ScriptedBridge {
    answers: Mutex<Vec<PermissionAnswer>>,
    asked: Mutex<Vec<String>>,
}

impl ScriptedBridge {
    fn new(answers: Vec<PermissionAnswer>) -> Arc<Self> {
        Arc::new(Self {
            answers: Mutex::new(answers),
            asked: Mutex::new(Vec::new()),
        })
    }

    fn asked(&self) -> Vec<String> {
        self.asked.lock().expect("asked").clone()
    }
}

#[async_trait]
impl PermissionBridge for ScriptedBridge {
    async fn confirm(&self, call: &ToolCall) -> PermissionAnswer {
        self.asked.lock().expect("asked").push(call.name.clone());
        let mut answers = self.answers.lock().expect("answers");
        if answers.is_empty() {
            return PermissionAnswer::Deny;
        }
        answers.remove(0)
    }
}

/// Run one turn asking for `tool` through `gate`, and report what the
/// executor saw.
async fn run_tool(
    tool: &'static str,
    mode: PermissionMode,
    bridge: Option<Arc<ScriptedBridge>>,
) -> Vec<String> {
    run_tool_turns(tool, 1, mode, bridge).await
}

/// [`run_tool`] with an explicit number of tool-calling turns.
async fn run_tool_turns(
    tool: &'static str,
    tool_turns: u32,
    mode: PermissionMode,
    bridge: Option<Arc<ScriptedBridge>>,
) -> Vec<String> {
    let gate = PermissionGate::new(mode);
    if let Some(bridge) = bridge {
        gate.set_bridge(Some(bridge));
    }
    let executor = Arc::new(RecordingExecutor::default());
    let stream: SharedStreamFn = Arc::new(CallsToolThenAnswers {
        tool,
        tool_turns,
        turn: AtomicU32::new(0),
    });
    let mut agent = Agent::new(
        AgentOptions::new(faux_model(), stream, "you are pi")
            .with_tool_executor(executor.clone())
            .with_before_tool_call(gate.into_arc()),
    );
    agent
        .prompt("run the tool")
        .await
        .expect("the turn completes either way");
    executor.ran()
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[tokio::test]
async fn yolo_runs_the_tool_without_asking() {
    let bridge = ScriptedBridge::new(Vec::new());
    assert_eq!(
        run_tool("bash", PermissionMode::Yolo, Some(bridge.clone())).await,
        vec!["bash".to_string()]
    );
    assert!(bridge.asked().is_empty(), "yolo must not ask");
}

#[tokio::test]
async fn default_without_a_bridge_refuses_the_tool() {
    // This is the `--print` / `--rpc` shape: a headless run has nobody to
    // ask, so `bash` must not reach the executor.
    assert!(run_tool("bash", PermissionMode::Default, None)
        .await
        .is_empty());
}

#[tokio::test]
async fn default_with_a_bridge_runs_the_tool_once_the_user_says_so() {
    let bridge = ScriptedBridge::new(vec![PermissionAnswer::AllowOnce]);
    assert_eq!(
        run_tool("bash", PermissionMode::Default, Some(bridge.clone())).await,
        vec!["bash".to_string()]
    );
    assert_eq!(bridge.asked(), vec!["bash".to_string()]);
}

#[tokio::test]
async fn a_denied_tool_never_reaches_the_executor() {
    let bridge = ScriptedBridge::new(vec![PermissionAnswer::Deny]);
    assert!(
        run_tool("bash", PermissionMode::Default, Some(bridge.clone()))
            .await
            .is_empty()
    );
    assert_eq!(bridge.asked(), vec!["bash".to_string()]);
}

#[tokio::test]
async fn a_bridge_with_no_answer_left_refuses_rather_than_assumes() {
    // An exhausted script models a bridge that cannot ask (channel gone,
    // modal closed). Failing open here would be the worst possible default.
    let bridge = ScriptedBridge::new(Vec::new());
    assert!(
        run_tool("bash", PermissionMode::Default, Some(bridge.clone()))
            .await
            .is_empty()
    );
    assert_eq!(bridge.asked(), vec!["bash".to_string()]);
}

#[tokio::test]
async fn allow_session_covers_a_second_call_without_asking_again() {
    let bridge = ScriptedBridge::new(vec![PermissionAnswer::AllowSession]);
    let gate = PermissionGate::new(PermissionMode::Default);
    gate.set_bridge(Some(bridge.clone()));
    let executor = Arc::new(RecordingExecutor::default());
    let stream: SharedStreamFn = Arc::new(CallsToolThenAnswers {
        tool: "bash",
        tool_turns: 2,
        turn: AtomicU32::new(0),
    });
    let mut agent = Agent::new(
        AgentOptions::new(faux_model(), stream, "you are pi")
            .with_tool_executor(executor.clone())
            .with_before_tool_call(gate.clone().into_arc()),
    );
    // One user turn drives two assistant turns, so this exercises the
    // grant on a call the model made *after* answering the first one.
    agent.prompt("run it twice").await.expect("turn completes");
    assert_eq!(executor.ran(), vec!["bash".to_string(), "bash".to_string()]);
    assert_eq!(bridge.asked(), vec!["bash".to_string()]);
    assert_eq!(gate.session_allows(), vec!["bash".to_string()]);
}

#[tokio::test]
async fn read_only_tools_are_never_gated() {
    // Same gate, same bridge, but the model asks for a read-only tool: it
    // runs with nobody asked. Asserted through the real executor so the
    // "not gated" half is covered end to end too.
    let bridge = ScriptedBridge::new(Vec::new());
    assert_eq!(
        run_tool("read", PermissionMode::Default, Some(bridge.clone())).await,
        vec!["read".to_string()]
    );
    assert!(bridge.asked().is_empty(), "read must not prompt");
}
