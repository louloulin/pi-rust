//! Tool calls that a tool makes while it runs (for example from codemode scripts).
//!
//! Port of `packages/coding-agent/src/core/nested-tool-calls.ts`. The agent loop does not know
//! about nested calls: the host runs each one through the same tool pipeline as a model-issued
//! call (see [`crate::codemode_tool::CodemodeHost`]), reports it to an optional event sink, and
//! records the calls of one model-issued call so they end up in its tool result.
//!
//! Nothing here runs until a tool makes a nested call.
//!
//! Deviation from upstream, caused by `pi-agent-core`'s result type having no room for it: the
//! record is attached to the tool result's `details` (`nestedCalls`) instead of a `nestedCalls`
//! field of the tool result message. The `tool_execution_*` events of nested calls reach the
//! agent's event stream through [`agent_event_sink`] / [`set_agent_event_sink`]. Nested results are
//! plain [`ToolResult`]s without `usage`, so no usage is summed.

use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;
use std::time::Instant;

use pi_agent_core::AgentEvent;
use pi_protocol::{Content, ToolCall, ToolResult};
use serde::Serialize;
use serde_json::Value;

/// Limits of the nested-call record on a tool result: arguments over the per-call or total size
/// are omitted, calls beyond the count are dropped, and the record is marked incomplete when any
/// of that happens.
#[derive(Debug, Clone, Copy)]
pub struct NestedCallLimits {
    /// Calls kept in the record.
    pub max_calls: usize,
    /// Serialized argument bytes kept for one call.
    pub max_argument_bytes_per_call: usize,
    /// Serialized argument bytes kept for all calls of one record.
    pub max_argument_bytes_total: usize,
    /// Characters of an error text kept.
    pub max_error_chars: usize,
}

/// The limits upstream uses (`NESTED_CALL_LIMITS`).
pub const NESTED_CALL_LIMITS: NestedCallLimits = NestedCallLimits {
    max_calls: 256,
    max_argument_bytes_per_call: 8 * 1024,
    max_argument_bytes_total: 32 * 1024,
    max_error_chars: 500,
};

/// How a recorded call ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum NestedCallStatus {
    /// Still running (or cut off) when the record was taken.
    Unfinished,
    /// Returned a result.
    Ok,
    /// Failed, was blocked, or was rejected.
    Error,
}

/// One entry of `nestedCalls.calls`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NestedCallRecord {
    /// Id of the nested call, `<caller id>/<n>`.
    pub id: String,
    /// Tool name.
    pub name: String,
    /// Final status.
    pub status: NestedCallStatus,
    /// The arguments, unless they exceeded a limit.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub arguments: Option<Value>,
    /// Size of the arguments that were left out.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub arguments_bytes: Option<usize>,
    /// Wall time of the call.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    /// Error text, cut to [`NestedCallLimits::max_error_chars`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Collects the nested calls of one model-issued tool call. The snapshot becomes `nestedCalls`.
#[derive(Debug, Default)]
pub struct NestedCallRecorder {
    calls: Vec<NestedCallRecord>,
    started_at: Vec<Instant>,
    incomplete: bool,
    argument_bytes: usize,
}

impl NestedCallRecorder {
    /// Record a call as it starts. Returns its index, or `None` when the call is dropped.
    pub fn start(&mut self, id: &str, name: &str, arguments: &Value) -> Option<usize> {
        if self.calls.len() >= NESTED_CALL_LIMITS.max_calls {
            self.incomplete = true;
            return None;
        }
        let mut record = NestedCallRecord {
            id: id.to_string(),
            name: name.to_string(),
            status: NestedCallStatus::Unfinished,
            arguments: None,
            arguments_bytes: None,
            duration_ms: None,
            error: None,
        };
        let json = serde_json::to_string(arguments).unwrap_or_else(|_| "{}".to_string());
        let bytes = json.len();
        if bytes > NESTED_CALL_LIMITS.max_argument_bytes_per_call
            || self.argument_bytes + bytes > NESTED_CALL_LIMITS.max_argument_bytes_total
        {
            record.arguments_bytes = Some(bytes);
            self.incomplete = true;
        } else {
            record.arguments = Some(arguments.clone());
            self.argument_bytes += bytes;
        }
        self.calls.push(record);
        self.started_at.push(Instant::now());
        Some(self.calls.len() - 1)
    }

    /// Mark the call at `index` finished.
    pub fn finish(&mut self, index: Option<usize>, is_error: bool, error_text: &str) {
        let Some(index) = index else {
            return;
        };
        let record = &mut self.calls[index];
        record.status = if is_error {
            NestedCallStatus::Error
        } else {
            NestedCallStatus::Ok
        };
        record.duration_ms = Some(self.started_at[index].elapsed().as_millis() as u64);
        if is_error && !error_text.is_empty() {
            record.error = Some(
                error_text
                    .chars()
                    .take(NESTED_CALL_LIMITS.max_error_chars)
                    .collect(),
            );
        }
    }

    /// The record so far, or `None` when no nested call was made.
    pub fn snapshot(&self) -> Option<Value> {
        if self.calls.is_empty() && !self.incomplete {
            return None;
        }
        let complete = !self.incomplete
            && self
                .calls
                .iter()
                .all(|call| call.status != NestedCallStatus::Unfinished);
        Some(serde_json::json!({
            "calls": self.calls,
            "complete": complete,
        }))
    }
}

/// `tool_execution_*` events of nested calls, with the id of the model-issued call as
/// `parentToolCallId`. Nested tools do not stream, so there is no update event.
#[derive(Debug, Clone, PartialEq)]
pub enum NestedToolExecutionEvent {
    /// A nested call is about to run.
    Start {
        /// Id of the nested call.
        tool_call_id: String,
        /// Tool name.
        tool_name: String,
        /// Arguments as the caller passed them.
        args: Value,
        /// Id of the model-issued call that made it.
        parent_tool_call_id: String,
    },
    /// A nested call finished.
    End {
        /// Id of the nested call.
        tool_call_id: String,
        /// Tool name.
        tool_name: String,
        /// Its result.
        result: ToolResult,
        /// Whether the result is an error.
        is_error: bool,
        /// Wall time of the call.
        duration_ms: u64,
        /// Id of the model-issued call that made it.
        parent_tool_call_id: String,
    },
}

/// Receives the events of nested calls.
pub type NestedEventSink = Arc<dyn Fn(NestedToolExecutionEvent) + Send + Sync>;

static AGENT_EVENT_SINK: parking_lot::RwLock<Option<Arc<dyn Fn(AgentEvent) + Send + Sync>>> =
    parking_lot::const_rwlock(None);

/// Route the nested-call events to the running agent's event stream. A mode calls this with
/// `agent.event_sink()` right after it builds its agent; a later call replaces the earlier one.
pub fn set_agent_event_sink(sink: Arc<dyn Fn(AgentEvent) + Send + Sync>) {
    *AGENT_EVENT_SINK.write() = Some(sink);
}

/// A [`NestedEventSink`] that forwards to the sink [`set_agent_event_sink`] installed, as
/// `tool_execution_*` events carrying `parentToolCallId`. Events are dropped while no agent runs.
pub fn agent_event_sink() -> NestedEventSink {
    Arc::new(|event| {
        let Some(sink) = AGENT_EVENT_SINK.read().clone() else {
            return;
        };
        sink(match event {
            NestedToolExecutionEvent::Start {
                tool_call_id,
                tool_name,
                args,
                parent_tool_call_id,
            } => AgentEvent::ToolExecutionStart {
                call: ToolCall {
                    id: tool_call_id,
                    name: tool_name,
                    arguments: args,
                },
                parent_tool_call_id: Some(parent_tool_call_id),
            },
            NestedToolExecutionEvent::End {
                tool_name,
                result,
                duration_ms,
                parent_tool_call_id,
                ..
            } => AgentEvent::ToolExecutionEnd {
                result,
                tool_name,
                duration_ms,
                parent_tool_call_id: Some(parent_tool_call_id),
            },
        });
    })
}

/// Calls below one model-issued call share its recorder.
struct CallScope {
    recorder: Arc<parking_lot::Mutex<NestedCallRecorder>>,
    next_id: u64,
}

/// The text of a result, for the error text of the record.
pub fn result_text(result: &ToolResult) -> String {
    match &*result.content {
        Content::Text(text) => text.text.clone(),
        _ => String::new(),
    }
}

/// Runs nested calls on behalf of model-issued calls: gives each an id, records it, reports it to
/// the sink, and serializes calls that must not run concurrently.
#[derive(Default)]
pub struct NestedToolCallRunner {
    /// Scopes by the id of the calling tool call.
    scopes: parking_lot::Mutex<HashMap<String, CallScope>>,
    /// Serializes nested calls that must run exclusively, as when the agent executes tool calls
    /// sequentially.
    queue: tokio::sync::Mutex<()>,
    sink: Option<NestedEventSink>,
}

impl NestedToolCallRunner {
    /// A runner that reports nested calls to `sink`.
    pub fn with_sink(sink: NestedEventSink) -> Self {
        Self {
            sink: Some(sink),
            ..Self::default()
        }
    }

    fn emit(&self, event: NestedToolExecutionEvent) {
        if let Some(sink) = &self.sink {
            sink(event);
        }
    }

    /// Run `name` on behalf of the call `caller_id`. The nested call gets the id
    /// `<caller_id>/<n>`. `run` receives the call and produces its result; tool failures are
    /// `is_error` results, not errors. With `exclusive`, the call waits for the other exclusive
    /// calls and runs alone.
    pub async fn execute<F, Fut>(
        &self,
        caller_id: &str,
        name: &str,
        args: Value,
        exclusive: bool,
        run: F,
    ) -> ToolResult
    where
        F: FnOnce(ToolCall) -> Fut,
        Fut: Future<Output = ToolResult>,
    {
        let (recorder, id) = {
            let mut scopes = self.scopes.lock();
            let scope = scopes
                .entry(caller_id.to_string())
                .or_insert_with(|| CallScope {
                    recorder: Arc::default(),
                    next_id: 1,
                });
            let id = format!("{caller_id}/{}", scope.next_id);
            scope.next_id += 1;
            (scope.recorder.clone(), id)
        };
        let args = if args.is_null() {
            Value::Object(serde_json::Map::new())
        } else {
            args
        };
        let index = recorder.lock().start(&id, name, &args);
        self.emit(NestedToolExecutionEvent::Start {
            tool_call_id: id.clone(),
            tool_name: name.to_string(),
            args: args.clone(),
            parent_tool_call_id: caller_id.to_string(),
        });
        let started = Instant::now();
        let call = ToolCall {
            id: id.clone(),
            name: name.to_string(),
            arguments: args,
        };
        let result = if exclusive {
            let _turn = self.queue.lock().await;
            run(call).await
        } else {
            run(call).await
        };
        recorder
            .lock()
            .finish(index, result.is_error, &result_text(&result));
        self.emit(NestedToolExecutionEvent::End {
            tool_call_id: id,
            tool_name: name.to_string(),
            result: result.clone(),
            is_error: result.is_error,
            duration_ms: started.elapsed().as_millis() as u64,
            parent_tool_call_id: caller_id.to_string(),
        });
        result
    }

    /// Remove and return the record (`nestedCalls`) of the nested calls a model-issued call made.
    pub fn take_record(&self, caller_id: &str) -> Option<Value> {
        let scope = self.scopes.lock().remove(caller_id)?;
        let snapshot = scope.recorder.lock().snapshot();
        snapshot
    }

    /// Forget every scope.
    pub fn clear(&self) {
        self.scopes.lock().clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn ok_result(call: &ToolCall) -> ToolResult {
        ToolResult {
            tool_call_id: call.id.clone(),
            content: Box::new(Content::text("done")),
            is_error: false,
            details: None,
            added_tool_names: None,
            images: Vec::new(),
        }
    }

    #[test]
    fn recorder_drops_calls_beyond_the_count_and_marks_the_record_incomplete() {
        let mut recorder = NestedCallRecorder::default();
        for n in 0..NESTED_CALL_LIMITS.max_calls {
            let index = recorder.start(&format!("c/{n}"), "t", &json!({}));
            recorder.finish(index, false, "");
        }
        assert!(recorder.start("c/over", "t", &json!({})).is_none());
        let snapshot = recorder.snapshot().expect("record");
        assert_eq!(snapshot["calls"].as_array().unwrap().len(), 256);
        assert_eq!(snapshot["complete"], false);
    }

    #[test]
    fn recorder_omits_oversized_arguments_and_cuts_errors() {
        let mut recorder = NestedCallRecorder::default();
        let big = json!({"text": "x".repeat(NESTED_CALL_LIMITS.max_argument_bytes_per_call)});
        let index = recorder.start("c/1", "t", &big);
        recorder.finish(index, true, &"e".repeat(2000));
        let snapshot = recorder.snapshot().unwrap();
        let call = &snapshot["calls"][0];
        assert!(call.get("arguments").is_none());
        assert!(call["argumentsBytes"].as_u64().unwrap() > 8 * 1024);
        assert_eq!(call["status"], "error");
        assert_eq!(call["error"].as_str().unwrap().len(), 500);
        assert_eq!(snapshot["complete"], false);
    }

    #[test]
    fn recorder_total_argument_budget_is_shared() {
        let mut recorder = NestedCallRecorder::default();
        let chunk = json!({"text": "x".repeat(7000)});
        for n in 0..6 {
            let index = recorder.start(&format!("c/{n}"), "t", &chunk);
            recorder.finish(index, false, "");
        }
        let snapshot = recorder.snapshot().unwrap();
        let kept = snapshot["calls"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|c| c.get("arguments").is_some())
            .count();
        assert_eq!(kept, 4);
        assert_eq!(snapshot["complete"], false);
    }

    #[test]
    fn empty_recorder_has_no_snapshot() {
        assert!(NestedCallRecorder::default().snapshot().is_none());
    }

    #[tokio::test]
    async fn runner_numbers_calls_records_them_and_reports_events() {
        let events: Arc<parking_lot::Mutex<Vec<NestedToolExecutionEvent>>> = Arc::default();
        let sink: NestedEventSink = {
            let events = events.clone();
            Arc::new(move |event| events.lock().push(event))
        };
        let runner = NestedToolCallRunner::with_sink(sink);
        let first = runner
            .execute(
                "parent",
                "read",
                json!({"path": "a"}),
                false,
                |call| async move {
                    assert_eq!(call.id, "parent/1");
                    ok_result(&call)
                },
            )
            .await;
        assert!(!first.is_error);
        runner
            .execute("parent", "bash", json!({}), true, |call| async move {
                assert_eq!(call.id, "parent/2");
                ToolResult {
                    is_error: true,
                    content: Box::new(Content::text("boom")),
                    ..ok_result(&call)
                }
            })
            .await;
        let record = runner.take_record("parent").expect("record");
        assert_eq!(record["complete"], true);
        assert_eq!(record["calls"][0]["id"], "parent/1");
        assert_eq!(record["calls"][0]["arguments"], json!({"path": "a"}));
        assert_eq!(record["calls"][1]["status"], "error");
        assert_eq!(record["calls"][1]["error"], "boom");
        assert!(runner.take_record("parent").is_none());
        let events = events.lock();
        assert_eq!(events.len(), 4);
        assert!(matches!(
            &events[0],
            NestedToolExecutionEvent::Start { parent_tool_call_id, .. } if parent_tool_call_id == "parent"
        ));
    }
}
