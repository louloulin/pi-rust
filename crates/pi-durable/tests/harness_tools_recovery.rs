//! Port of `test/harness-tools-recovery.test.ts`. Reopen cases run over `SqliteStorage` on a temporary file.
//!
//! Differences from the TS file:
//! - "lets context derivation answer a faulted tool": the TS case faults the tool task with a result that is not
//!   strict JSON (a function in `details`), which `serde_json::Value` cannot hold. The Rust case faults the task with
//!   an `after_tool` hook that throws (`final_result` propagates the error out of the phase), which takes the same
//!   scheduler path (the task faults, no result entry is written, context derivation answers the call).
//! - The environment of the cwd case is a test-local `CwdEnv` (the Rust `ExecutionEnv` marker has no `cwd`); the bash
//!   case uses `LocalEnv` through `ToolEnv`.
//!
//! Dropped cases: none.

mod harness_more_support;
mod harness_support;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use futures::FutureExt;
use harness_more_support::*;
use harness_support::*;
use parking_lot::Mutex;
use pi_durable::env::{LocalEnv, LocalEnvOptions};
use pi_durable::harness::types::EnvFn;
use pi_durable::harness::{
    AgentChange, Change, Conversation, EnvTarget, ExecutionEnv, Harness, HarnessOptions, ModelRef,
    NamesChange, Replay, SubmissionDraft, ToolDiagnostic, ToolExecutionResult, ToolRegistration,
};
use pi_durable::storage::sqlite::{open_sqlite_storage, NodeSqliteStorageOptions};
use pi_durable::tools::{create_bash_tool, BashToolOptions, ToolEnv};
use pi_durable::types::{Storage, SubmissionStatus, TaskOutcome, TaskState};
use pi_durable::Error;
use serde_json::{json, Value};

fn sqlite_path() -> (tempfile::TempDir, PathBuf) {
    let directory = tempfile::tempdir().expect("temp dir");
    let path = directory.path().join("session.sqlite");
    (directory, path)
}

async fn open_at(path: &Path, setup: &Setup, env: Option<EnvFn>) -> (Harness, Conversation) {
    let storage: Arc<dyn Storage> = Arc::new(
        open_sqlite_storage(path, NodeSqliteStorageOptions::default())
            .await
            .expect("open sqlite"),
    );
    let settings = setup.settings.clone();
    let reports = setup.reports.clone();
    let mut options = HarnessOptions::new(setup.faux.clone(), setup.registry.clone());
    options.settings = Some(Arc::new(move || settings.lock().clone()));
    options.on_report = Some(Arc::new(move |error: &Error| {
        reports.lock().push(error.to_string())
    }));
    options.env = env;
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
    harness.resume().unwrap();
    (harness, root)
}

async fn open(path: &Path, setup: &Setup) -> (Harness, Conversation) {
    open_at(path, setup, None).await
}

async fn wait_done(harness: &Harness, id: pi_durable::ids::SubmissionId) {
    let settled = harness
        .submission(id, ctx())
        .await
        .unwrap()
        .expect("submission")
        .wait(ctx())
        .await
        .unwrap();
    assert_eq!(settled.status, SubmissionStatus::Done);
}

fn text(message: &Value) -> String {
    result_text(message)
}

/// A tool that writes output, then blocks until its invocation is cancelled the first time it runs.
/// `started` is set once the output is durable.
struct Blocking {
    registration: ToolRegistration,
    started: Latch,
    runs: Arc<AtomicUsize>,
}

fn blocking_tool(name: &str, replay: Option<Replay>) -> Blocking {
    let started = Latch::new();
    let runs = Arc::new(AtomicUsize::new(0));
    let mut registration = {
        let (started, runs) = (started.clone(), runs.clone());
        tool(name, move |_, api, context| {
            let (started, runs) = (started.clone(), runs.clone());
            async move {
                let run = runs.fetch_add(1, Ordering::SeqCst) + 1;
                out(&api, &format!("run {run}\n"));
                api.details(json!({"run": run}), &context).await?;
                if run <= 1 {
                    started.set();
                    return aborted(&context).await;
                }
                Ok(ToolExecutionResult::default())
            }
        })
    };
    registration.replay = replay;
    Blocking {
        registration,
        started,
        runs,
    }
}

const INTERRUPTED: &str =
    "<harness>\n[error] Tool work was interrupted and may have partially run\n</harness>";

#[tokio::test]
async fn answers_an_unsafe_tool_interrupted_after_intent_with_its_durable_partial_output() {
    let (_directory, path) = sqlite_path();
    let setup = setup();
    let blocking = blocking_tool("work", None);
    add_tool(&setup.registry, blocking.registration.clone());
    setup.faux.respond([call("work", "c1"), done()]);
    let (harness, root) = open(&path, &setup).await;
    let id = root
        .submit(SubmissionDraft::input("go"), ctx())
        .await
        .unwrap()
        .id;
    blocking.started.wait().await;
    let task_id = tool_task_id(&harness, &root).await;
    harness.close(ctx()).await.unwrap();

    let (harness, root) = open(&path, &setup).await;
    let record = harness.get_task(task_id, ctx()).await.unwrap().unwrap();
    match &record.state {
        TaskState::Pending { checkpoint } => {
            assert_eq!(
                *checkpoint,
                json!({"phase": "execute", "arguments": {}, "replay": "unsafe"})
            );
        }
        other => panic!("unexpected state {other:?}"),
    }
    wait_done(&harness, id).await;
    assert_eq!(blocking.runs.load(Ordering::SeqCst), 1);
    let all = results(&all_entries(&root).await);
    assert_eq!(all[0]["isError"], true);
    assert_eq!(all[0]["details"], json!({"run": 1}));
    assert_eq!(text(&all[0]), format!("run 1\n|{INTERRUPTED}"));
    assert_eq!(live(&harness, &root).await, Default::default());
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn reruns_a_tool_only_when_both_the_stored_and_the_current_replay_policy_are_safe() {
    let cases = [
        (Replay::Safe, Replay::Safe, true),
        (Replay::Safe, Replay::Unsafe, false),
        (Replay::Unsafe, Replay::Safe, false),
    ];
    for (stored, current, reruns) in cases {
        let (_directory, path) = sqlite_path();
        let setup = setup();
        let blocking = blocking_tool("work", Some(stored));
        add_tool(&setup.registry, blocking.registration.clone());
        setup.faux.respond([call("work", "c1"), done()]);
        let (harness, root) = open(&path, &setup).await;
        let id = root
            .submit(SubmissionDraft::input("go"), ctx())
            .await
            .unwrap()
            .id;
        blocking.started.wait().await;
        harness.close(ctx()).await.unwrap();

        remove_tool(&setup.registry, "work");
        add_tool(
            &setup.registry,
            ToolRegistration {
                replay: Some(current),
                ..blocking.registration.clone()
            },
        );
        let (harness, root) = open(&path, &setup).await;
        wait_done(&harness, id).await;
        let all = results(&all_entries(&root).await);
        assert_eq!(
            blocking.runs.load(Ordering::SeqCst),
            if reruns { 2 } else { 1 },
            "{stored:?} {current:?}"
        );
        assert_eq!(all[0]["isError"], !reruns, "{stored:?} {current:?}");
        if reruns {
            assert_eq!(text(&all[0]), "run 2\n");
        }
        harness.close(ctx()).await.unwrap();
    }
}

struct CwdEnv {
    cwd: String,
}

impl ExecutionEnv for CwdEnv {
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

#[tokio::test]
async fn reruns_a_safe_tool_with_the_environment_of_the_conversations_cwd_at_rerun_and_not_once_it_is_deselected(
) {
    for change in ["cwd", "deselect"] {
        let (_directory, path) = sqlite_path();
        let setup = setup();
        let cwds: Arc<Mutex<Vec<Option<String>>>> = Arc::default();
        let started = Latch::new();
        let mut work = {
            let (cwds, started) = (cwds.clone(), started.clone());
            tool("work", move |_, api, context| {
                let (cwds, started) = (cwds.clone(), started.clone());
                async move {
                    let cwd = api
                        .env
                        .as_ref()
                        .and_then(|env| env.as_any().downcast_ref::<CwdEnv>())
                        .map(|env| env.cwd.clone());
                    let first = {
                        let mut cwds = cwds.lock();
                        cwds.push(cwd);
                        cwds.len() == 1
                    };
                    if first {
                        started.set();
                        return aborted(&context).await;
                    }
                    Ok(ToolExecutionResult::default())
                }
            })
        };
        work.replay = Some(Replay::Safe);
        add_tool(&setup.registry, work);
        setup.faux.respond([call("work", "c1"), done()]);
        let env: EnvFn = Arc::new(|target: EnvTarget, _| {
            async move {
                let env: Arc<dyn ExecutionEnv> = Arc::new(CwdEnv {
                    cwd: target.cwd.unwrap_or_else(|| "/".into()),
                });
                Ok(Some(env))
            }
            .boxed()
        });
        let (harness, root) = open_at(&path, &setup, Some(env.clone())).await;
        root.configure(
            AgentChange {
                cwd: Change::Set("/one".into()),
                ..Default::default()
            },
            ctx(),
        )
        .await
        .unwrap();
        let id = root
            .submit(SubmissionDraft::input("go"), ctx())
            .await
            .unwrap()
            .id;
        started.wait().await;
        let next = if change == "cwd" {
            AgentChange {
                cwd: Change::Set("/two".into()),
                ..Default::default()
            }
        } else {
            AgentChange {
                extensions: Change::Set(NamesChange::List(vec![])),
                ..Default::default()
            }
        };
        root.configure(next, ctx()).await.unwrap();
        harness.close(ctx()).await.unwrap();

        let (harness, root) = open_at(&path, &setup, Some(env)).await;
        wait_done(&harness, id).await;
        let all = results(&all_entries(&root).await);
        if change == "cwd" {
            assert_eq!(
                *cwds.lock(),
                [Some("/one".to_owned()), Some("/two".to_owned())]
            );
            assert_eq!(all[0]["isError"], false);
        } else {
            // A tool that no longer resolves is treated as unsafe: interrupted, not rerun.
            assert_eq!(*cwds.lock(), [Some("/one".to_owned())]);
            assert!(
                text(&all[0]).contains("was interrupted"),
                "{}",
                text(&all[0])
            );
        }
        harness.close(ctx()).await.unwrap();
    }
}

#[tokio::test]
async fn reruns_before_tool_when_interrupted_before_intent_and_executes_once() {
    let (_directory, path) = sqlite_path();
    let setup = setup();
    let runs = Arc::new(AtomicUsize::new(0));
    {
        let runs = runs.clone();
        add_tool(
            &setup.registry,
            tool("work", move |_, _, _| {
                let runs = runs.clone();
                async move {
                    runs.fetch_add(1, Ordering::SeqCst);
                    Ok(ToolExecutionResult {
                        output: Some(vec![]),
                        ..Default::default()
                    })
                }
            }),
        );
    }
    let reached = Latch::new();
    let asked = Arc::new(AtomicUsize::new(0));
    let decisions: Arc<Mutex<Vec<String>>> = Arc::default();
    {
        let (reached, asked, decisions) = (reached.clone(), asked.clone(), decisions.clone());
        add_tool_hooks(
            &setup.registry,
            FnToolHooks::new().before(move |_call, api, context| {
                let (reached, asked, decisions) =
                    (reached.clone(), asked.clone(), decisions.clone());
                async move {
                    let attempt = asked.fetch_add(1, Ordering::SeqCst) + 1;
                    // A durable first-writer-wins decision survives the rerun.
                    let decision = api
                        .memo_or_set(
                            "test:decision",
                            json!(format!("attempt {attempt}")),
                            &context,
                        )
                        .await?;
                    decisions.lock().push(decision.as_str().unwrap().to_owned());
                    if attempt == 1 {
                        reached.set();
                        return aborted(&context).await;
                    }
                    Ok(None)
                }
            }),
        );
    }
    setup.faux.respond([call("work", "c1"), done()]);
    let (harness, root) = open(&path, &setup).await;
    let id = root
        .submit(SubmissionDraft::input("go"), ctx())
        .await
        .unwrap()
        .id;
    reached.wait().await;
    harness.close(ctx()).await.unwrap();

    let (harness, _root) = open(&path, &setup).await;
    wait_done(&harness, id).await;
    assert_eq!(
        (asked.load(Ordering::SeqCst), runs.load(Ordering::SeqCst)),
        (2, 1)
    );
    assert_eq!(*decisions.lock(), ["attempt 1", "attempt 1"]);
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn reruns_the_generation_tools_phase_interrupted_before_its_commit() {
    let (_directory, path) = sqlite_path();
    let setup = setup();
    add_tool(&setup.registry, noop_tool("work"));
    let reached = Latch::new();
    let observed = Arc::new(AtomicUsize::new(0));
    {
        let (reached, observed) = (reached.clone(), observed.clone());
        add_gen_hooks(
            &setup.registry,
            FnGenHooks::new().after_tools(move |_assistant, _results, _api, context| {
                let (reached, observed) = (reached.clone(), observed.clone());
                async move {
                    if observed.fetch_add(1, Ordering::SeqCst) + 1 == 1 {
                        reached.set();
                        return aborted(&context).await;
                    }
                    Ok(())
                }
            }),
        );
    }
    setup.faux.respond([call("work", "c1"), done()]);
    let (harness, root) = open(&path, &setup).await;
    let id = root
        .submit(SubmissionDraft::input("go"), ctx())
        .await
        .unwrap()
        .id;
    reached.wait().await;
    harness.close(ctx()).await.unwrap();

    let (harness, root) = open(&path, &setup).await;
    wait_done(&harness, id).await;
    assert_eq!(observed.load(Ordering::SeqCst), 2);
    assert_eq!(
        kinds(&all_entries(&root).await),
        [
            "pi.user",
            "pi.system",
            "pi.assistant",
            "pi.tool-result",
            "pi.assistant"
        ]
    );
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn answers_an_aborted_tool_with_its_partial_output_and_continues_the_run() {
    let (_directory, path) = sqlite_path();
    let setup = setup();
    let blocking = blocking_tool("work", None);
    add_tool(&setup.registry, blocking.registration.clone());
    setup.faux.respond([call("work", "c1"), done()]);
    let (harness, root) = open(&path, &setup).await;
    let submission = root
        .submit(SubmissionDraft::input("go"), ctx())
        .await
        .unwrap();
    blocking.started.wait().await;
    let task_id = tool_task_id(&harness, &root).await;
    assert_eq!(
        format!("{:?}", harness.abort_task(task_id, ctx()).await.unwrap()),
        "Marked"
    );
    match &harness.wait_for_task(task_id, ctx()).await.unwrap().state {
        TaskState::Terminal {
            outcome:
                TaskOutcome::Aborted {
                    result: Some(result),
                    ..
                },
        } => {
            assert!(result["entryId"].is_number(), "{result}");
        }
        other => panic!("unexpected state {other:?}"),
    }
    assert_eq!(
        submission.wait(ctx()).await.unwrap().status,
        SubmissionStatus::Done
    );
    let all = results(&all_entries(&root).await);
    assert_eq!(
        text(&all[0]),
        "run 1\n|<harness>\n[error] Tool work was aborted\n</harness>"
    );
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn lets_context_derivation_answer_a_faulted_tool_and_continues_the_run() {
    let (_directory, path) = sqlite_path();
    let setup = setup();
    add_tool(&setup.registry, noop_tool("bad"));
    // A throwing after_tool fails the result commit's phase, so the scheduler faults the task.
    add_tool_hooks(
        &setup.registry,
        FnToolHooks::new()
            .after(|_call, _result, _api, _context| async { Err(Error::msg("kaboom")) }),
    );
    let requests: Arc<Mutex<Vec<String>>> = Arc::default();
    setup.faux.push(Step::Message(call("bad", "c1")));
    {
        let requests = requests.clone();
        setup
            .faux
            .push(Step::With(Box::new(move |messages: &[Value]| {
                let result = messages
                    .iter()
                    .find(|message| message["role"] == "toolResult");
                requests
                    .lock()
                    .push(result.map(text).unwrap_or_else(|| "none".into()));
                done()
            })));
    }
    let (harness, root) = open(&path, &setup).await;
    let settled = root
        .submit(SubmissionDraft::input("go"), ctx())
        .await
        .unwrap()
        .wait(ctx())
        .await
        .unwrap();
    assert_eq!(settled.status, SubmissionStatus::Done);
    assert!(results(&all_entries(&root).await).is_empty());
    assert_eq!(
        *requests.lock(),
        ["Tool result unavailable: history ends before this call completed."]
    );
    let tasks = tool_tasks(&harness).await;
    let faulted = tasks
        .iter()
        .find(|task| task.kind == "pi.tool")
        .expect("tool task");
    match &faulted.state {
        TaskState::Terminal {
            outcome: TaskOutcome::Faulted { .. },
        } => {}
        other => panic!("unexpected state {other:?}"),
    }
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn answers_a_real_bash_command_interrupted_by_close_and_reopen_then_finishes_the_run() {
    let (_directory, path) = sqlite_path();
    let cwd = path.parent().unwrap().to_string_lossy().to_string();
    let setup = setup();
    add_tool(
        &setup.registry,
        create_bash_tool(BashToolOptions::default()),
    );
    setup.faux.respond([
        assistant_calls(
            "",
            &[("b", "bash", json!({"command": "echo started; sleep 30"}))],
        ),
        done(),
    ]);
    let env: EnvFn = Arc::new(move |_, _| {
        let cwd = cwd.clone();
        async move {
            let env: Arc<dyn pi_durable::env::ExecutionEnv> =
                Arc::new(LocalEnv::new(LocalEnvOptions::new(cwd)));
            let marker: Arc<dyn ExecutionEnv> = ToolEnv::shared(env);
            Ok(Some(marker))
        }
        .boxed()
    });
    let (harness, root) = open_at(&path, &setup, Some(env.clone())).await;
    let id = root
        .submit(SubmissionDraft::input("go"), ctx())
        .await
        .unwrap()
        .id;
    wait_for(|| {
        let (harness, root) = (harness.clone(), root.clone());
        async move {
            let state = live(&harness, &root).await;
            state
                .tools
                .and_then(|tools| tools.first().and_then(|slot| slot.output.clone()))
                .as_deref()
                == Some("started\n")
        }
    })
    .await;
    harness.close(ctx()).await.unwrap();

    let (harness, root) = open_at(&path, &setup, Some(env)).await;
    wait_done(&harness, id).await;
    let all = results(&all_entries(&root).await);
    assert_eq!(
        text(&all[0]),
        "started\n|<harness>\n[error] Tool bash was interrupted and may have partially run\n</harness>"
    );
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn clears_the_interrupted_attempts_progress_before_a_safe_rerun() {
    let (_directory, path) = sqlite_path();
    let setup = setup();
    let started = [Latch::new(), Latch::new()];
    let runs = Arc::new(AtomicUsize::new(0));
    let mut work = {
        let (started, runs) = (started.clone(), runs.clone());
        tool("work", move |_, api, context| {
            let (started, runs) = (started.clone(), runs.clone());
            async move {
                let run = runs.fetch_add(1, Ordering::SeqCst);
                let diagnostic = |message: &str| ToolDiagnostic {
                    severity: "info".into(),
                    message: message.into(),
                    code: None,
                };
                if run == 0 {
                    api.diagnostic(diagnostic("first a"))?;
                    api.diagnostic(diagnostic("first b"))?;
                    api.details(json!({"run": 1, "extra": true}), &context)
                        .await?;
                } else {
                    api.diagnostic(diagnostic("second"))?;
                    api.details(json!({"run": 2}), &context).await?;
                }
                started[run].set();
                aborted(&context).await
            }
        })
    };
    work.replay = Some(Replay::Safe);
    add_tool(&setup.registry, work);
    setup.faux.respond([call("work", "c1"), done()]);
    let (harness, root) = open(&path, &setup).await;
    root.submit(SubmissionDraft::input("go"), ctx())
        .await
        .unwrap();
    started[0].wait().await;
    harness.close(ctx()).await.unwrap();

    let (harness, root) = open(&path, &setup).await;
    started[1].wait().await;
    let slot = live(&harness, &root)
        .await
        .tools
        .and_then(|tools| tools.into_iter().next())
        .expect("slot");
    assert_eq!(
        serde_json::to_value(&slot.diagnostics).unwrap(),
        json!([{"severity": "info", "message": "second"}])
    );
    assert_eq!(slot.details, Some(json!({"run": 2})));
    harness.close(ctx()).await.unwrap();
}
