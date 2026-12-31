//! Port of `test/harness-task-graph.test.ts`: the task graph mount (`Harness::task_graph` / `watch_task_graph`).
//!
//! Not ported: the SQLite-reopen variant of "builds from committed tasks" runs over a reopened `MemoryStorage` instead
//! (same committed records and owner edges), and reference identity (`toBe`) assertions use `Arc::ptr_eq`.

mod harness_support;

use std::sync::Arc;
use std::time::Duration;

use harness_support::*;
use parking_lot::Mutex;
use pi_chord::context::{with_abort_signal, AbortController};
use pi_chord::delta::{apply_immutable, Op};
use pi_durable::harness::scheduler::AbortTaskResult;
use pi_durable::harness::{
    define_task, Extension, NextTaskState, Task, TaskGraph, TaskInspectionState,
};
use pi_durable::storage::MemoryStorage;
use pi_durable::types::{ConversationOwnership, JoinPolicy, TaskOptions, TaskOwnership};
use serde_json::{json, Value};
use tokio::sync::Notify;

async fn flush() {
    tokio::time::sleep(Duration::from_millis(20)).await;
}

/// A parent that creates a child task and two conversations it owns, waits for the child, creates a second child, and
/// completes while that child is still live, so its outcome is held as `completing`.
fn family(child_gate: Arc<Notify>, late_gate: Arc<Notify>) -> (Task, Task) {
    let child = define_task(
        "test.graph-child",
        1,
        |_| Ok(json!({"phase": "work"})),
        |_task, runtime, context| async move {
            runtime
                .commit(
                    |_, _| async { Ok(Some(NextTaskState::aborted(None))) },
                    &context,
                )
                .await
        },
    )
    .phase("work", move |task, runtime, context| {
        let (child_gate, late_gate) = (child_gate.clone(), late_gate.clone());
        async move {
            let late = task.input["late"].as_bool().unwrap_or(false);
            if late {
                late_gate.notified().await;
            } else {
                child_gate.notified().await;
            }
            runtime
                .commit(
                    |_, _| async { Ok(Some(NextTaskState::completed(&Value::Null)?)) },
                    &context,
                )
                .await
        }
    })
    .build();
    let parent = define_task(
        "test.graph-parent",
        1,
        |_| Ok(json!({"phase": "spawn"})),
        |_task, runtime, context| async move {
            runtime
                .commit(
                    |_, _| async { Ok(Some(NextTaskState::aborted(None))) },
                    &context,
                )
                .await
        },
    )
    .phase("spawn", {
        let child = child.clone();
        move |task, runtime, context| {
            let child = child.clone();
            async move {
                let owner = task.id;
                // Two conversations in a commit that leaves the parent's record unchanged.
                runtime
                    .commit(
                        move |tx, _| async move {
                            tx.create_conversation(ConversationOwnership::Task(owner))
                                .await?;
                            tx.create_conversation(ConversationOwnership::Task(owner))
                                .await?;
                            Ok(None)
                        },
                        &context,
                    )
                    .await?;
                runtime
                    .commit(
                        move |tx, _| async move {
                            let id = tx
                                .create_task(
                                    &child,
                                    json!({"late": false}),
                                    TaskOptions::new(TaskOwnership::Task(owner)),
                                )
                                .await?;
                            Ok(Some(NextTaskState::waiting(
                                &json!({"phase": "join", "child": id}),
                                vec![id],
                                JoinPolicy::AllSettled,
                            )?))
                        },
                        &context,
                    )
                    .await
            }
        }
    })
    .phase("join", {
        let child = child.clone();
        move |task, runtime, context| {
            let child = child.clone();
            async move {
                let owner = task.id;
                runtime
                    .commit(
                        move |tx, _| async move {
                            tx.create_task(
                                &child,
                                json!({"late": true}),
                                TaskOptions::new(TaskOwnership::Task(owner)),
                            )
                            .await?;
                            Ok(Some(NextTaskState::running(&json!({"phase": "finish"}))?))
                        },
                        &context,
                    )
                    .await
            }
        }
    })
    .phase("finish", |_task, runtime, context| async move {
        runtime
            .commit(
                |_, _| async { Ok(Some(NextTaskState::completed(&Value::Null)?)) },
                &context,
            )
            .await
    })
    .build();
    (parent, child)
}

fn typed(value: &Value) -> TaskGraph {
    TaskGraph::from_value(value).unwrap()
}

/// Node states by task kind, for compact assertions.
fn statuses(value: &Value) -> std::collections::BTreeMap<String, String> {
    value["tasks"]
        .as_object()
        .unwrap()
        .values()
        .map(|node| {
            (
                format!("{}#{}", node["kind"].as_str().unwrap(), node["id"]),
                node["state"]["status"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

fn child_id(value: &Value) -> Option<String> {
    value["tasks"]
        .as_object()
        .unwrap()
        .values()
        .find(|node| node["kind"] == "test.graph-child")
        .map(|node| node["id"].to_string())
}

#[tokio::test]
async fn follows_every_live_task_through_its_statuses_owner_edges_and_owned_conversations() {
    let setup = setup();
    let (child_gate, late_gate) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let (parent_task, child_task) = family(child_gate.clone(), late_gate.clone());
    install(
        &setup.registry,
        Extension::new("tasks")
            .with_task(parent_task.clone())
            .with_task(child_task),
    );
    let (harness, root) = open_chat(memory(), &setup).await;
    let seen: Arc<Mutex<Vec<Arc<Value>>>> = Arc::new(Mutex::new(Vec::new()));
    let observe = |harness: pi_durable::harness::Harness, seen: Arc<Mutex<Vec<Arc<Value>>>>| async move {
        let opened = harness.task_graph(ctx()).await.unwrap();
        let _ = opened.subscribe(move |value, _, delivery| {
            if delivery.kind == pi_durable::session::DeliveryKind::Update {
                if let Some(value) = value {
                    seen.lock().push(value.clone());
                }
            }
        });
        opened
    };
    let mut graph = observe(harness.clone(), seen.clone()).await;
    assert_eq!(*graph.value().unwrap(), json!({"tasks": {}}));

    let parent = root
        .commit(
            move |tx| async move {
                tx.create_task(
                    &parent_task,
                    Value::Null,
                    TaskOptions::new(TaskOwnership::Conversation),
                )
                .await
            },
            ctx(),
        )
        .await
        .unwrap();
    flush().await;
    assert_eq!(
        graph.value().unwrap()["tasks"][parent.to_string()],
        json!({
            "id": parent, "kind": "test.graph-parent", "conversationId": root.id, "background": false,
            "abortRequested": false, "state": {"status": "pending", "phase": "spawn"}, "conversations": [],
        })
    );

    harness.resume().unwrap();
    {
        let graph = graph.clone();
        wait_for(move || {
            let value = graph.value().unwrap();
            let done = value["tasks"].as_object().unwrap().len() == 2
                && child_id(&value).is_some_and(|id| {
                    statuses(&value)[&format!("test.graph-child#{id}")] == "running"
                });
            async move { done }
        })
        .await;
    }
    let value = graph.value().unwrap();
    let first: u64 = child_id(&value).unwrap().parse().unwrap();
    let parent_node = value["tasks"][parent.to_string()].clone();
    assert_eq!(
        parent_node["state"],
        json!({"status": "waiting", "phase": "join", "on": [first], "policy": "allSettled"})
    );
    let conversations = parent_node["conversations"].as_array().unwrap().clone();
    assert_eq!(conversations.len(), 2);
    let mut sorted = conversations.clone();
    sorted.sort_by_key(|id| id.as_u64());
    assert_eq!(sorted, conversations);
    assert_eq!(value["tasks"][first.to_string()]["owner"], json!(parent));
    assert_eq!(
        value["tasks"][first.to_string()]["conversationId"],
        json!(root.id)
    );

    // The advanced value equals a fresh build from Storage once the last observer left.
    let rebuild = |graph: pi_durable::session::DocumentState| {
        let harness = harness.clone();
        let seen = seen.clone();
        async move {
            let advanced = graph.value().unwrap();
            graph.dispose();
            let next = observe(harness, seen).await;
            let rebuilt = next.value().unwrap();
            assert!(!Arc::ptr_eq(&rebuilt, &advanced));
            assert_eq!(*rebuilt, *advanced);
            next
        }
    };
    graph = rebuild(graph).await;

    child_gate.notify_one();
    // The parent completes while the late child lives: its outcome is held.
    {
        let graph = graph.clone();
        wait_for(move || {
            let held = graph.value().unwrap()["tasks"][parent.to_string()]["state"]["status"]
                == "completing";
            async move { held }
        })
        .await;
    }
    let value = graph.value().unwrap();
    assert_eq!(
        value["tasks"][parent.to_string()]["state"],
        json!({"status": "completing", "outcome": "completed"})
    );
    assert!(value["tasks"].get(first.to_string()).is_none());
    // Owned conversations stay listed while the owner lives.
    assert_eq!(
        value["tasks"][parent.to_string()]["conversations"],
        parent_node["conversations"]
    );
    graph = rebuild(graph).await;

    late_gate.notify_one();
    harness.wait_for_task(parent, ctx()).await.unwrap();
    flush().await;
    assert_eq!(*graph.value().unwrap(), json!({"tasks": {}}));
    // Every revision is one commit that changed a node; none repeats its predecessor.
    let seen = seen.lock().clone();
    for pair in seen.windows(2) {
        assert_ne!(pair[0], pair[1]);
    }
    // The commit that created the two conversations published one revision setting them.
    assert!(seen.iter().any(|value| typed(value)
        .tasks
        .get(&parent.to_string())
        .is_some_and(|node| node.conversations.len() == 2)));
    graph.dispose();
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn builds_from_committed_tasks_shows_surviving_tasks_as_pending_after_reopen_and_marks_aborts(
) {
    let setup = setup();
    let gate = Arc::new(Notify::new());
    let work = define_task(
        "test.graph-work",
        1,
        |_| Ok(json!({"phase": "work"})),
        |_task, runtime, context| async move {
            runtime
                .commit(
                    |_, _| async { Ok(Some(NextTaskState::aborted(Some("test".into())))) },
                    &context,
                )
                .await
        },
    )
    .phase("work", {
        let gate = gate.clone();
        move |_task, runtime, context| {
            let gate = gate.clone();
            async move {
                tokio::select! {
                    _ = gate.notified() => {}
                    _ = runtime.signal().wait() => return Err(pi_durable::Error::msg("aborted")),
                }
                runtime
                    .commit(
                        |_, _| async { Ok(Some(NextTaskState::completed(&Value::Null)?)) },
                        &context,
                    )
                    .await
            }
        }
    })
    .build();
    install(
        &setup.registry,
        Extension::new("tasks").with_task(work.clone()),
    );
    let storage = Arc::new(MemoryStorage::new());
    let (first, first_root) = open_chat(storage.clone(), &setup).await;
    let (foreground, background, owned) = first_root
        .commit(
            {
                let work = work.clone();
                move |tx| async move {
                    let foreground = tx
                        .create_task(
                            &work,
                            Value::Null,
                            TaskOptions::new(TaskOwnership::Conversation),
                        )
                        .await?;
                    let mut options = TaskOptions::new(TaskOwnership::Conversation);
                    options.background = Some(true);
                    let background = tx.create_task(&work, Value::Null, options).await?;
                    let owned = tx
                        .create_conversation(ConversationOwnership::Task(foreground))
                        .await?;
                    Ok((foreground, background, owned.id))
                }
            },
            ctx(),
        )
        .await
        .unwrap();
    first.resume().unwrap();
    {
        let first = first.clone();
        wait_for(move || {
            let first = first.clone();
            async move {
                first
                    .inspect(ctx())
                    .await
                    .unwrap()
                    .tasks
                    .iter()
                    .all(|task| task.state == TaskInspectionState::Running)
            }
        })
        .await;
    }
    let running = first.task_graph(ctx()).await.unwrap();
    let expected: std::collections::BTreeMap<String, String> = [
        (
            format!("test.graph-work#{foreground}"),
            "running".to_owned(),
        ),
        (
            format!("test.graph-work#{background}"),
            "running".to_owned(),
        ),
    ]
    .into_iter()
    .collect();
    assert_eq!(statuses(&running.value().unwrap()), expected);
    first.close(ctx()).await.unwrap();

    // Acquired after reopen: built from the committed records and owner edges; open reconciled running to pending.
    storage.reopen();
    let harness = open(storage.clone(), &setup).await;
    let watch = harness.watch_task_graph(ctx()).await.unwrap();
    let initial = watch.value().unwrap();
    let pending: std::collections::BTreeMap<String, String> = expected
        .keys()
        .map(|key| (key.clone(), "pending".to_owned()))
        .collect();
    assert_eq!(statuses(&initial), pending);
    assert_eq!(
        initial["tasks"][foreground.to_string()]["conversations"],
        json!([owned])
    );
    assert_eq!(
        initial["tasks"][background.to_string()]["background"],
        json!(true)
    );

    // Exact frames: replaying their operations from the acquisition revision gives each delivered value.
    let replica: Arc<Mutex<Value>> = Arc::new(Mutex::new((*initial).clone()));
    let frames: Arc<Mutex<Vec<Vec<Value>>>> = Arc::new(Mutex::new(Vec::new()));
    {
        let (replica, frames) = (replica.clone(), frames.clone());
        watch
            .start(move |value, ops: Vec<Op>, _| {
                let (replica, frames) = (replica.clone(), frames.clone());
                Box::pin(async move {
                    let mut replica = replica.lock();
                    *replica = apply_immutable(Some(replica.clone()), &ops).unwrap();
                    assert_eq!(&*replica, &*value.unwrap());
                    frames.lock().push(ops.iter().map(Op::to_json).collect());
                    Ok(())
                })
            })
            .unwrap();
    }
    harness.resume().unwrap();
    {
        let watch = watch.clone();
        wait_for(move || {
            let running = watch.value().unwrap()["tasks"][background.to_string()]["state"]
                ["status"]
                == "running";
            async move { running }
        })
        .await;
    }
    assert_eq!(
        harness.abort_task(background, ctx()).await.unwrap(),
        AbortTaskResult::Marked
    );
    harness.wait_for_task(background, ctx()).await.unwrap();
    flush().await;
    let frames = frames.lock().clone();
    assert!(frames.iter().any(|ops| ops.len() == 1
        && ops[0][0] == "s"
        && ops[0][1] == json!(["tasks", background.to_string()])
        && ops[0][2]["abortRequested"] == true));
    assert_eq!(
        frames.last().unwrap(),
        &vec![json!(["d", ["tasks", background.to_string()]])]
    );
    let keys: Vec<String> = replica.lock()["tasks"]
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    assert_eq!(keys, vec![foreground.to_string()]);
    watch.stop().await;
    gate.notify_one();
    harness.wait_for_task(foreground, ctx()).await.unwrap();
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn lists_owned_conversations_in_id_order_whatever_order_one_commit_creates_them_in() {
    let setup = setup();
    let gate = Arc::new(Notify::new());
    let created: Arc<Mutex<Vec<u64>>> = Arc::new(Mutex::new(Vec::new()));
    let spawner = define_task(
        "test.graph-spawner",
        1,
        |_| Ok(json!({"phase": "spawn"})),
        |_task, runtime, context| async move {
            runtime
                .commit(
                    |_, _| async { Ok(Some(NextTaskState::aborted(None))) },
                    &context,
                )
                .await
        },
    )
    .phase("spawn", {
        let (gate, created) = (gate.clone(), created.clone());
        move |task, runtime, context| {
            let (gate, created) = (gate.clone(), created.clone());
            async move {
                let owner = task.id;
                let at: u64 = task.input["at"].as_u64().unwrap();
                let conversation = runtime.conversation_id();
                let created_in = created.clone();
                runtime
                    .commit(
                        move |tx, _| async move {
                            let fresh = tx
                                .create_conversation(ConversationOwnership::Task(owner))
                                .await?;
                            let forked = tx
                                .fork_conversation(
                                    conversation,
                                    pi_durable::ids::EntryId(at),
                                    ConversationOwnership::Task(owner),
                                )
                                .await?;
                            created_in
                                .lock()
                                .extend([forked.id.0 as u64, fresh.id.0 as u64]);
                            Ok(None)
                        },
                        &context,
                    )
                    .await?;
                gate.notified().await;
                runtime
                    .commit(
                        |_, _| async { Ok(Some(NextTaskState::completed(&Value::Null)?)) },
                        &context,
                    )
                    .await
            }
        }
    })
    .build();
    install(
        &setup.registry,
        Extension::new("tasks").with_task(spawner.clone()),
    );
    let (harness, root) = open_chat(memory(), &setup).await;
    let graph = harness.task_graph(ctx()).await.unwrap();
    let root_id = root.id;
    let id = root
        .commit(
            move |tx| async move {
                let entry = tx
                    .append_entry(root_id, pi_durable::types::EntryDraft::new("note"))
                    .await?;
                tx.create_task(
                    &spawner,
                    json!({"at": entry.id.0}),
                    TaskOptions::new(TaskOwnership::Conversation),
                )
                .await
            },
            ctx(),
        )
        .await
        .unwrap();
    harness.resume().unwrap();
    {
        let graph = graph.clone();
        wait_for(move || {
            let count = graph.value().unwrap()["tasks"][id.to_string()]["conversations"]
                .as_array()
                .map_or(0, Vec::len);
            async move { count == 2 }
        })
        .await;
    }
    let advanced = graph.value().unwrap();
    let mut expected = created.lock().clone();
    expected.sort();
    assert_eq!(
        advanced["tasks"][id.to_string()]["conversations"],
        json!(expected)
    );
    graph.dispose();
    let rebuilt = harness.task_graph(ctx()).await.unwrap();
    assert_eq!(*rebuilt.value().unwrap(), *advanced);
    rebuilt.dispose();
    gate.notify_one();
    harness.wait_for_task(id, ctx()).await.unwrap();
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn registers_nothing_for_an_acquisition_cancelled_while_it_waits_for_the_line() {
    let setup = setup();
    let (parent, child) = family(Arc::new(Notify::new()), Arc::new(Notify::new()));
    install(
        &setup.registry,
        Extension::new("tasks")
            .with_task(parent)
            .with_task(child.clone()),
    );
    let (harness, root) = open_chat(memory(), &setup).await;
    root.commit(
        move |tx| async move {
            tx.create_task(
                &child,
                json!({"late": false}),
                TaskOptions::new(TaskOwnership::Conversation),
            )
            .await
        },
        ctx(),
    )
    .await
    .unwrap();
    let release = Arc::new(Notify::new());
    let gate = release.clone();
    let blocking = tokio::spawn({
        let harness = harness.clone();
        async move {
            harness
                .commit(
                    move |_tx| async move {
                        gate.notified().await;
                        Ok(())
                    },
                    ctx(),
                )
                .await
        }
    });
    flush().await;
    let controller = AbortController::new();
    let cancelled_context = with_abort_signal(controller.signal(), ctx());
    let cancelled = tokio::spawn({
        let harness = harness.clone();
        async move {
            harness
                .watch_task_graph(&cancelled_context)
                .await
                .map(|_| ())
        }
    });
    flush().await;
    controller.abort("cancelled");
    release.notify_one();
    blocking.await.unwrap().unwrap();
    assert!(cancelled.await.unwrap().is_err());
    // No observer kept the mount: each new observer builds a new revision.
    let first = harness.task_graph(ctx()).await.unwrap();
    let value = first.value().unwrap();
    first.dispose();
    let second = harness.task_graph(ctx()).await.unwrap();
    assert!(!Arc::ptr_eq(&second.value().unwrap(), &value));
    assert_eq!(*second.value().unwrap(), *value);
    second.dispose();
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn publishes_no_revision_for_a_commit_that_changes_no_node_and_shares_one_mount_between_observers(
) {
    let setup = setup();
    let gate = Arc::new(Notify::new());
    let reached = Arc::new(Notify::new());
    let memo = define_task(
        "test.graph-memo",
        1,
        |_| Ok(json!({"phase": "work"})),
        |_task, runtime, context| async move {
            runtime
                .commit(
                    |_, _| async { Ok(Some(NextTaskState::aborted(None))) },
                    &context,
                )
                .await
        },
    )
    .phase("work", {
        let (gate, reached) = (gate.clone(), reached.clone());
        move |_task, runtime, context| {
            let (gate, reached) = (gate.clone(), reached.clone());
            async move {
                runtime.memo_or_set("seen", json!(true), &context).await?;
                reached.notify_one();
                gate.notified().await;
                runtime
                    .commit(
                        |_, _| async { Ok(Some(NextTaskState::completed(&Value::Null)?)) },
                        &context,
                    )
                    .await
            }
        }
    })
    .build();
    install(
        &setup.registry,
        Extension::new("tasks").with_task(memo.clone()),
    );
    let (harness, root) = open_chat(memory(), &setup).await;
    let id = root
        .commit(
            move |tx| async move {
                tx.create_task(
                    &memo,
                    Value::Null,
                    TaskOptions::new(TaskOwnership::Conversation),
                )
                .await
            },
            ctx(),
        )
        .await
        .unwrap();
    let first = harness.task_graph(ctx()).await.unwrap();
    let second = harness.task_graph(ctx()).await.unwrap();
    assert!(Arc::ptr_eq(
        &second.value().unwrap(),
        &first.value().unwrap()
    ));
    let updates: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    {
        let updates = updates.clone();
        let _ = first.subscribe(move |value, _, delivery| {
            if delivery.kind == pi_durable::session::DeliveryKind::Update {
                let status = value
                    .as_ref()
                    .and_then(|value| {
                        value["tasks"][id.to_string()]["state"]["status"]
                            .as_str()
                            .map(str::to_owned)
                    })
                    .unwrap_or_else(|| "gone".to_owned());
                updates.lock().push(status);
            }
        });
    }
    harness.resume().unwrap();
    reached.notified().await;
    flush().await;
    // Reservation changed the node; the memo commit did not.
    assert_eq!(*updates.lock(), vec!["running".to_owned()]);
    gate.notify_one();
    harness.wait_for_task(id, ctx()).await.unwrap();
    flush().await;
    assert_eq!(
        *updates.lock(),
        vec!["running".to_owned(), "gone".to_owned()]
    );
    let last = first.value().unwrap();
    first.dispose();
    second.dispose();
    let rebuilt = harness.task_graph(ctx()).await.unwrap();
    assert_eq!(*rebuilt.value().unwrap(), *last);
    assert!(!Arc::ptr_eq(&rebuilt.value().unwrap(), &last));
    rebuilt.dispose();
    harness.close(ctx()).await.unwrap();
}
