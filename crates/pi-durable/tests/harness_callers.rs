//! Port of `test/harness-callers.test.ts`: who may call a tool (`callers`), `modelTools` and `addTools`.
//!
//! Rust deviations: tools are named in `AgentChange` (`NamesChange`), not passed as registrations; the faux model is
//! scripted with raw assistant JSON. The `addTools` control (`ToolControl.add_tools`) is used for the last case.

mod harness_support;

use std::sync::Arc;

use harness_support::*;
use parking_lot::Mutex;
use pi_durable::harness::agent::agent_doc;
use pi_durable::harness::types::{AgentState, NameSelection};
use pi_durable::harness::SubmissionDraft;
use pi_durable::harness::{
    AgentChange, Caller, Change, Extension, NamesChange, NestedToolExecutionResult, ToolControl,
    ToolExecutionResult, ToolRegistration,
};
use serde_json::json;
use std::collections::HashMap;

fn tool(name: &'static str, callers: Option<Vec<Caller>>) -> ToolRegistration {
    let mut registration = ToolRegistration::new(
        name,
        name,
        json!({"type": "object", "properties": {}}),
        move |_, _, _| async move { Ok(ToolExecutionResult::text(format!("{name} ran"))) },
    );
    registration.callers = callers;
    registration
}

type Received = Arc<Mutex<HashMap<String, NestedToolExecutionResult>>>;

/// A tool that calls each of `names` as a nested call and records what it got back.
fn prober(names: &'static [&'static str]) -> (ToolRegistration, Received) {
    let received: Received = Arc::new(Mutex::new(HashMap::new()));
    let sink = received.clone();
    let registration = ToolRegistration::new(
        "probe",
        "probe",
        json!({"type": "object", "properties": {}}),
        move |_, api, context| {
            let sink = sink.clone();
            async move {
                for name in names {
                    let result = api
                        .execute_tool(name, Default::default(), &context, Default::default())
                        .await?;
                    sink.lock().insert((*name).to_owned(), result);
                }
                Ok(ToolExecutionResult::default())
            }
        },
    );
    (registration, received)
}

fn call(name: &str) -> serde_json::Value {
    assistant_calls("", &[("c1", name, json!({}))])
}

fn names(list: &[&str]) -> Vec<String> {
    list.iter().map(|name| (*name).to_owned()).collect()
}

async fn offered(root: &pi_durable::harness::Conversation) -> Vec<String> {
    root.agent(ctx())
        .await
        .unwrap()
        .tools
        .into_iter()
        .map(|tool| tool.name)
        .collect()
}

async fn callable(root: &pi_durable::harness::Conversation) -> Vec<String> {
    root.agent(ctx())
        .await
        .unwrap()
        .callable
        .into_iter()
        .map(|tool| tool.name)
        .collect()
}

fn setup_with(tools: Vec<ToolRegistration>) -> Setup {
    let setup = setup();
    for tool in tools {
        let name = format!("tool:{}", tool.name);
        install(&setup.registry, Extension::new(name).with_tool(tool));
    }
    setup
}

async fn stored_agent(
    harness: &pi_durable::harness::Harness,
    root: &pi_durable::harness::Conversation,
) -> AgentState {
    harness
        .session()
        .snapshot_as::<AgentState>(agent_doc(), root.id, ctx())
        .await
        .unwrap()
        .unwrap()
}

#[tokio::test]
async fn offers_the_model_only_tools_it_may_call_and_lets_tools_call_only_tools_they_may_call() {
    let script = tool("script", Some(vec![Caller::Model]));
    let hidden = tool("hidden", Some(vec![Caller::Tools]));
    let both = tool("both", None);
    let (probe, received) = prober(&["script", "hidden", "both"]);
    let setup = setup_with(vec![script, hidden, both, probe]);
    setup.faux.respond([call("probe"), assistant("done")]);
    let (harness, root) = open_chat(memory(), &setup).await;
    assert_eq!(offered(&root).await, names(&["script", "both", "probe"]));
    assert_eq!(callable(&root).await, names(&["hidden", "both", "probe"]));
    root.submit(SubmissionDraft::input("go"), ctx())
        .await
        .unwrap()
        .wait(ctx())
        .await
        .unwrap();
    let received = received.lock();
    assert_eq!(
        received["script"].diagnostics[0].code.as_deref(),
        Some("tool_unavailable")
    );
    assert!(!received["hidden"].is_error);
    assert_eq!(
        received["hidden"].structured_output,
        Some(json!("hidden ran"))
    );
    assert!(!received["both"].is_error);
    assert_eq!(received["both"].structured_output, Some(json!("both ran")));
    drop(received);
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn narrows_what_the_model_is_offered_with_model_tools_leaving_the_rest_callable_by_tools() {
    let (probe, received) = prober(&["read", "bash"]);
    let setup = setup_with(vec![tool("read", None), tool("bash", None), probe]);
    setup.faux.respond([call("probe"), assistant("done")]);
    let (harness, root) = open_chat(memory(), &setup).await;
    root.configure(
        AgentChange {
            model_tools: Change::Set(NamesChange::List(names(&["probe"]))),
            ..Default::default()
        },
        ctx(),
    )
    .await
    .unwrap();
    assert_eq!(offered(&root).await, names(&["probe"]));
    assert_eq!(callable(&root).await, names(&["read", "bash", "probe"]));
    root.submit(SubmissionDraft::input("go"), ctx())
        .await
        .unwrap()
        .wait(ctx())
        .await
        .unwrap();
    assert!(!received.lock()["read"].is_error);
    assert!(!received.lock()["bash"].is_error);

    root.configure(
        AgentChange {
            model_tools: Change::Set(NamesChange::Edit {
                add: None,
                remove: Some(names(&["bash"])),
            }),
            ..Default::default()
        },
        ctx(),
    )
    .await
    .unwrap();
    assert_eq!(offered(&root).await, names(&["read", "probe"]));
    assert_eq!(
        stored_agent(&harness, &root).await.model_tools,
        Some(NameSelection::Edit {
            add: None,
            remove: Some(names(&["bash"]))
        })
    );
    root.configure(
        AgentChange {
            model_tools: Change::Clear,
            ..Default::default()
        },
        ctx(),
    )
    .await
    .unwrap();
    assert_eq!(offered(&root).await, names(&["read", "bash", "probe"]));
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn never_offers_a_tool_that_is_not_enabled_nor_lets_tools_call_it() {
    let (probe, received) = prober(&["bash"]);
    let setup = setup_with(vec![tool("read", None), tool("bash", None), probe]);
    setup.faux.respond([call("probe"), assistant("done")]);
    let (harness, root) = open_chat(memory(), &setup).await;
    // modelTools cannot bring back what tools disabled.
    root.configure(
        AgentChange {
            tools: Change::Set(NamesChange::Edit {
                add: None,
                remove: Some(names(&["bash"])),
            }),
            model_tools: Change::Set(NamesChange::List(names(&["bash", "probe"]))),
            ..Default::default()
        },
        ctx(),
    )
    .await
    .unwrap();
    assert_eq!(offered(&root).await, names(&["probe"]));
    assert_eq!(callable(&root).await, names(&["read", "probe"]));
    root.submit(SubmissionDraft::input("go"), ctx())
        .await
        .unwrap()
        .wait(ctx())
        .await
        .unwrap();
    assert_eq!(
        received.lock()["bash"].diagnostics[0].code.as_deref(),
        Some("tool_unavailable")
    );
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn answers_a_model_issued_call_of_a_tool_it_was_not_offered_as_unavailable() {
    let setup = setup_with(vec![tool("read", None), tool("bash", None)]);
    setup.faux.respond([call("bash"), assistant("done")]);
    let (harness, root) = open_chat(memory(), &setup).await;
    root.configure(
        AgentChange {
            model_tools: Change::Set(NamesChange::List(names(&["read"]))),
            ..Default::default()
        },
        ctx(),
    )
    .await
    .unwrap();
    root.submit(SubmissionDraft::input("go"), ctx())
        .await
        .unwrap()
        .wait(ctx())
        .await
        .unwrap();
    let entries = all_entries(&root).await;
    let result = entries
        .iter()
        .find(|entry| entry.kind == "pi.tool-result")
        .unwrap();
    assert!(serde_json::to_string(&result.model)
        .unwrap()
        .contains("Tool bash is not available"));
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn applies_add_tools_to_model_tools_too_so_the_model_is_offered_the_added_tools() {
    let grow = ToolRegistration::new(
        "grow",
        "grow",
        json!({"type": "object", "properties": {}}),
        |_, _, _| async {
            Ok(ToolExecutionResult {
                control: Some(ToolControl {
                    add_tools: names(&["extra"]),
                    ..Default::default()
                }),
                ..Default::default()
            })
        },
    );
    let setup = setup_with(vec![tool("extra", None), grow]);
    setup.faux.respond([call("grow"), assistant("done")]);
    let (harness, root) = open_chat(memory(), &setup).await;
    root.configure(
        AgentChange {
            model_tools: Change::Set(NamesChange::List(names(&["grow"]))),
            ..Default::default()
        },
        ctx(),
    )
    .await
    .unwrap();
    root.submit(SubmissionDraft::input("go"), ctx())
        .await
        .unwrap()
        .wait(ctx())
        .await
        .unwrap();
    assert_eq!(
        stored_agent(&harness, &root).await.model_tools,
        Some(NameSelection::List(names(&["grow", "extra"])))
    );
    assert_eq!(offered(&root).await, names(&["grow", "extra"]));
    harness.close(ctx()).await.unwrap();
}
