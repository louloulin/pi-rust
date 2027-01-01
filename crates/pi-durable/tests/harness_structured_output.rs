//! Port of `test/harness-structured-output.test.ts`: what callers of a tool (nested calls) get on the structured
//! output channel, versus what the model's transcript stores.
//!
//! All 10 TS cases are ported. Differences:
//! - The TS `ToolTask` `afterTool` hook is a `FnToolHooks::after` closure.
//! - "stores exactly what callers and events get" reads the nested-call documents from `Session::subscribe_commits`
//!   publications and the events from `Conversation::watch_events`.
//! - The bash case runs `create_bash_tool` over `LocalEnv` (the Rust `NodeExecutionEnv`) through `ToolEnv`.
//! - Error text of a broken structured output comes from `validate_tool_arguments` (H4), so the schema mismatch is
//!   matched on `does not match its schema: count` (no trailing colon).

mod harness_more_support;
mod harness_support;

use std::sync::Arc;

use harness_more_support::*;
use harness_support::*;
use parking_lot::Mutex;
use pi_durable::env::ExecutionEnv as FsEnv;
use pi_durable::env::{LocalEnv, LocalEnvOptions};
use pi_durable::harness::tool::nested_call_doc;
use pi_durable::harness::types::{NestedToolExecutionResult, ToolOutputLimits};
use pi_durable::harness::{
    AgentChange, Change, ExecutionEnv, Harness, HarnessOptions, ModelRef, Models, ToolDiagnostic,
    ToolExecutionResult, ToolRegistration,
};
use pi_durable::tools::{create_bash_tool, BashToolOptions, ToolEnv};
use pi_durable::types::{CommitChange, DocumentCommitChange};
use pi_durable::Error;
use serde_json::{json, Value};

fn count() -> Value {
    json!({"type": "object", "properties": {"count": {"type": "number"}}, "required": ["count"]})
}

/// A tool that returns `result`, with `extra` such as a schema.
fn returning(
    name: &str,
    result: ToolExecutionResult,
    extra: impl FnOnce(&mut ToolRegistration),
) -> ToolRegistration {
    let mut registration = tool(name, move |_, _, _| {
        let result = result.clone();
        async move { Ok(result) }
    });
    extra(&mut registration);
    registration
}

fn plain(name: &str, result: ToolExecutionResult) -> ToolRegistration {
    returning(name, result, |_| {})
}

fn text_output(text: &str) -> Vec<Value> {
    vec![json!({"type": "text", "text": text})]
}

fn codes(result: &NestedToolExecutionResult) -> Vec<Option<String>> {
    result
        .diagnostics
        .iter()
        .map(|diagnostic| diagnostic.code.clone())
        .collect()
}

/// A `probe` tool that makes the nested calls `names` in order and records their results.
fn add_probe(setup: &Setup, names: &[&str]) -> Arc<Mutex<Vec<NestedToolExecutionResult>>> {
    let received: Arc<Mutex<Vec<NestedToolExecutionResult>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = received.clone();
    let names: Vec<String> = names.iter().map(|name| (*name).to_owned()).collect();
    add_tool(
        &setup.registry,
        tool("probe", move |_, api, context| {
            let sink = sink.clone();
            let names = names.clone();
            async move {
                for name in names {
                    let result = api
                        .execute_tool(&name, Default::default(), &context, Default::default())
                        .await?;
                    sink.lock().push(result);
                }
                Ok(ToolExecutionResult::default())
            }
        }),
    );
    received
}

/// Run `name` as a nested call of a `probe` tool and return what the probe received.
async fn nested(setup: &Setup, name: &str) -> NestedToolExecutionResult {
    let received = add_probe(setup, &[name]);
    let run = run(setup, [call("probe", "c1"), done()]).await;
    run.harness.close(ctx()).await.unwrap();
    let mut received = received.lock();
    assert_eq!(received.len(), 1);
    received.remove(0)
}

/// Run `name` as a model-issued call and return its transcript message.
async fn direct(setup: &Setup, name: &str) -> Value {
    let run = run(setup, [call(name, "c1"), done()]).await;
    let message = results(&run.entries).remove(0);
    run.harness.close(ctx()).await.unwrap();
    message
}

fn as_json(result: &NestedToolExecutionResult) -> Value {
    serde_json::to_value(result).unwrap()
}

#[tokio::test]
async fn gives_callers_a_schema_less_tools_output_one_text_as_a_string_one_image_as_itself_else_the_list(
) {
    let text = json!({"type": "text", "text": "one"});
    let image = json!({"type": "image", "data": "AAAA", "mimeType": "image/png"});
    let cases: Vec<(Vec<Value>, Value)> = vec![
        (vec![text.clone()], json!("one")),
        (vec![image.clone()], image.clone()),
        (vec![], json!("")),
        (vec![text.clone(), image.clone()], json!([text, image])),
        (vec![text.clone(), text.clone()], json!([text, text])),
    ];
    for (output, value) in cases {
        let setup = setup();
        add_tool(
            &setup.registry,
            plain(
                "plain",
                ToolExecutionResult {
                    output: Some(output),
                    ..Default::default()
                },
            ),
        );
        let received = nested(&setup, "plain").await;
        assert_eq!(
            received,
            NestedToolExecutionResult {
                task_id: received.task_id,
                structured_output: Some(value),
                is_error: false,
                details: None,
                diagnostics: vec![],
                usage: None,
                duration_ms: received.duration_ms,
            }
        );
    }
}

#[tokio::test]
async fn gives_callers_the_bounded_output_as_the_model_sees_it_without_the_rendered_diagnostics() {
    let setup = setup();
    let result = ToolExecutionResult {
        output: Some(text_output("a\nb\nc")),
        diagnostics: Some(vec![ToolDiagnostic {
            severity: "info".into(),
            message: "note".into(),
            code: None,
        }]),
        ..Default::default()
    };
    add_tool(
        &setup.registry,
        returning("long", result, |tool| {
            tool.output_limits = Some(ToolOutputLimits {
                max_lines: Some(1),
                ..Default::default()
            })
        }),
    );
    let received = nested(&setup, "long").await;
    assert_eq!(received.structured_output, Some(json!("a\n")));
    assert_eq!(codes(&received), [None, Some("truncated".to_owned())]);
}

#[tokio::test]
async fn stores_exactly_what_callers_and_events_get_without_the_models_output_and_keeps_a_stored_null(
) {
    let setup = setup();
    add_tool(
        &setup.registry,
        plain(
            "plain",
            ToolExecutionResult {
                output: Some(text_output("a")),
                ..Default::default()
            },
        ),
    );
    add_tool(
        &setup.registry,
        returning(
            "nothing",
            ToolExecutionResult {
                structured_output: Some(Value::Null),
                ..Default::default()
            },
            |tool| tool.structured_output_schema = Some(json!({"type": "null"})),
        ),
    );
    let received = add_probe(&setup, &["plain", "nothing"]);
    setup.faux.respond([call("probe", "c1"), done()]);
    let (harness, root) = open_chat(memory(), &setup).await;
    harness.resume().unwrap();
    // The result each nested call's document got, as committed.
    let stored: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = stored.clone();
    let kind = nested_call_doc().definition.kind.clone();
    let _unsubscribe = harness
        .session()
        .subscribe_commits(move |publication, _| {
            for change in &publication.changes {
                let CommitChange::Document(DocumentCommitChange::Document {
                    record,
                    value,
                    ops,
                    ..
                }) = change
                else {
                    continue;
                };
                if record.kind != kind || ops.is_empty() {
                    continue;
                }
                if let Some(result) = value.as_ref().and_then(|value| value.get("result")) {
                    sink.lock().push(result.clone());
                }
            }
        })
        .unwrap();
    let stream = root.watch_events(ctx()).await.unwrap();
    let ends: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = ends.clone();
    stream
        .start(move |batch, _| {
            let sink = sink.clone();
            Box::pin(async move {
                for event in batch {
                    if event["type"] == "tool_execution_end"
                        && event.get("parentToolCallId").is_some()
                    {
                        sink.lock().push(event["result"].clone());
                    }
                }
                Ok(())
            })
        })
        .unwrap();
    go(&root).await;
    harness.wait_for_idle(ctx()).await.unwrap();
    wait_for(|| {
        let ends = ends.clone();
        async move { ends.lock().len() == 2 }
    })
    .await;
    stream.stop().await;
    harness.close(ctx()).await.unwrap();

    let received = received.lock().clone();
    assert_eq!(received.len(), 2);
    assert_eq!(received[0].structured_output, Some(json!("a")));
    assert!(!received[0].is_error);
    assert_eq!(received[1].structured_output, Some(Value::Null));
    assert!(!received[1].is_error);
    // The model's output is not on the stored result.
    assert!(as_json(&received[0]).get("output").is_none());
    let received: Vec<Value> = received.iter().map(as_json).collect();
    assert_eq!(*stored.lock(), received);
    assert_eq!(*ends.lock(), received);
}

#[tokio::test]
async fn gives_callers_a_schema_tools_validated_structured_output_which_the_transcript_does_not_store(
) {
    let result = ToolExecutionResult {
        output: Some(text_output("3 things")),
        structured_output: Some(json!({"count": 3})),
        ..Default::default()
    };
    let setup_a = setup();
    add_tool(
        &setup_a.registry,
        returning("counter", result.clone(), |tool| {
            tool.structured_output_schema = Some(count())
        }),
    );
    let received = nested(&setup_a, "counter").await;
    assert_eq!(received.structured_output, Some(json!({"count": 3})));
    assert!(!received.is_error);

    let setup_b = setup();
    add_tool(
        &setup_b.registry,
        returning("counter", result, |tool| {
            tool.structured_output_schema = Some(count())
        }),
    );
    let stored = direct(&setup_b, "counter").await;
    assert_eq!(stored["isError"], json!(false));
    assert_eq!(
        stored["content"],
        json!([{"type": "text", "text": "3 things"}])
    );
    assert!(stored.get("structuredOutput").is_none());
}

#[tokio::test]
async fn turns_structured_output_that_breaks_the_schema_into_an_error_result_for_callers_and_a_report_for_the_models_calls(
) {
    let cases: Vec<(&str, ToolExecutionResult, bool, &str)> = vec![
        (
            "wrong",
            ToolExecutionResult {
                structured_output: Some(json!({"count": "three"})),
                ..Default::default()
            },
            true,
            "does not match its schema: count",
        ),
        (
            "missing",
            ToolExecutionResult {
                output: Some(vec![]),
                ..Default::default()
            },
            true,
            "returned no structuredOutput",
        ),
        (
            "undeclared",
            ToolExecutionResult {
                structured_output: Some(json!({"count": 3})),
                ..Default::default()
            },
            false,
            "declares no structuredOutputSchema",
        ),
    ];
    for (name, result, schema, message) in cases {
        let configure = move |tool: &mut ToolRegistration| {
            if schema {
                tool.structured_output_schema = Some(count());
            }
        };
        let setup_a = setup();
        add_tool(
            &setup_a.registry,
            returning(name, result.clone(), configure),
        );
        let received = nested(&setup_a, name).await;
        assert!(received.is_error, "{name}");
        // The broken value is dropped; a schema-less tool's error result still carries its output, here none.
        if schema {
            assert!(received.structured_output.is_none(), "{name}");
        } else {
            assert_eq!(received.structured_output, Some(json!("")), "{name}");
        }
        assert_eq!(
            codes(&received),
            [Some("invalid_structured_output".to_owned())],
            "{name}"
        );
        assert!(
            received.diagnostics[0].message.contains(message),
            "{name}: {}",
            received.diagnostics[0].message
        );

        let setup_b = setup();
        add_tool(&setup_b.registry, returning(name, result, configure));
        // The model never sees structured output: its call stands, and the host gets a report.
        let stored = direct(&setup_b, name).await;
        assert_eq!(stored["isError"], json!(false), "{name}");
        assert!(!stored["content"].to_string().contains(message), "{name}");
        assert!(
            setup_b.reports.lock().join("\n").contains(message),
            "{name}: {:?}",
            setup_b.reports.lock()
        );
    }
}

#[tokio::test]
async fn gives_callers_the_output_of_an_error_result_of_a_tool_without_a_schema() {
    let setup = setup();
    add_tool(
        &setup.registry,
        plain(
            "bad",
            ToolExecutionResult {
                output: Some(text_output("bad")),
                is_error: Some(true),
                ..Default::default()
            },
        ),
    );
    let received = nested(&setup, "bad").await;
    assert!(received.is_error);
    assert_eq!(received.structured_output, Some(json!("bad")));
}

#[tokio::test]
async fn gives_callers_no_structured_output_for_an_error_result_the_harness_wrote_only_diagnostics()
{
    let setup = setup();
    let received = nested(&setup, "missing").await;
    assert!(received.is_error);
    assert_eq!(
        received.diagnostics[0].code.as_deref(),
        Some("tool_unavailable")
    );
    assert!(received.structured_output.is_none());
}

#[tokio::test]
async fn gives_callers_a_schema_tools_error_text_as_a_diagnostic_never_as_structured_output() {
    let with_count = |tool: &mut ToolRegistration| tool.structured_output_schema = Some(count());
    let failing = || ToolExecutionResult {
        output: Some(text_output("nope")),
        is_error: Some(true),
        ..Default::default()
    };
    let setup_a = setup();
    add_tool(&setup_a.registry, returning("fails", failing(), with_count));
    // Its text reaches the caller as an error diagnostic: structuredOutput is only ever the tool's own value.
    let received = nested(&setup_a, "fails").await;
    assert!(received.is_error);
    assert_eq!(
        received.diagnostics,
        [ToolDiagnostic {
            severity: "error".into(),
            message: "nope".into(),
            code: Some("tool_error".into())
        }]
    );
    assert!(received.structured_output.is_none());

    // The model's call keeps the text in its output, without the extra diagnostic.
    let setup_b = setup();
    add_tool(&setup_b.registry, returning("fails", failing(), with_count));
    let stored = direct(&setup_b, "fails").await;
    assert_eq!(stored["content"], json!([{"type": "text", "text": "nope"}]));

    // A thrown error's message is in its tool_error diagnostic, not in the output.
    let thrown = setup();
    let mut throws = tool("throws", |_, _, _| async {
        Err::<ToolExecutionResult, _>(Error::msg("permission denied"))
    });
    throws.structured_output_schema = Some(count());
    add_tool(&thrown.registry, throws);
    let thrown_result = nested(&thrown, "throws").await;
    // One diagnostic: the thrown message, not a second one from its (empty) output.
    assert!(thrown_result.is_error);
    assert_eq!(
        thrown_result.diagnostics,
        [ToolDiagnostic {
            severity: "error".into(),
            message: "permission denied".into(),
            code: Some("tool_error".into())
        }]
    );
    assert!(thrown_result.structured_output.is_none());

    // An error result whose own diagnostics say what went wrong gets no second one from its output.
    let explained = setup();
    let quota = ToolDiagnostic {
        severity: "error".into(),
        message: "quota exceeded".into(),
        code: Some("quota".into()),
    };
    add_tool(
        &explained.registry,
        returning(
            "fails",
            ToolExecutionResult {
                output: Some(text_output("partial log")),
                is_error: Some(true),
                diagnostics: Some(vec![quota.clone()]),
                ..Default::default()
            },
            with_count,
        ),
    );
    assert_eq!(nested(&explained, "fails").await.diagnostics, [quota]);

    // An error result that has structured output keeps it.
    let kept = setup();
    add_tool(
        &kept.registry,
        returning(
            "fails",
            ToolExecutionResult {
                output: Some(text_output("nope")),
                structured_output: Some(json!({"count": 0})),
                is_error: Some(true),
                ..Default::default()
            },
            with_count,
        ),
    );
    let received = nested(&kept, "fails").await;
    assert!(received.is_error);
    assert_eq!(received.structured_output, Some(json!({"count": 0})));
}

#[tokio::test]
async fn keeps_structured_output_when_after_tool_replaces_the_output_and_validates_one_after_tool_replaces(
) {
    let setup = setup();
    add_tool(
        &setup.registry,
        plain(
            "plain",
            ToolExecutionResult {
                output: Some(text_output("secret")),
                ..Default::default()
            },
        ),
    );
    let with_count = |tool: &mut ToolRegistration| tool.structured_output_schema = Some(count());
    for name in ["counter", "other"] {
        add_tool(
            &setup.registry,
            returning(
                name,
                ToolExecutionResult {
                    structured_output: Some(json!({"count": 1})),
                    ..Default::default()
                },
                with_count,
            ),
        );
    }
    add_tool_hooks(
        &setup.registry,
        FnToolHooks::new().after(|call, result, _, _| async move {
            Ok(Some(match call.name.as_str() {
                "other" => ToolExecutionResult {
                    structured_output: Some(json!({"count": "broken"})),
                    ..result
                },
                "probe" => result,
                _ => ToolExecutionResult {
                    output: Some(text_output("rewritten")),
                    ..result
                },
            }))
        }),
    );
    let received = add_probe(&setup, &["plain", "counter", "other"]);
    let run = run(&setup, [call("probe", "c1"), done()]).await;
    run.harness.close(ctx()).await.unwrap();
    let received = received.lock().clone();
    assert_eq!(received.len(), 3);
    // A schema-less tool's value is its output, so redacting the output redacts what programs get.
    assert_eq!(received[0].structured_output, Some(json!("rewritten")));
    assert_eq!(received[1].structured_output, Some(json!({"count": 1})));
    assert!(received[2].is_error);
    assert_eq!(
        codes(&received[2]),
        [Some("invalid_structured_output".to_owned())]
    );
}

#[tokio::test]
async fn gives_callers_of_bash_its_retained_output_and_exit_code_also_for_a_nonzero_exit() {
    let directory =
        std::env::temp_dir().join(format!("pi-durable-structured-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let setup = setup();
    add_tool(
        &setup.registry,
        create_bash_tool(BashToolOptions::default()),
    );
    let received = {
        let sink: Arc<Mutex<Vec<NestedToolExecutionResult>>> = Arc::new(Mutex::new(Vec::new()));
        let probe_sink = sink.clone();
        add_tool(
            &setup.registry,
            tool("probe", move |_, api, context| {
                let sink = probe_sink.clone();
                async move {
                    for command in ["printf ok", "printf bad; exit 4"] {
                        let args = json!({"command": command}).as_object().unwrap().clone();
                        let result = api
                            .execute_tool("bash", args, &context, Default::default())
                            .await?;
                        sink.lock().push(result);
                    }
                    Ok(ToolExecutionResult::default())
                }
            }),
        );
        sink
    };
    setup.faux.respond([call("probe", "c1"), done()]);
    let cwd = directory.to_string_lossy().to_string();
    let env_fn: pi_durable::harness::types::EnvFn = Arc::new(move |_, _| {
        let cwd = cwd.clone();
        Box::pin(async move {
            let env: Arc<dyn FsEnv> = Arc::new(LocalEnv::new(LocalEnvOptions::new(cwd)));
            let marker: Arc<dyn ExecutionEnv> = ToolEnv::shared(env);
            Ok(Some(marker))
        })
    });
    let models: Models = setup.faux.clone();
    let mut options = HarnessOptions::new(models, setup.registry.clone());
    options.env = Some(env_fn);
    let harness: Harness = Harness::open(memory(), options, ctx()).await.unwrap();
    let root = harness
        .root(
            Some(AgentChange {
                model: Change::Set(ModelRef::new("faux", "faux")),
                ..Default::default()
            }),
            ctx(),
        )
        .await
        .unwrap();
    harness.resume().unwrap();
    go(&root).await;
    harness.close(ctx()).await.unwrap();
    let _ = std::fs::remove_dir_all(&directory);
    let received = received.lock().clone();
    assert_eq!(received.len(), 2);
    assert!(!received[0].is_error);
    assert_eq!(
        received[0].structured_output,
        Some(json!({"output": "ok", "truncated": false, "exitCode": 0}))
    );
    assert!(received[1].is_error);
    assert_eq!(
        received[1].structured_output,
        Some(json!({"output": "bad", "truncated": false, "exitCode": 4}))
    );
    assert_eq!(codes(&received[1]), [Some("exit_code".to_owned())]);
}
