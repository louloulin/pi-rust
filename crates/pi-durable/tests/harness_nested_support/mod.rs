//! Helpers shared by `harness_nested_tools` and `harness_nested_tools_restart`: event collection, an eagerly started
//! detached nested call, and small result accessors. Each file declares `mod harness_support; mod
//! harness_more_support; mod harness_nested_support;`.
#![allow(dead_code)]

use std::future::Future;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::task::Poll;

use parking_lot::Mutex;
use pi_chord::context::Context;
use pi_durable::harness::tool::ExecuteToolOptions;
use pi_durable::harness::types::NestedToolExecutionResult;
use pi_durable::harness::{
    AgentEventStream, Conversation, ToolExecutionApi, ToolExecutionResult, ToolRegistration,
};
use pi_durable::types::JsonObject;
use serde_json::{json, Value};

use crate::harness_more_support::tool;
use crate::harness_support::ctx;

pub fn jo(value: Value) -> JsonObject {
    value.as_object().cloned().expect("object")
}

/// `echo <text>`; counts its runs.
pub fn echo_tool() -> (ToolRegistration, Arc<AtomicUsize>) {
    let runs = Arc::new(AtomicUsize::new(0));
    let counter = runs.clone();
    let registration = tool("echo", move |args, _, _| {
        let counter = counter.clone();
        async move {
            counter.fetch_add(1, Ordering::SeqCst);
            let text = args
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            Ok(ToolExecutionResult::text(format!("echo {text}")))
        }
    });
    (registration, runs)
}

/// A call named `name` with `{ text }` arguments.
pub fn call_text(name: &str, text: &str, id: &str) -> Value {
    crate::harness_support::assistant_calls("", &[(id, name, json!({"text": text}))])
}

/// What a schema-less nested call gives programs: the string value, or `""`.
pub fn ntext(result: &NestedToolExecutionResult) -> String {
    result
        .structured_output
        .as_ref()
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned()
}

pub fn codes(result: &NestedToolExecutionResult) -> Vec<String> {
    result
        .diagnostics
        .iter()
        .filter_map(|diagnostic| diagnostic.code.clone())
        .collect()
}

/// Collect every event of `conversation` from now on.
pub async fn collect_events(
    conversation: &Conversation,
) -> (AgentEventStream, Arc<Mutex<Vec<Value>>>) {
    let stream = conversation
        .watch_events(ctx())
        .await
        .expect("watch events");
    let events: Arc<Mutex<Vec<Value>>> = Arc::default();
    let sink = events.clone();
    stream
        .start(move |batch, _| {
            let sink = sink.clone();
            Box::pin(async move {
                sink.lock().extend(batch);
                Ok(())
            })
        })
        .expect("start events");
    (stream, events)
}

/// The `tool_execution_end` events of `events`.
pub fn ends(events: &Arc<Mutex<Vec<Value>>>) -> Vec<Value> {
    events
        .lock()
        .iter()
        .filter(|event| event["type"] == "tool_execution_end")
        .cloned()
        .collect()
}

pub fn end_of(events: &Arc<Mutex<Vec<Value>>>, call_id: &str) -> Value {
    ends(events)
        .into_iter()
        .find(|event| event["toolCallId"] == call_id)
        .unwrap_or_else(|| panic!("no end event of {call_id}"))
}

/// Start a nested call the caller does not await. The first poll registers its admission synchronously, as a JS
/// promise that starts running when it is created; the rest runs on its own task.
pub fn detach(
    api: &ToolExecutionApi,
    context: &Context,
    name: &str,
    args: Value,
    options: ExecuteToolOptions,
) {
    let api = api.clone();
    let context = context.clone();
    let name = name.to_owned();
    let args = jo(args);
    let mut future: std::pin::Pin<Box<dyn Future<Output = ()> + Send>> = Box::pin(async move {
        let _ = api.execute_tool(&name, args, &context, options).await;
    });
    let waker = futures::task::noop_waker();
    let mut task_context = std::task::Context::from_waker(&waker);
    if let Poll::Pending = future.as_mut().poll(&mut task_context) {
        tokio::spawn(future);
    }
}
