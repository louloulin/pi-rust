//! Port of selected cases of `test/harness-generation.test.ts` hooks, `test/harness-structured-output.test.ts`,
//! `test/harness-conversations.test.ts` and `test/harness-context.test.ts`.

mod harness_support;

use async_trait::async_trait;
use harness_support::*;
use pi_chord::context::Context;
use pi_durable::harness::tool::ExecuteToolOptions;
use pi_durable::harness::{
    generation_hook, ConversationCreateOptions, Extension, GenerationHooks, HookApi,
    SubmissionDraft, ToolExecutionResult, ToolRegistration, UserInput,
};
use pi_durable::types::{ConversationOwnership, SubmissionStatus};
use pi_durable::Result;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicUsize, Ordering};

struct Continue {
    left: AtomicUsize,
}

#[async_trait]
impl GenerationHooks for Continue {
    async fn on_yield(
        &self,
        _answer: &Value,
        _api: &HookApi,
        _context: &Context,
    ) -> Result<Option<UserInput>> {
        if self
            .left
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            .is_ok()
        {
            Ok(Some(json!("keep going")))
        } else {
            Ok(None)
        }
    }
}

#[tokio::test]
async fn on_yield_continues_the_run_with_a_user_message() {
    let setup = setup();
    install(
        &setup.registry,
        Extension::new("loop").with_hook(generation_hook(Continue {
            left: AtomicUsize::new(1),
        })),
    );
    setup
        .faux
        .respond([assistant("first"), assistant("second")]);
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
    assert_eq!(
        kinds(&entries),
        ["pi.user", "pi.assistant", "pi.user", "pi.assistant"]
    );
    assert_eq!(settled.answer, Some(entries[3].id));
    let described: Vec<String> = setup.faux.requests()[1].iter().map(describe).collect();
    assert_eq!(described, ["user:go", "assistant:first", "user:keep going"]);
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn a_schema_tool_returns_structured_output_to_nested_callers() {
    let setup = setup();
    let mut inner = ToolRegistration::new(
        "inner",
        "inner",
        json!({"type": "object", "properties": {}}),
        |_, _, _| async {
            Ok(ToolExecutionResult {
                structured_output: Some(json!({"n": 7})),
                ..ToolExecutionResult::text("text")
            })
        },
    );
    inner.structured_output_schema =
        Some(json!({"type": "object", "properties": {"n": {"type": "number"}}, "required": ["n"]}));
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
            Ok(ToolExecutionResult::text(format!(
                "n={}",
                nested.structured_output.unwrap()["n"]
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
    assert_eq!(text_of(&result.model.as_ref().unwrap()[0]), "n=7");
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn a_structured_output_that_breaks_the_schema_is_an_error_for_nested_callers() {
    let setup = setup();
    let mut inner = ToolRegistration::new(
        "inner",
        "inner",
        json!({"type": "object", "properties": {}}),
        |_, _, _| async {
            Ok(ToolExecutionResult {
                structured_output: Some(json!({"n": "seven"})),
                ..ToolExecutionResult::text("text")
            })
        },
    );
    inner.structured_output_schema =
        Some(json!({"type": "object", "properties": {"n": {"type": "number"}}, "required": ["n"]}));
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
            assert!(nested.is_error);
            assert!(nested.structured_output.is_none());
            Ok(ToolExecutionResult::text(
                nested.diagnostics[0].code.clone().unwrap_or_default(),
            ))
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
        text_of(&result.model.as_ref().unwrap()[0]),
        "invalid_structured_output"
    );
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn reset_starts_a_new_context_with_the_handoff_text() {
    let setup = setup();
    setup.faux.respond([assistant("one"), assistant("two")]);
    let (harness, root) = open_chat(memory(), &setup).await;
    harness.resume().unwrap();
    root.submit(SubmissionDraft::input("first"), ctx())
        .await
        .unwrap()
        .wait(ctx())
        .await
        .unwrap();
    root.reset(Some("carry on from here".into()), ctx())
        .await
        .unwrap();
    root.wait_for_idle(ctx()).await.unwrap();
    root.submit(SubmissionDraft::input("second"), ctx())
        .await
        .unwrap()
        .wait(ctx())
        .await
        .unwrap();
    let described: Vec<String> = setup.faux.requests()[1].iter().map(describe).collect();
    // The head marker is followed by one complete system baseline, even without sections or tools.
    assert_eq!(
        described,
        ["system:", "user:carry on from here", "user:second"]
    );
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn a_fork_inherits_history_up_to_its_entry() {
    let setup = setup();
    setup
        .faux
        .respond([assistant("one"), assistant("two"), assistant("forked")]);
    let (harness, root) = open_chat(memory(), &setup).await;
    harness.resume().unwrap();
    let first = root
        .submit(SubmissionDraft::input("first"), ctx())
        .await
        .unwrap()
        .wait(ctx())
        .await
        .unwrap();
    root.submit(SubmissionDraft::input("second"), ctx())
        .await
        .unwrap()
        .wait(ctx())
        .await
        .unwrap();
    let fork = root
        .fork(
            first.answer.unwrap(),
            ConversationCreateOptions::new(ConversationOwnership::Ownerless),
            ctx(),
        )
        .await
        .unwrap();
    fork.submit(SubmissionDraft::input("third"), ctx())
        .await
        .unwrap()
        .wait(ctx())
        .await
        .unwrap();
    // The fork's agent was copied at the fork entry, so it uses the same model and sees only the first exchange.
    let described: Vec<String> = setup.faux.requests()[2].iter().map(describe).collect();
    assert_eq!(described, ["user:first", "assistant:one", "user:third"]);
    harness.close(ctx()).await.unwrap();
}
