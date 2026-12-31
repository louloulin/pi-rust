//! Port of `test/harness-structured.test.ts` (structured concurrency of tasks): ownership, waiting, completing,
//! abort order, boundaries, recovery, definitions and waits, conversation abort. The "tool rounds" and "tool rounds and
//! events" groups are in `harness_structured_rounds.rs`.
//!
//! Dropped or changed (reason):
//! - "rejects no ownership": `TaskOptions::ownership` is required by the Rust type, so the `{}` case cannot be
//!   written; the other three rejections are kept.
//! - Reopens through `openNodeSqliteStorage(path)` use `MemoryStorage::reopen` (SQLite itself is covered by
//!   `sqlite_storage.rs`); `seed` writes the crash states through a Session over the same storage, as TS does.
//! - "fails the Harness on a failed finalization": the failing storage is a `HookStorage` rejecting the terminal
//!   write of one task (the TS `ControlledStorage` subclass); `harness.closed` is `Session::closed`.
//! - "treats a held task as live: outcomes() rejects": the rejection text is matched as `Task <id> is not terminal`.
//! - The tool-handler gates of the TS `Node` ignore their signal only through `aborted(signal)`; here the default run
//!   returns an error once the invocation is signalled (the same rejection).

mod harness_boundary_support;
mod harness_structured_support;
mod harness_support;
mod support;

use std::sync::Arc;

use harness_boundary_support::*;
use harness_structured_support::*;
use harness_support::*;
use parking_lot::Mutex;
use pi_durable::documents::define_doc;
use pi_durable::harness::scheduler::AbortTaskResult;
use pi_durable::harness::TaskInspectionState;
use pi_durable::ids::{ConversationId, TaskId};
use pi_durable::types::{
    ConversationOwnership, DocumentSemantics, JoinPolicy, JsonObject, TaskOutcome, TaskQuery,
    TaskState, TaskStatus,
};
use serde_json::json;

type ConvSlot = Arc<Mutex<Option<ConversationId>>>;

fn conv_slot() -> ConvSlot {
    Arc::new(Mutex::new(None))
}

/// `Never registered`: aborting it can only orphan it.
fn unregistered() -> pi_durable::harness::Task {
    pi_durable::harness::define_task(
        "test.unregistered",
        1,
        |_| Ok(json!({"phase": "run"})),
        |_, _, _| async { Ok(()) },
    )
    .phase("run", |_, _, _| async { Ok(()) })
    .build()
}

// ─── Ownership ──────────────────────────────────────────────────────────────

#[tokio::test]
async fn creates_a_child_in_its_owners_conversation_with_its_owner_recorded() {
    let env = Env::new().await;
    let child = spawn_and_wait(&env.fx, "parent", "child");
    let parent = env.start("parent").await;
    let child = slot_wait(&child).await;
    let record = env.record(child).await;
    assert_eq!(record.owner, Some(parent));
    assert_eq!(record.conversation_id, env.root.id);
    assert!(!record.background);
    assert_eq!(env.record(parent).await.owner, None);
    env.fx.open("child");
    assert_eq!(env.outcome(parent).await, "completed");
    env.close().await;
}

#[tokio::test]
async fn rejects_a_missing_owner_a_child_in_another_conversation_and_a_background_child() {
    let env = Env::new().await;
    let parent = env.start("parent").await;
    let other = env
        .harness
        .create_conversation(
            pi_durable::harness::ConversationCreateOptions::new(ConversationOwnership::Ownerless),
            ctx(),
        )
        .await
        .unwrap();
    let create = |options: pi_durable::types::TaskOptions| {
        let node = env.fx.node();
        let root = env.root.clone();
        async move {
            root.commit(
                move |tx| async move { tx.create_task(&node, json!({"name": "x"}), options).await },
                ctx(),
            )
            .await
        }
    };
    expect_contains(create(owned(TaskId(999_999))).await, "does not exist");
    expect_contains(
        create(pi_durable::types::TaskOptions {
            conversation_id: Some(other.id),
            ..owned(parent)
        })
        .await,
        "owner's conversation",
    );
    expect_contains(
        create(pi_durable::types::TaskOptions {
            background: Some(true),
            ..owned(parent)
        })
        .await,
        "cannot be background",
    );
    // The owner's conversation is the default, even from a commit bound to another conversation.
    let child = {
        let fx = env.fx.clone();
        other
            .commit(
                move |tx| async move { spawn_child(&tx, &fx, parent, "child").await },
                ctx(),
            )
            .await
            .unwrap()
    };
    assert_eq!(env.record(child).await.conversation_id, env.root.id);
    env.fx.open("parent");
    env.fx.open("child");
    env.harness.wait_for_task(parent, ctx()).await.unwrap();
    env.close().await;
}

#[tokio::test]
async fn rejects_new_owned_work_below_an_owner_that_is_completing_terminal_or_abort_marked() {
    let env = Env::new().await;
    let _ = spawn_and_finish(&env.fx, "parent", "child");
    let parent = env.start("parent").await;
    env.until_status(parent, TaskStatus::Completing).await;
    let create_child = || {
        let (fx, root) = (env.fx.clone(), env.root.clone());
        async move {
            root.commit(
                move |tx| async move { spawn_child(&tx, &fx, parent, "late").await },
                ctx(),
            )
            .await
        }
    };
    let create_conversation = || {
        let root = env.root.clone();
        async move {
            root.commit(
                move |tx| async move {
                    Ok(tx
                        .create_conversation(ConversationOwnership::Task(parent))
                        .await?
                        .id)
                },
                ctx(),
            )
            .await
        }
    };
    expect_contains(create_child().await, "is completing");
    expect_contains(create_conversation().await, "is completing");
    env.fx.open("child");
    env.harness.wait_for_task(parent, ctx()).await.unwrap();
    expect_contains(create_child().await, "is terminal");
    expect_contains(create_conversation().await, "is terminal");

    env.fx.slow_abort("slow");
    let slow = env.start("slow").await;
    env.until_logged("run:slow").await;
    env.harness.abort_task(slow, ctx()).await.unwrap();
    let late = {
        let (fx, root) = (env.fx.clone(), env.root.clone());
        root.commit(
            move |tx| async move { spawn_child(&tx, &fx, slow, "late").await },
            ctx(),
        )
        .await
    };
    expect_contains(late, "is abort-marked");
    env.fx.open("abort.slow");
    assert_eq!(env.outcome(slow).await, "aborted");
    env.close().await;
}

#[tokio::test]
async fn cannot_create_a_child_in_its_finishing_commit_but_work_it_starts_in_an_owned_conversation_holds_it(
) {
    let env = Env::new().await;
    {
        let fx = env.fx.clone();
        env.fx.script_run("eager", move |runtime, context| {
            let fx = fx.clone();
            async move {
                let owner = runtime.task_id();
                runtime
                    .commit(
                        move |tx, _| async move {
                            spawn_child(&tx, &fx, owner, "never").await?;
                            Ok(Some(end(Ending::Completed, "eager")))
                        },
                        &context,
                    )
                    .await
            }
        });
    }
    let eager = env.start("eager").await;
    let record = env.harness.wait_for_task(eager, ctx()).await.unwrap();
    assert!(
        faulted_message(&record).contains("is completing"),
        "{:?}",
        record.state
    );
    // The rejected commit wrote nothing.
    let nodes = env
        .harness
        .commit(
            |tx| async move {
                tx.scan_tasks(
                    &TaskQuery {
                        kind: Some("test.node".into()),
                        ..Default::default()
                    },
                    20,
                    None,
                )
                .await
            },
            ctx(),
        )
        .await
        .unwrap();
    let names: Vec<String> = nodes.items.iter().map(name_of).collect();
    assert_eq!(names, ["eager"]);

    let child = conv_slot();
    {
        let sink = child.clone();
        env.fx.script_run("host", move |runtime, context| {
            let sink = sink.clone();
            async move {
                let owner = runtime.task_id();
                runtime
                    .commit(
                        move |tx, _| async move {
                            *sink.lock() = Some(
                                tx.create_conversation(ConversationOwnership::Task(owner))
                                    .await?
                                    .id,
                            );
                            Ok(Some(resume_running(1)))
                        },
                        &context,
                    )
                    .await
            }
        });
        let (fx, source) = (env.fx.clone(), child.clone());
        env.fx.script_resume("host", move |runtime, context, _| {
            let (fx, source) = (fx.clone(), source.clone());
            async move {
                runtime
                    .commit(
                        move |tx, _| async move {
                            let conversation = source.lock().expect("child conversation");
                            create_node(&tx, &fx, "inner", own_in(conversation)).await?;
                            Ok(Some(end(Ending::Completed, "host")))
                        },
                        &context,
                    )
                    .await
            }
        });
    }
    let host = env.start("host").await;
    env.until_status(host, TaskStatus::Completing).await;
    let waiting = spawn({
        let harness = env.harness.clone();
        async move { harness.wait_for_task(host, ctx()).await }
    });
    assert!(!settled(&waiting).await);
    env.fx.open("inner");
    assert_eq!(env.outcome(host).await, "completed");
    env.close().await;
}

// ─── Waiting ────────────────────────────────────────────────────────────────

#[tokio::test]
async fn resumes_once_every_awaited_task_is_terminal_and_reads_their_outcomes_in_order_all_settled()
{
    let env = Env::new().await;
    let found = Found {
        ids: Arc::new(Mutex::new(Vec::new())),
        outcomes: Arc::new(Mutex::new(Vec::new())),
    };
    let orphan = unregistered();
    {
        let (fx, found_run) = (env.fx.clone(), found.clone());
        env.fx.script_run("parent", move |runtime, context| {
            let (fx, found, orphan) = (fx.clone(), found_run.clone(), orphan.clone());
            async move {
                let owner = runtime.task_id();
                runtime
                    .commit(
                        move |tx, _| async move {
                            let mut ids = Vec::new();
                            for name in ["ok", "fails", "throws", "aborted"] {
                                ids.push(spawn_child(&tx, &fx, owner, name).await?);
                            }
                            ids.push(
                                tx.create_task(&orphan, json!({"name": "orphan"}), owned(owner))
                                    .await?,
                            );
                            *found.ids.lock() = ids.clone();
                            Ok(Some(wait_on(&ids, JoinPolicy::AllSettled, 1)))
                        },
                        &context,
                    )
                    .await
            }
        });
        let found = found.clone();
        env.fx.script_resume("parent", move |runtime, context, _| {
            let found = found.clone();
            async move {
                let ids = found.ids.lock().clone();
                let outcomes = runtime.outcomes(&ids, &context).await?;
                *found.outcomes.lock() = outcomes
                    .iter()
                    .map(|outcome| outcome_name(outcome).to_owned())
                    .collect();
                set(&runtime, &context, end(Ending::Completed, "parent")).await
            }
        });
    }
    let parent = env.start("parent").await;
    let ids = {
        let found = found.clone();
        wait_value(|| {
            let found = found.clone();
            async move { Some(found.ids.lock().clone()).filter(|ids| ids.len() == 5) }
        })
        .await
    };
    env.until_status(parent, TaskStatus::Waiting).await;
    env.fx.open("ok");
    env.fx.open_with("fails", Ending::Failed);
    env.fx.open_with("throws", Ending::Throw);
    env.harness.abort_task(ids[3], ctx()).await.unwrap();
    assert!(matches!(
        env.harness.abort_task(ids[4], ctx()).await.unwrap(),
        AbortTaskResult::Marked
    ));
    assert_eq!(env.outcome(parent).await, "completed");
    assert_eq!(
        *found.outcomes.lock(),
        ["completed", "failed", "faulted", "aborted", "orphaned"]
    );
    // allSettled never marks siblings.
    assert_eq!(env.fx.log_with("abort:"), ["abort:aborted"]);
    env.close().await;
}

async fn fails_fast_when_a_child_ends(ending: Ending) {
    let env = Env::new().await;
    let found = parent_of(
        &env.fx,
        "checkout",
        &["p1", "p2", "p3", "p4"],
        JoinPolicy::FailFast,
    );
    let parent = env.start("checkout").await;
    env.until_status(parent, TaskStatus::Waiting).await;
    env.fx.open_with("p2", ending);
    assert_eq!(env.outcome(parent).await, "completed");
    let second = if ending == Ending::Throw {
        "faulted"
    } else {
        "failed"
    };
    assert_eq!(
        *found.outcomes.lock(),
        ["aborted", second, "aborted", "aborted"]
    );
    assert!(!env.record(parent).await.abort_requested);
    let mut aborts = env.fx.log_with("abort:");
    aborts.sort();
    assert_eq!(aborts, ["abort:p1", "abort:p3", "abort:p4"]);
    env.close().await;
}

#[tokio::test]
async fn fails_fast_when_a_child_ends_failed_its_live_siblings_are_aborted_the_parent_is_not() {
    fails_fast_when_a_child_ends(Ending::Failed).await;
}

#[tokio::test]
async fn fails_fast_when_a_child_ends_faulted_its_live_siblings_are_aborted_the_parent_is_not() {
    fails_fast_when_a_child_ends(Ending::Throw).await;
}

#[tokio::test]
async fn fails_fast_on_a_held_failure_before_the_failing_child_drains() {
    let env = Env::new().await;
    let ids: Arc<Mutex<Vec<TaskId>>> = Arc::new(Mutex::new(Vec::new()));
    let outside = slot();
    {
        let fx = env.fx.clone();
        env.fx.script_run("p1", move |runtime, context| {
            let fx = fx.clone();
            async move {
                let owner = runtime.task_id();
                runtime
                    .commit(
                        move |tx, _| async move {
                            spawn_child(&tx, &fx, owner, "grandchild").await?;
                            Ok(Some(resume_running(1)))
                        },
                        &context,
                    )
                    .await
            }
        });
        env.fx
            .script_resume("p1", |runtime, context, _| async move {
                set(&runtime, &context, end(Ending::Failed, "p1")).await
            });
        env.fx.slow_abort("grandchild");
        let (fx, ids, outside) = (env.fx.clone(), ids.clone(), outside.clone());
        env.fx.script_run("parent", move |runtime, context| {
            let (fx, ids, outside) = (fx.clone(), ids.clone(), outside.clone());
            async move {
                let owner = runtime.task_id();
                runtime
                    .commit(
                        move |tx, _| async move {
                            let mut found = Vec::new();
                            for name in ["p1", "p2"] {
                                found.push(spawn_child(&tx, &fx, owner, name).await?);
                            }
                            outside.put(spawn_child(&tx, &fx, owner, "outside").await?);
                            *ids.lock() = found.clone();
                            Ok(Some(wait_on(&found, JoinPolicy::FailFast, 1)))
                        },
                        &context,
                    )
                    .await
            }
        });
    }
    let parent = env.start("parent").await;
    let ids = {
        let ids = ids.clone();
        wait_value(|| {
            let ids = ids.clone();
            async move { Some(ids.lock().clone()).filter(|ids| ids.len() == 2) }
        })
        .await
    };
    // p1 holds `failed` while its grandchild's abort handler runs; p2 is already aborted.
    assert_eq!(env.outcome(ids[1]).await, "aborted");
    let held = env.state(ids[0]).await;
    assert!(
        matches!(
            &held,
            TaskState::Completing {
                outcome: TaskOutcome::Failed { .. }
            }
        ),
        "{held:?}"
    );
    assert_eq!(env.status(parent).await, TaskStatus::Waiting);
    env.fx.open("abort.grandchild");
    env.until_logged("resume:parent").await;
    // Only the other tasks in `on` are marked: not the failed one, not the parent, not a child outside `on`.
    assert_eq!(env.outcome(ids[0]).await, "failed");
    async fn marked(env: &Env, id: TaskId) -> bool {
        env.record(id).await.abort_requested
    }
    assert_eq!(
        [
            marked(&env, ids[0]).await,
            marked(&env, ids[1]).await,
            marked(&env, outside.get()).await
        ],
        [false, true, false]
    );
    assert!(!marked(&env, parent).await);
    assert_eq!(env.status(outside.get()).await, TaskStatus::Running);
    // Finished, the parent holds for the child outside `on`.
    env.until_status(parent, TaskStatus::Completing).await;
    env.fx.open("outside");
    assert_eq!(env.outcome(parent).await, "completed");
    env.close().await;
}

#[tokio::test]
async fn waits_with_all_settled_on_tasks_it_does_not_own_including_already_terminal_ones() {
    let env = Env::new().await;
    let done = env.start("done").await;
    env.fx.open("done");
    env.harness.wait_for_task(done, ctx()).await.unwrap();
    let live = env.start("live").await;
    let outcomes: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    env.fx
        .script_run("parent", move |runtime, context| async move {
            set(
                &runtime,
                &context,
                wait_on(&[done, live], JoinPolicy::AllSettled, 1),
            )
            .await
        });
    {
        let outcomes = outcomes.clone();
        env.fx.script_resume("parent", move |runtime, context, _| {
            let outcomes = outcomes.clone();
            async move {
                let found = runtime.outcomes(&[done, live], &context).await?;
                *outcomes.lock() = found
                    .iter()
                    .map(|outcome| outcome_name(outcome).to_owned())
                    .collect();
                set(&runtime, &context, end(Ending::Completed, "parent")).await
            }
        });
    }
    let parent = env.start("parent").await;
    env.until_status(parent, TaskStatus::Waiting).await;
    // A task it does not own is not its work: the parent may finish while it lives, but here it waits for it.
    env.fx.open_with("live", Ending::Failed);
    assert_eq!(env.outcome(parent).await, "completed");
    assert_eq!(*outcomes.lock(), ["completed", "failed"]);
    env.close().await;
}

#[tokio::test]
async fn rejects_waits_on_itself_its_owner_a_missing_task_and_fail_fast_on_a_task_it_does_not_own()
{
    let env = Env::new().await;
    let other = env.start("other").await;
    let cases: Vec<(&str, JoinPolicy, &str)> = vec![
        ("self", JoinPolicy::AllSettled, "is a wait cycle"),
        ("missing", JoinPolicy::AllSettled, "does not exist"),
        ("foreign", JoinPolicy::FailFast, "only on tasks it owns"),
    ];
    for (name, policy, message) in cases {
        env.fx.script_run(name, move |runtime, context| async move {
            let on = match name {
                "self" => vec![runtime.task_id()],
                "missing" => vec![TaskId(999_999)],
                _ => vec![other],
            };
            set(&runtime, &context, wait_on(&on, policy, 1)).await
        });
        let id = env.start(name).await;
        let record = env.harness.wait_for_task(id, ctx()).await.unwrap();
        assert!(
            faulted_message(&record).contains(message),
            "{name}: {:?}",
            record.state
        );
    }
    // A child waiting on its owner could never resume.
    let parent = slot();
    let child = {
        let (fx, parent) = (env.fx.clone(), parent.clone());
        env.fx.script_run("child", move |runtime, context| {
            let parent = parent.clone();
            async move {
                let owner = slot_wait(&parent).await;
                set(
                    &runtime,
                    &context,
                    wait_on(&[owner], JoinPolicy::AllSettled, 1),
                )
                .await
            }
        });
        let _ = fx;
        spawn_and_wait(&env.fx, "parent", "child")
    };
    let parent_id = env.start("parent").await;
    parent.put(parent_id);
    assert_eq!(env.outcome(parent_id).await, "completed");
    let record = env.harness.wait_for_task(child.get(), ctx()).await.unwrap();
    assert!(
        faulted_message(&record).contains("is a wait cycle"),
        "{:?}",
        record.state
    );
    env.fx.open("other");
    env.close().await;
}

// #10411; this test and the next two are from #10533 by @odysseus0.
#[tokio::test]
async fn rejects_the_wait_that_closes_a_cycle() {
    let env = Env::new().await;
    let (a, b) = (slot(), slot());
    waits_on(&env.fx, "a", &[&b]);
    waits_on(&env.fx, "b", &[&a]);
    create_all(&env.root, &env.fx, &["a", "b"], &[&a, &b]).await;
    // a -> b and b -> a are waits, and whichever comes second closes the cycle.
    let mut outcomes = vec![env.outcome(a.get()).await, env.outcome(b.get()).await];
    outcomes.sort();
    assert_eq!(outcomes, ["completed", "faulted"]);
    env.close().await;
}

// #10411
#[tokio::test]
async fn rejects_the_wait_that_closes_a_cycle_through_a_held_owner() {
    let env = Env::new().await;
    let (held, other) = (slot(), slot());
    let child = spawn_and_finish(&env.fx, "held", "child");
    waits_on(&env.fx, "child", &[&other]);
    waits_on(&env.fx, "other", &[&held]);
    create_all(&env.root, &env.fx, &["held", "other"], &[&held, &other]).await;
    // held -> child is a hold; child -> other -> held are waits, and whichever wait comes second closes the cycle.
    assert_eq!(env.outcome(held.get()).await, "completed");
    let mut outcomes = vec![
        env.outcome(child.get()).await,
        env.outcome(other.get()).await,
    ];
    outcomes.sort();
    assert_eq!(outcomes, ["completed", "faulted"]);
    env.close().await;
}

// #10411
#[tokio::test]
async fn rejects_a_cycle_through_holds_two_levels_deep() {
    let env = Env::new().await;
    let (held, other) = (slot(), slot());
    let child = spawn_and_finish(&env.fx, "held", "child");
    let grandchild = spawn_and_finish(&env.fx, "child", "grandchild");
    waits_on(&env.fx, "grandchild", &[&other]);
    waits_on(&env.fx, "other", &[&held]);
    create_all(&env.root, &env.fx, &["held", "other"], &[&held, &other]).await;
    // held -> child -> grandchild are holds; grandchild -> other -> held are waits.
    let grandchild = slot_wait(&grandchild).await;
    let mut outcomes = vec![
        env.outcome(grandchild).await,
        env.outcome(other.get()).await,
    ];
    outcomes.sort();
    assert_eq!(outcomes, ["completed", "faulted"]);
    assert_eq!(env.outcome(child.get()).await, "completed");
    env.close().await;
}

// #10411
#[tokio::test]
async fn lets_a_background_task_wait_on_the_owner_of_its_conversation() {
    let env = Env::new().await;
    let owner = slot();
    waits_on(&env.fx, "background", &[&owner]);
    let background = {
        let (fx, owner) = (env.fx.clone(), owner.clone());
        env.root
            .commit(
                move |tx| async move {
                    let id = create_node(&tx, &fx, "owner", own()).await?;
                    owner.put(id);
                    let conversation = tx
                        .create_conversation(ConversationOwnership::Task(id))
                        .await?;
                    create_node(
                        &tx,
                        &fx,
                        "background",
                        pi_durable::types::TaskOptions {
                            background: Some(true),
                            ..own_in(conversation.id)
                        },
                    )
                    .await
                },
                ctx(),
            )
            .await
            .unwrap()
    };
    // background -> owner is a wait but owner -> background is no hold, so there is no cycle.
    env.until_status(background, TaskStatus::Waiting).await;
    env.fx.open("owner");
    assert_eq!(env.outcome(background).await, "completed");
    env.close().await;
}

// #10411: the issue's orchestrator, worker, and reviewer.
#[tokio::test]
async fn rejects_a_cycle_of_a_hold_and_two_waits_that_each_look_reasonable() {
    let env = Env::new().await;
    let (orchestrator, worker, reviewer) = (slot(), slot(), slot());
    let reviewer_waits = Latch::new();
    // The orchestrator spawns a worker and finishes; the running worker holds it as completing.
    {
        let (fx, worker) = (env.fx.clone(), worker.clone());
        env.fx.script_run("orchestrator", move |runtime, context| {
            let (fx, worker) = (fx.clone(), worker.clone());
            async move {
                let owner = runtime.task_id();
                runtime
                    .commit(
                        move |tx, _| async move {
                            worker.put(spawn_child(&tx, &fx, owner, "worker").await?);
                            Ok(Some(resume_running(1)))
                        },
                        &context,
                    )
                    .await
            }
        });
    }
    // The reviewer waits for the orchestrator's result.
    {
        let (orchestrator, latch) = (orchestrator.clone(), reviewer_waits.clone());
        env.fx.script_run("reviewer", move |runtime, context| {
            let (orchestrator, latch) = (orchestrator.clone(), latch.clone());
            async move {
                let on = slot_wait(&orchestrator).await;
                set(
                    &runtime,
                    &context,
                    wait_on(&[on], JoinPolicy::AllSettled, 1),
                )
                .await?;
                latch.set();
                Ok(())
            }
        });
    }
    // The worker waits for the reviewer, closing the cycle.
    {
        let (reviewer, latch) = (reviewer.clone(), reviewer_waits.clone());
        env.fx.script_run("worker", move |runtime, context| {
            let (reviewer, latch) = (reviewer.clone(), latch.clone());
            async move {
                latch.wait().await;
                let on = slot_wait(&reviewer).await;
                set(
                    &runtime,
                    &context,
                    wait_on(&[on], JoinPolicy::AllSettled, 1),
                )
                .await
            }
        });
    }
    orchestrator.put(env.start("orchestrator").await);
    env.until_status(orchestrator.get(), TaskStatus::Completing)
        .await;
    reviewer.put(env.start("reviewer").await);
    let outcomes = [
        env.outcome(orchestrator.get()).await,
        env.outcome(worker.get()).await,
        env.outcome(reviewer.get()).await,
    ];
    assert_eq!(outcomes, ["completed", "faulted", "completed"]);
    let record = env
        .harness
        .wait_for_task(worker.get(), ctx())
        .await
        .unwrap();
    let expected = format!(
        "{} -> {} -> {} -> {} is a wait cycle",
        worker.get(),
        reviewer.get(),
        orchestrator.get(),
        worker.get()
    );
    assert!(
        faulted_message(&record).contains(&expected),
        "{:?}",
        record.state
    );
    env.close().await;
}

// #10411
#[tokio::test]
async fn allows_a_diamond_of_waits() {
    let env = Env::new().await;
    let (top, left, right, bottom) = (slot(), slot(), slot(), slot());
    // A diamond: top waits on left and right, both wait on bottom. No cycle.
    waits_on(&env.fx, "top", &[&left, &right]);
    waits_on(&env.fx, "left", &[&bottom]);
    waits_on(&env.fx, "right", &[&bottom]);
    create_all(
        &env.root,
        &env.fx,
        &["bottom", "left", "right", "top"],
        &[&bottom, &left, &right, &top],
    )
    .await;
    env.fx.open("bottom");
    assert_eq!(env.outcome(top.get()).await, "completed");
    env.close().await;
}

// #10411
#[tokio::test]
async fn follows_no_wait_of_an_abort_marked_task_which_waits_only_for_its_owned_work() {
    let env = Env::new().await;
    let (a, b, c) = (slot(), slot(), slot());
    let cleanup = Latch::new();
    // b owns c and waits on a; aborting b leaves c's cleanup pending, so b waits only for c.
    {
        let (fx, a, c) = (env.fx.clone(), a.clone(), c.clone());
        env.fx.script_run("b", move |runtime, context| {
            let (fx, a, c) = (fx.clone(), a.clone(), c.clone());
            async move {
                let owner = runtime.task_id();
                let on = slot_wait(&a).await;
                runtime
                    .commit(
                        move |tx, _| async move {
                            c.put(spawn_child(&tx, &fx, owner, "c").await?);
                            Ok(Some(wait_on(&[on], JoinPolicy::AllSettled, 1)))
                        },
                        &context,
                    )
                    .await
            }
        });
        let cleanup = cleanup.clone();
        env.fx.script_abort("c", move |runtime, context| {
            let cleanup = cleanup.clone();
            async move {
                cleanup.wait().await;
                set(&runtime, &context, aborted_with("c")).await
            }
        });
    }
    let a_waits = Latch::new();
    {
        let (latch, b) = (a_waits.clone(), b.clone());
        env.fx.script_run("a", move |runtime, context| {
            let (latch, b) = (latch.clone(), b.clone());
            async move {
                latch.wait().await;
                set(
                    &runtime,
                    &context,
                    wait_on(&[b.get()], JoinPolicy::AllSettled, 1),
                )
                .await
            }
        });
    }
    create_all(&env.root, &env.fx, &["a", "b"], &[&a, &b]).await;
    env.until_status(b.get(), TaskStatus::Waiting).await;
    assert!(matches!(
        env.harness.abort_task(b.get(), ctx()).await.unwrap(),
        AbortTaskResult::Marked
    ));
    env.until_logged("abort:c").await;
    // a -> b would close a -> b -> a through b's stale wait; b now waits only for c.
    a_waits.set();
    env.until_status(a.get(), TaskStatus::Waiting).await;
    cleanup.set();
    assert_eq!(env.outcome(b.get()).await, "aborted");
    assert_eq!(env.outcome(a.get()).await, "completed");
    env.close().await;
}

// #10411
#[tokio::test]
async fn rejects_a_longer_cycle_of_waits() {
    let env = Env::new().await;
    let names = ["x", "y", "z"];
    let slots: Vec<Slot> = names.iter().map(|_| slot()).collect();
    for (index, name) in names.iter().enumerate() {
        waits_on(&env.fx, name, &[&slots[(index + 1) % names.len()]]);
    }
    create_all(
        &env.root,
        &env.fx,
        &names,
        &slots.iter().collect::<Vec<_>>(),
    )
    .await;
    let mut outcomes = Vec::new();
    for slot in &slots {
        outcomes.push(env.outcome(slot.get()).await);
    }
    assert_eq!(
        outcomes
            .iter()
            .filter(|outcome| **outcome == "faulted")
            .count(),
        1
    );
    assert_eq!(
        outcomes
            .iter()
            .filter(|outcome| **outcome == "completed")
            .count(),
        2
    );
    env.close().await;
}

#[tokio::test]
async fn resumes_at_the_next_pass_when_it_waits_on_nothing() {
    let env = Env::new().await;
    env.fx.script_run("parent", |runtime, context| async move {
        set(&runtime, &context, wait_on(&[], JoinPolicy::FailFast, 1)).await
    });
    let parent = env.start("parent").await;
    assert_eq!(env.outcome(parent).await, "completed");
    assert_eq!(env.fx.log_lines(), ["run:parent", "resume:parent"]);
    env.close().await;
}

#[tokio::test]
async fn keeps_running_phases_after_spawning_and_waits_on_subsets_in_sequence() {
    let env = Env::new().await;
    let ids: Arc<Mutex<Vec<TaskId>>> = Arc::new(Mutex::new(Vec::new()));
    {
        let (fx, ids_run) = (env.fx.clone(), ids.clone());
        env.fx.script_run("parent", move |runtime, context| {
            let (fx, ids) = (fx.clone(), ids_run.clone());
            async move {
                let owner = runtime.task_id();
                runtime
                    .commit(
                        move |tx, _| async move {
                            let mut found = Vec::new();
                            for name in ["a", "b", "c"] {
                                found.push(spawn_child(&tx, &fx, owner, name).await?);
                            }
                            *ids.lock() = found;
                            Ok(Some(resume_running(0)))
                        },
                        &context,
                    )
                    .await
            }
        });
        let (fx, ids) = (env.fx.clone(), ids.clone());
        env.fx
            .script_resume("parent", move |runtime, context, round| {
                let (fx, ids) = (fx.clone(), ids.clone());
                async move {
                    fx.log.lock().push(format!("round:{round}"));
                    let ids = ids.lock().clone();
                    match round {
                        0 => {
                            set(
                                &runtime,
                                &context,
                                wait_on(&ids[..1], JoinPolicy::AllSettled, 1),
                            )
                            .await
                        }
                        1 => {
                            set(
                                &runtime,
                                &context,
                                wait_on(&ids[1..], JoinPolicy::FailFast, 2),
                            )
                            .await
                        }
                        _ => set(&runtime, &context, end(Ending::Completed, "parent")).await,
                    }
                }
            });
    }
    let parent = env.start("parent").await;
    env.until_logged("round:0").await;
    env.until_status(parent, TaskStatus::Waiting).await;
    let ids = ids.lock().clone();
    env.fx.open("b");
    let waiting_b = spawn({
        let harness = env.harness.clone();
        let id = ids[1];
        async move { harness.wait_for_task(id, ctx()).await }
    });
    join(waiting_b).await.unwrap();
    assert_eq!(env.status(parent).await, TaskStatus::Waiting);
    env.fx.open("a");
    env.until_logged("round:1").await;
    env.fx.open("c");
    assert_eq!(env.outcome(parent).await, "completed");
    assert_eq!(env.fx.log_with("round:"), ["round:0", "round:1", "round:2"]);
    env.close().await;
}

// ─── Completing ─────────────────────────────────────────────────────────────

#[tokio::test]
async fn holds_a_finished_task_until_its_owned_work_drains_waiters_and_task_documents_wait_for_the_final_commit(
) {
    let env = Env::new().await;
    let notes = define_doc("test.task-notes", 1, DocumentSemantics::Task, || {
        let mut object = JsonObject::new();
        object.insert("text".into(), json!(""));
        object
    })
    .build()
    .unwrap();
    let child = slot();
    {
        let (fx, child, notes) = (env.fx.clone(), child.clone(), notes.clone());
        env.fx.script_run("parent", move |runtime, context| {
            let (fx, child, notes) = (fx.clone(), child.clone(), notes.clone());
            async move {
                let owner = runtime.task_id();
                runtime
                    .commit(
                        move |tx, _| async move {
                            tx.doc(&notes, owner).await?.update(|object| {
                                object.insert("text".into(), json!("notes"));
                            })?;
                            child.put(spawn_child(&tx, &fx, owner, "child").await?);
                            Ok(Some(resume_running(1)))
                        },
                        &context,
                    )
                    .await
            }
        });
    }
    let parent = env.start("parent").await;
    env.until_status(parent, TaskStatus::Completing).await;
    assert_eq!(
        env.state(parent).await,
        TaskState::Completing {
            outcome: TaskOutcome::Completed {
                result: json!("parent")
            }
        }
    );
    let waiter = spawn({
        let harness = env.harness.clone();
        async move { harness.wait_for_task(parent, ctx()).await }
    });
    assert!(!settled(&waiter).await);
    let snapshot = env
        .harness
        .session()
        .snapshot(&notes, parent, ctx())
        .await
        .unwrap();
    assert_eq!(snapshot.as_deref(), Some(&json!({"text": "notes"})));
    let inspected = env.harness.inspect(ctx()).await.unwrap();
    let state = inspected
        .tasks
        .iter()
        .find(|task| task.record.id == parent)
        .map(|task| task.state.clone());
    assert_eq!(state, Some(TaskInspectionState::Completing));
    let idle = spawn({
        let root = env.root.clone();
        async move { root.wait_for_idle(ctx()).await }
    });
    assert!(!settled(&idle).await);
    env.fx.open("child");
    let record = join(waiter).await.unwrap();
    assert_eq!(
        outcome_of(&record),
        TaskOutcome::Completed {
            result: json!("parent")
        }
    );
    assert!(env
        .harness
        .session()
        .snapshot(&notes, parent, ctx())
        .await
        .unwrap()
        .is_none());
    env.root.wait_for_idle(ctx()).await.unwrap();
    assert!(child.is_set());
    env.close().await;
}

#[tokio::test]
async fn keeps_holding_for_ordinary_work_created_during_the_hold() {
    let env = Env::new().await;
    let conversation = conv_slot();
    {
        let (fx, sink) = (env.fx.clone(), conversation.clone());
        env.fx.script_run("parent", move |runtime, context| {
            let (fx, sink) = (fx.clone(), sink.clone());
            async move {
                let owner = runtime.task_id();
                runtime
                    .commit(
                        move |tx, _| async move {
                            let id = tx
                                .create_conversation(ConversationOwnership::Task(owner))
                                .await?
                                .id;
                            *sink.lock() = Some(id);
                            create_node(&tx, &fx, "first", own_in(id)).await?;
                            Ok(Some(resume_running(1)))
                        },
                        &context,
                    )
                    .await
            }
        });
    }
    let parent = env.start("parent").await;
    env.until_status(parent, TaskStatus::Completing).await;
    let child = env
        .harness
        .conversation(conversation.lock().unwrap(), ctx())
        .await
        .unwrap()
        .unwrap();
    env.start_as(&child, "second", own()).await;
    env.fx.open("first");
    env.until_logged("run:second").await;
    assert_eq!(env.status(parent).await, TaskStatus::Completing);
    env.fx.open("second");
    assert_eq!(env.outcome(parent).await, "completed");
    env.close().await;
}

async fn aborts_the_work_below_a_held_ending(ending: Ending) {
    let env = Env::new().await;
    let child = slot();
    {
        let (fx, child) = (env.fx.clone(), child.clone());
        env.fx.script_run("parent", move |runtime, context| {
            let (fx, child) = (fx.clone(), child.clone());
            async move {
                let owner = runtime.task_id();
                runtime
                    .commit(
                        move |tx, _| async move {
                            child.put(spawn_child(&tx, &fx, owner, "child").await?);
                            Ok(Some(resume_running(1)))
                        },
                        &context,
                    )
                    .await
            }
        });
        env.fx
            .script_resume("parent", move |runtime, context, _| async move {
                if ending == Ending::Throw {
                    return Err(pi_durable::Error::msg("parent threw"));
                }
                set(&runtime, &context, end(Ending::Failed, "parent")).await
            });
    }
    let parent = env.start("parent").await;
    let child = slot_wait(&child).await;
    assert_eq!(env.outcome(child).await, "aborted");
    assert_eq!(
        env.outcome(parent).await,
        if ending == Ending::Throw {
            "faulted"
        } else {
            "failed"
        }
    );
    env.close().await;
}

#[tokio::test]
async fn aborts_the_work_below_a_held_failure_then_finishes_with_the_held_outcome() {
    aborts_the_work_below_a_held_ending(Ending::Failed).await;
}

#[tokio::test]
async fn aborts_the_work_below_a_held_scheduler_fault_then_finishes_with_the_held_outcome() {
    aborts_the_work_below_a_held_ending(Ending::Throw).await;
}

#[tokio::test]
async fn only_marks_a_completing_task_when_aborted_the_work_below_is_aborted_the_held_outcome_stays(
) {
    let env = Env::new().await;
    let child = spawn_and_finish(&env.fx, "parent", "child");
    let parent = env.start("parent").await;
    env.until_status(parent, TaskStatus::Completing).await;
    assert!(matches!(
        env.harness.abort_task(parent, ctx()).await.unwrap(),
        AbortTaskResult::Marked
    ));
    assert_eq!(env.outcome(child.get()).await, "aborted");
    let settled_parent = env.harness.wait_for_task(parent, ctx()).await.unwrap();
    assert_eq!(
        outcome_of(&settled_parent),
        TaskOutcome::Completed {
            result: json!("parent")
        }
    );
    assert!(settled_parent.abort_requested);
    assert!(!env.fx.logged("abort:parent"));
    assert!(matches!(
        env.harness.abort_task(parent, ctx()).await.unwrap(),
        AbortTaskResult::Terminal
    ));
    env.close().await;
}

// ─── Abort order ────────────────────────────────────────────────────────────

/// Script `name` to spawn `child` and wait on it; its abort handler records the child's status first.
fn chain(
    env_harness: Arc<Mutex<Option<pi_durable::harness::Harness>>>,
    fx: &Fx,
    name: &str,
    child: &str,
) -> Slot {
    let found = spawn_and_wait(fx, name, child);
    let (log, sink, name) = (fx.log.clone(), found.clone(), name.to_owned());
    fx.script_abort(&name.clone(), move |runtime, context| {
        let (log, sink, name, harness) =
            (log.clone(), sink.clone(), name.clone(), env_harness.clone());
        async move {
            let harness = harness.lock().clone().expect("harness");
            let status = harness
                .get_task(sink.get(), &context)
                .await?
                .expect("child")
                .state
                .status();
            log.lock().push(format!(
                "{name} saw {}",
                format!("{status:?}").to_lowercase()
            ));
            set(&runtime, &context, aborted_next(None)).await
        }
    });
    found
}

#[tokio::test]
async fn runs_abort_handlers_bottom_up_across_three_levels_each_after_the_level_below_is_terminal()
{
    let env = Env::new().await;
    let shared = Arc::new(Mutex::new(Some(env.harness.clone())));
    let b = chain(shared.clone(), &env.fx, "a", "b");
    let c = chain(shared, &env.fx, "b", "c");
    let a = env.start("a").await;
    env.until_logged("run:c").await;
    env.until_status(slot_wait(&c).await, TaskStatus::Running)
        .await;
    assert!(matches!(
        env.harness.abort_task(a, ctx()).await.unwrap(),
        AbortTaskResult::Marked
    ));
    assert_eq!(env.outcome(a).await, "aborted");
    let lines: Vec<String> = env
        .fx
        .log_lines()
        .into_iter()
        .filter(|line| line.starts_with("abort:") || line.contains(" saw "))
        .collect();
    assert_eq!(
        lines,
        [
            "abort:c",
            "abort:b",
            "b saw terminal",
            "abort:a",
            "a saw terminal"
        ]
    );
    assert!(b.is_set());
    env.close().await;
}

#[tokio::test]
async fn does_not_wait_for_a_task_it_waits_on_but_does_not_own() {
    let env = Env::new().await;
    let other = env.start("other").await;
    env.fx
        .script_run("parent", move |runtime, context| async move {
            set(
                &runtime,
                &context,
                wait_on(&[other], JoinPolicy::AllSettled, 1),
            )
            .await
        });
    let parent = env.start("parent").await;
    env.until_status(parent, TaskStatus::Waiting).await;
    env.harness.abort_task(parent, ctx()).await.unwrap();
    assert_eq!(env.outcome(parent).await, "aborted");
    assert_eq!(env.status(other).await, TaskStatus::Running);
    env.fx.open("other");
    env.close().await;
}

#[tokio::test]
async fn reports_an_abort_marked_task_as_waiting_for_its_live_owned_work() {
    let env = Env::new().await;
    env.fx.slow_abort("child");
    let child = spawn_and_wait(&env.fx, "parent", "child");
    let parent = env.start("parent").await;
    env.until_status(parent, TaskStatus::Waiting).await;
    env.harness.abort_task(parent, ctx()).await.unwrap();
    env.until_logged("abort:child").await;
    let inspected = env.harness.inspect(ctx()).await.unwrap();
    let state = inspected
        .tasks
        .iter()
        .find(|task| task.record.id == parent)
        .map(|task| task.state.clone());
    assert_eq!(
        state,
        Some(TaskInspectionState::Waiting {
            on: vec![child.get()]
        })
    );
    env.fx.open("abort.child");
    assert_eq!(env.outcome(parent).await, "aborted");
    env.close().await;
}

#[tokio::test]
async fn faults_an_abort_handler_that_tries_to_wait() {
    let env = Env::new().await;
    env.fx
        .script_abort("parent", |runtime, context| async move {
            set(&runtime, &context, wait_on(&[], JoinPolicy::AllSettled, 1)).await
        });
    let parent = env.start("parent").await;
    env.until_logged("run:parent").await;
    env.harness.abort_task(parent, ctx()).await.unwrap();
    let record = env.harness.wait_for_task(parent, ctx()).await.unwrap();
    assert!(
        faulted_message(&record).contains("cannot wait"),
        "{:?}",
        record.state
    );
    env.close().await;
}

#[tokio::test]
async fn orphans_a_blocked_task_only_after_its_owned_work_drained() {
    let env = Env::new().await;
    let orphan = unregistered();
    let (owner, child) = {
        let fx = env.fx.clone();
        env.root
            .commit(
                move |tx| async move {
                    let owner = tx
                        .create_task(&orphan, json!({"name": "owner"}), own())
                        .await?;
                    Ok((owner, spawn_child(&tx, &fx, owner, "child").await?))
                },
                ctx(),
            )
            .await
            .unwrap()
    };
    env.until_logged("run:child").await;
    assert!(matches!(
        env.harness.abort_task(owner, ctx()).await.unwrap(),
        AbortTaskResult::Marked
    ));
    assert_eq!(env.outcome(child).await, "aborted");
    let record = env.harness.wait_for_task(owner, ctx()).await.unwrap();
    assert_eq!(
        outcome_of(&record),
        TaskOutcome::Orphaned {
            reason: "missing_task".into()
        }
    );
    env.close().await;
}

#[tokio::test]
async fn cascades_through_task_and_conversation_edges_bottom_up() {
    let env = Env::new().await;
    let b = spawn_and_wait(&env.fx, "a", "b");
    let x = slot();
    {
        let (fx, x) = (env.fx.clone(), x.clone());
        env.fx.script_run("b", move |runtime, context| {
            let (fx, x) = (fx.clone(), x.clone());
            async move {
                let owner = runtime.task_id();
                runtime
                    .commit(
                        move |tx, _| async move {
                            let conversation = tx
                                .create_conversation(ConversationOwnership::Task(owner))
                                .await?;
                            x.put(create_node(&tx, &fx, "x", own_in(conversation.id)).await?);
                            Ok(Some(resume_running(1)))
                        },
                        &context,
                    )
                    .await
            }
        });
        env.fx.script_resume("b", |runtime, _, _| async move {
            runtime.signal().wait().await;
            Err(pi_durable::Error::msg("aborted"))
        });
    }
    let a = env.start("a").await;
    env.until_logged("run:x").await;
    env.harness.abort_task(a, ctx()).await.unwrap();
    assert_eq!(env.outcome(a).await, "aborted");
    assert_eq!(env.outcome(x.get()).await, "aborted");
    assert_eq!(env.fx.log_with("abort:"), ["abort:x", "abort:b", "abort:a"]);
    assert!(b.is_set());
    env.close().await;
}

// ─── Background and terminal owners ─────────────────────────────────────────

#[tokio::test]
async fn keeps_background_work_through_conversation_abort_and_background_true_aborts_it_and_waits()
{
    let env = Env::new().await;
    let foreground = env.start("foreground").await;
    let (child, below) = (slot(), slot());
    {
        let (fx, child, below) = (env.fx.clone(), child.clone(), below.clone());
        env.fx.script_run("background", move |runtime, context| {
            let (fx, child, below) = (fx.clone(), child.clone(), below.clone());
            async move {
                let owner = runtime.task_id();
                runtime
                    .commit(
                        move |tx, _| async move {
                            let id = spawn_child(&tx, &fx, owner, "child").await?;
                            child.put(id);
                            let conversation = tx
                                .create_conversation(ConversationOwnership::Task(owner))
                                .await?;
                            below.put(
                                create_node(&tx, &fx, "below", own_in(conversation.id)).await?,
                            );
                            Ok(Some(wait_on(&[id], JoinPolicy::AllSettled, 1)))
                        },
                        &context,
                    )
                    .await
            }
        });
    }
    let background_task = env.start_as(&env.root, "background", background()).await;
    env.until_logged("run:below").await;
    env.until_logged("run:child").await;
    env.root.abort(ctx(), Default::default()).await.unwrap();
    assert_eq!(env.outcome(foreground).await, "aborted");
    for id in [background_task, child.get(), below.get()] {
        assert_ne!(env.status(id).await, TaskStatus::Terminal);
    }
    env.root
        .abort(
            ctx(),
            pi_durable::harness::ConversationAbortOptions { background: true },
        )
        .await
        .unwrap();
    for id in [background_task, child.get(), below.get()] {
        assert_eq!(env.status(id).await, TaskStatus::Terminal);
    }
    env.close().await;
}

#[tokio::test]
async fn never_cascades_from_a_terminal_owner_an_aborted_subagents_conversation_runs_new_work_normally(
) {
    let env = Env::new().await;
    let conversation = conv_slot();
    {
        let sink = conversation.clone();
        env.fx.script_run("agent", move |runtime, context| {
            let sink = sink.clone();
            async move {
                let owner = runtime.task_id();
                runtime
                    .commit(
                        move |tx, _| async move {
                            *sink.lock() = Some(
                                tx.create_conversation(ConversationOwnership::Task(owner))
                                    .await?
                                    .id,
                            );
                            Ok(Some(resume_running(1)))
                        },
                        &context,
                    )
                    .await
            }
        });
        env.fx.script_resume("agent", |runtime, _, _| async move {
            runtime.signal().wait().await;
            Err(pi_durable::Error::msg("aborted"))
        });
    }
    let agent = env.start("agent").await;
    env.until_logged("resume:agent").await;
    env.harness.abort_task(agent, ctx()).await.unwrap();
    assert_eq!(env.outcome(agent).await, "aborted");
    let child = env
        .harness
        .conversation(conversation.lock().unwrap(), ctx())
        .await
        .unwrap()
        .unwrap();
    let question = env.start_as(&child, "question", own()).await;
    env.fx.open("question");
    assert_eq!(env.outcome(question).await, "completed");
    env.close().await;
}

// ─── Recovery ───────────────────────────────────────────────────────────────

struct Seeded {
    parent: TaskId,
    children: Vec<TaskId>,
}

fn waiting(on: &[TaskId], policy: JoinPolicy) -> TaskState {
    TaskState::Waiting {
        checkpoint: json!({"phase": "resume", "round": 1}),
        on: on.to_vec(),
        policy,
    }
}

fn completed_state() -> TaskState {
    TaskState::Terminal {
        outcome: TaskOutcome::Completed {
            result: json!("done"),
        },
    }
}

fn held_state() -> TaskState {
    TaskState::Completing {
        outcome: TaskOutcome::Completed {
            result: json!("parent"),
        },
    }
}

/// Write the records a crash could leave, without a Harness: `parent` with children named `children`.
async fn seed(
    storage: Arc<pi_durable::storage::MemoryStorage>,
    fx: &Fx,
    children: &[&str],
) -> (pi_durable::session::Session, Seeded) {
    let session = pi_durable::session::create_session(
        storage,
        pi_durable::session::SessionOptions::default(),
    );
    let (node, names) = (
        fx.node(),
        children
            .iter()
            .map(|name| (*name).to_owned())
            .collect::<Vec<_>>(),
    );
    let (parent, ids) = session
        .commit(
            move |tx| async move {
                let root = tx
                    .create_conversation(ConversationOwnership::Ownerless)
                    .await?;
                let parent = tx
                    .create_task(&node, json!({"name": "parent"}), own_in(root.id))
                    .await?;
                let mut ids = Vec::new();
                for name in &names {
                    ids.push(
                        tx.create_task(&node, json!({"name": name}), owned(parent))
                            .await?,
                    );
                }
                Ok((parent, ids))
            },
            ctx(),
        )
        .await
        .unwrap();
    (
        session,
        Seeded {
            parent,
            children: ids,
        },
    )
}

/// Replace the stored record of `id` through the internal task write.
async fn patch(
    session: &pi_durable::session::Session,
    id: TaskId,
    change: impl FnOnce(&mut pi_durable::types::TaskRecord) + Send + 'static,
) {
    session
        .commit(
            move |tx| async move {
                let mut record = tx.task(id).await?.expect("task");
                change(&mut record);
                tx.set_task(record)
            },
            ctx(),
        )
        .await
        .unwrap();
}

async fn seeded_env(
    storage: Arc<pi_durable::storage::MemoryStorage>,
    session: pi_durable::session::Session,
    parts: (Fx, Setup),
) -> Env {
    session.close(ctx()).await.unwrap();
    storage.reopen();
    Env::with(parts.0, parts.1, storage).await
}

/// A storage and a ready `Fx` and `Setup`, for `seed` before the first Harness opens.
fn fresh() -> (Arc<pi_durable::storage::MemoryStorage>, (Fx, Setup)) {
    (memory(), Env::parts())
}

#[tokio::test]
async fn resumes_a_parent_whose_awaited_children_finished_before_the_crash() {
    let (storage, parts) = fresh();
    let (session, seeded) = seed(storage.clone(), &parts.0, &["c1"]).await;
    let on = seeded.children.clone();
    patch(&session, seeded.children[0], |record| {
        record.state = completed_state()
    })
    .await;
    patch(&session, seeded.parent, move |record| {
        record.state = waiting(&on, JoinPolicy::AllSettled)
    })
    .await;
    let env = seeded_env(storage, session, parts).await;
    assert_eq!(env.outcome(seeded.parent).await, "completed");
    assert_eq!(env.fx.log_lines(), ["resume:parent"]);
    env.close().await;
}

#[tokio::test]
async fn marks_fail_fast_siblings_a_crash_left_unmarked() {
    let (storage, parts) = fresh();
    let (session, seeded) = seed(storage.clone(), &parts.0, &["c1", "c2"]).await;
    let on = seeded.children.clone();
    patch(&session, seeded.children[0], |record| {
        record.state = failed_state("declined")
    })
    .await;
    patch(&session, seeded.parent, move |record| {
        record.state = waiting(&on, JoinPolicy::FailFast)
    })
    .await;
    let env = seeded_env(storage, session, parts).await;
    assert_eq!(env.outcome(seeded.children[1]).await, "aborted");
    assert_eq!(env.outcome(seeded.parent).await, "completed");
    assert!(!env.fx.logged("run:c2"));
    env.close().await;
}

#[tokio::test]
async fn finalizes_a_held_outcome_whose_work_drained_before_the_crash_and_keeps_one_whose_work_lives(
) {
    let (storage, parts) = fresh();
    let (session, seeded) = seed(storage.clone(), &parts.0, &["c1"]).await;
    patch(&session, seeded.parent, |record| {
        record.state = held_state()
    })
    .await;
    let env = seeded_env(storage.clone(), session, parts).await;
    env.until_logged("run:c1").await;
    assert_eq!(env.state(seeded.parent).await, held_state());
    env.close().await;

    storage.reopen();
    let env = env.reopened(storage.clone()).await;
    env.fx.open("c1");
    assert_eq!(env.outcome(seeded.children[0]).await, "completed");
    assert_eq!(env.outcome(seeded.parent).await, "completed");
    env.close().await;

    let (drained, parts) = fresh();
    let (session, second) = seed(drained.clone(), &parts.0, &["c1"]).await;
    patch(&session, second.children[0], |record| {
        record.state = completed_state()
    })
    .await;
    patch(&session, second.parent, |record| {
        record.state = held_state()
    })
    .await;
    let env = seeded_env(drained, session, parts).await;
    assert_eq!(env.outcome(second.parent).await, "completed");
    env.close().await;
}

#[tokio::test]
async fn resumes_a_bottom_up_abort_a_crash_interrupted_before_the_cascade() {
    let (storage, parts) = fresh();
    let (session, seeded) = seed(storage.clone(), &parts.0, &["c1"]).await;
    let on = seeded.children.clone();
    patch(&session, seeded.parent, move |record| {
        record.abort_requested = true;
        record.state = waiting(&on, JoinPolicy::AllSettled);
    })
    .await;
    let env = seeded_env(storage, session, parts).await;
    assert_eq!(env.outcome(seeded.parent).await, "aborted");
    assert_eq!(env.outcome(seeded.children[0]).await, "aborted");
    assert_eq!(env.fx.log_with("abort:"), ["abort:c1", "abort:parent"]);
    env.close().await;
}

#[tokio::test]
async fn reopens_a_checkout_waiting_on_live_payments_and_finishes_it() {
    let storage = memory();
    let env = Env::on(storage.clone()).await;
    let found = parent_of(&env.fx, "checkout", &["p1", "p2"], JoinPolicy::FailFast);
    let parent = env.start("checkout").await;
    env.until_status(parent, TaskStatus::Waiting).await;
    env.until_logged("run:p1").await;
    env.until_logged("run:p2").await;
    env.close().await;

    storage.reopen();
    let env = env.reopened(storage.clone()).await;
    match env.state(parent).await {
        TaskState::Waiting { on, .. } => *found.ids.lock() = on,
        other => panic!("{other:?}"),
    }
    env.fx.open("p1");
    env.fx.open("p2");
    assert_eq!(env.outcome(parent).await, "completed");
    assert_eq!(*found.outcomes.lock(), ["completed", "completed"]);
    env.close().await;
}

// ─── Review follow-ups ──────────────────────────────────────────────────────

/// A waiter of its own kind, so its definition can be removed or replaced.
fn versioned(version: u32) -> pi_durable::harness::Task {
    let builder = pi_durable::harness::define_task(
        "test.versioned",
        version,
        |_| Ok(json!({"phase": "wait"})),
        |_, runtime, context| async move { set(&runtime, &context, aborted_next(None)).await },
    )
    .phase("wait", |task, runtime, context| async move {
        let on: Vec<TaskId> = serde_json::from_value(task.input["on"].clone())?;
        set(&runtime, &context, wait_on(&on, JoinPolicy::AllSettled, 0)).await
    })
    .phase("resume", |_, runtime, context| async move {
        set(&runtime, &context, completed_next(json!("v1"))).await
    })
    .phase("migrated", |_, runtime, context| async move {
        set(&runtime, &context, completed_next(json!("v2"))).await
    });
    if version == 2 {
        builder
            .migrate(|input, _, _| Ok((input.clone(), json!({"phase": "migrated"}))))
            .build()
    } else {
        builder.build()
    }
}

async fn create_versioned_waiter(
    env: &Env,
    task: &pi_durable::harness::Task,
    on: TaskId,
) -> TaskId {
    let task = task.clone();
    env.root
        .commit(
            move |tx| async move { tx.create_task(&task, json!({"on": [on]}), own()).await },
            ctx(),
        )
        .await
        .unwrap()
}

async fn inspected(env: &Env, id: TaskId) -> Option<TaskInspectionState> {
    let inspection = env.harness.inspect(ctx()).await.unwrap();
    inspection
        .tasks
        .iter()
        .find(|task| task.record.id == id)
        .map(|task| task.state.clone())
}

fn install_task(env: &Env, task: pi_durable::harness::Task) {
    install(
        &env.setup.registry,
        pi_durable::harness::Extension::new("task:test.versioned").with_task(task),
    );
}

#[tokio::test]
async fn keeps_a_waiting_task_blocked_without_its_definition_and_resumes_it_migrated_under_a_newer_one(
) {
    let env = Env::new().await;
    let v1 = versioned(1);
    install_task(&env, v1.clone());
    let other = env.start("other").await;
    let waiter = create_versioned_waiter(&env, &v1, other).await;
    env.until_status(waiter, TaskStatus::Waiting).await;
    env.setup.registry.uninstall("task:test.versioned").unwrap();
    env.fx.open("other");
    env.harness.wait_for_task(other, ctx()).await.unwrap();
    assert_eq!(
        inspected(&env, waiter).await,
        Some(TaskInspectionState::Blocked {
            reason: pi_durable::harness::BlockedReason::MissingTask,
            error: None
        })
    );
    assert_eq!(env.status(waiter).await, TaskStatus::Waiting);
    install_task(&env, versioned(2));
    let record = env.harness.wait_for_task(waiter, ctx()).await.unwrap();
    assert_eq!(
        outcome_of(&record),
        TaskOutcome::Completed {
            result: json!("v2")
        }
    );
    env.close().await;
}

#[tokio::test]
async fn orphans_an_aborted_waiting_task_without_its_definition_at_once_leaving_the_task_it_waits_on_running(
) {
    let env = Env::new().await;
    let v1 = versioned(1);
    install_task(&env, v1.clone());
    let other = env.start("other").await;
    let waiter = create_versioned_waiter(&env, &v1, other).await;
    env.until_status(waiter, TaskStatus::Waiting).await;
    env.setup.registry.uninstall("task:test.versioned").unwrap();
    assert!(matches!(
        env.harness.abort_task(waiter, ctx()).await.unwrap(),
        AbortTaskResult::Marked
    ));
    assert_eq!(
        env.state(waiter).await,
        TaskState::Terminal {
            outcome: TaskOutcome::Orphaned {
                reason: "missing_task".into()
            }
        }
    );
    assert_eq!(env.status(other).await, TaskStatus::Running);
    env.fx.open("other");
    env.close().await;
}

#[tokio::test]
async fn never_migrates_a_held_outcome_a_newer_definition_leaves_it_and_its_version_alone() {
    let env = Env::new().await;
    let holder = |version: u32| {
        let fx = env.fx.clone();
        pi_durable::harness::define_task(
            "test.holder",
            version,
            |_| Ok(json!({"phase": "run"})),
            |_, runtime, context| async move { set(&runtime, &context, aborted_next(None)).await },
        )
        .phase("run", move |task, runtime, context| {
            let fx = fx.clone();
            async move {
                let id = task.id;
                runtime
                    .commit(
                        move |tx, _| async move {
                            spawn_child(&tx, &fx, id, "child").await?;
                            Ok(None)
                        },
                        &context,
                    )
                    .await?;
                set(&runtime, &context, completed_next(json!("held"))).await
            }
        })
        .migrate(|_, _, _| Err(pi_durable::Error::msg("never migrates")))
        .build()
    };
    let install_holder = |task: pi_durable::harness::Task| {
        install(
            &env.setup.registry,
            pi_durable::harness::Extension::new("task:test.holder").with_task(task),
        )
    };
    let v1 = holder(1);
    install_holder(v1.clone());
    let parent = env
        .root
        .commit(
            move |tx| async move { tx.create_task(&v1, serde_json::Value::Null, own()).await },
            ctx(),
        )
        .await
        .unwrap();
    env.until_status(parent, TaskStatus::Completing).await;
    // The same extension name replaces the old one in place.
    install_holder(holder(2));
    env.fx.open("child");
    let settled_parent = env.harness.wait_for_task(parent, ctx()).await.unwrap();
    assert_eq!(
        outcome_of(&settled_parent),
        TaskOutcome::Completed {
            result: json!("held")
        }
    );
    assert_eq!(settled_parent.version, 1);
    assert!(
        env.setup.reports.lock().is_empty(),
        "{:?}",
        env.setup.reports.lock()
    );
    env.close().await;
}

#[tokio::test]
async fn treats_a_held_task_as_live_outcomes_rejects_and_a_task_waiting_on_it_resumes_at_its_final_commit(
) {
    let env = Env::new().await;
    let _ = spawn_and_finish(&env.fx, "held", "child");
    let held = env.start("held").await;
    env.until_status(held, TaskStatus::Completing).await;
    let rejection: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
    {
        let rejection = rejection.clone();
        env.fx.script_run("reader", move |runtime, context| {
            let rejection = rejection.clone();
            async move {
                *rejection.lock() = match runtime.outcomes(&[held], &context).await {
                    Ok(_) => "resolved".to_owned(),
                    Err(error) => error.to_string(),
                };
                set(
                    &runtime,
                    &context,
                    wait_on(&[held], JoinPolicy::AllSettled, 1),
                )
                .await
            }
        });
    }
    let reader = env.start("reader").await;
    env.until_status(reader, TaskStatus::Waiting).await;
    assert_eq!(*rejection.lock(), format!("Task {held} is not terminal"));
    env.fx.open("child");
    assert_eq!(env.outcome(reader).await, "completed");
    assert!(env.fx.logged("resume:reader"));
    env.close().await;
}

// ─── Conversation abort and boundaries ──────────────────────────────────────

#[tokio::test]
async fn marks_a_held_completed_task_with_conversation_abort_the_work_below_is_aborted_the_outcome_stays(
) {
    let env = Env::new().await;
    let child = spawn_and_finish(&env.fx, "held", "child");
    let held = env.start("held").await;
    env.until_status(held, TaskStatus::Completing).await;
    env.root.abort(ctx(), Default::default()).await.unwrap();
    assert_eq!(env.outcome(child.get()).await, "aborted");
    let record = env.harness.wait_for_task(held, ctx()).await.unwrap();
    assert_eq!(outcome_name(&outcome_of(&record)), "completed");
    assert!(record.abort_requested);
    env.close().await;
}

#[tokio::test]
async fn marks_and_awaits_only_the_background_work_reached_when_background_true_is_admitted() {
    let env = Env::new().await;
    env.fx.slow_abort("first");
    let first = env.start_as(&env.root, "first", background()).await;
    env.until_logged("run:first").await;
    let aborting = spawn({
        let root = env.root.clone();
        async move {
            root.abort(
                ctx(),
                pi_durable::harness::ConversationAbortOptions { background: true },
            )
            .await
        }
    });
    env.until_abort_marked(first).await;
    let later = env.start_as(&env.root, "later", background()).await;
    env.fx.open("abort.first");
    join(aborting).await.unwrap();
    assert_ne!(env.status(later).await, TaskStatus::Terminal);
    assert!(!env.record(later).await.abort_requested);
    env.harness.abort_task(later, ctx()).await.unwrap();
    env.close().await;
}

#[tokio::test]
async fn stops_a_cascade_at_an_unmarked_background_task_but_not_at_a_marked_one() {
    let env = Env::new().await;
    env.fx.slow_abort("owner");
    let (owner, outer, background_task, inner) = {
        let fx = env.fx.clone();
        env.root
            .commit(
                move |tx| async move {
                    let owner = create_node(&tx, &fx, "owner", own()).await?;
                    let outer = tx
                        .create_conversation(ConversationOwnership::Task(owner))
                        .await?;
                    let background_task = create_node(
                        &tx,
                        &fx,
                        "background",
                        pi_durable::types::TaskOptions {
                            background: Some(true),
                            ..own_in(outer.id)
                        },
                    )
                    .await?;
                    let inner = tx
                        .create_conversation(ConversationOwnership::Task(background_task))
                        .await?;
                    Ok((owner, outer.id, background_task, inner.id))
                },
                ctx(),
            )
            .await
            .unwrap()
    };
    env.until_logged("run:owner").await;
    env.until_logged("run:background").await;
    // The owner's abort handler starts at once: background work is not its ordinary owned work.
    env.harness.abort_task(owner, ctx()).await.unwrap();
    env.until_logged("abort:owner").await;
    let inner = env
        .harness
        .conversation(inner, ctx())
        .await
        .unwrap()
        .unwrap();
    let outer = env
        .harness
        .conversation(outer, ctx())
        .await
        .unwrap()
        .unwrap();
    let shielded = env.start_as(&inner, "shielded", own()).await;
    let exposed = env.start_as(&outer, "exposed", own()).await;
    assert_eq!(env.outcome(exposed).await, "aborted");
    assert!(!env.record(shielded).await.abort_requested);
    // Marked directly, the background task cascades into its own subtree.
    env.harness
        .abort_task(background_task, ctx())
        .await
        .unwrap();
    assert_eq!(env.outcome(shielded).await, "aborted");
    assert_eq!(env.outcome(background_task).await, "aborted");
    env.fx.open("abort.owner");
    assert_eq!(env.outcome(owner).await, "aborted");
    env.close().await;
}

/// Rejects, once, the commit that makes the task in `target` terminal.
struct RejectFinalize {
    target: Mutex<Option<TaskId>>,
}

#[async_trait::async_trait]
impl Hooks for RejectFinalize {
    async fn commit(&self, writes: &[pi_durable::types::StorageWrite]) -> pi_durable::Result<()> {
        let target = *self.target.lock();
        let finalizes = writes.iter().any(|write| match write {
            pi_durable::types::StorageWrite::Task { value } => {
                Some(value.id) == target && matches!(value.state, TaskState::Terminal { .. })
            }
            _ => false,
        });
        if finalizes {
            *self.target.lock() = None;
            return Err(pi_durable::Error::msg("disk gone"));
        }
        Ok(())
    }
}

#[tokio::test]
async fn fails_the_harness_on_a_failed_finalization_which_reopening_applies() {
    let hooks = Arc::new(RejectFinalize {
        target: Mutex::new(None),
    });
    let storage = HookStorage::new(hooks.clone());
    let env = Env::on(storage.clone()).await;
    let _ = spawn_and_finish(&env.fx, "parent", "child");
    let parent = env.start("parent").await;
    env.until_status(parent, TaskStatus::Completing).await;
    *hooks.target.lock() = Some(parent);
    env.fx.open("child");
    match env.harness.session().closed().await {
        pi_durable::types::SessionEnd::Failed(error) => assert_eq!(error.to_string(), "disk gone"),
        pi_durable::types::SessionEnd::Closed => panic!("the session closed without failing"),
    }
    assert_eq!(*env.setup.reports.lock(), ["disk gone".to_owned()]);
    env.close().await;
    storage.inner.reopen();
    let env = env.reopened(storage.clone()).await;
    assert_eq!(env.outcome(parent).await, "completed");
    env.close().await;
}

// ─── Recovery through ownership edges ───────────────────────────────────────

#[tokio::test]
async fn shows_an_abort_marked_owner_waiting_for_work_in_its_owned_conversation_before_resume_after_reopen(
) {
    let (storage, parts) = fresh();
    let session = pi_durable::session::create_session(
        storage.clone(),
        pi_durable::session::SessionOptions::default(),
    );
    let (owner, inner) = {
        let node = parts.0.node();
        session
            .commit(
                move |tx| async move {
                    let conversation = tx
                        .create_conversation(ConversationOwnership::Ownerless)
                        .await?;
                    let owner = tx
                        .create_task(&node, json!({"name": "owner"}), own_in(conversation.id))
                        .await?;
                    let child = tx
                        .create_conversation(ConversationOwnership::Task(owner))
                        .await?;
                    let inner = tx
                        .create_task(&node, json!({"name": "inner"}), own_in(child.id))
                        .await?;
                    Ok((owner, inner))
                },
                ctx(),
            )
            .await
            .unwrap()
    };
    patch(&session, owner, |record| record.abort_requested = true).await;
    session.close(ctx()).await.unwrap();
    storage.reopen();

    let harness = open(storage, &parts.1).await;
    let inspection = harness.inspect(ctx()).await.unwrap();
    let state = inspection
        .tasks
        .iter()
        .find(|task| task.record.id == owner)
        .map(|task| task.state.clone());
    assert_eq!(
        state,
        Some(TaskInspectionState::Waiting { on: vec![inner] })
    );
    harness.resume().unwrap();
    assert_eq!(
        outcome_status(&harness.wait_for_task(owner, ctx()).await.unwrap()),
        "aborted"
    );
    assert_eq!(parts.0.log_with("abort:"), ["abort:inner", "abort:owner"]);
    harness.close(ctx()).await.unwrap();
}

/// Script `child` to own a conversation (with a held `inner` task when asked), and keep running.
fn child_with_inner(fx: &Fx, conversation: Option<ConvSlot>, with_inner: bool) {
    let fx_task = fx.clone();
    fx.script_run("child", move |runtime, context| {
        let (fx, conversation) = (fx_task.clone(), conversation.clone());
        async move {
            let owner = runtime.task_id();
            runtime
                .commit(
                    move |tx, _| async move {
                        let created = tx
                            .create_conversation(ConversationOwnership::Task(owner))
                            .await?;
                        if let Some(slot) = &conversation {
                            *slot.lock() = Some(created.id);
                        }
                        if with_inner {
                            create_node(&tx, &fx, "inner", own_in(created.id)).await?;
                        }
                        Ok(Some(resume_running(1)))
                    },
                    &context,
                )
                .await
        }
    });
}

#[tokio::test]
async fn keeps_the_root_busy_after_reopen_for_work_below_a_child_tasks_owned_conversation() {
    let storage = memory();
    let env = Env::on(storage.clone()).await;
    child_with_inner(&env.fx, None, true);
    let _ = parent_of(&env.fx, "parent", &["child"], JoinPolicy::AllSettled);
    let parent = env.start("parent").await;
    env.until_logged("run:inner").await;
    env.close().await;

    storage.reopen();
    let env = env.reopened(storage.clone()).await;
    let idle = spawn({
        let root = env.root.clone();
        async move { root.wait_for_idle(ctx()).await }
    });
    assert!(!settled(&idle).await);
    env.fx.open("inner");
    join(idle).await.unwrap();
    assert_eq!(env.outcome(parent).await, "completed");
    env.close().await;
}

#[tokio::test]
async fn keeps_a_finished_background_ancestor_a_boundary_after_reopen_which_background_true_crosses(
) {
    let storage = memory();
    let env = Env::on(storage.clone()).await;
    let conversation = conv_slot();
    child_with_inner(&env.fx, Some(conversation.clone()), false);
    let _ = parent_of(&env.fx, "background", &["child"], JoinPolicy::AllSettled);
    let background_task = env.start_as(&env.root, "background", background()).await;
    env.harness
        .wait_for_task(background_task, ctx())
        .await
        .unwrap();
    env.close().await;

    storage.reopen();
    let env = env.reopened(storage.clone()).await;
    let child = env
        .harness
        .conversation(conversation.lock().unwrap(), ctx())
        .await
        .unwrap()
        .unwrap();
    let below = env.start_as(&child, "below", own()).await;
    env.until_logged("run:below").await;
    env.root.wait_for_idle(ctx()).await.unwrap();
    env.root.abort(ctx(), Default::default()).await.unwrap();
    assert_eq!(env.status(below).await, TaskStatus::Running);
    env.root
        .abort(
            ctx(),
            pi_durable::harness::ConversationAbortOptions { background: true },
        )
        .await
        .unwrap();
    assert_eq!(env.outcome(below).await, "aborted");
    env.close().await;
}
