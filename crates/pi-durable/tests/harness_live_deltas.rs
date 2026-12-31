//! Port of `test/harness-live-deltas.test.ts`: the exact Chord operations of `pi.live` commits.
//!
//! Not ported: "keeps a complete base exactly while nothing runs" and "stores a complete base exactly in the commits where nothing runs" (`checkpoint_when` is private to the `pi.live` definition and the Rust test storage does not expose base/delta kinds); "streams partial text as appends" (the Rust faux model emits scripted partial messages, so the
//! per-token append granularity of the TS faux provider does not exist; the append shape is checked with scripted
//! partials below instead) and the 100 KiB overlap-scan case of "writes the whole window" (the Rust `pi-chord`
//! overlap search is a port with the same bounds, asserted on the repetitive half only).

mod harness_support;

use std::collections::VecDeque;
use std::sync::Arc;

use futures::future::BoxFuture;
use futures::FutureExt;
use harness_support::*;
use parking_lot::Mutex;
use pi_chord::context::Context;
use pi_durable::harness::live::{live_doc, LiveState};
use pi_durable::harness::output::{Chunk, Retain};
use pi_durable::harness::{
    Extension, Harness, SubmissionDraft, ToolDiagnostic, ToolExecutionApi, ToolExecutionResult,
    ToolOutputLimits, ToolRegistration,
};
use pi_durable::types::{CommitChange, DocumentCommitChange};
use serde_json::{json, Value};
use tokio::sync::Notify;

type Action = Box<dyn FnOnce(ToolExecutionApi, Context) -> BoxFuture<'static, bool> + Send>;

/// `pi.live` commits with operations, as JSON.
type Commits = Arc<Mutex<Vec<Vec<Value>>>>;

fn watch_live(harness: &Harness) -> Commits {
    let commits: Commits = Arc::default();
    let sink = commits.clone();
    let _ = harness.session().subscribe_commits(move |publication, _| {
        for change in &publication.changes {
            if let CommitChange::Document(DocumentCommitChange::Document { record, ops, .. }) =
                change
            {
                if record.kind == "pi.live" && !ops.is_empty() {
                    sink.lock()
                        .push(ops.iter().map(|op| op.to_json()).collect());
                }
            }
        }
    });
    commits
}

async fn live(harness: &Harness) -> Option<LiveState> {
    harness
        .session()
        .snapshot_as::<LiveState>(live_doc(), pi_durable::ids::ConversationId(1), ctx())
        .await
        .unwrap()
}

struct Run {
    harness: Harness,
    commits: Commits,
    actions: Arc<Mutex<VecDeque<Action>>>,
    wake: Arc<Notify>,
    submission: pi_durable::harness::Submission,
}

/// Drive one tool call step by step and capture the operations of every `pi.live` commit.
async fn drive(limits: ToolOutputLimits) -> Run {
    let setup = setup();
    setup.settings.lock().progress.partial_interval_ms = Some(0);
    setup.settings.lock().progress.output_interval_ms = Some(0);
    let actions: Arc<Mutex<VecDeque<Action>>> = Arc::default();
    let wake = Arc::new(Notify::new());
    let mut tool = {
        let (actions, wake) = (actions.clone(), wake.clone());
        ToolRegistration::new(
            "drive",
            "Driven by the test",
            json!({"type": "object", "properties": {}}),
            move |_, api, context| {
                let (actions, wake) = (actions.clone(), wake.clone());
                async move {
                    loop {
                        let next = actions.lock().pop_front();
                        match next {
                            Some(action) => {
                                if !action(api.clone(), context.clone()).await {
                                    return Ok(ToolExecutionResult::default());
                                }
                            }
                            None => {
                                let signal = context.abort_signal().cloned();
                                tokio::select! {
                                    _ = wake.notified() => {}
                                    _ = async { match &signal { Some(signal) => signal.wait().await, None => std::future::pending().await } } => {
                                        return Err(pi_durable::Error::msg("aborted"));
                                    }
                                }
                            }
                        }
                    }
                }
            },
        )
    };
    tool.output_limits = Some(limits);
    install(&setup.registry, Extension::new("drive").with_tool(tool));
    setup.faux.respond([
        assistant_calls("", &[("c1", "drive", json!({}))]),
        assistant("done"),
    ]);
    let (harness, root) = open_chat(memory(), &setup).await;
    harness.resume().unwrap();
    let commits = watch_live(&harness);
    let submission = root
        .submit(SubmissionDraft::input("go"), ctx())
        .await
        .unwrap();
    let probe = harness.clone();
    wait_for(|| {
        let harness = probe.clone();
        async move {
            live(&harness)
                .await
                .and_then(|state| state.tools)
                .is_some_and(|tools| tools.first().is_some_and(|slot| slot.status == "running"))
        }
    })
    .await;
    Run {
        harness,
        commits,
        actions,
        wake,
        submission,
    }
}

impl Run {
    fn push(&self, action: Action) {
        self.actions.lock().push_back(action);
        self.wake.notify_one();
    }

    /// Run one action inside the tool; the operations of the commit it caused.
    async fn step<F>(&self, action: F) -> Vec<Value>
    where
        F: FnOnce(ToolExecutionApi, Context) -> BoxFuture<'static, ()> + Send + 'static,
    {
        let before = self.commits.lock().len();
        self.push(Box::new(move |api, context| {
            async move {
                action(api, context).await;
                true
            }
            .boxed()
        }));
        let commits = self.commits.clone();
        wait_for(|| {
            let commits = commits.clone();
            async move { commits.lock().len() > before }
        })
        .await;
        let last = self.commits.lock().last().cloned().unwrap();
        last
    }

    async fn output(&self, text: &'static str) -> Vec<Value> {
        self.step(move |api, _| async move { api.output(Chunk::Text(text), None).unwrap() }.boxed())
            .await
    }

    /// Let the tool return and the run finish; the commits made meanwhile.
    async fn finish(self) -> Vec<Vec<Value>> {
        let before = self.commits.lock().len();
        self.push(Box::new(|_, _| async { false }.boxed()));
        self.submission.wait(ctx()).await.unwrap();
        let commits = self.commits.lock()[before..].to_vec();
        self.harness.close(ctx()).await.unwrap();
        commits
    }
}

/// The Rust slot object has its keys in alphabetical order (serde_json without `preserve_order`, deviation H2), so
/// field ops come before `output` ops where TS lists them after; the ops themselves are equal.
fn sorted_ops(mut ops: Vec<Value>) -> Vec<String> {
    ops.sort_by_key(|op| op.to_string());
    ops.iter().map(Value::to_string).collect()
}

fn output_path() -> Value {
    json!(["tools", 0, "output"])
}

#[tokio::test]
async fn appends_head_output_and_then_only_updates_the_dropped_counts_once_the_window_is_full() {
    let run = drive(ToolOutputLimits {
        max_lines: Some(2),
        ..Default::default()
    })
    .await;
    assert_eq!(
        run.output("one\n").await,
        [json!(["s", output_path(), "one\n"])]
    );
    assert_eq!(
        run.output("two\n").await,
        [json!(["a", output_path(), "two\n"])]
    );
    // The window is full: the retained text stays; only the counts change.
    assert_eq!(
        run.output("three\n").await,
        [
            json!(["s", ["tools", 0, "droppedBytes"], 6]),
            json!(["s", ["tools", 0, "droppedLines"], 1])
        ]
    );
    assert_eq!(
        run.output("four\n").await,
        [
            json!(["s", ["tools", 0, "droppedBytes"], 11]),
            json!(["s", ["tools", 0, "droppedLines"], 2])
        ]
    );
    run.finish().await;
}

#[tokio::test]
async fn slides_a_tail_window_as_a_front_trim_plus_an_append() {
    let run = drive(ToolOutputLimits {
        max_lines: Some(3),
        retain: Some(Retain::Tail),
        ..Default::default()
    })
    .await;
    assert_eq!(
        run.output("line 1\nline 2\nline 3\n").await,
        [json!(["s", output_path(), "line 1\nline 2\nline 3\n"])]
    );
    assert_eq!(
        sorted_ops(run.output("line 4\n").await),
        sorted_ops(vec![
            json!(["t", output_path(), 7]),
            json!(["a", output_path(), "line 4\n"]),
            json!(["s", ["tools", 0, "droppedBytes"], 7]),
            json!(["s", ["tools", 0, "droppedLines"], 1]),
        ])
    );
    // The buffer keeps only the window, and later slides stay minimal and exact.
    let slid = run.output("line 5\nline 6\n").await;
    // The trim precedes its append.
    let position = |kind: &str| {
        slid.iter()
            .position(|op| op[0] == kind && op[1] == output_path())
            .unwrap()
    };
    assert!(position("t") < position("a"));
    assert_eq!(
        sorted_ops(slid),
        sorted_ops(vec![
            json!(["t", output_path(), 14]),
            json!(["a", output_path(), "line 5\nline 6\n"]),
            json!(["s", ["tools", 0, "droppedBytes"], 21]),
            json!(["s", ["tools", 0, "droppedLines"], 3]),
        ])
    );
    assert_eq!(
        live(&run.harness).await.unwrap().tools.unwrap()[0]
            .output
            .as_deref(),
        Some("line 4\nline 5\nline 6\n")
    );
    run.finish().await;
}

#[tokio::test]
async fn finds_the_shared_part_of_repetitive_output() {
    let run = drive(ToolOutputLimits {
        max_lines: Some(50),
        retain: Some(Retain::Tail),
        ..Default::default()
    })
    .await;
    run.output(Box::leak("y\n".repeat(50).into_boxed_str()))
        .await;
    let repeated = run.output("z\n").await;
    let output: Vec<Value> = repeated
        .into_iter()
        .filter(|op| op[1] == output_path())
        .collect();
    assert_eq!(
        output,
        [
            json!(["t", output_path(), 2]),
            json!(["a", output_path(), "z\n"])
        ]
    );
    run.finish().await;
}

#[tokio::test]
async fn diffs_details_leaf_by_leaf_and_appends_diagnostics() {
    let run = drive(ToolOutputLimits::default()).await;
    let details = json!(["tools", 0, "details"]);
    let details_at = |leaf: &str| json!(["tools", 0, "details", leaf]);
    assert_eq!(
        run.step(|api, context| async move {
            api.details(json!({"step": 1, "log": "a"}), &context)
                .await
                .unwrap()
        }
        .boxed())
            .await,
        [json!(["s", details, {"step": 1, "log": "a"}])]
    );
    let second = run
        .step(|api, context| {
            async move {
                api.details(json!({"step": 2, "log": "ab"}), &context)
                    .await
                    .unwrap()
            }
            .boxed()
        })
        .await;
    assert!(
        second.contains(&json!(["s", details_at("step"), 2])),
        "{second:?}"
    );
    assert!(
        second.contains(&json!(["a", details_at("log"), "b"])),
        "{second:?}"
    );
    assert_eq!(
        run.step(|api, context| {
            async move { api.details(json!({"step": 2}), &context).await.unwrap() }.boxed()
        })
        .await,
        [json!(["d", details_at("log")])]
    );
    let diagnostics = json!(["tools", 0, "diagnostics"]);
    let first = json!({"severity": "info", "message": "first"});
    let second_diagnostic = json!({"severity": "warn", "message": "second"});
    let diagnostic = |severity: &'static str, message: &'static str| ToolDiagnostic {
        severity: severity.into(),
        message: message.into(),
        code: None,
    };
    assert_eq!(
        run.step(
            move |api, _| async move { api.diagnostic(diagnostic("info", "first")).unwrap() }
                .boxed()
        )
        .await,
        [json!(["s", diagnostics, [first]])]
    );
    assert_eq!(
        run.step(move |api, _| {
            async move { api.diagnostic(diagnostic("warn", "second")).unwrap() }.boxed()
        })
        .await,
        [json!(["p", diagnostics, 1, 0, [second_diagnostic]])]
    );
    // Settlement moves everything into the result entry and keeps the slot small.
    let commits = run.finish().await;
    let settled = &commits[0];
    for expected in [
        json!(["s", ["tools", 0, "status"], "done"]),
        json!(["d", details]),
        json!(["d", diagnostics]),
    ] {
        assert!(settled.contains(&expected), "{expected} not in {settled:?}");
    }
}

#[tokio::test]
async fn writes_an_aborted_tools_slot_with_field_level_ops() {
    let run = drive(ToolOutputLimits::default()).await;
    run.output("partial\n").await;
    run.step(|api, context| {
        async move { api.details(json!({"n": 1}), &context).await.unwrap() }.boxed()
    })
    .await;
    let task_id = live(&run.harness).await.unwrap().tools.unwrap()[0]
        .task_id
        .unwrap();
    let before = run.commits.lock().len();
    run.harness.abort_task(task_id, ctx()).await.unwrap();
    let is_abort = |ops: &Vec<Value>| {
        ops.iter()
            .any(|op| op[0] == "s" && op[1] == json!(["tools", 0, "status"]))
    };
    let commits = run.commits.clone();
    wait_for(|| {
        let commits = commits.clone();
        async move { commits.lock()[before..].iter().any(is_abort) }
    })
    .await;
    let abort_commit = run.commits.lock()[before..]
        .iter()
        .find(|ops| is_abort(ops))
        .cloned()
        .unwrap();
    assert_eq!(abort_commit.len(), 4, "{abort_commit:?}");
    assert!(abort_commit.contains(&json!(["s", ["tools", 0, "status"], "done"])));
    assert!(abort_commit.contains(&json!(["d", output_path()])));
    assert!(abort_commit.contains(&json!(["d", ["tools", 0, "details"]])));
    assert!(abort_commit
        .iter()
        .any(|op| op[0] == "s" && op[1] == json!(["tools", 0, "entry"]) && op[2].is_number()));
    run.submission.wait(ctx()).await.unwrap();
    run.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn streams_partial_text_as_appends() {
    let setup = setup();
    setup.settings.lock().progress.partial_interval_ms = Some(0);
    let full = "word ".repeat(50);
    let partials: Vec<Value> = (1..=5)
        .map(|n| assistant(&full[..full.len() / 5 * n]))
        .collect();
    setup
        .faux
        .push(Step::Stream(partials, 30, assistant(&full)));
    let (harness, root) = open_chat(memory(), &setup).await;
    harness.resume().unwrap();
    let commits = watch_live(&harness);
    root.submit(SubmissionDraft::input("go"), ctx())
        .await
        .unwrap()
        .wait(ctx())
        .await
        .unwrap();
    let all = commits.lock().clone();
    let appends: Vec<&Vec<Value>> = all
        .iter()
        .filter(|ops| {
            ops.len() == 1
                && ops[0][0] == "a"
                && ops[0][1] == json!(["generation", "message", "content", 0, "text"])
        })
        .collect();
    assert!(appends.len() >= 2, "{all:?}");
    let first_partial = all.iter().position(|ops| {
        ops.iter()
            .any(|op| op[0] == "s" && op[1] == json!(["generation", "message"]))
    });
    assert!(first_partial.is_some(), "{all:?}");
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn starts_calls_the_request_did_not_offer_as_done() {
    let setup = setup();
    install(
        &setup.registry,
        Extension::new("noop").with_tool(ToolRegistration::new(
            "noop",
            "noop",
            json!({"type": "object", "properties": {}}),
            |_, _, _| async { Ok(ToolExecutionResult::default()) },
        )),
    );
    setup.faux.respond([
        assistant_calls("", &[("g", "ghost", json!({})), ("b", "noop", json!({}))]),
        assistant("done"),
    ]);
    let (harness, root) = open_chat(memory(), &setup).await;
    harness.resume().unwrap();
    let commits = watch_live(&harness);
    root.submit(SubmissionDraft::input("go"), ctx())
        .await
        .unwrap()
        .wait(ctx())
        .await
        .unwrap();
    let handover = commits
        .lock()
        .iter()
        .find(|ops| {
            ops.iter()
                .any(|op| op[0] == "s" && op[1] == json!(["tools"]))
        })
        .cloned()
        .unwrap();
    let slots = handover
        .iter()
        .find(|op| op[1] == json!(["tools"]))
        .unwrap()[2]
        .clone();
    assert_eq!(slots[0]["callId"], "g");
    assert_eq!(slots[0]["name"], "ghost");
    assert_eq!(slots[0]["status"], "done");
    assert!(slots[0]["entry"].is_number());
    assert_eq!(slots[1]["callId"], "b");
    assert_eq!(slots[1]["status"], "pending");
    assert!(slots[1]["taskId"].is_number());
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn commits_the_tool_calling_answer_its_tool_tasks_the_generations_wait_and_the_tool_round_in_one_commit(
) {
    let setup = setup();
    install(
        &setup.registry,
        Extension::new("noop").with_tool(ToolRegistration::new(
            "noop",
            "noop",
            json!({"type": "object", "properties": {}}),
            |_, _, _| async { Ok(ToolExecutionResult::default()) },
        )),
    );
    setup.faux.respond([
        assistant_calls("", &[("a", "noop", json!({})), ("b", "noop", json!({}))]),
        assistant("done"),
    ]);
    let (harness, root) = open_chat(memory(), &setup).await;
    harness.resume().unwrap();
    let handover: Arc<Mutex<Option<Vec<String>>>> = Arc::default();
    {
        let handover = handover.clone();
        let _ = harness.session().subscribe_commits(move |publication, _| {
            let two_tools = publication.changes.iter().any(|change| {
                matches!(change, CommitChange::Document(DocumentCommitChange::Document { record, value: Some(value), .. })
                    if record.kind == "pi.live" && value["tools"].as_array().is_some_and(|tools| tools.len() == 2))
            });
            if two_tools && handover.lock().is_none() {
                let kinds = publication
                    .changes
                    .iter()
                    .filter_map(|change| match change {
                        CommitChange::Entry(entry) => Some(entry.kind.clone()),
                        CommitChange::Task(task) => Some(task.kind.clone()),
                        _ => None,
                    })
                    .collect();
                *handover.lock() = Some(kinds);
            }
        });
    }
    root.submit(SubmissionDraft::input("go"), ctx())
        .await
        .unwrap()
        .wait(ctx())
        .await
        .unwrap();
    let mut kinds = handover.lock().clone().expect("a handover commit");
    kinds.sort();
    assert_eq!(
        kinds,
        ["pi.assistant", "pi.generation", "pi.tool", "pi.tool"]
    );
    harness.close(ctx()).await.unwrap();
}
