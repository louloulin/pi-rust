//! Port of the "tool rounds" and "tool rounds and events" groups of `test/harness-structured.test.ts` (the rest is in
//! `harness_structured.rs`).
//!
//! Changed (reason):
//! - The faulting generation and tool tasks of the TS tests come from values that are not strict JSON (a final message
//!   with a function property, `details: { fn }`). A `serde_json::Value` is always strict JSON, so the generation case
//!   faults through a model layer whose `stream` returns an error, and the tool case through a tool that panics after
//!   starting owned work (a panicking phase faults the task).
//! - "fails the Harness on a failed final commit" rejects the terminal write of the generation through a
//!   `HookStorage`; `harness.closed` is `Session::closed`, and the rejected `wait` is a `SessionFailed` error.

mod harness_boundary_support;
mod harness_more_support;
mod harness_structured_support;
mod harness_support;
mod support;

use std::sync::Arc;

use async_trait::async_trait;
use harness_boundary_support::{
    err_of, join, outcome_status, session_failed_cause, spawn, HookStorage, Hooks,
};
use harness_more_support::{
    add_gen_hooks, add_tool, calls, done, live, noop_tool, results, tool, FnGenHooks,
};
use harness_structured_support::{create_node, own_in, owned, Fx, Latch};
use harness_support::*;
use parking_lot::Mutex;
use pi_durable::harness::models::PartialSink;
use pi_durable::harness::{
    AgentChange, Change, Extension, Harness, HarnessModels, HarnessOptions, ModelInfo, ModelRef,
    Models, StreamOptions, SubmissionDraft, ToolExecutionMode, ToolExecutionResult,
    ToolRegistration,
};
use pi_durable::ids::TaskId;
use pi_durable::types::{
    ConversationOwnership, EntryDraft, StorageWrite, SubmissionStatus, TaskOutcome, TaskQuery,
    TaskState, TaskStatus,
};
use pi_durable::{Error, Result};
use serde_json::{json, Value};

async fn scan(harness: &Harness, query: TaskQuery) -> Vec<pi_durable::types::TaskRecord> {
    harness
        .commit(
            move |tx| async move { tx.scan_tasks(&query, 20, None).await.map(|page| page.items) },
            ctx(),
        )
        .await
        .unwrap()
}

async fn task_state(harness: &Harness, id: TaskId) -> TaskState {
    harness
        .get_task(id, ctx())
        .await
        .unwrap()
        .expect("task")
        .state
}

fn blocking_tool(name: &str, mode: ToolExecutionMode) -> (Latch, ToolRegistration) {
    let started = Latch::new();
    let signal = started.clone();
    let mut registration = tool(name, move |_, api, context| {
        let signal = signal.clone();
        async move {
            harness_more_support::out(&api, "partial");
            signal.set();
            harness_more_support::aborted::<ToolExecutionResult>(&context).await
        }
    });
    registration.execution_mode = Some(mode);
    (started, registration)
}

fn tool_calls(list: &[(&str, &str)]) -> Value {
    let list: Vec<(&str, Value, &str)> = list
        .iter()
        .map(|(name, id)| (*name, json!({}), *id))
        .collect();
    calls(&list)
}

async fn generation_task(
    harness: &Harness,
    conversation: &pi_durable::harness::Conversation,
) -> TaskId {
    live(harness, conversation).await.run.expect("run").task_id
}

/// Install the `test.node` task and return its `Fx`.
fn with_nodes(setup: &Setup) -> Fx {
    let fx = Fx::new();
    install(
        &setup.registry,
        Extension::new("tasks").with_task(fx.node()),
    );
    fx
}

#[tokio::test]
async fn owns_its_tool_tasks_waits_for_them_and_hands_the_run_to_a_conversation_owned_generation() {
    let setup = setup();
    add_tool(&setup.registry, noop_tool("noop"));
    setup
        .faux
        .respond([tool_calls(&[("noop", "c1"), ("noop", "c2")]), done()]);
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
    let tasks = scan(
        &harness,
        TaskQuery {
            conversation_id: Some(root.id),
            ..Default::default()
        },
    )
    .await;
    let generations: Vec<_> = tasks
        .iter()
        .filter(|task| task.kind == "pi.generation")
        .collect();
    let (first, second) = (generations[0], generations[1]);
    let owners: Vec<_> = tasks
        .iter()
        .filter(|task| task.kind == "pi.tool")
        .map(|task| task.owner)
        .collect();
    assert_eq!(owners, [Some(first.id), Some(first.id)]);
    assert_eq!(first.owner, None);
    assert_eq!(second.owner, None);
    let assistant = all_entries(&root)
        .await
        .into_iter()
        .find(|entry| entry.kind == "pi.assistant")
        .unwrap();
    assert_eq!(
        first.state,
        TaskState::Terminal {
            outcome: TaskOutcome::Completed {
                result: json!({"entryId": assistant.id})
            }
        }
    );
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn aborts_a_parallel_round_with_its_generation_tools_first_then_the_generation_with_every_result_written(
) {
    let setup = setup();
    let (one_started, one) = blocking_tool("one", ToolExecutionMode::Parallel);
    let (two_started, two) = blocking_tool("two", ToolExecutionMode::Parallel);
    add_tool(&setup.registry, one);
    add_tool(&setup.registry, two);
    setup
        .faux
        .respond([tool_calls(&[("one", "c1"), ("two", "c2")])]);
    let (harness, root) = open_chat(memory(), &setup).await;
    harness.resume().unwrap();
    let submission = root
        .submit(SubmissionDraft::input("go"), ctx())
        .await
        .unwrap();
    one_started.wait().await;
    two_started.wait().await;
    let generation = generation_task(&harness, &root).await;
    harness.abort_task(generation, ctx()).await.unwrap();
    let settled = submission.wait(ctx()).await.unwrap();
    assert_eq!(settled.status, SubmissionStatus::Unanswered);
    assert_eq!(settled.reason.as_deref(), Some("aborted"));
    let ids: Vec<_> = results(&all_entries(&root).await)
        .iter()
        .map(|message| message["toolCallId"].clone())
        .collect();
    assert_eq!(ids, [json!("c1"), json!("c2")]);
    assert_eq!(live(&harness, &root).await, Default::default());
    let record = harness.wait_for_task(generation, ctx()).await.unwrap();
    assert!(matches!(
        task_state(&harness, record.id).await,
        TaskState::Terminal {
            outcome: TaskOutcome::Aborted { .. }
        }
    ));
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn answers_the_unstarted_calls_of_an_aborted_sequential_round_with_aborted_results_in_call_order(
) {
    let setup = setup();
    let (one_started, one) = blocking_tool("one", ToolExecutionMode::Sequential);
    add_tool(&setup.registry, one);
    add_tool(
        &setup.registry,
        blocking_tool("two", ToolExecutionMode::Sequential).1,
    );
    setup
        .faux
        .respond([tool_calls(&[("one", "c1"), ("two", "c2"), ("two", "c3")])]);
    let (harness, root) = open_chat(memory(), &setup).await;
    harness.resume().unwrap();
    let submission = root
        .submit(SubmissionDraft::input("go"), ctx())
        .await
        .unwrap();
    one_started.wait().await;
    let slots: Vec<bool> = live(&harness, &root)
        .await
        .tools
        .unwrap()
        .iter()
        .map(|slot| slot.task_id.is_some())
        .collect();
    assert_eq!(slots, [true, false, false]);
    let generation = generation_task(&harness, &root).await;
    harness.abort_task(generation, ctx()).await.unwrap();
    let settled = submission.wait(ctx()).await.unwrap();
    assert_eq!(settled.status, SubmissionStatus::Unanswered);
    assert_eq!(settled.reason.as_deref(), Some("aborted"));
    let messages = results(&all_entries(&root).await);
    let ids: Vec<_> = messages
        .iter()
        .map(|message| message["toolCallId"].clone())
        .collect();
    assert_eq!(ids, [json!("c1"), json!("c2"), json!("c3")]);
    assert!(messages
        .iter()
        .all(|message| message["isError"] == json!(true)));
    assert_eq!(
        messages[1]["content"],
        json!([{"type": "text", "text": "<harness>\n[error] Tool two was aborted\n</harness>"}])
    );
    assert_eq!(harness_more_support::tool_tasks(&harness).await.len(), 1);
    harness.close(ctx()).await.unwrap();
}

/// Events delivered to a started stream, in order.
struct Listener {
    stream: pi_durable::harness::AgentEventStream,
    events: Arc<Mutex<Vec<Value>>>,
}

impl Listener {
    async fn new(conversation: &pi_durable::harness::Conversation) -> Listener {
        let stream = conversation.watch_events(ctx()).await.unwrap();
        let events: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = events.clone();
        stream
            .start(move |batch, _| {
                let sink = sink.clone();
                Box::pin(async move {
                    sink.lock().extend(batch);
                    Ok(())
                })
            })
            .unwrap();
        Listener { stream, events }
    }

    fn types(&self, prefix: &str) -> Vec<String> {
        self.events
            .lock()
            .iter()
            .filter_map(|event| event["type"].as_str())
            .filter(|kind| kind.starts_with(prefix))
            .map(str::to_owned)
            .collect()
    }

    fn count(&self, kind: &str) -> usize {
        self.events
            .lock()
            .iter()
            .filter(|event| event["type"] == kind)
            .count()
    }

    /// Event types, with tool ends and message ends labelled by call ID and whether an entry came along.
    fn labels(&self) -> Vec<String> {
        self.events
            .lock()
            .iter()
            .filter_map(|event| match event["type"].as_str()? {
                "tool_execution_end" => Some(format!(
                    "end:{}:{}",
                    event["toolCallId"].as_str().unwrap_or(""),
                    event.get("entry").is_some_and(|entry| !entry.is_null())
                )),
                "message_end" => {
                    let message = &event["entry"]["model"][0];
                    Some(if message["role"] == "toolResult" {
                        format!("result:{}", message["toolCallId"].as_str().unwrap_or(""))
                    } else {
                        format!("message:{}", message["role"].as_str().unwrap_or(""))
                    })
                }
                _ => None,
            })
            .collect()
    }
}

/// Start `hooked` work owned by the generation, from its `afterTools` hook.
fn hook_node_after_tools(setup: &Setup, fx: &Fx, harness: &Arc<Mutex<Option<Harness>>>) {
    let (fx, harness) = (fx.clone(), harness.clone());
    add_gen_hooks(
        &setup.registry,
        FnGenHooks::new().after_tools(move |_, _, api, context| {
            let (fx, harness) = (fx.clone(), harness.clone());
            async move {
                let harness = harness.lock().clone().expect("harness");
                let task = api.task_id;
                harness
                    .commit(
                        move |tx| async move {
                            tx.create_task(&fx.node(), json!({"name": "hooked"}), owned(task))
                                .await
                        },
                        &context,
                    )
                    .await?;
                Ok(())
            }
        }),
    );
}

#[tokio::test]
async fn ends_a_turn_at_the_generations_hold_before_its_successors_turn_starts() {
    let setup = setup();
    let fx = with_nodes(&setup);
    add_tool(&setup.registry, noop_tool("noop"));
    let opened: Arc<Mutex<Option<Harness>>> = Arc::new(Mutex::new(None));
    hook_node_after_tools(&setup, &fx, &opened);
    setup.faux.respond([tool_calls(&[("noop", "c1")]), done()]);
    let (harness, root) = open_chat(memory(), &setup).await;
    *opened.lock() = Some(harness.clone());
    harness.resume().unwrap();
    let listener = Listener::new(&root).await;
    root.submit(SubmissionDraft::input("go"), ctx())
        .await
        .unwrap()
        .wait(ctx())
        .await
        .unwrap();
    let first = scan(
        &harness,
        TaskQuery {
            kind: Some("pi.generation".into()),
            ..Default::default()
        },
    )
    .await
    .remove(0);
    assert_eq!(
        task_state(&harness, first.id).await.status(),
        TaskStatus::Completing
    );
    wait_for(|| {
        let turns = listener.types("turn_").len();
        async move { turns == 4 }
    })
    .await;
    assert_eq!(
        listener.types("turn_"),
        ["turn_start", "turn_end", "turn_start", "turn_end"]
    );
    fx.open("hooked");
    let record = harness.wait_for_task(first.id, ctx()).await.unwrap();
    assert_eq!(outcome_status(&record), "completed");
    assert_eq!(listener.types("turn_").len(), 4);
    listener.stream.stop().await;
    harness.close(ctx()).await.unwrap();
}

/// Models whose `stream` emits one partial, then fails: the generation task faults.
struct FailingModels(Arc<Faux>);

#[async_trait]
impl HarnessModels for FailingModels {
    fn get_model(&self, provider: &str, model_id: &str) -> Option<ModelInfo> {
        self.0.get_model(provider, model_id)
    }

    async fn stream(
        &self,
        _: &ModelInfo,
        _: &[Value],
        _: &StreamOptions,
        on_partial: PartialSink<'_>,
    ) -> Result<Value> {
        on_partial(&assistant("partial"));
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        Err(Error::msg("final message is not strict JSON"))
    }
}

/// Rejects, once, the commit that makes the task in `target` terminal.
struct RejectFinalize {
    target: Mutex<Option<TaskId>>,
}

#[async_trait]
impl Hooks for RejectFinalize {
    async fn commit(&self, writes: &[StorageWrite]) -> Result<()> {
        let target = *self.target.lock();
        let finalizes = writes.iter().any(|write| match write {
            StorageWrite::Task { value } => {
                Some(value.id) == target && matches!(value.state, TaskState::Terminal { .. })
            }
            _ => false,
        });
        if finalizes {
            *self.target.lock() = None;
            return Err(Error::msg("disk gone"));
        }
        Ok(())
    }
}

async fn open_with_models(
    storage: Arc<dyn pi_durable::types::Storage>,
    setup: &Setup,
    models: Models,
) -> (Harness, pi_durable::harness::Conversation) {
    let settings = setup.settings.clone();
    let reports = setup.reports.clone();
    let mut options = HarnessOptions::new(models, setup.registry.clone());
    options.settings = Some(Arc::new(move || settings.lock().clone()));
    options.on_report = Some(Arc::new(move |error: &Error| {
        reports.lock().push(error.to_string())
    }));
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
async fn keeps_run_control_with_a_faulted_generation_until_its_owned_work_drains_and_fails_the_harness_on_a_failed_final_commit(
) {
    let setup = setup();
    // No retry: the failing stream faults the generation at once.
    setup.settings.lock().retry.enabled = Some(false);
    let fx = with_nodes(&setup);
    fx.script_abort("hooked", {
        let fx = fx.clone();
        move |runtime, context| {
            let fx = fx.clone();
            async move {
                fx.gates.wait("abort.hooked").await;
                harness_structured_support::set(
                    &runtime,
                    &context,
                    harness_boundary_support::aborted_next(None),
                )
                .await
            }
        }
    });
    let opened: Arc<Mutex<Option<Harness>>> = Arc::new(Mutex::new(None));
    {
        let (fx, opened) = (fx.clone(), opened.clone());
        add_gen_hooks(
            &setup.registry,
            FnGenHooks::new().before_request(move |_, api, context| {
                let (fx, opened) = (fx.clone(), opened.clone());
                async move {
                    let harness = opened.lock().clone().expect("harness");
                    let task = api.task_id;
                    harness
                        .commit(move |tx| async move { create_node(&tx, &fx, "hooked", owned(task)).await }, &context)
                        .await?;
                    Ok(None)
                }
            }),
        );
    }
    let hooks = Arc::new(RejectFinalize {
        target: Mutex::new(None),
    });
    let storage = HookStorage::new(hooks.clone());
    let failing: Models = Arc::new(FailingModels(setup.faux.clone()));
    let (harness, root) = open_with_models(storage.clone(), &setup, failing).await;
    *opened.lock() = Some(harness.clone());
    harness.resume().unwrap();
    let submission = root
        .submit(SubmissionDraft::input("hi"), ctx())
        .await
        .unwrap();
    let generation = {
        let (harness, root) = (harness.clone(), root.clone());
        wait_value(|| {
            let (harness, root) = (harness.clone(), root.clone());
            async move {
                let generation = live(&harness, &root).await.run?.task_id;
                (task_state(&harness, generation).await.status() == TaskStatus::Completing)
                    .then_some(generation)
            }
        })
        .await
    };
    let state = task_state(&harness, generation).await;
    assert!(
        matches!(
            state,
            TaskState::Completing {
                outcome: TaskOutcome::Faulted { .. }
            }
        ),
        "{state:?}"
    );
    let waiting = spawn({
        let id = submission.id;
        let (harness, root) = (harness.clone(), root.clone());
        async move {
            let _ = root;
            harness
                .submission(id, ctx())
                .await
                .unwrap()
                .unwrap()
                .wait(ctx())
                .await
        }
    });
    assert!(!harness_boundary_support::settled(&waiting).await);
    assert_eq!(
        live(&harness, &root).await.run.map(|run| run.task_id),
        Some(generation)
    );
    // The faulted outcome is cancellation intent: the hooked work is aborted, then the run settles.
    {
        let fx = fx.clone();
        wait_for(|| {
            let fx = fx.clone();
            async move { fx.logged("abort:hooked") }
        })
        .await;
    }
    *hooks.target.lock() = Some(generation);
    fx.open("abort.hooked");
    // The final commit, with the run's cleanup, fails: nothing of the cleanup lands, and the Harness fails.
    match harness.session().closed().await {
        pi_durable::types::SessionEnd::Failed(error) => assert_eq!(error.to_string(), "disk gone"),
        pi_durable::types::SessionEnd::Closed => panic!("the session closed without failing"),
    }
    let rejected = err_of(join(waiting).await);
    assert_eq!(session_failed_cause(&rejected), "disk gone");
    harness.close(ctx()).await.unwrap();
    // Reopening finalizes the run; the partial becomes one aborted entry.
    storage.inner.reopen();
    let (reopened, reopened_root) = open_chat(storage.clone(), &setup).await;
    reopened.resume().unwrap();
    let again = reopened
        .submission(submission.id, ctx())
        .await
        .unwrap()
        .unwrap()
        .wait(ctx())
        .await
        .unwrap();
    assert_eq!(again.status, SubmissionStatus::Unanswered);
    assert_eq!(again.reason.as_deref(), Some("faulted"));
    assert_eq!(live(&reopened, &reopened_root).await, Default::default());
    assert_eq!(
        kinds(&all_entries(&reopened_root).await),
        ["pi.user", "pi.assistant"]
    );
    reopened.close(ctx()).await.unwrap();
}

// ─── Tool rounds and events ─────────────────────────────────────────────────

#[tokio::test]
async fn ends_an_aborted_sequential_rounds_unstarted_calls_with_their_result_entries_right_before_them(
) {
    let setup = setup();
    let (one_started, one) = blocking_tool("one", ToolExecutionMode::Sequential);
    add_tool(&setup.registry, one);
    add_tool(
        &setup.registry,
        blocking_tool("two", ToolExecutionMode::Sequential).1,
    );
    setup
        .faux
        .respond([tool_calls(&[("one", "c1"), ("two", "c2"), ("two", "c3")])]);
    let (harness, root) = open_chat(memory(), &setup).await;
    harness.resume().unwrap();
    let listener = Listener::new(&root).await;
    let submission = root
        .submit(SubmissionDraft::input("go"), ctx())
        .await
        .unwrap();
    one_started.wait().await;
    harness
        .abort_task(generation_task(&harness, &root).await, ctx())
        .await
        .unwrap();
    submission.wait(ctx()).await.unwrap();
    wait_for(|| {
        let has = listener.labels().contains(&"result:c3".to_owned());
        async move { has }
    })
    .await;
    let labels: Vec<String> = listener
        .labels()
        .into_iter()
        .filter(|label| !label.starts_with("message:"))
        .collect();
    assert_eq!(
        labels,
        [
            "end:c1:true",
            "result:c1",
            "end:c2:true",
            "result:c2",
            "end:c3:true",
            "result:c3"
        ]
    );
    listener.stream.stop().await;
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn emits_one_turn_end_per_generation_also_for_a_stream_attached_while_it_holds() {
    let setup = setup();
    let fx = with_nodes(&setup);
    add_tool(&setup.registry, noop_tool("noop"));
    let opened: Arc<Mutex<Option<Harness>>> = Arc::new(Mutex::new(None));
    hook_node_after_tools(&setup, &fx, &opened);
    setup.faux.respond([tool_calls(&[("noop", "c1")]), done()]);
    let (harness, root) = open_chat(memory(), &setup).await;
    *opened.lock() = Some(harness.clone());
    harness.resume().unwrap();
    let early = Listener::new(&root).await;
    root.submit(SubmissionDraft::input("go"), ctx())
        .await
        .unwrap()
        .wait(ctx())
        .await
        .unwrap();
    let late = Listener::new(&root).await;
    fx.open("hooked");
    let first = scan(
        &harness,
        TaskQuery {
            kind: Some("pi.generation".into()),
            ..Default::default()
        },
    )
    .await
    .remove(0);
    harness.wait_for_task(first.id, ctx()).await.unwrap();
    let id = root.id;
    root.commit(
        move |tx| async move {
            tx.append_entry(id, EntryDraft::new("note"))
                .await
                .map(|_| ())
        },
        ctx(),
    )
    .await
    .unwrap();
    wait_for(|| {
        let seen = late.count("entry_appended") > 0;
        async move { seen }
    })
    .await;
    assert_eq!(early.count("turn_end"), 2);
    assert_eq!(late.count("turn_end"), 0);
    early.stream.stop().await;
    late.stream.stop().await;
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn lets_a_tool_that_owns_live_work_finish_its_call_at_the_hold_while_the_generation_waits_for_its_final_commit(
) {
    let setup = setup();
    let fx = with_nodes(&setup);
    {
        let fx = fx.clone();
        add_tool(
            &setup.registry,
            tool("delegate", move |_, api, context| {
                let fx = fx.clone();
                async move {
                    let task = api.task_id;
                    api.commit(
                        move |tx| async move {
                            let child = tx
                                .create_conversation(ConversationOwnership::Task(task))
                                .await?;
                            create_node(&tx, &fx, "sub", own_in(child.id)).await?;
                            Ok(())
                        },
                        &context,
                    )
                    .await?;
                    Ok(ToolExecutionResult::text("started"))
                }
            }),
        );
    }
    setup
        .faux
        .respond([tool_calls(&[("delegate", "c1")]), done()]);
    let (harness, root) = open_chat(memory(), &setup).await;
    harness.resume().unwrap();
    let listener = Listener::new(&root).await;
    let submission = root
        .submit(SubmissionDraft::input("go"), ctx())
        .await
        .unwrap();
    {
        let (harness, root) = (harness.clone(), root.clone());
        wait_for(|| {
            let (harness, root) = (harness.clone(), root.clone());
            async move {
                live(&harness, &root)
                    .await
                    .tools
                    .is_some_and(|tools| tools.first().is_some_and(|slot| slot.status == "done"))
            }
        })
        .await;
    }
    let snapshot = live(&harness, &root).await;
    let slot = snapshot.tools.as_ref().unwrap()[0].clone();
    assert!(slot.entry.is_some());
    assert_eq!(
        task_state(&harness, slot.task_id.unwrap()).await.status(),
        TaskStatus::Completing
    );
    assert_eq!(
        task_state(&harness, snapshot.run.as_ref().unwrap().task_id)
            .await
            .status(),
        TaskStatus::Waiting
    );
    wait_for(|| {
        let has = listener.labels().contains(&"end:c1:true".to_owned());
        async move { has }
    })
    .await;
    let waiting = spawn({
        let id = submission.id;
        let harness = harness.clone();
        async move {
            harness
                .submission(id, ctx())
                .await
                .unwrap()
                .unwrap()
                .wait(ctx())
                .await
        }
    });
    assert!(!harness_boundary_support::settled(&waiting).await);
    fx.open("sub");
    assert_eq!(join(waiting).await.unwrap().status, SubmissionStatus::Done);
    let record = harness
        .wait_for_task(slot.task_id.unwrap(), ctx())
        .await
        .unwrap();
    assert_eq!(outcome_status(&record), "completed");
    listener.stream.stop().await;
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn holds_a_faulted_tools_slot_and_task_failed_until_the_work_it_owns_drained() {
    let setup = setup();
    let fx = with_nodes(&setup);
    fx.slow_abort("held");
    {
        let fx = fx.clone();
        add_tool(
            &setup.registry,
            tool("broken", move |_, api, context| {
                let fx = fx.clone();
                async move {
                    let task = api.task_id;
                    api.commit(
                        move |tx| async move {
                            create_node(&tx, &fx, "held", owned(task)).await.map(|_| ())
                        },
                        &context,
                    )
                    .await?;
                    // A panicking phase faults the task (the TS result was not strict JSON).
                    if task.0 > 0 {
                        panic!("broken tool");
                    }
                    Ok(ToolExecutionResult::default())
                }
            }),
        );
    }
    setup
        .faux
        .respond([tool_calls(&[("broken", "c1")]), done()]);
    let (harness, root) = open_chat(memory(), &setup).await;
    harness.resume().unwrap();
    let listener = Listener::new(&root).await;
    let submission = root
        .submit(SubmissionDraft::input("go"), ctx())
        .await
        .unwrap();
    {
        let fx = fx.clone();
        wait_for(|| {
            let fx = fx.clone();
            async move { fx.logged("abort:held") }
        })
        .await;
    }
    let snapshot = live(&harness, &root).await;
    let slot = snapshot.tools.unwrap()[0].clone();
    let tool_task = slot.task_id.unwrap();
    let state = task_state(&harness, tool_task).await;
    assert!(
        matches!(
            state,
            TaskState::Completing {
                outcome: TaskOutcome::Faulted { .. }
            }
        ),
        "{state:?}"
    );
    assert_ne!(slot.status, "done");
    assert_eq!(listener.count("task_failed"), 0);
    fx.open("abort.held");
    assert_eq!(
        submission.wait(ctx()).await.unwrap().status,
        SubmissionStatus::Done
    );
    let record = harness.wait_for_task(tool_task, ctx()).await.unwrap();
    assert_eq!(outcome_status(&record), "faulted");
    wait_for(|| {
        let seen = listener.count("task_failed") > 0;
        async move { seen }
    })
    .await;
    assert!(
        listener.labels().contains(&"end:c1:false".to_owned()),
        "{:?}",
        listener.labels()
    );
    listener.stream.stop().await;
    harness.close(ctx()).await.unwrap();
}
