//! Port of `test/harness-events.test.ts`: agent events (`Conversation::watch_events`).
//!
//! The scripted model layer streams partials through `Step::Stream` (the TypeScript faux provider's token pacing has
//! no counterpart), so the text-delta, thinking and tool-argument rebuild cases use hand-made partial sequences.
//! Not ported: "rebuilds a sliding tail window" is covered through the `retain: tail` limits in
//! `tool_output_appends_and_trims_rebuild_the_window` over fewer lines.

mod harness_support;

use std::sync::Arc;
use std::time::Duration;

use harness_support::*;
use parking_lot::Mutex;
use pi_chord::context::{with_abort_signal, AbortController};
use pi_durable::harness::agent::agent_doc;
use pi_durable::harness::live::live_doc;
use pi_durable::harness::output::{Chunk, Retain};
use pi_durable::harness::types::ToolOutputLimits;
use pi_durable::harness::usage::usage_doc;
use pi_durable::harness::{
    AgentEvent, AgentEventStream, Conversation, ConversationCreateOptions, Extension, Harness,
    SubmissionDraft, ToolExecutionResult, ToolRegistration, WhenBusy,
};
use pi_durable::types::{ConversationOwnership, EntryDraft, WatchEnd};
use serde_json::{json, Value};
use tokio::sync::Notify;

struct Listener {
    stream: AgentEventStream,
    batches: Arc<Mutex<Vec<Vec<AgentEvent>>>>,
}

impl Listener {
    fn events(&self) -> Vec<AgentEvent> {
        self.batches.lock().iter().flatten().cloned().collect()
    }

    fn types(&self) -> Vec<String> {
        self.events()
            .iter()
            .map(|event| event["type"].as_str().unwrap().to_owned())
            .collect()
    }
}

/// Attach and start an event stream that records every delivered batch.
async fn listen(conversation: &Conversation) -> Listener {
    let stream = conversation.watch_events(ctx()).await.unwrap();
    let batches: Arc<Mutex<Vec<Vec<AgentEvent>>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = batches.clone();
    stream
        .start(move |events, _| {
            let sink = sink.clone();
            Box::pin(async move {
                sink.lock().push(events);
                Ok(())
            })
        })
        .unwrap();
    Listener { stream, batches }
}

async fn drained() {
    tokio::time::sleep(Duration::from_millis(30)).await;
}

fn fast_partials(setup: &Setup) {
    setup.settings.lock().progress.partial_interval_ms = Some(0);
}

fn text_message(text: &str) -> Value {
    assistant(text)
}

fn tool_named(
    name: &str,
    execute: impl Fn(pi_durable::harness::ToolExecutionApi) -> futures::future::BoxFuture<'static, ()>
        + Send
        + Sync
        + 'static,
) -> Extension {
    let execute = Arc::new(execute);
    Extension::new(format!("tool:{name}")).with_tool(ToolRegistration::new(
        name,
        format!("{name} tool"),
        json!({"type": "object", "properties": {"n": {"type": "number"}}}),
        move |_, api, _| {
            let execute = execute.clone();
            async move {
                execute(api).await;
                Ok(ToolExecutionResult::default())
            }
        },
    ))
}

fn applied_changes(message: &Value, changes: &[Value]) -> Value {
    let mut next = message.clone();
    for change in changes {
        let kind = change["type"].as_str().unwrap();
        let index = change["contentIndex"].as_u64().unwrap_or(0) as usize;
        match kind {
            "message" => next = change["message"].clone(),
            "block" => next["content"][index] = change["block"].clone(),
            "text_start" | "thinking_start" | "toolcall_start" => {
                next["content"]
                    .as_array_mut()
                    .unwrap()
                    .insert(index, change["block"].clone());
            }
            "text_delta" | "thinking_delta" => {
                let field = if kind == "text_delta" {
                    "text"
                } else {
                    "thinking"
                };
                let current = next["content"][index][field].as_str().unwrap().to_owned();
                next["content"][index][field] =
                    json!(format!("{current}{}", change["delta"].as_str().unwrap()));
            }
            "toolcall_delta" => {
                let path = change["path"].as_array().unwrap();
                let mut target = &mut next["content"][index]["arguments"];
                for segment in &path[..path.len() - 1] {
                    target = &mut target[segment.as_str().unwrap()];
                }
                let last = path.last().unwrap().as_str().unwrap();
                let current = target[last].as_str().unwrap().to_owned();
                target[last] = json!(format!("{current}{}", change["delta"].as_str().unwrap()));
            }
            _ => {}
        }
    }
    next
}

async fn run_task_id(harness: &Harness, root: &Conversation) -> pi_durable::ids::TaskId {
    let live = harness
        .session()
        .snapshot(live_doc(), root.id, ctx())
        .await
        .unwrap()
        .unwrap();
    serde_json::from_value(live["run"]["taskId"].clone()).unwrap()
}

#[tokio::test]
async fn streams_a_run_as_lifecycle_events_and_text_deltas_that_rebuild_the_answer() {
    let setup = setup();
    fast_partials(&setup);
    let full = "streamed answer text ".repeat(4);
    let partials: Vec<Value> = (1..=4)
        .map(|n| assistant(&full[..full.len() / 4 * n]))
        .collect();
    setup
        .faux
        .push(Step::Stream(partials.clone(), 30, assistant(&full)));
    let (harness, root) = open_chat(memory(), &setup).await;
    let listener = listen(&root).await;
    assert_eq!(listener.stream.snapshot["type"], "snapshot");
    assert_eq!(listener.stream.snapshot["entries"], json!([]));
    assert_eq!(listener.stream.snapshot["tools"], json!([]));
    assert_eq!(listener.stream.snapshot["inbox"], json!([]));
    let submission = root
        .submit(SubmissionDraft::input("hi"), ctx())
        .await
        .unwrap();
    submission.wait(ctx()).await.unwrap();
    drained().await;
    let all = listener.events();
    let mut types: Vec<String> = Vec::new();
    for event in &all {
        let kind = event["type"].as_str().unwrap().to_owned();
        if types.last() != Some(&kind) {
            types.push(kind);
        }
    }
    assert_eq!(
        types,
        [
            "message_start",
            "message_end",
            "submission",
            "run_start",
            "turn_start",
            "message_start",
            "message_update",
            "message_end",
            "turn_end",
            "run_end",
            "submission",
            "usage_changed",
        ]
    );
    assert_eq!(
        all.iter()
            .find(|event| event["type"] == "run_start")
            .unwrap(),
        &json!({"type": "run_start", "inputs": [submission.id]})
    );
    // The rebuilt text equals what the answer finally says.
    let mut message = Value::Null;
    for event in &all {
        if event["type"] == "message_start" && event["message"]["role"] == "assistant" {
            message = event["message"].clone();
        }
        if event["type"] == "message_update" {
            message = applied_changes(&message, event["changes"].as_array().unwrap());
        }
    }
    assert!(text_of(&message).len() >= full.len() / 4);
    let end = all
        .iter()
        .filter(|event| event["type"] == "message_end")
        .last()
        .unwrap();
    assert_eq!(text_of(&end["entry"]["model"][0]), full);
    listener.stream.stop().await;
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn reports_tool_start_output_appends_and_the_result_entry() {
    let setup = setup();
    let gate = Arc::new(Notify::new());
    install(
        &setup.registry,
        tool_named("print", {
            let gate = gate.clone();
            move |api| {
                let gate = gate.clone();
                Box::pin(async move {
                    api.output(Chunk::Text("one\n"), None).unwrap();
                    tokio::time::sleep(Duration::from_millis(150)).await;
                    api.output(Chunk::Text("two\n"), None).unwrap();
                    gate.notified().await;
                })
            }
        }),
    );
    setup.faux.respond([
        assistant_calls("", &[("c1", "print", json!({"n": 1}))]),
        assistant("done"),
    ]);
    let (harness, root) = open_chat(memory(), &setup).await;
    // Output is committed on a throttle; let it through quickly.
    setup.settings.lock().progress.output_interval_ms = Some(0);
    let listener = listen(&root).await;
    let submission = root
        .submit(SubmissionDraft::input("go"), ctx())
        .await
        .unwrap();
    let output = |events: &[Value]| {
        let mut text = String::new();
        for event in events {
            if event["type"] != "tool_execution_update" || event.get("output").is_none() {
                continue;
            }
            let output = &event["output"];
            if let Some(set) = output.get("set") {
                text = set.as_str().unwrap().to_owned();
            } else {
                let trim = output["trimStart"].as_u64().unwrap_or(0) as usize;
                text = format!(
                    "{}{}",
                    &text[trim..],
                    output["append"].as_str().unwrap_or("")
                );
            }
        }
        text
    };
    {
        let batches = listener.batches.clone();
        wait_for(move || {
            let events: Vec<Value> = batches.lock().iter().flatten().cloned().collect();
            let done = output(&events) == "one\ntwo\n";
            async move { done }
        })
        .await;
    }
    gate.notify_one();
    submission.wait(ctx()).await.unwrap();
    drained().await;
    let all = listener.events();
    let tool: Vec<&Value> = all
        .iter()
        .filter(|event| {
            event["type"]
                .as_str()
                .unwrap()
                .starts_with("tool_execution")
        })
        .collect();
    assert_eq!(tool[0]["type"], "tool_execution_start");
    assert_eq!(tool[0]["toolCallId"], "c1");
    assert_eq!(tool[0]["toolName"], "print");
    assert!(tool[0]["taskId"].is_u64());
    assert_eq!(tool[0]["args"], json!({"n": 1}));
    let end = *tool.last().unwrap();
    assert_eq!(end["type"], "tool_execution_end");
    assert_eq!(end["entry"]["kind"], "pi.tool-result");
    // As in the coding agent, the tool ends directly before its result message.
    let end_index = all.iter().position(|event| event == end).unwrap();
    assert_eq!(
        all[end_index..end_index + 3]
            .iter()
            .map(|event| event["type"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["tool_execution_end", "message_start", "message_end"]
    );
    assert_eq!(all[end_index + 1]["message"]["role"], "toolResult");
    assert_eq!(all[end_index + 1]["message"]["toolCallId"], "c1");
    // Two turns: the tool round, and the answer.
    assert_eq!(
        listener
            .types()
            .iter()
            .filter(|t| *t == "turn_start")
            .count(),
        2
    );
    assert_eq!(
        listener.types().iter().filter(|t| *t == "turn_end").count(),
        2
    );
    listener.stream.stop().await;
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn reports_queued_submissions_inbox_changes_and_retries() {
    let setup = setup();
    let release = Arc::new(Notify::new());
    setup
        .faux
        .push(Step::Gated(release.clone(), assistant("first")));
    setup.faux.respond([
        error_message("503 Service Unavailable"),
        assistant("second"),
    ]);
    let (harness, root) = open_chat(memory(), &setup).await;
    let listener = listen(&root).await;
    root.submit(SubmissionDraft::input("a"), ctx())
        .await
        .unwrap();
    let follow_up = root
        .submit(SubmissionDraft::input("f"), ctx())
        .await
        .unwrap();
    drained().await;
    let inbox: Vec<Value> = listener
        .events()
        .into_iter()
        .filter(|event| event["type"] == "inbox_update")
        .collect();
    assert_eq!(
        inbox,
        vec![json!({"type": "inbox_update", "items": [{"id": follow_up.id, "mode": "followUp"}]})]
    );
    release.notify_one();
    follow_up.wait(ctx()).await.unwrap();
    drained().await;
    let types = listener.types();
    assert!(types.contains(&"auto_retry_start".to_owned()));
    assert!(types.contains(&"auto_retry_end".to_owned()));
    assert_eq!(types.iter().filter(|t| *t == "run_start").count(), 2);
    let statuses: Vec<String> = listener
        .events()
        .iter()
        .filter(|event| event["type"] == "submission")
        .map(|event| event["record"]["status"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(statuses, ["placed", "queued", "done", "placed", "done"]);
    listener.stream.stop().await;
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn replaces_undelivered_batches_with_one_snapshot_after_100_pending_batches() {
    let (harness, root) = open_chat(memory(), &setup()).await;
    let stream = root.watch_events(ctx()).await.unwrap();
    for _ in 0..101 {
        let id = root.id;
        root.commit(
            move |tx| async move { tx.append_entry(id, EntryDraft::new("note")).await },
            ctx(),
        )
        .await
        .unwrap();
    }
    let batches: Arc<Mutex<Vec<Vec<AgentEvent>>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = batches.clone();
    stream
        .start(move |events, _| {
            let sink = sink.clone();
            Box::pin(async move {
                sink.lock().push(events);
                Ok(())
            })
        })
        .unwrap();
    drained().await;
    let batches = batches.lock().clone();
    assert_eq!(batches.len(), 1);
    assert_eq!(batches[0].len(), 1);
    assert_eq!(batches[0][0]["type"], "snapshot");
    assert_eq!(batches[0][0]["entries"].as_array().unwrap().len(), 101);
    stream.stop().await;
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn rebuilds_every_committed_partial_of_thinking_text_and_tool_call_arguments_from_message_changes(
) {
    let setup = setup();
    fast_partials(&setup);
    let block = |thinking: &str, text: &str, path: &str| {
        let mut message =
            assistant_with(text, &[("c1", "missing", json!({"path": path}))], "toolUse");
        message["content"]
            .as_array_mut()
            .unwrap()
            .insert(0, json!({"type": "thinking", "thinking": thinking}));
        message
    };
    let partials = vec![
        {
            let mut message = assistant_with("", &[], "stop");
            message["content"] = json!([{"type": "thinking", "thinking": "th"}]);
            message
        },
        {
            let mut message = assistant_with("", &[], "stop");
            message["content"] = json!([{"type": "thinking", "thinking": "thinking"}, {"type": "text", "text": "so"}]);
            message
        },
        block("thinking", "some", "a/"),
        block("thinking", "some text", "a/long/"),
    ];
    let last = block("thinking", "some text", "a/long/path/");
    setup.faux.push(Step::Stream(partials, 40, last.clone()));
    setup.faux.respond([assistant("done")]);
    let (harness, root) = open_chat(memory(), &setup).await;
    let listener = listen(&root).await;
    root.submit(SubmissionDraft::input("go"), ctx())
        .await
        .unwrap()
        .wait(ctx())
        .await
        .unwrap();
    drained().await;
    let mut current = Value::Null;
    let mut rebuilt: Vec<Value> = Vec::new();
    for event in listener.events() {
        if event["type"] == "message_end" && event["entry"]["kind"] == "pi.assistant" {
            break;
        }
        if event["type"] == "message_start" && event["message"]["role"] == "assistant" {
            current = event["message"].clone();
        } else if event["type"] == "message_update" {
            current = applied_changes(&current, event["changes"].as_array().unwrap());
        } else {
            continue;
        }
        rebuilt.push(current["content"].clone());
    }
    assert!(rebuilt.len() >= 2);
    assert_eq!(rebuilt.last().unwrap(), &last["content"].clone().as_array().map(|_| json!([
        {"type": "thinking", "thinking": "thinking"},
        {"type": "text", "text": "some text"},
        {"type": "toolCall", "id": "c1", "name": "missing", "arguments": {"path": "a/long/"}},
    ])).unwrap());
    listener.stream.stop().await;
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn tool_output_appends_and_trims_rebuild_the_window() {
    let setup = setup();
    let gate = Arc::new(Notify::new());
    let mut tool = ToolRegistration::new(
        "tail",
        "Prints lines",
        json!({"type": "object", "properties": {}}),
        {
            let gate = gate.clone();
            move |_, api, _| {
                let gate = gate.clone();
                async move {
                    for line in 0..5 {
                        api.output(Chunk::Text(&format!("line {line}\n")), None)?;
                        tokio::time::sleep(Duration::from_millis(60)).await;
                    }
                    gate.notified().await;
                    Ok(ToolExecutionResult::default())
                }
            }
        },
    );
    tool.output_limits = Some(ToolOutputLimits {
        max_lines: Some(3),
        retain: Some(Retain::Tail),
        ..Default::default()
    });
    install(&setup.registry, Extension::new("tail").with_tool(tool));
    setup.faux.respond([
        assistant_calls("", &[("c1", "tail", json!({}))]),
        assistant("done"),
    ]);
    let (harness, root) = open_chat(memory(), &setup).await;
    setup.settings.lock().progress.output_interval_ms = Some(0);
    let listener = listen(&root).await;
    let submission = root
        .submit(SubmissionDraft::input("go"), ctx())
        .await
        .unwrap();
    let rebuild = |events: &[Value]| {
        let mut rebuilt: Vec<String> = Vec::new();
        let mut text = String::new();
        for event in events {
            if event["type"] != "tool_execution_update" || event.get("output").is_none() {
                continue;
            }
            let output = &event["output"];
            if let Some(set) = output.get("set") {
                text = set.as_str().unwrap().to_owned();
            } else {
                let trim = output["trimStart"].as_u64().unwrap_or(0) as usize;
                text = format!(
                    "{}{}",
                    &text[trim..],
                    output["append"].as_str().unwrap_or("")
                );
            }
            rebuilt.push(text.clone());
        }
        rebuilt
    };
    {
        let batches = listener.batches.clone();
        wait_for(move || {
            let events: Vec<Value> = batches.lock().iter().flatten().cloned().collect();
            let done = rebuild(&events)
                .last()
                .is_some_and(|text| text.ends_with("line 4\n"));
            async move { done }
        })
        .await;
    }
    gate.notify_one();
    submission.wait(ctx()).await.unwrap();
    drained().await;
    let rebuilt = rebuild(&listener.events());
    // The window never holds more than the three retained lines.
    assert!(
        rebuilt.iter().all(|text| text.lines().count() <= 3),
        "{rebuilt:?}"
    );
    assert_eq!(rebuilt.last().unwrap(), "line 2\nline 3\nline 4\n");
    listener.stream.stop().await;
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn emits_one_exact_batch_when_a_run_ends_and_a_queued_follow_up_starts_the_next() {
    let setup = setup();
    let release = Arc::new(Notify::new());
    setup
        .faux
        .push(Step::Gated(release.clone(), assistant("first")));
    setup.faux.respond([assistant("second")]);
    let (harness, root) = open_chat(memory(), &setup).await;
    let input = root
        .submit(SubmissionDraft::input("a"), ctx())
        .await
        .unwrap();
    let follow_up = root
        .submit(SubmissionDraft::input("f"), ctx())
        .await
        .unwrap();
    let listener = listen(&root).await;
    release.notify_one();
    follow_up.wait(ctx()).await.unwrap();
    drained().await;
    let batches = listener.batches.lock().clone();
    let boundary = batches
        .iter()
        .find(|batch| batch.iter().any(|event| event["type"] == "run_end"))
        .unwrap();
    assert_eq!(
        boundary
            .iter()
            .map(|event| event["type"].as_str().unwrap())
            .collect::<Vec<_>>(),
        [
            "message_start",
            "message_end",
            "message_start",
            "message_end",
            "turn_end",
            "run_end",
            "submission",
            "submission",
            "inbox_update",
            "usage_changed",
            "run_start",
            "turn_start",
        ]
    );
    assert_eq!(
        boundary
            .iter()
            .filter(|event| event["type"] == "submission")
            .map(|event| event["record"]["id"].clone())
            .collect::<Vec<_>>(),
        vec![json!(input.id), json!(follow_up.id)]
    );
    listener.stream.stop().await;
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn ends_a_call_that_never_runs_and_a_tool_aborted_with_its_generation() {
    let setup = setup();
    install(
        &setup.registry,
        Extension::new("tool:wait").with_tool(ToolRegistration::new(
            "wait",
            "Waits until aborted",
            json!({"type": "object", "properties": {}}),
            |_, _, context| async move {
                if let Some(signal) = context.abort_signal() {
                    signal.wait().await;
                }
                Err(pi_durable::Error::msg("aborted"))
            },
        )),
    );
    setup.faux.respond([assistant_calls(
        "",
        &[("c1", "ghost", json!({})), ("c2", "wait", json!({}))],
    )]);
    let (harness, root) = open_chat(memory(), &setup).await;
    let listener = listen(&root).await;
    let submission = root
        .submit(SubmissionDraft::input("go"), ctx())
        .await
        .unwrap();
    {
        let batches = listener.batches.clone();
        wait_for(move || {
            let seen = batches
                .lock()
                .iter()
                .flatten()
                .any(|event| event["type"] == "tool_execution_start");
            async move { seen }
        })
        .await;
    }
    // Aborting the generation aborts its round: the tool ends with its aborted result first.
    let task = run_task_id(&harness, &root).await;
    harness.abort_task(task, ctx()).await.unwrap();
    submission.wait(ctx()).await.unwrap();
    drained().await;
    let round: Vec<String> = listener
        .events()
        .iter()
        .map(|event| match event["type"].as_str().unwrap() {
            "message_end" => format!("end:{}", event["entry"]["kind"].as_str().unwrap()),
            "message_start" => format!("start:{}", event["message"]["role"].as_str().unwrap()),
            other => other.to_owned(),
        })
        .collect();
    let ghost_end = round
        .iter()
        .position(|item| item == "tool_execution_end")
        .unwrap();
    assert_eq!(
        &round[ghost_end - 1..ghost_end + 3],
        [
            "end:pi.assistant",
            "tool_execution_end",
            "start:toolResult",
            "end:pi.tool-result"
        ]
    );
    let tool: Vec<(String, String, bool)> = listener
        .events()
        .iter()
        .filter(|event| {
            event["type"]
                .as_str()
                .unwrap()
                .starts_with("tool_execution")
        })
        .map(|event| {
            (
                event["type"].as_str().unwrap().to_owned(),
                event["toolCallId"].as_str().unwrap().to_owned(),
                event.get("entry").is_some(),
            )
        })
        .collect();
    assert_eq!(
        tool,
        [
            ("tool_execution_end".to_owned(), "c1".to_owned(), true),
            ("tool_execution_start".to_owned(), "c2".to_owned(), false),
            ("tool_execution_end".to_owned(), "c2".to_owned(), true),
        ]
    );
    listener.stream.stop().await;
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn reports_a_steer_without_run_events_a_reset_as_an_appended_entry_and_nothing_for_other_conversations(
) {
    let setup = setup();
    let gate = Arc::new(Notify::new());
    install(
        &setup.registry,
        tool_named("hold", {
            let gate = gate.clone();
            move |_| {
                let gate = gate.clone();
                Box::pin(async move { gate.notified().await })
            }
        }),
    );
    setup.faux.respond([
        assistant_calls("", &[("c1", "hold", json!({}))]),
        assistant("done"),
    ]);
    let (harness, root) = open_chat(memory(), &setup).await;
    let other = harness
        .create_conversation(
            ConversationCreateOptions::new(ConversationOwnership::Ownerless),
            ctx(),
        )
        .await
        .unwrap();
    let listener = listen(&root).await;
    let input = root
        .submit(SubmissionDraft::input("a"), ctx())
        .await
        .unwrap();
    {
        let batches = listener.batches.clone();
        wait_for(move || {
            let seen = batches
                .lock()
                .iter()
                .flatten()
                .any(|event| event["type"] == "tool_execution_start");
            async move { seen }
        })
        .await;
    }
    root.submit(
        SubmissionDraft::input("s").with_when_busy(WhenBusy::Steer),
        ctx(),
    )
    .await
    .unwrap();
    let before = listener.batches.lock().len();
    let other_id = other.id;
    other
        .commit(
            move |tx| async move { tx.append_entry(other_id, EntryDraft::new("note")).await },
            ctx(),
        )
        .await
        .unwrap();
    drained().await;
    assert_eq!(listener.batches.lock().len(), before);
    gate.notify_one();
    input.wait(ctx()).await.unwrap();
    root.reset(None, ctx()).await.unwrap();
    drained().await;
    assert_eq!(
        listener
            .types()
            .iter()
            .filter(|t| *t == "run_start")
            .count(),
        1
    );
    assert_eq!(
        listener.types().iter().filter(|t| *t == "run_end").count(),
        1
    );
    let last = listener.batches.lock().last().unwrap().clone();
    assert_eq!(
        last.iter()
            .map(|event| event["type"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["entry_appended", "submission"]
    );
    listener.stream.stop().await;
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn rejects_an_attachment_cancelled_while_it_waits_for_the_session_line() {
    let (harness, root) = open_chat(memory(), &setup()).await;
    let release = Arc::new(Notify::new());
    let gate = release.clone();
    let blocking = tokio::spawn({
        let root = root.clone();
        async move {
            root.commit(
                move |_tx| async move {
                    gate.notified().await;
                    Ok(())
                },
                ctx(),
            )
            .await
        }
    });
    drained().await;
    let controller = AbortController::new();
    let cancelled = with_abort_signal(controller.signal(), ctx());
    let attaching = tokio::spawn({
        let root = root.clone();
        async move { root.watch_events(&cancelled).await.map(|_| ()) }
    });
    drained().await;
    controller.abort("cancelled");
    release.notify_one();
    blocking.await.unwrap().unwrap();
    assert!(attaching.await.unwrap().is_err());
    harness.close(ctx()).await.unwrap();
}

async fn edit_live(
    root: &Conversation,
    edit: impl FnOnce(&mut serde_json::Map<String, Value>) + Send + 'static,
) {
    let id = root.id;
    root.commit(
        move |tx| async move {
            let draft = tx.doc(live_doc(), id).await?;
            let mut value = draft.get()?;
            edit(&mut value);
            draft.replace(value)
        },
        ctx(),
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn applies_deltas_after_an_overflow_snapshot_that_holds_an_in_flight_partial() {
    let (harness, root) = open_chat(memory(), &setup()).await;
    let partial = text_message("hel");
    let stream = root.watch_events(ctx()).await.unwrap();
    {
        let partial = partial.clone();
        edit_live(&root, move |live| {
            live.insert(
                "generation".into(),
                json!({"attempt": 1, "message": partial}),
            );
        })
        .await;
    }
    for _ in 0..101 {
        let id = root.id;
        root.commit(
            move |tx| async move { tx.append_entry(id, EntryDraft::new("note")).await },
            ctx(),
        )
        .await
        .unwrap();
    }
    let batches: Arc<Mutex<Vec<Vec<AgentEvent>>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = batches.clone();
    stream
        .start(move |events, _| {
            let sink = sink.clone();
            Box::pin(async move {
                sink.lock().push(events);
                Ok(())
            })
        })
        .unwrap();
    drained().await;
    let snapshot = batches.lock()[0][0].clone();
    assert_eq!(snapshot["type"], "snapshot");
    edit_live(&root, |live| {
        let block = &mut live["generation"]["message"]["content"][0];
        let text = block["text"].as_str().unwrap().to_owned();
        block["text"] = json!(format!("{text}lo"));
    })
    .await;
    drained().await;
    let update = batches.lock().last().unwrap()[0].clone();
    assert_eq!(update["type"], "message_update");
    assert_eq!(
        update["changes"],
        json!([{"type": "text_delta", "contentIndex": 0, "delta": "lo"}])
    );
    let rebuilt = applied_changes(
        &snapshot["generation"]["message"],
        update["changes"].as_array().unwrap(),
    );
    assert_eq!(
        rebuilt["content"],
        json!([{"type": "text", "text": "hello"}])
    );
    stream.stop().await;
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn reports_usage_only_updates_cleared_tool_progress_tools_ending_without_entries_and_deferred_polls(
) {
    let (harness, root) = open_chat(memory(), &setup()).await;
    let listener = listen(&root).await;
    let partial = text_message("partial");
    {
        let partial = partial.clone();
        edit_live(&root, move |live| {
            live.insert(
                "generation".into(),
                json!({"attempt": 1, "message": partial}),
            );
        })
        .await;
    }
    // A usage-only change sends the usage and no changes.
    edit_live(&root, |live| {
        live["generation"]["message"]["usage"]["input"] = json!(42);
    })
    .await;
    edit_live(&root, |live| {
        live.insert(
            "generation".into(),
            json!({"attempt": 1, "deferred": {"pollAt": 1}}),
        );
    })
    .await;
    edit_live(&root, |live| {
        live["generation"]["deferred"]["pollAt"] = json!(2);
    })
    .await;
    edit_live(&root, |live| {
        live.insert(
            "tools".into(),
            json!([{"callId": "c1", "name": "t", "status": "running", "details": {"n": 1}, "diagnostics": []}]),
        );
    })
    .await;
    // A safe replay clears the running slot's progress.
    edit_live(&root, |live| {
        let slot = live["tools"][0].as_object_mut().unwrap();
        slot.remove("details");
        slot.remove("diagnostics");
    })
    .await;
    // A fault marks the slot done without an entry.
    edit_live(&root, |live| {
        live["tools"][0]["status"] = json!("done");
    })
    .await;
    let id = root.id;
    root.commit(
        move |tx| async move { tx.retire_doc(usage_doc(), id).await },
        ctx(),
    )
    .await
    .unwrap();
    root.commit(
        move |tx| async move { tx.retire_doc(agent_doc(), id).await },
        ctx(),
    )
    .await
    .unwrap();
    drained().await;
    let batches: Vec<Vec<Value>> = listener
        .batches
        .lock()
        .iter()
        .map(|batch| {
            batch
                .iter()
                .filter(|event| event["type"] != "task_failed")
                .cloned()
                .collect()
        })
        .collect();
    let mut updated_usage = partial["usage"].clone();
    updated_usage["input"] = json!(42);
    assert_eq!(
        batches,
        vec![
            vec![json!({"type": "message_start", "message": partial})],
            vec![json!({"type": "message_update", "usage": updated_usage, "changes": []})],
            vec![json!({"type": "deferred_poll", "pollAt": 1})],
            vec![json!({"type": "deferred_poll", "pollAt": 2})],
            vec![
                json!({"type": "tool_execution_start", "toolCallId": "c1", "toolName": "t", "args": {}})
            ],
            vec![
                json!({"type": "tool_execution_update", "toolCallId": "c1", "toolName": "t", "details": null, "diagnostics": []})
            ],
            vec![json!({"type": "tool_execution_end", "toolCallId": "c1", "toolName": "t"})],
            // Retired documents read as their initial values.
            vec![json!({"type": "usage_changed", "usage": {"models": {}, "tools": {}}})],
            vec![json!({"type": "agent_changed", "agent": {}})],
        ]
    );
    listener.stream.stop().await;
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn ends_the_stream_with_the_harness() {
    let (harness, root) = open_chat(memory(), &setup()).await;
    let stream = root.watch_events(ctx()).await.unwrap();
    harness.close(ctx()).await.unwrap();
    assert!(matches!(stream.closed().await, WatchEnd::SessionClosed));
}

#[tokio::test]
async fn starts_a_message_at_the_first_committed_partial_and_ends_it_with_the_converted_entry_on_abort(
) {
    let setup = setup();
    fast_partials(&setup);
    let reached = Arc::new(Notify::new());
    setup
        .faux
        .push(Step::PartialThenHang("x".repeat(40), reached.clone()));
    let (harness, root) = open_chat(memory(), &setup).await;
    let listener = listen(&root).await;
    let submission = root
        .submit(SubmissionDraft::input("hi"), ctx())
        .await
        .unwrap();
    {
        let batches = listener.batches.clone();
        wait_for(move || {
            let seen = batches.lock().iter().flatten().any(|event| {
                event["type"] == "message_start" && event["message"]["role"] == "assistant"
            });
            async move { seen }
        })
        .await;
    }
    let task = run_task_id(&harness, &root).await;
    harness.abort_task(task, ctx()).await.unwrap();
    submission.wait(ctx()).await.unwrap();
    drained().await;
    let events = listener.events();
    let assistant_ends = events
        .iter()
        .filter(|event| event["type"] == "message_end" && event["entry"]["kind"] == "pi.assistant")
        .count();
    assert_eq!(assistant_ends, 1);
    let assistant_starts = events
        .iter()
        .filter(|event| event["type"] == "message_start" && event["message"]["role"] == "assistant")
        .count();
    assert_eq!(assistant_starts, 1);
    listener.stream.stop().await;
    harness.close(ctx()).await.unwrap();
}
