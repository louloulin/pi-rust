//! Port of the core cases of `test/harness-tools.test.ts` and `test/harness-nested-tools.test.ts`.

mod harness_support;

use async_trait::async_trait;
use harness_support::*;
use pi_chord::context::Context;
use pi_durable::harness::tool::ExecuteToolOptions;
use pi_durable::harness::{
    tool_hook, BeforeToolDecision, Extension, HookApi, SubmissionDraft, ToolControl,
    ToolExecutionResult, ToolHookCall, ToolHooks, ToolRegistration,
};
use pi_durable::types::SubmissionStatus;
use pi_durable::Result;
use serde_json::{json, Value};

fn user_run_messages(requests: &[Vec<Value>], index: usize) -> Vec<String> {
    requests[index].iter().map(describe).collect()
}

#[tokio::test]
async fn runs_a_tool_round_and_answers_with_the_result() {
    let setup = setup();
    install(
        &setup.registry,
        Extension::new("tools").with_tool(text_tool("echo", "echoed")),
    );
    setup.faux.respond([
        assistant_calls("calling", &[("c1", "echo", json!({}))]),
        assistant("done"),
    ]);
    let (harness, root) = open_chat(memory(), &setup).await;
    harness.resume().unwrap();
    let settled = root
        .submit(SubmissionDraft::input("go"), ctx())
        .await
        .unwrap()
        .wait(ctx())
        .await
        .unwrap();
    assert_eq!(settled.status, SubmissionStatus::Done);
    let entries = all_entries(&root).await;
    assert!(kinds(&entries).iter().any(|kind| kind == "pi.tool-result"));
    let result = entries
        .iter()
        .find(|entry| entry.kind == "pi.tool-result")
        .unwrap();
    assert_eq!(
        describe(&result.model.as_ref().unwrap()[0]),
        "result:c1:echoed"
    );
    let requests = setup.faux.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(
        user_run_messages(&requests, 1).last().map(String::as_str),
        Some("result:c1:echoed")
    );
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn answers_a_call_to_an_unoffered_tool_with_tool_unavailable() {
    let setup = setup();
    setup.faux.respond([
        assistant_calls("calling", &[("c1", "missing", json!({}))]),
        assistant("done"),
    ]);
    let (harness, root) = open_chat(memory(), &setup).await;
    harness.resume().unwrap();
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
    let message = &result.model.as_ref().unwrap()[0];
    assert_eq!(message["isError"], true);
    assert_eq!(
        result.data.as_ref().unwrap()["diagnostics"][0]["code"],
        "tool_unavailable"
    );
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn rejects_invalid_arguments_without_running_the_tool() {
    let setup = setup();
    let strict = ToolRegistration::new(
        "strict",
        "needs a name",
        json!({"type": "object", "properties": {"name": {"type": "string"}}, "required": ["name"]}),
        |_, _, _| async { panic!("must not run") },
    );
    install(&setup.registry, Extension::new("tools").with_tool(strict));
    setup.faux.respond([
        assistant_calls("calling", &[("c1", "strict", json!({}))]),
        assistant("done"),
    ]);
    let (harness, root) = open_chat(memory(), &setup).await;
    harness.resume().unwrap();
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
    assert_eq!(
        result.data.as_ref().unwrap()["diagnostics"][0]["code"],
        "invalid_arguments"
    );
    harness.close(ctx()).await.unwrap();
}

struct Block;

#[async_trait]
impl ToolHooks for Block {
    async fn before_tool(
        &self,
        call: &ToolHookCall,
        _: &HookApi,
        _: &Context,
    ) -> Result<Option<BeforeToolDecision>> {
        Ok((call.name == "echo").then(|| BeforeToolDecision {
            block: Some("not today".into()),
            ..Default::default()
        }))
    }
}

#[tokio::test]
async fn blocks_a_call_through_before_tool() {
    let setup = setup();
    install(
        &setup.registry,
        Extension::new("tools").with_tool(text_tool("echo", "never")),
    );
    install(
        &setup.registry,
        Extension::new("guard").with_hook(tool_hook(Block)),
    );
    setup.faux.respond([
        assistant_calls("calling", &[("c1", "echo", json!({}))]),
        assistant("done"),
    ]);
    let (harness, root) = open_chat(memory(), &setup).await;
    harness.resume().unwrap();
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
    assert!(text_of(&result.model.as_ref().unwrap()[0]).contains("Tool call blocked: not today"));
    assert_eq!(
        result.data.as_ref().unwrap()["diagnostics"][0]["code"],
        "blocked"
    );
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn a_throwing_tool_becomes_an_error_result_and_the_run_continues() {
    let setup = setup();
    let boom = ToolRegistration::new(
        "boom",
        "throws",
        json!({"type": "object", "properties": {}}),
        |_, _, _| async { Err(pi_durable::Error::msg("kaput")) },
    );
    install(&setup.registry, Extension::new("tools").with_tool(boom));
    setup.faux.respond([
        assistant_calls("calling", &[("c1", "boom", json!({}))]),
        assistant("done"),
    ]);
    let (harness, root) = open_chat(memory(), &setup).await;
    harness.resume().unwrap();
    let settled = root
        .submit(SubmissionDraft::input("go"), ctx())
        .await
        .unwrap()
        .wait(ctx())
        .await
        .unwrap();
    assert_eq!(settled.status, SubmissionStatus::Done);
    let entries = all_entries(&root).await;
    let result = entries
        .iter()
        .find(|entry| entry.kind == "pi.tool-result")
        .unwrap();
    assert_eq!(result.model.as_ref().unwrap()[0]["isError"], true);
    assert_eq!(
        result.data.as_ref().unwrap()["diagnostics"][0]["message"],
        "kaput"
    );
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn terminate_control_ends_the_run_after_the_round() {
    let setup = setup();
    let finish = ToolRegistration::new(
        "finish",
        "ends",
        json!({"type": "object", "properties": {}}),
        |_, _, _| async {
            Ok(ToolExecutionResult {
                control: Some(ToolControl {
                    terminate: true,
                    ..Default::default()
                }),
                ..ToolExecutionResult::text("bye")
            })
        },
    );
    install(&setup.registry, Extension::new("tools").with_tool(finish));
    setup.faux.respond([
        assistant_calls("calling", &[("c1", "finish", json!({}))]),
        assistant("never"),
    ]);
    let (harness, root) = open_chat(memory(), &setup).await;
    harness.resume().unwrap();
    let settled = root
        .submit(SubmissionDraft::input("go"), ctx())
        .await
        .unwrap()
        .wait(ctx())
        .await
        .unwrap();
    assert_eq!(settled.status, SubmissionStatus::Done);
    assert_eq!(setup.faux.calls(), 1);
    assert_eq!(setup.faux.pending(), 1);
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn a_tool_calls_another_tool_as_a_nested_call() {
    let setup = setup();
    let inner = ToolRegistration::new(
        "inner",
        "inner",
        json!({"type": "object", "properties": {}}),
        |_, _, _| async { Ok(ToolExecutionResult::text("inner text")) },
    );
    let outer = ToolRegistration::new(
        "outer",
        "outer",
        json!({"type": "object", "properties": {}}),
        |_, api, ctx| async move {
            let nested = api
                .execute_tool(
                    "inner",
                    Default::default(),
                    &ctx,
                    ExecuteToolOptions::default(),
                )
                .await?;
            assert!(!nested.is_error, "{:?}", nested.diagnostics);
            Ok(ToolExecutionResult::text(format!(
                "outer saw {}",
                nested.structured_output.unwrap()
            )))
        },
    );
    install(
        &setup.registry,
        Extension::new("tools").with_tool(inner).with_tool(outer),
    );
    setup.faux.respond([
        assistant_calls("calling", &[("c1", "outer", json!({}))]),
        assistant("done"),
    ]);
    let (harness, root) = open_chat(memory(), &setup).await;
    harness.resume().unwrap();
    let settled = root
        .submit(SubmissionDraft::input("go"), ctx())
        .await
        .unwrap()
        .wait(ctx())
        .await
        .unwrap();
    assert_eq!(settled.status, SubmissionStatus::Done);
    let entries = all_entries(&root).await;
    let result = entries
        .iter()
        .find(|entry| entry.kind == "pi.tool-result")
        .unwrap();
    assert_eq!(
        text_of(&result.model.as_ref().unwrap()[0]),
        "outer saw \"inner text\""
    );
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn sequential_rounds_run_calls_in_order() {
    let setup = setup();
    setup.settings.lock().tool_execution = Some(pi_durable::harness::ToolExecutionMode::Sequential);
    let order = std::sync::Arc::new(parking_lot::Mutex::new(Vec::<String>::new()));
    let make = |name: &'static str| {
        let order = order.clone();
        ToolRegistration::new(
            name,
            name,
            json!({"type": "object", "properties": {}}),
            move |_, _, _| {
                let order = order.clone();
                async move {
                    order.lock().push(name.to_owned());
                    Ok(ToolExecutionResult::text(name))
                }
            },
        )
    };
    install(
        &setup.registry,
        Extension::new("tools")
            .with_tool(make("a"))
            .with_tool(make("b")),
    );
    setup.faux.respond([
        assistant_calls("calling", &[("c1", "a", json!({})), ("c2", "b", json!({}))]),
        assistant("done"),
    ]);
    let (harness, root) = open_chat(memory(), &setup).await;
    harness.resume().unwrap();
    root.submit(SubmissionDraft::input("go"), ctx())
        .await
        .unwrap()
        .wait(ctx())
        .await
        .unwrap();
    assert_eq!(*order.lock(), ["a", "b"]);
    let described: Vec<String> = setup.faux.requests()[1].iter().map(describe).collect();
    assert_eq!(
        &described[described.len() - 2..],
        ["result:c1:a", "result:c2:b"]
    );
    harness.close(ctx()).await.unwrap();
}
