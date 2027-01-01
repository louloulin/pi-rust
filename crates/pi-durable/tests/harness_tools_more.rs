//! Port of the cases of `test/harness-tools.test.ts` that `harness_tools.rs` does not cover.
//!
//! Skipped, with the reason:
//! - "validates arguments before and after beforeTool": message text is not compared (H4).
//! - "runs a nested call whose repaired arguments set an optional property to undefined" and "drops control keys set to
//!   undefined" (`undefined` keys are JS only); the second keeps its `addTools` filter part.
//! - the whole "coding tools" group (`createBashTool`/`createReadTool`/`createEditTool` over `NodeExecutionEnv`): the
//!   tools layer is ported separately in `src/tools`, and the Rust `ExecutionEnv` is a marker without a shell.
//! - "rejects invocation-bound waits and stops watches when the tool's invocation ends": the `watchDoc` half has no
//!   `ToolExecutionApi` counterpart; the wait half is kept.
//! - "observes responses that arrive by polling a deferred request": deferred responses are in `harness_deferred.rs`.
//! - "keeps durable hook decisions in task memos" uses `HookApi::memo_or_set` (the TS `memo()` is first-writer-wins).
//! - Stream-pacing of the faux provider is replaced by gated or immediate scripted steps.

mod harness_more_support;
mod harness_support;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use futures::FutureExt;
use harness_more_support::*;
use harness_support::*;
use parking_lot::Mutex;
use pi_durable::harness::agent::{agent_doc, configure};
use pi_durable::harness::output::{Chunk, OutputSkip, Retain};
use pi_durable::harness::task::NextTaskState;
use pi_durable::harness::types::ToolOutputLimits;
use pi_durable::harness::{
    define_task, generation_hook, section, AgentChange, AgentState, Change,
    ConversationCreateOptions, EnvTarget, ExecutionEnv, Extension, Harness, HarnessOptions,
    ModelRef, Models, NameSelection, NamesChange, SubmissionDraft, ToolControl, ToolDiagnostic,
    ToolExecutionMode, ToolExecutionResult,
};
use pi_durable::types::{
    ConversationOwnership, EntryDraft, SubmissionStatus, TaskOptions, TaskOutcome, TaskOwnership,
    TaskState,
};
use pi_durable::{Error, Result};
use serde_json::{json, Value};
use tokio::sync::Notify;

fn text_arg(args: &serde_json::Map<String, Value>) -> String {
    args.get("text")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned()
}

fn diag(severity: &str, message: &str) -> ToolDiagnostic {
    ToolDiagnostic {
        severity: severity.into(),
        message: message.into(),
        code: None,
    }
}

fn diagnostic_codes(entries: &[pi_durable::types::EntryRecord]) -> Vec<Option<String>> {
    let entry = entries
        .iter()
        .find(|entry| entry.kind == "pi.tool-result")
        .expect("tool result entry");
    entry.data.as_ref().unwrap()["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .map(|diagnostic| diagnostic["code"].as_str().map(str::to_owned))
        .collect()
}

fn unavailable(name: &str) -> String {
    format!("<harness>\n[error] Tool {name} is not available\n</harness>")
}

fn tools_change(names: &[&str]) -> AgentChange {
    AgentChange {
        tools: Change::Set(NamesChange::List(
            names.iter().map(|name| (*name).to_owned()).collect(),
        )),
        ..Default::default()
    }
}

// ─── tool round ─────────────────────────────────────────────────────────────

#[tokio::test]
async fn runs_input_tool_call_tool_result_and_answer_and_settles_the_input() {
    let setup = setup();
    add_tool(
        &setup.registry,
        tool("echo", |args, _, _| async move {
            Ok(ToolExecutionResult::text(format!(
                "echo {}",
                text_arg(&args)
            )))
        }),
    );
    let r = run(
        &setup,
        [calls(&[("echo", json!({"text": "hi"}), "c1")]), done()],
    )
    .await;
    assert_eq!(r.status, SubmissionStatus::Done);
    assert_eq!(
        kinds(&r.entries),
        [
            "pi.user",
            "pi.system",
            "pi.assistant",
            "pi.tool-result",
            "pi.assistant"
        ]
    );
    let system = &r.entries[1].model.as_ref().unwrap()[0];
    let added = system["toolsAdded"].as_array().unwrap();
    assert_eq!(added.len(), 1);
    assert_eq!(
        (added[0]["name"].as_str(), added[0]["description"].as_str()),
        (Some("echo"), Some("The echo tool"))
    );
    assert!(added[0]["parameters"].is_object());
    let all = results(&r.entries);
    assert_eq!(
        (
            all[0]["toolCallId"].as_str(),
            all[0]["toolName"].as_str(),
            all[0]["isError"].as_bool()
        ),
        (Some("c1"), Some("echo"), Some(false))
    );
    assert_eq!(result_text(&all[0]), "echo hi");
    assert_eq!(r.entries[3].data, Some(json!({"diagnostics": []})));
    assert!(r.entries[3].by_task_id.is_some());
    assert_eq!(setup.faux.calls(), 2);
    assert_eq!(live(&r.harness, &r.root).await, Default::default());
    r.harness.close(ctx()).await.unwrap();
}

// #10395
#[tokio::test]
async fn gives_tools_and_hooks_the_harness_models() {
    let setup = setup();
    let seen: Arc<Mutex<Vec<Models>>> = Arc::new(Mutex::new(Vec::new()));
    {
        let seen = seen.clone();
        add_tool(
            &setup.registry,
            tool("echo", move |_, api, _| {
                let seen = seen.clone();
                async move {
                    seen.lock().push(api.models.clone());
                    Ok(ToolExecutionResult::default())
                }
            }),
        );
    }
    {
        let seen = seen.clone();
        add_tool_hooks(
            &setup.registry,
            FnToolHooks::new().before(move |_, api, _| {
                let seen = seen.clone();
                async move {
                    seen.lock().push(api.models.clone());
                    Ok(None)
                }
            }),
        );
    }
    let r = run(&setup, [call("echo", "c1"), done()]).await;
    assert_eq!(r.status, SubmissionStatus::Done);
    let expected: Models = setup.faux.clone();
    let seen = seen.lock();
    assert_eq!(seen.len(), 2);
    assert!(seen
        .iter()
        .all(|models| std::ptr::addr_eq(Arc::as_ptr(models), Arc::as_ptr(&expected))));
    drop(seen);
    r.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn answers_calls_to_tools_the_request_did_not_offer_without_a_task() {
    let setup = setup();
    add_tool(&setup.registry, noop_tool("echo"));
    let r = run(
        &setup,
        [
            calls(&[("ghost", json!({}), "c1"), ("echo", json!({}), "c2")]),
            done(),
        ],
    )
    .await;
    assert_eq!(r.status, SubmissionStatus::Done);
    let all = results(&r.entries);
    assert_eq!(
        (all[0]["toolCallId"].as_str(), all[0]["isError"].as_bool()),
        (Some("c1"), Some(true))
    );
    assert_eq!(result_text(&all[0]), unavailable("ghost"));
    assert_eq!(
        (all[1]["toolCallId"].as_str(), all[1]["isError"].as_bool()),
        (Some("c2"), Some(false))
    );
    let ghost = r
        .entries
        .iter()
        .find(|entry| entry.kind == "pi.tool-result")
        .unwrap();
    assert_eq!(
        ghost.data,
        Some(
            json!({"diagnostics": [{"severity": "error", "code": "tool_unavailable", "message": "Tool ghost is not available"}]})
        )
    );
    assert_eq!(tool_tasks(&r.harness).await.len(), 1);
    r.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn answers_a_call_to_a_tool_deactivated_after_preparation_with_tool_unavailable() {
    let setup = setup();
    let ran = Arc::new(AtomicUsize::new(0));
    {
        let ran = ran.clone();
        add_tool(
            &setup.registry,
            tool("echo", move |_, _, _| {
                let ran = ran.clone();
                async move {
                    ran.fetch_add(1, Ordering::SeqCst);
                    Ok(ToolExecutionResult::default())
                }
            }),
        );
    }
    // The request is held while the conversation drops its tools, then answers with a call.
    let release = Arc::new(Notify::new());
    setup
        .faux
        .push(Step::Gated(release.clone(), call("echo", "c1")));
    setup.faux.push(Step::Message(done()));
    let (harness, root) = open_chat(memory(), &setup).await;
    harness.resume().unwrap();
    let submission = root
        .submit(SubmissionDraft::input("go"), ctx())
        .await
        .unwrap();
    wait_for(|| async { setup.faux.calls() == 1 }).await;
    root.configure(tools_change(&[]), ctx()).await.unwrap();
    release.notify_one();
    submission.wait(ctx()).await.unwrap();
    assert_eq!(ran.load(Ordering::SeqCst), 0);
    let entries = all_entries(&root).await;
    assert_eq!(result_text(&results(&entries)[0]), unavailable("echo"));
    // The next preparation removes it.
    let systems: Vec<_> = entries
        .iter()
        .filter(|entry| entry.kind == "pi.system")
        .collect();
    assert_eq!(
        systems.last().unwrap().model.as_ref().unwrap()[0]["toolsRemoved"],
        json!([{"name": "echo"}])
    );
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn removes_unregistered_active_tools_from_the_offer_and_adds_them_back_after_reregistration()
{
    let setup = setup();
    let echo = noop_tool("echo");
    add_tool(&setup.registry, echo.clone());
    let first = run(&setup, [done()]).await;
    remove_tool(&setup.registry, "echo");
    setup.faux.respond([call("echo", "c1"), done()]);
    let second = first
        .root
        .submit(SubmissionDraft::input("again"), ctx())
        .await
        .unwrap()
        .wait(ctx())
        .await
        .unwrap();
    assert_eq!(second.status, SubmissionStatus::Done);
    let entries = all_entries(&first.root).await;
    let removal = entries
        .iter()
        .filter(|entry| entry.kind == "pi.system")
        .next_back()
        .unwrap()
        .model
        .as_ref()
        .unwrap()[0]
        .clone();
    assert_eq!(removal["toolsRemoved"], json!([{"name": "echo"}]));
    assert_eq!(results(&entries)[0]["isError"], true);
    // The stored agent is not rewritten; the tool is only not resolved.
    assert!(first.root.agent(ctx()).await.unwrap().tools.is_empty());

    add_tool(&setup.registry, echo);
    setup.faux.respond([done()]);
    first
        .root
        .submit(SubmissionDraft::input("back"), ctx())
        .await
        .unwrap()
        .wait(ctx())
        .await
        .unwrap();
    let entries = all_entries(&first.root).await;
    let addition = entries
        .iter()
        .filter(|entry| entry.kind == "pi.system")
        .next_back()
        .unwrap()
        .model
        .as_ref()
        .unwrap()[0]
        .clone();
    let names: Vec<&str> = addition["toolsAdded"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["echo"]);
    first.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn produces_tool_unavailable_when_the_implementation_is_unregistered_before_its_task_runs() {
    let setup = setup();
    let registry = setup.registry.clone();
    let mut first = tool("first", move |_, _, _| {
        let registry = registry.clone();
        async move {
            remove_tool(&registry, "second");
            Ok(ToolExecutionResult::default())
        }
    });
    first.execution_mode = Some(ToolExecutionMode::Sequential);
    add_tool(&setup.registry, first);
    add_tool(
        &setup.registry,
        tool("second", |_, _, _| async {
            Ok(ToolExecutionResult::text("ran"))
        }),
    );
    let r = run(
        &setup,
        [
            calls(&[("first", json!({}), "c1"), ("second", json!({}), "c2")]),
            done(),
        ],
    )
    .await;
    assert_eq!(r.status, SubmissionStatus::Done);
    assert_eq!(result_text(&results(&r.entries)[1]), unavailable("second"));
    r.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn reads_the_execution_mode_when_a_round_starts_and_keeps_it_for_the_round() {
    let setup = setup();
    let events: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let slow = |name: &'static str| {
        let events = events.clone();
        let settings = setup.settings.clone();
        tool(name, move |_, _, _| {
            let events = events.clone();
            let settings = settings.clone();
            async move {
                events.lock().push(format!("start {name}"));
                // Changed after the round started: not seen by this round.
                settings.lock().tool_execution = Some(ToolExecutionMode::Parallel);
                tokio::time::sleep(Duration::from_millis(20)).await;
                events.lock().push(format!("end {name}"));
                Ok(ToolExecutionResult::default())
            }
        })
    };
    add_tool(&setup.registry, slow("a"));
    add_tool(&setup.registry, slow("b"));
    // Changed while the model request runs: the round that follows uses it.
    let settings = setup.settings.clone();
    setup.faux.push(Step::With(Box::new(move |_| {
        settings.lock().tool_execution = Some(ToolExecutionMode::Sequential);
        calls(&[("a", json!({}), "c1"), ("b", json!({}), "c2")])
    })));
    let r = run(&setup, [done()]).await;
    assert_eq!(*events.lock(), ["start a", "end a", "start b", "end b"]);
    r.harness.close(ctx()).await.unwrap();
}

async fn trace(sequential: bool) -> Vec<String> {
    let setup = setup();
    if sequential {
        setup.settings.lock().tool_execution = Some(ToolExecutionMode::Sequential);
    }
    let events: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    for name in ["a", "b"] {
        let events = events.clone();
        add_tool(
            &setup.registry,
            tool(name, move |_, _, _| {
                let events = events.clone();
                async move {
                    events.lock().push(format!("start {name}"));
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    events.lock().push(format!("end {name}"));
                    Ok(ToolExecutionResult::default())
                }
            }),
        );
    }
    let r = run(
        &setup,
        [
            calls(&[("a", json!({}), "c1"), ("b", json!({}), "c2")]),
            done(),
        ],
    )
    .await;
    r.harness.close(ctx()).await.unwrap();
    let events = events.lock().clone();
    events
}

#[tokio::test]
async fn runs_a_round_in_parallel_by_default_and_sequentially_when_configured_or_required_by_a_tool(
) {
    assert_eq!(trace(false).await[..2], ["start a", "start b"]);
    assert_eq!(trace(true).await, ["start a", "end a", "start b", "end b"]);

    let setup = setup();
    let events: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    {
        let events = events.clone();
        let mut a = tool("a", move |_, _, _| {
            let events = events.clone();
            async move {
                tokio::time::sleep(Duration::from_millis(20)).await;
                events.lock().push("a".into());
                Ok(ToolExecutionResult::default())
            }
        });
        a.execution_mode = Some(ToolExecutionMode::Sequential);
        add_tool(&setup.registry, a);
    }
    {
        let events = events.clone();
        add_tool(
            &setup.registry,
            tool("b", move |_, _, _| {
                let events = events.clone();
                async move {
                    events.lock().push("b".into());
                    Ok(ToolExecutionResult::default())
                }
            }),
        );
    }
    let r = run(
        &setup,
        [
            calls(&[("a", json!({}), "c1"), ("b", json!({}), "c2")]),
            done(),
        ],
    )
    .await;
    let tools = tool_tasks(&r.harness).await;
    // The generation owns both tools and creates the second only after the first ended.
    let generation = tasks_of_kind(&r.harness, "pi.generation").await.remove(0);
    assert_eq!(
        tools.iter().map(|task| task.owner).collect::<Vec<_>>(),
        [Some(generation.id), Some(generation.id)]
    );
    assert_eq!(*events.lock(), ["a", "b"]);
    r.harness.close(ctx()).await.unwrap();
}

// ─── tool results ───────────────────────────────────────────────────────────

#[tokio::test]
async fn uses_retained_output_and_the_last_details_when_the_result_omits_them_with_diagnostics_in_order(
) {
    let setup = setup();
    let mut log = tool("log", |_, api, ctx| async move {
        api.output(Chunk::Text("line 1\n"), None)?;
        api.output(Chunk::Bytes(b"line 2\nline 3\n"), None)?;
        api.diagnostic(diag("info", "from api"))?;
        api.details(json!({"step": 1}), &ctx).await?;
        api.details(json!({"step": 2}), &ctx).await?;
        Ok(ToolExecutionResult {
            diagnostics: Some(vec![diag("warn", "from result")]),
            ..Default::default()
        })
    });
    log.output_limits = Some(ToolOutputLimits {
        max_lines: Some(2),
        ..Default::default()
    });
    add_tool(&setup.registry, log);
    let r = run(&setup, [call("log", "c1"), done()]).await;
    let all = results(&r.entries);
    assert_eq!(all[0]["details"], json!({"step": 2}));
    assert_eq!(
        result_text(&all[0]),
        "line 1\nline 2\n|<harness>\n[info] from api\n[warn] from result\n[warn] Output truncated to its beginning: 1 lines, 7 bytes dropped\n</harness>"
    );
    assert_eq!(
        diagnostic_codes(&r.entries),
        [None, None, Some("truncated".to_owned())]
    );
    r.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn offers_the_tail_window_with_the_configured_pace_not_a_head_window_and_accepts_skipped_output(
) {
    let setup = setup();
    setup.settings.lock().progress.output_interval_ms = Some(250);
    let windows: Arc<Mutex<Vec<Option<(usize, usize, u64, u64)>>>> =
        Arc::new(Mutex::new(Vec::new()));
    {
        let windows = windows.clone();
        let mut tailed = tool("tailed", move |_, api, _| {
            let windows = windows.clone();
            async move {
                windows.lock().push(api.output_window.map(|w| {
                    (
                        w.max_bytes,
                        w.max_lines,
                        w.min_interval_ms,
                        w.bytes_per_second,
                    )
                }));
                api.output(Chunk::Text("dropped\n"), None)?;
                api.output(
                    Chunk::Text("x\ny\n"),
                    Some(OutputSkip {
                        bytes: 8,
                        newlines: 1,
                        ends_with_newline: true,
                    }),
                )?;
                Ok(ToolExecutionResult::default())
            }
        });
        tailed.output_limits = Some(ToolOutputLimits {
            max_lines: Some(1),
            retain: Some(Retain::Tail),
            ..Default::default()
        });
        add_tool(&setup.registry, tailed);
    }
    {
        let windows = windows.clone();
        let mut headed = tool("headed", move |_, api, _| {
            let windows = windows.clone();
            async move {
                windows.lock().push(api.output_window.map(|w| {
                    (
                        w.max_bytes,
                        w.max_lines,
                        w.min_interval_ms,
                        w.bytes_per_second,
                    )
                }));
                Ok(ToolExecutionResult::default())
            }
        });
        headed.output_limits = Some(ToolOutputLimits {
            max_lines: Some(1),
            ..Default::default()
        });
        add_tool(&setup.registry, headed);
    }
    let r = run(
        &setup,
        [
            calls(&[("tailed", json!({}), "c1"), ("headed", json!({}), "c2")]),
            done(),
        ],
    )
    .await;
    let windows = windows.lock().clone();
    assert!(
        windows.contains(&Some((50 * 1024, 1, 250, 100 * 1024))),
        "{windows:?}"
    );
    assert!(windows.contains(&None));
    // 8 bytes written, 8 skipped, then "x\n" dropped by the window: 3 lines, 18 bytes in all.
    let all = results(&r.entries);
    assert_eq!(
        result_text(result_for(&all, "c1")),
        "y\n|<harness>\n[warn] Output truncated to its end: 3 lines, 18 bytes dropped\n</harness>"
    );
    r.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn bounds_explicit_text_content_and_keeps_other_content() {
    let setup = setup();
    let image = json!({"type": "image", "data": "AAAA", "mimeType": "image/png"});
    let mut big = tool("big", {
        let image = image.clone();
        move |_, _, _| {
            let image = image.clone();
            async move {
                Ok(ToolExecutionResult {
                    output: Some(vec![
                        json!({"type": "text", "text": "a\nb\n"}),
                        image,
                        json!({"type": "text", "text": "c\nd\n"}),
                    ]),
                    ..Default::default()
                })
            }
        }
    });
    big.output_limits = Some(ToolOutputLimits {
        max_lines: Some(2),
        retain: Some(Retain::Tail),
        ..Default::default()
    });
    add_tool(&setup.registry, big);
    let r = run(&setup, [call("big", "c1"), done()]).await;
    assert_eq!(
        result_text(&results(&r.entries)[0]),
        "[image]|c\nd\n|<harness>\n[warn] Output truncated to its end: 2 lines, 4 bytes dropped\n</harness>"
    );
    r.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn turns_a_throw_into_a_tool_error_result_with_the_partial_output() {
    let setup = setup();
    add_tool(
        &setup.registry,
        tool("fail", |_, api, _| async move {
            api.output(Chunk::Text("partial\n"), None)?;
            Err(Error::msg("boom"))
        }),
    );
    let r = run(&setup, [call("fail", "c1"), done()]).await;
    assert_eq!(r.status, SubmissionStatus::Done);
    let all = results(&r.entries);
    assert_eq!(all[0]["isError"], true);
    assert_eq!(
        result_text(&all[0]),
        "partial\n|<harness>\n[error] boom\n</harness>"
    );
    r.harness.close(ctx()).await.unwrap();
}

// #10549
#[tokio::test]
async fn records_how_long_execute_took_excluding_hooks_and_nothing_for_calls_that_did_not_run() {
    let setup = setup();
    add_tool(
        &setup.registry,
        tool("slow", |_, _, _| async {
            tokio::time::sleep(Duration::from_millis(30)).await;
            Ok(ToolExecutionResult::default())
        }),
    );
    add_tool(
        &setup.registry,
        tool("thrower", |_, _, _| async {
            tokio::time::sleep(Duration::from_millis(30)).await;
            Err(Error::msg("boom"))
        }),
    );
    add_tool_hooks(
        &setup.registry,
        FnToolHooks::new().before(|call, _, _| async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            if call.id == "blocked" {
                block("no")
            } else {
                Ok(None)
            }
        }),
    );
    let r = run(
        &setup,
        [
            calls(&[
                ("slow", json!({}), "slow"),
                ("thrower", json!({}), "thrower"),
                ("slow", json!({}), "blocked"),
            ]),
            done(),
        ],
    )
    .await;
    let all = results(&r.entries);
    for id in ["slow", "thrower"] {
        let duration = result_for(&all, id)["durationMs"]
            .as_u64()
            .unwrap_or_else(|| panic!("{id} has no durationMs"));
        assert!((25..100).contains(&duration), "{id}: {duration}");
    }
    assert_eq!(result_for(&all, "thrower")["isError"], true);
    assert!(result_for(&all, "blocked").get("durationMs").is_none());
    r.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn validates_arguments_before_and_after_before_tool_and_applies_blocks_and_replacements() {
    let setup = setup();
    let seen: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    {
        let seen = seen.clone();
        add_tool(
            &setup.registry,
            tool("echo", move |args, _, _| {
                let seen = seen.clone();
                async move {
                    seen.lock().push(text_arg(&args));
                    Ok(ToolExecutionResult::default())
                }
            }),
        );
    }
    add_tool_hooks(&setup.registry, FnToolHooks::new().before(|call, _, _| async move {
        match call.id.as_str() {
            "block" => block("not today"),
            "throw" => Err(Error::msg("hook failed")),
            "bad" => Ok(Some(pi_durable::harness::BeforeToolDecision {
                arguments: Some(json!({"text": {"not": "a string"}}).as_object().unwrap().clone()),
                ..Default::default()
            })),
            _ => Ok(Some(pi_durable::harness::BeforeToolDecision {
                arguments: Some(json!({"text": format!("{}!", call.arguments["text"].as_str().unwrap_or(""))}).as_object().unwrap().clone()),
                ..Default::default()
            })),
        }
    }));
    let r = run(
        &setup,
        [
            calls(&[
                ("echo", json!({"text": 1}), "number"),
                ("echo", json!({"text": {"not": "a string"}}), "invalid"),
                ("echo", json!({}), "block"),
                ("echo", json!({}), "throw"),
                ("echo", json!({"text": "x"}), "bad"),
                ("echo", json!({"text": "x"}), "ok"),
            ]),
            done(),
        ],
    )
    .await;
    // Parallel tools append their results in completion order.
    let all = results(&r.entries);
    assert_eq!(
        result_text(result_for(&all, "block")),
        "<harness>\n[error] Tool call blocked: not today\n</harness>"
    );
    assert_eq!(
        result_text(result_for(&all, "throw")),
        "<harness>\n[error] Tool call blocked: hook failed\n</harness>"
    );
    assert_eq!(result_for(&all, "ok")["isError"], false);
    assert_eq!(result_text(result_for(&all, "ok")), "");
    let codes: std::collections::HashMap<String, String> = r
        .entries
        .iter()
        .filter(|entry| entry.kind == "pi.tool-result")
        .map(|entry| {
            (
                entry.model.as_ref().unwrap()[0]["toolCallId"]
                    .as_str()
                    .unwrap()
                    .to_owned(),
                entry.data.as_ref().unwrap()["diagnostics"][0]["code"]
                    .as_str()
                    .unwrap_or("")
                    .to_owned(),
            )
        })
        .collect();
    // The number is coerced to "1" before the first validation, so the hook sees a string and the tool runs.
    assert_eq!(result_for(&all, "number")["isError"], false);
    for id in ["invalid", "bad"] {
        assert_eq!(result_for(&all, id)["isError"], true, "{id}");
        assert_eq!(codes[id], "invalid_arguments", "{id}");
    }
    let mut seen = seen.lock().clone();
    seen.sort();
    assert_eq!(seen, ["1!", "x!"]);
    r.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn repairs_arguments_with_prepare_arguments_before_validation_and_a_throwing_repair_is_invalid(
) {
    let setup = setup();
    let seen: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let mut echo = {
        let seen = seen.clone();
        tool("echo", move |args, _, _| {
            let seen = seen.clone();
            async move {
                seen.lock().push(Value::Object(args));
                Ok(ToolExecutionResult::default())
            }
        })
    };
    echo.prepare_arguments = Some(Arc::new(|args: &Value| match &args["text"] {
        Value::String(text) if text == "throw" => Err("cannot repair".to_owned()),
        Value::Number(number) => Ok(json!({"text": format!("#{number}")})),
        _ => Ok(args.clone()),
    }));
    add_tool(&setup.registry, echo);
    let r = run(
        &setup,
        [
            calls(&[
                ("echo", json!({"text": 7}), "fixed"),
                ("echo", json!({"text": "throw"}), "broken"),
            ]),
            done(),
        ],
    )
    .await;
    let all = results(&r.entries);
    assert_eq!(result_text(result_for(&all, "fixed")), "");
    assert_eq!(
        result_text(result_for(&all, "broken")),
        "<harness>\n[error] cannot repair\n</harness>"
    );
    assert_eq!(*seen.lock(), [json!({"text": "#7"})]);
    // The stored call keeps what the model sent.
    let stored = &r.entries[2].model.as_ref().unwrap()[0]["content"];
    let first = stored
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["type"] == "toolCall")
        .unwrap();
    assert_eq!(first["arguments"], json!({"text": 7}));
    r.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn lets_the_first_before_tool_block_win_and_skips_later_handlers() {
    let setup = setup();
    add_tool(&setup.registry, noop_tool("echo"));
    let asked: Arc<Mutex<Vec<&'static str>>> = Arc::new(Mutex::new(Vec::new()));
    for (name, reason) in [("first", "first says no"), ("second", "second says no")] {
        let asked = asked.clone();
        add_tool_hooks(
            &setup.registry,
            FnToolHooks::new().before(move |_, _, _| {
                let asked = asked.clone();
                async move {
                    asked.lock().push(name);
                    block(reason)
                }
            }),
        );
    }
    let r = run(&setup, [call("echo", "c1"), done()]).await;
    assert_eq!(*asked.lock(), ["first"]);
    assert_eq!(
        result_text(&results(&r.entries)[0]),
        "<harness>\n[error] Tool call blocked: first says no\n</harness>"
    );
    r.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn chains_after_tool_replacements_and_observes_the_round_with_after_tools() {
    let setup = setup();
    add_tool(
        &setup.registry,
        tool("echo", |_, _, _| async {
            Ok(ToolExecutionResult::text("raw"))
        }),
    );
    add_tool_hooks(
        &setup.registry,
        FnToolHooks::new().after(|_, result, _, _| async move {
            Ok(Some(ToolExecutionResult {
                output: Some(vec![json!({"type": "text", "text": "first"})]),
                ..result
            }))
        }),
    );
    add_tool_hooks(
        &setup.registry,
        FnToolHooks::new().after(|_, result, _, _| async move {
            let joined: Vec<String> = result
                .output
                .iter()
                .flatten()
                .map(|item| item["text"].as_str().unwrap_or("").to_owned())
                .collect();
            Ok(Some(ToolExecutionResult {
                details: Some(json!({"replaced": joined.join("|")})),
                ..result
            }))
        }),
    );
    let observed: Arc<Mutex<Vec<(pi_durable::ids::EntryId, Vec<pi_durable::ids::EntryId>)>>> =
        Arc::new(Mutex::new(Vec::new()));
    {
        let observed = observed.clone();
        add_gen_hooks(
            &setup.registry,
            FnGenHooks::new().after_tools(move |assistant, results, _, _| {
                let observed = observed.clone();
                async move {
                    observed.lock().push((assistant, results));
                    Ok(())
                }
            }),
        );
    }
    let r = run(&setup, [call("echo", "c1"), done()]).await;
    let all = results(&r.entries);
    assert_eq!(result_text(&all[0]), "first");
    assert_eq!(all[0]["details"], json!({"replaced": "first"}));
    let result_entry = r
        .entries
        .iter()
        .find(|entry| entry.kind == "pi.tool-result")
        .unwrap();
    assert_eq!(*observed.lock(), [(r.entries[2].id, vec![result_entry.id])]);
    r.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn runs_the_hooks_of_the_selected_extensions_and_a_task_owned_child_copies_its_owners_selection(
) {
    let setup = setup();
    let called_in: Arc<Mutex<Vec<pi_durable::ids::ConversationId>>> =
        Arc::new(Mutex::new(Vec::new()));
    let echo = Extension::new("echo").with_tool(noop_tool("echo"));
    let audit = {
        let called_in = called_in.clone();
        Extension::new("audit").with_hook(pi_durable::harness::tool_hook(
            FnToolHooks::new().before(move |_, api, _| {
                let called_in = called_in.clone();
                async move {
                    called_in.lock().push(api.conversation_id);
                    Ok(None)
                }
            }),
        ))
    };
    install(&setup.registry, echo.clone());
    install(&setup.registry, audit);
    // Audit is installed but not in the default selection.
    setup.settings.lock().extensions = Some(vec![Arc::new(echo)]);
    let first = run(&setup, [done()]).await;
    first
        .root
        .configure(
            AgentChange {
                extensions: Change::Set(NamesChange::Edit {
                    add: Some(vec!["audit".into()]),
                    remove: None,
                }),
                ..Default::default()
            },
            ctx(),
        )
        .await
        .unwrap();
    // An owner task no registered definition takes stays live and pending.
    let owner = define_task(
        "test.owner",
        1,
        |_| Ok(json!({"phase": "never"})),
        |_, _, _| async { Ok(()) },
    )
    .phase("never", |_, _, _| async { Ok(()) })
    .build();
    let root_id = first.root.id;
    let child_id = first
        .harness
        .commit(
            move |tx| async move {
                let mut options = TaskOptions::new(TaskOwnership::Conversation);
                options.conversation_id = Some(root_id);
                let task_id = tx.create_task(&owner, json!({}), options).await?;
                Ok(tx
                    .create_conversation(ConversationOwnership::Task(task_id))
                    .await?
                    .id)
            },
            ctx(),
        )
        .await
        .unwrap();
    let child = first
        .harness
        .conversation(child_id, ctx())
        .await
        .unwrap()
        .unwrap();
    let other = first
        .harness
        .create_conversation(
            {
                let mut options = ConversationCreateOptions::new(ConversationOwnership::Ownerless);
                options.agent = Some(AgentChange {
                    model: Change::Set(ModelRef::new("faux", "faux")),
                    ..Default::default()
                });
                options
            },
            ctx(),
        )
        .await
        .unwrap();
    for conversation in [&first.root, &child, &other] {
        setup.faux.respond([call("echo", "c1"), done()]);
        go(conversation).await;
    }
    assert_eq!(*called_in.lock(), [first.root.id, child.id]);
    first.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn applies_add_tools_and_terminates_only_when_every_result_of_the_round_asks_to() {
    let setup = setup();
    add_tool(
        &setup.registry,
        tool("stop", |_, _, _| async {
            Ok(ToolExecutionResult {
                control: Some(ToolControl {
                    terminate: true,
                    ..Default::default()
                }),
                ..Default::default()
            })
        }),
    );
    add_tool(
        &setup.registry,
        tool("grow", |_, _, _| async {
            Ok(ToolExecutionResult {
                control: Some(ToolControl {
                    add_tools: vec!["extra".into(), "stop".into()],
                    ..Default::default()
                }),
                ..Default::default()
            })
        }),
    );
    add_tool(&setup.registry, noop_tool("extra"));
    setup.faux.respond([call("stop", "c1")]);
    let (harness, root) = open_chat(memory(), &setup).await;
    root.configure(tools_change(&["stop", "grow"]), ctx())
        .await
        .unwrap();
    harness.resume().unwrap();
    let first = go(&root).await;
    assert_eq!(first.status, SubmissionStatus::Done);
    let entries = all_entries(&root).await;
    assert_eq!(entries.last().unwrap().kind, "pi.tool-result");
    let tasks = tasks_in(&harness, &root).await;
    assert!(tasks
        .iter()
        .all(|task| matches!(task.state, TaskState::Terminal { .. })));

    setup.faux.respond([
        calls(&[("stop", json!({}), "c1"), ("grow", json!({}), "c2")]),
        done(),
    ]);
    let second = root
        .submit(SubmissionDraft::input("again"), ctx())
        .await
        .unwrap()
        .wait(ctx())
        .await
        .unwrap();
    assert_eq!(second.status, SubmissionStatus::Done);
    assert_eq!(
        all_entries(&root).await.last().unwrap().kind,
        "pi.assistant"
    );
    // addTools appends to the stored tool array, skipping names it already holds.
    let stored = harness
        .session()
        .snapshot_as::<AgentState>(agent_doc(), root.id, ctx())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        stored.tools,
        Some(NameSelection::List(vec![
            "stop".into(),
            "grow".into(),
            "extra".into()
        ]))
    );
    harness.close(ctx()).await.unwrap();
}

// ─── generation hooks ───────────────────────────────────────────────────────

#[tokio::test]
async fn replaces_request_messages_observes_responses_and_continues_on_yield() {
    let setup = setup();
    add_gen_hooks(
        &setup.registry,
        FnGenHooks::new().before_request(|messages, _, _| async move {
            let mut replaced = messages;
            replaced.push(json!({"role": "user", "content": "injected", "timestamp": 0}));
            Ok(Some(replaced))
        }),
    );
    let responses: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    {
        let responses = responses.clone();
        add_gen_hooks(
            &setup.registry,
            FnGenHooks::new().after_response(move |message, _, _| {
                let responses = responses.clone();
                async move {
                    responses.lock().push(text_of(&message));
                    Ok(())
                }
            }),
        );
    }
    let yields = Arc::new(AtomicUsize::new(0));
    {
        let yields = yields.clone();
        add_gen_hooks(
            &setup.registry,
            FnGenHooks::new().on_yield(move |_, _, _| {
                let yields = yields.clone();
                async move {
                    Ok((yields.fetch_add(1, Ordering::SeqCst) == 0).then(|| json!("keep going")))
                }
            }),
        );
    }
    let r = run(&setup, [assistant("answer 1"), assistant("answer 2")]).await;
    assert_eq!(r.status, SubmissionStatus::Done);
    let requests = setup.faux.requests();
    let first: Vec<String> = requests[0].iter().map(describe).collect();
    assert_eq!(first[first.len() - 2..], ["user:go", "user:injected"]);
    assert_eq!(*responses.lock(), ["answer 1", "answer 2"]);
    assert_eq!(
        kinds(&r.entries),
        ["pi.user", "pi.assistant", "pi.user", "pi.assistant"]
    );
    // The injected message was used for the request only.
    assert!(!r.entries.iter().any(|entry| entry
        .model
        .as_ref()
        .is_some_and(|model| text_of(&model[0]) == "injected")));
    r.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn keeps_the_runs_input_open_across_an_on_yield_continuation_and_answers_it_with_the_final_answer(
) {
    let setup = setup();
    let yields = Arc::new(AtomicUsize::new(0));
    {
        let yields = yields.clone();
        add_gen_hooks(&setup.registry, FnGenHooks::new().on_yield(move |_, _, _| {
            let yields = yields.clone();
            async move { Ok((yields.fetch_add(1, Ordering::SeqCst) == 0).then(|| json!("again"))) }
        }));
    }
    // The second request's hook looks at the run's input, which must still be placed.
    let harness_slot: Arc<Mutex<Option<Harness>>> = Arc::new(Mutex::new(None));
    let observed: Arc<Mutex<Option<(pi_durable::ids::SubmissionId, SubmissionStatus)>>> =
        Arc::new(Mutex::new(None));
    {
        let harness_slot = harness_slot.clone();
        let observed = observed.clone();
        let requests = Arc::new(AtomicUsize::new(0));
        add_gen_hooks(
            &setup.registry,
            FnGenHooks::new().before_request(move |_, api, context| {
                let harness_slot = harness_slot.clone();
                let observed = observed.clone();
                let requests = requests.clone();
                async move {
                    if requests.fetch_add(1, Ordering::SeqCst) == 1 {
                        let harness = harness_slot.lock().clone().unwrap();
                        let live = api
                            .read()
                            .snapshot_as::<pi_durable::harness::live::LiveState>(
                                pi_durable::harness::live::live_doc(),
                                api.conversation_id,
                                &context,
                            )
                            .await?
                            .unwrap_or_default();
                        let input = live.run.unwrap().inputs[0];
                        let status = harness
                            .submission(input, &context)
                            .await?
                            .unwrap()
                            .status(&context)
                            .await?
                            .status;
                        *observed.lock() = Some((input, status));
                    }
                    Ok(None)
                }
            }),
        );
    }
    setup
        .faux
        .respond([assistant("first"), assistant("second")]);
    let (harness, root) = open_chat(memory(), &setup).await;
    *harness_slot.lock() = Some(harness.clone());
    harness.resume().unwrap();
    go(&root).await;
    let (input, status) = observed.lock().take().unwrap();
    assert_eq!(status, SubmissionStatus::Placed);
    let answers: Vec<_> = all_entries(&root)
        .await
        .into_iter()
        .filter(|entry| entry.kind == "pi.assistant")
        .collect();
    let record = harness
        .submission(input, ctx())
        .await
        .unwrap()
        .unwrap()
        .status(ctx())
        .await
        .unwrap();
    assert_eq!(
        (record.status, record.answer),
        (SubmissionStatus::Done, Some(answers[1].id))
    );
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn lets_the_first_on_yield_continuation_win_and_reports_throws_without_stopping_later_handlers(
) {
    let setup = setup();
    let called: Arc<Mutex<Vec<&'static str>>> = Arc::new(Mutex::new(Vec::new()));
    {
        let called = called.clone();
        add_gen_hooks(
            &setup.registry,
            FnGenHooks::new().after_response(move |_, _, _| {
                let called = called.clone();
                async move {
                    called.lock().push("throwing observer");
                    Err(Error::msg("observer failed"))
                }
            }),
        );
    }
    {
        let called = called.clone();
        add_gen_hooks(
            &setup.registry,
            FnGenHooks::new().after_response(move |_, _, _| {
                let called = called.clone();
                async move {
                    called.lock().push("next observer");
                    Ok(())
                }
            }),
        );
    }
    let yields = Arc::new(AtomicUsize::new(0));
    {
        let yields = yields.clone();
        add_gen_hooks(&setup.registry, FnGenHooks::new().on_yield(move |_, _, _| {
            let yields = yields.clone();
            async move { Ok((yields.fetch_add(1, Ordering::SeqCst) == 0).then(|| json!("first"))) }
        }));
    }
    {
        let called = called.clone();
        add_gen_hooks(
            &setup.registry,
            FnGenHooks::new().on_yield(move |_, _, _| {
                let called = called.clone();
                async move {
                    called.lock().push("second onYield");
                    let count = called
                        .lock()
                        .iter()
                        .filter(|name| **name == "second onYield")
                        .count();
                    Ok((count == 1).then(|| json!("second")))
                }
            }),
        );
    }
    let r = run(&setup, [assistant("a"), assistant("b"), assistant("c")]).await;
    // The first continuation skips the second handler; on the next answer the second handler's continuation wins.
    let users: Vec<String> = r
        .entries
        .iter()
        .filter(|entry| entry.kind == "pi.user")
        .map(|entry| text_of(&entry.model.as_ref().unwrap()[0]))
        .collect();
    assert_eq!(users, ["go", "first", "second"]);
    let called = called.lock();
    assert_eq!(
        called
            .iter()
            .filter(|name| **name == "second onYield")
            .count(),
        2
    );
    assert_eq!(
        called
            .iter()
            .filter(|name| **name == "next observer")
            .count(),
        3
    );
    drop(called);
    assert!(setup
        .reports
        .lock()
        .iter()
        .any(|report| report.contains("observer failed")));
    r.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn keeps_durable_hook_decisions_in_task_memos() {
    let setup = setup();
    add_tool(&setup.registry, noop_tool("echo"));
    let asked = Arc::new(AtomicUsize::new(0));
    let decisions: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    {
        let asked = asked.clone();
        let decisions = decisions.clone();
        add_tool_hooks(
            &setup.registry,
            FnToolHooks::new().before(move |_, api, context| {
                let asked = asked.clone();
                let decisions = decisions.clone();
                async move {
                    asked.fetch_add(1, Ordering::SeqCst);
                    let decision = api
                        .memo_or_set("approval:decision", json!("approved"), &context)
                        .await?;
                    let again = api
                        .memo_or_set("approval:decision", json!("denied"), &context)
                        .await?;
                    decisions.lock().extend([decision, again]);
                    Ok(None)
                }
            }),
        );
    }
    let r = run(&setup, [call("echo", "c1"), done()]).await;
    assert_eq!(asked.load(Ordering::SeqCst), 1);
    assert_eq!(*decisions.lock(), [json!("approved"), json!("approved")]);
    r.harness.close(ctx()).await.unwrap();
}

// ─── tool execution api ─────────────────────────────────────────────────────

struct TestEnv {
    cwd: String,
}

impl ExecutionEnv for TestEnv {
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

async fn open_chat_env(
    storage: Arc<pi_durable::storage::MemoryStorage>,
    setup: &Setup,
    env: pi_durable::harness::types::EnvFn,
) -> (Harness, pi_durable::harness::Conversation) {
    let models: Models = setup.faux.clone();
    let settings = setup.settings.clone();
    let reports = setup.reports.clone();
    let mut options = HarnessOptions::new(models, setup.registry.clone());
    options.settings = Some(Arc::new(move || settings.lock().clone()));
    options.on_report = Some(Arc::new(move |error: &Error| {
        reports.lock().push(error.to_string())
    }));
    options.env = Some(env);
    let harness = Harness::open(storage, options, ctx())
        .await
        .expect("open harness");
    let root = harness
        .root(
            Some(AgentChange {
                model: Change::Set(ModelRef::new("faux", "faux")),
                ..Default::default()
            }),
            ctx(),
        )
        .await
        .expect("root");
    (harness, root)
}

#[tokio::test]
async fn builds_the_environment_per_call_from_the_conversations_cwd_and_runs_commits_memos_and_child_tasks(
) {
    let setup = setup();
    let child = define_task(
        "test.child",
        1,
        |_| Ok(json!({"phase": "run"})),
        |_, runtime, context| async move {
            runtime
                .commit(
                    |_, _| async { Ok(Some(NextTaskState::aborted(None))) },
                    &context,
                )
                .await
        },
    )
    .phase("run", |task, runtime, context| async move {
        let n = task.input["n"].as_i64().unwrap();
        runtime
            .commit(
                move |_, _| async move { Ok(Some(NextTaskState::completed(&(n * 2))?)) },
                &context,
            )
            .await
    })
    .build();
    install(
        &setup.registry,
        Extension::new("task:test.child").with_task(child.clone()),
    );
    let seen: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    {
        let seen = seen.clone();
        add_tool(
            &setup.registry,
            tool("probe", move |_, api, context| {
                let seen = seen.clone();
                let child = child.clone();
                async move {
                    let mut values: Vec<Value> = Vec::new();
                    let cwd = api
                        .env
                        .as_ref()
                        .and_then(|env| env.as_any().downcast_ref::<TestEnv>())
                        .map(|env| env.cwd.clone());
                    values.push(json!(cwd));
                    values.push(json!(api
                        .agent(&context)
                        .await?
                        .tools
                        .iter()
                        .map(|tool| tool.name.clone())
                        .collect::<Vec<_>>()));
                    values.push(json!(api.registry.extension("tool:probe").is_some()));
                    let conversation_id = api.conversation_id;
                    let call_id = api.call_id.clone();
                    let entry = api
                        .commit(
                            move |tx| async move {
                                // The next call runs in the new directory: its environment is built when it executes.
                                configure(
                                    &tx,
                                    conversation_id,
                                    &AgentChange {
                                        cwd: Change::Set("/".into()),
                                        ..Default::default()
                                    },
                                )
                                .await?;
                                let mut draft = EntryDraft::new("test.note");
                                draft.data = Some(json!(call_id));
                                tx.append_entry(conversation_id, draft).await
                            },
                            &context,
                        )
                        .await?;
                    values.push(json!(entry.by_task_id == Some(api.task_id)));
                    values.push(json!(api.memo_or_set("m", json!(1), &context).await?));
                    values.push(json!(api.memo_or_set("m", json!(2), &context).await?));
                    let id = api
                        .create_task(
                            &child,
                            json!({"n": 21}),
                            TaskOptions::new(TaskOwnership::Conversation),
                            &context,
                        )
                        .await?;
                    let done = api.runtime().wait_for_task(id, &context).await?;
                    values.push(match done.state {
                        TaskState::Terminal {
                            outcome: TaskOutcome::Completed { result },
                        } => json!({"completed": result}),
                        other => json!(format!("{other:?}")),
                    });
                    seen.lock().extend(values);
                    Ok(ToolExecutionResult::default())
                }
            }),
        );
    }
    setup.settings.lock().tool_execution = Some(ToolExecutionMode::Sequential);
    setup.faux.respond([
        calls(&[("probe", json!({}), "c1"), ("probe", json!({}), "c2")]),
        done(),
    ]);
    let targets: Arc<Mutex<Vec<(pi_durable::ids::ConversationId, Option<String>)>>> =
        Arc::new(Mutex::new(Vec::new()));
    let env: pi_durable::harness::types::EnvFn = {
        let targets = targets.clone();
        Arc::new(move |target: EnvTarget, _| {
            let targets = targets.clone();
            async move {
                targets
                    .lock()
                    .push((target.conversation_id, target.cwd.clone()));
                let env: Arc<dyn ExecutionEnv> = Arc::new(TestEnv {
                    cwd: target.cwd.unwrap_or_else(|| "/tmp".into()),
                });
                Ok(Some(env))
            }
            .boxed()
        })
    };
    let (harness, root) = open_chat_env(memory(), &setup, env).await;
    root.configure(
        AgentChange {
            cwd: Change::Set("/tmp".into()),
            ..Default::default()
        },
        ctx(),
    )
    .await
    .unwrap();
    harness.resume().unwrap();
    go(&root).await;
    let call = |cwd: &str| {
        vec![
            json!(cwd),
            json!(["probe"]),
            json!(true),
            json!(true),
            json!(1),
            json!(1),
            json!({"completed": 42}),
        ]
    };
    let expected: Vec<Value> = call("/tmp").into_iter().chain(call("/")).collect();
    assert_eq!(*seen.lock(), expected);
    let targets = targets.lock();
    assert!(targets.contains(&(root.id, Some("/tmp".into()))));
    assert!(targets.contains(&(root.id, Some("/".into()))));
    drop(targets);
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn answers_a_throwing_environment_with_a_tool_error_result_and_reports_it_once_per_preparation(
) {
    let setup = setup();
    add_tool(
        &setup.registry,
        tool("probe", |_, _, _| async {
            Ok(ToolExecutionResult::text("ran"))
        }),
    );
    setup.faux.respond([call("probe", "c1"), done()]);
    let env: pi_durable::harness::types::EnvFn = Arc::new(|_, _| {
        async { Err::<Option<Arc<dyn ExecutionEnv>>, _>(Error::msg("no sandbox")) }.boxed()
    });
    let (harness, root) = open_chat_env(memory(), &setup, env).await;
    harness.resume().unwrap();
    go(&root).await;
    let all = results(&all_entries(&root).await);
    assert_eq!(all[0]["isError"], true);
    assert_eq!(
        result_text(&all[0]),
        "<harness>\n[error] no sandbox\n</harness>"
    );
    // Each preparation reports the failure and renders without an environment.
    assert_eq!(
        setup
            .reports
            .lock()
            .iter()
            .filter(|report| report.as_str() == "no sandbox")
            .count(),
        2
    );
    harness.close(ctx()).await.unwrap();
}

// ─── tool progress and lifetime ─────────────────────────────────────────────

#[tokio::test]
async fn applies_the_default_output_limits() {
    let setup = setup();
    add_tool(
        &setup.registry,
        tool("lines", |_, api, _| async move {
            for index in 1..=2500 {
                api.output(Chunk::Text(&format!("{index}\n")), None)?;
            }
            Ok(ToolExecutionResult::default())
        }),
    );
    let r = run(&setup, [call("lines", "c1"), done()]).await;
    let text = result_text(&results(&r.entries)[0]);
    assert!(text.starts_with("1\n2\n"));
    assert!(text.ends_with("\n2000\n|<harness>\n[warn] Output truncated to its beginning: 500 lines, 2500 bytes dropped\n</harness>"));
    r.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn sanitizes_running_output_but_keeps_explicit_result_content_as_the_tool_returned_it() {
    let setup = setup();
    let slot_output: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    {
        let slot_output = slot_output.clone();
        add_tool(
            &setup.registry,
            tool("noisy", move |_, api, context| {
                let slot_output = slot_output.clone();
                async move {
                    api.output(Chunk::Text("a\u{7}b\r\n"), None)?;
                    api.details(json!({"ready": true}), &context).await?;
                    let live = api
                        .runtime()
                        .snapshot_as::<pi_durable::harness::live::LiveState>(
                            pi_durable::harness::live::live_doc(),
                            api.conversation_id,
                            &context,
                        )
                        .await?
                        .unwrap_or_default();
                    *slot_output.lock() = live.tools.and_then(|tools| tools[0].output.clone());
                    Ok(ToolExecutionResult::default())
                }
            }),
        );
    }
    add_tool(
        &setup.registry,
        tool("explicit", |_, _, _| async {
            Ok(ToolExecutionResult::text("c\u{1b}d"))
        }),
    );
    let r = run(
        &setup,
        [
            calls(&[("noisy", json!({}), "c1"), ("explicit", json!({}), "c2")]),
            done(),
        ],
    )
    .await;
    assert_eq!(slot_output.lock().as_deref(), Some("ab\n"));
    let all = results(&r.entries);
    assert_eq!(result_text(result_for(&all, "c1")), "ab\n");
    assert_eq!(result_text(result_for(&all, "c2")), "c\u{1b}d");
    r.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn add_tools_removes_the_name_from_a_stored_remove_filter() {
    let setup = setup();
    add_tool(
        &setup.registry,
        tool("grow", |_, _, _| async {
            Ok(ToolExecutionResult {
                control: Some(ToolControl {
                    add_tools: vec!["extra".into()],
                    ..Default::default()
                }),
                ..Default::default()
            })
        }),
    );
    add_tool(&setup.registry, noop_tool("extra"));
    setup.faux.respond([call("grow", "c1"), done()]);
    let (harness, root) = open_chat(memory(), &setup).await;
    root.configure(
        AgentChange {
            tools: Change::Set(NamesChange::Edit {
                add: None,
                remove: Some(vec!["extra".into()]),
            }),
            ..Default::default()
        },
        ctx(),
    )
    .await
    .unwrap();
    harness.resume().unwrap();
    assert_eq!(go(&root).await.status, SubmissionStatus::Done);
    // addTools deletes the name from a stored `{ remove }` filter.
    let stored = harness
        .session()
        .snapshot_as::<AgentState>(agent_doc(), root.id, ctx())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        stored.tools,
        Some(NameSelection::Edit {
            add: None,
            remove: Some(vec![])
        })
    );
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn uses_explicit_null_details_instead_of_the_last_reported_value() {
    let setup = setup();
    add_tool(
        &setup.registry,
        tool("null", |_, api, context| async move {
            api.details(json!({"old": 1}), &context).await?;
            Ok(ToolExecutionResult {
                output: Some(vec![]),
                details: Some(Value::Null),
                ..Default::default()
            })
        }),
    );
    let r = run(&setup, [call("null", "c1"), done()]).await;
    assert_eq!(results(&r.entries)[0].get("details"), Some(&Value::Null));
    r.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn settles_details_promises_with_coalesced_progress_commits_and_the_terminal_commit() {
    let setup = setup();
    let settled_order: Arc<Mutex<Vec<&'static str>>> = Arc::new(Mutex::new(Vec::new()));
    {
        let settled_order = settled_order.clone();
        add_tool(
            &setup.registry,
            tool("details", move |_, api, context| {
                let settled_order = settled_order.clone();
                async move {
                    // Three updates in one throttle window coalesce; the last is still pending when execute() returns.
                    let spawn_details = |n: i64, label: &'static str| {
                        let api = api.clone();
                        let context = context.clone();
                        let settled_order = settled_order.clone();
                        tokio::spawn(async move {
                            api.details(json!({"n": n}), &context)
                                .await
                                .expect("details");
                            settled_order.lock().push(label);
                        })
                    };
                    let first = spawn_details(1, "first");
                    let _second = spawn_details(2, "second");
                    tokio::task::yield_now().await;
                    first.await.unwrap();
                    let _third = spawn_details(3, "third");
                    tokio::task::yield_now().await;
                    tokio::task::yield_now().await;
                    Ok(ToolExecutionResult {
                        output: Some(vec![]),
                        ..Default::default()
                    })
                }
            }),
        );
    }
    let r = run(&setup, [call("details", "c1"), done()]).await;
    wait_for(|| async { settled_order.lock().len() == 3 }).await;
    assert_eq!(*settled_order.lock(), ["first", "second", "third"]);
    assert_eq!(results(&r.entries)[0]["details"], json!({"n": 3}));
    r.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn finishes_a_call_under_the_implementation_it_resolved_when_the_tool_is_replaced_mid_call() {
    let setup = setup();
    let started = Latch::new();
    let finish = Latch::new();
    {
        let (started, finish) = (started.clone(), finish.clone());
        add_tool(
            &setup.registry,
            tool("work", move |_, _, _| {
                let (started, finish) = (started.clone(), finish.clone());
                async move {
                    started.set();
                    finish.wait().await;
                    Ok(ToolExecutionResult::text("v1"))
                }
            }),
        );
    }
    setup.faux.respond([call("work", "c1"), done()]);
    let (harness, root) = open_chat(memory(), &setup).await;
    harness.resume().unwrap();
    let submission = root
        .submit(SubmissionDraft::input("go"), ctx())
        .await
        .unwrap();
    started.wait().await;
    // The same extension name replaces the old one in place.
    add_tool(
        &setup.registry,
        tool("work", |_, _, _| async {
            Ok(ToolExecutionResult::text("v2"))
        }),
    );
    finish.set();
    submission.wait(ctx()).await.unwrap();
    assert_eq!(result_text(&results(&all_entries(&root).await)[0]), "v1");
    harness.close(ctx()).await.unwrap();
}

fn prompt_extension(version: &'static str, requests: Arc<Mutex<Vec<String>>>) -> Extension {
    Extension::new("prompt")
        .with_section(section("mode", move |_, _| async move {
            Ok(Some(version.to_owned()))
        }))
        .with_hook(generation_hook(FnGenHooks::new().before_request(
            move |_, _, _| {
                let requests = requests.clone();
                async move {
                    requests.lock().push(version.to_owned());
                    Ok(None)
                }
            },
        )))
}

#[tokio::test]
async fn uses_a_section_and_hook_extension_reloaded_mid_run_from_the_runs_next_request() {
    let setup = setup();
    let requests: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    install(&setup.registry, prompt_extension("v1", requests.clone()));
    let running = Latch::new();
    let reloaded = Latch::new();
    {
        let (running, reloaded) = (running.clone(), reloaded.clone());
        add_tool(
            &setup.registry,
            tool("work", move |_, _, _| {
                let (running, reloaded) = (running.clone(), reloaded.clone());
                async move {
                    running.set();
                    reloaded.wait().await;
                    Ok(ToolExecutionResult::default())
                }
            }),
        );
    }
    setup.faux.respond([call("work", "c1"), done()]);
    let (harness, root) = open_chat(memory(), &setup).await;
    harness.resume().unwrap();
    let submission = root
        .submit(SubmissionDraft::input("go"), ctx())
        .await
        .unwrap();
    running.wait().await;
    install(&setup.registry, prompt_extension("v2", requests.clone()));
    reloaded.set();
    submission.wait(ctx()).await.unwrap();
    let sections: Vec<Value> = all_entries(&root)
        .await
        .iter()
        .filter_map(|entry| entry.model.as_ref().map(|model| model[0].clone()))
        .filter(|message| message["role"] == "system" && message.get("sections").is_some())
        .map(|message| message["sections"].clone())
        .collect();
    assert_eq!(
        sections,
        [
            json!({"mode": "<mode>\nv1\n</mode>"}),
            json!({"mode": "<mode>\nv2\n</mode>"})
        ]
    );
    assert_eq!(*requests.lock(), ["v1", "v2"]);
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn rejects_invocation_bound_waits_when_the_tools_invocation_ends() {
    let setup = setup();
    // The child's definition is not registered, so it stays pending.
    let never = define_task(
        "test.never",
        1,
        |_| Ok(json!({"phase": "never"})),
        |_, _, _| async { Ok(()) },
    )
    .phase("never", |_, _, _| async { Ok(()) })
    .build();
    let wait: Arc<Mutex<Option<tokio::task::JoinHandle<Result<pi_durable::types::TaskRecord>>>>> =
        Arc::new(Mutex::new(None));
    {
        let wait = wait.clone();
        add_tool(
            &setup.registry,
            tool("detach", move |_, api, context| {
                let wait = wait.clone();
                let never = never.clone();
                async move {
                    let child = api
                        .create_task(
                            &never,
                            json!({}),
                            TaskOptions::new(TaskOwnership::Conversation),
                            &context,
                        )
                        .await?;
                    let runtime = api.runtime().clone();
                    *wait.lock() = Some(tokio::spawn(async move {
                        runtime.wait_for_task(child, &context).await
                    }));
                    Ok(ToolExecutionResult::default())
                }
            }),
        );
    }
    let r = run(&setup, [call("detach", "c1"), done()]).await;
    let handle = wait.lock().take().unwrap();
    let error = tokio::time::timeout(Duration::from_secs(5), handle)
        .await
        .expect("wait settles")
        .unwrap()
        .unwrap_err();
    assert!(
        error.to_string().contains("invocation has ended"),
        "{error}"
    );
    r.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn rejects_details_still_waiting_when_the_call_is_aborted_during_after_tool() {
    let setup = setup();
    let pending: Arc<Mutex<Option<tokio::task::JoinHandle<Result<()>>>>> =
        Arc::new(Mutex::new(None));
    {
        let pending = pending.clone();
        add_tool(
            &setup.registry,
            tool("slow", move |_, api, context| {
                let pending = pending.clone();
                async move {
                    api.output(Chunk::Text("first\n"), None)?;
                    // The output commit is in flight, so these details wait for the next throttle window.
                    let api = api.clone();
                    *pending.lock() = Some(tokio::spawn(async move {
                        api.details(json!({"step": 1}), &context).await
                    }));
                    tokio::task::yield_now().await;
                    Ok(ToolExecutionResult::default())
                }
            }),
        );
    }
    let in_after_tool = Latch::new();
    {
        let in_after_tool = in_after_tool.clone();
        add_tool_hooks(
            &setup.registry,
            FnToolHooks::new().after(move |_, _, _, context| {
                let in_after_tool = in_after_tool.clone();
                async move {
                    in_after_tool.set();
                    aborted(&context).await
                }
            }),
        );
    }
    setup.faux.respond([call("slow", "c1"), done()]);
    let (harness, root) = open_chat(memory(), &setup).await;
    harness.resume().unwrap();
    let submission = root
        .submit(SubmissionDraft::input("go"), ctx())
        .await
        .unwrap();
    in_after_tool.wait().await;
    let task_id = tool_task_id(&harness, &root).await;
    harness.abort_task(task_id, ctx()).await.unwrap();
    let handle = pending.lock().take().unwrap();
    assert!(tokio::time::timeout(Duration::from_secs(5), handle)
        .await
        .expect("details settles")
        .unwrap()
        .is_err());
    submission.wait(ctx()).await.unwrap();
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn answers_an_aborted_tool_with_only_its_durable_output_discarding_buffered_output() {
    let setup = setup();
    let buffered = Latch::new();
    {
        let buffered = buffered.clone();
        add_tool(
            &setup.registry,
            tool("slow", move |_, api, context| {
                let buffered = buffered.clone();
                async move {
                    api.output(Chunk::Text("durable\n"), None)?;
                    // The first output commits at once; this one waits for the next throttle window.
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    api.output(Chunk::Text("buffered\n"), None)?;
                    buffered.set();
                    aborted(&context).await
                }
            }),
        );
    }
    setup.faux.respond([call("slow", "c1"), done()]);
    let (harness, root) = open_chat(memory(), &setup).await;
    harness.resume().unwrap();
    let submission = root
        .submit(SubmissionDraft::input("go"), ctx())
        .await
        .unwrap();
    buffered.wait().await;
    let task_id = tool_task_id(&harness, &root).await;
    harness.abort_task(task_id, ctx()).await.unwrap();
    submission.wait(ctx()).await.unwrap();
    assert_eq!(
        result_text(&results(&all_entries(&root).await)[0]),
        "durable\n|<harness>\n[error] Tool slow was aborted\n</harness>"
    );
    harness.close(ctx()).await.unwrap();
}
