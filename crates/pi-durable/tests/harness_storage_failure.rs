//! Port of the `a failed Storage call` cases of `test/harness-storage-failure.test.ts`.
//!
//! Skipped (reason):
//! - "ends everything ...": the `watchDoc` and `watchEvents` stream halves (their `closed` reasons are covered by
//!   `session_watches` and `harness_events`); the task wait, idle wait, later calls, `closed`, signal and report halves
//!   are kept.
//! - "fails only the call for an invalid request": the TS requests are malformed cursors and ranges that the typed Rust
//!   `Cursor`/`EntryQuery` cannot express.
//! - "fails it for a throw in its own commit listeners": `Harness::observe_commits` is not public in Rust.
//! - "does not fail it for a read its caller cancelled": a `Hooks` cannot see the caller's context.
//! - All of `listener and report errors`: they test JS promise/thenable/realm behavior (rejecting `onReport`
//!   promises, fulfilled thenables, cross-realm rejections, unformattable thrown values, throwing clocks); Rust
//!   callbacks are synchronous closures and panics are not caught.

mod harness_boundary_support;
mod harness_support;
mod support;

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use harness_boundary_support::*;
use harness_support::{ctx, install, open, setup, wait_for, Setup};
use parking_lot::Mutex;
use pi_durable::harness::Conversation;
use pi_durable::harness::{define_task, Extension, Harness, SubmissionDraft, Task};
use pi_durable::ids::TaskId;
use pi_durable::types::{
    ConversationOwnership, EntryDraft, SessionEnd, TaskOptions, TaskOwnership,
};
use pi_durable::{Error, Result};
use serde_json::{json, Value};
use support::ControlledStorage;

/// Fails each method named in `failing` once, with `error`; holds the context read's range scan (a scan with a limit
/// above 1) while `held` is set; records the order of range pages and close.
struct FailingCalls {
    failing: Mutex<HashSet<&'static str>>,
    held_entered: tokio::sync::Notify,
    held: tokio::sync::watch::Sender<bool>,
    hold_range: AtomicBool,
    log: Mutex<Vec<String>>,
    fail_close: AtomicBool,
}

impl FailingCalls {
    fn new() -> Arc<FailingCalls> {
        Arc::new(FailingCalls {
            failing: Mutex::new(HashSet::new()),
            held_entered: tokio::sync::Notify::new(),
            held: tokio::sync::watch::channel(true).0,
            hold_range: AtomicBool::new(false),
            log: Mutex::new(Vec::new()),
            fail_close: AtomicBool::new(false),
        })
    }

    fn fail(&self, method: &'static str) {
        self.failing.lock().insert(method);
    }

    fn take(&self, method: &'static str) -> Result<()> {
        if self.failing.lock().remove(method) {
            Err(Error::msg("disk gone"))
        } else {
            Ok(())
        }
    }
}

#[async_trait]
impl Hooks for FailingCalls {
    async fn task(&self, _id: TaskId) -> Result<()> {
        self.take("task")
    }

    async fn mint_id(&self) -> Result<()> {
        self.take("mintId")
    }

    async fn scan_entries(&self, limit: usize, has_cursor: bool) -> Result<()> {
        if limit > 1 {
            self.log.lock().push(if has_cursor {
                "next".into()
            } else {
                "first".into()
            });
            if self.hold_range.load(Ordering::SeqCst) && !has_cursor {
                self.held_entered.notify_one();
                let mut receiver = self.held.subscribe();
                let _ = receiver.wait_for(|held| !*held).await;
            }
            self.take("scanRange")?;
        }
        Ok(())
    }

    async fn before_close(&self) {
        self.log.lock().push("close".into());
    }

    async fn after_close(&self) -> Result<()> {
        if self.fail_close.load(Ordering::SeqCst) {
            return Err(Error::msg("close failed"));
        }
        Ok(())
    }
}

/// Waits for its signal, records that it saw it, and ends `aborted` through its abort handler.
fn waiting_task(signals: Arc<Mutex<Vec<&'static str>>>) -> Task {
    define_task(
        "test.waiting",
        1,
        |_| Ok(json!({"phase": "work"})),
        |_task, runtime, context| async move {
            runtime
                .commit(|_, _| async { Ok(Some(aborted_next(None))) }, &context)
                .await
        },
    )
    .phase("work", move |_task, runtime, _context| {
        let signals = signals.clone();
        async move {
            runtime.signal().wait().await;
            signals.lock().push("aborted");
            Err(Error::msg("aborted"))
        }
    })
    .build()
}

struct Started {
    harness: Harness,
    root: Conversation,
    setup: Setup,
    waiting: Task,
    signals: Arc<Mutex<Vec<&'static str>>>,
}

async fn started(storage: Arc<dyn pi_durable::types::Storage>) -> Started {
    let signals = Arc::new(Mutex::new(Vec::new()));
    let waiting = waiting_task(signals.clone());
    let setup = setup();
    install(
        &setup.registry,
        Extension::new("tasks").with_task(waiting.clone()),
    );
    let harness = open(storage, &setup).await;
    let root = harness.root(None, ctx()).await.unwrap();
    Started {
        harness,
        root,
        setup,
        waiting,
        signals,
    }
}

async fn note(root: &Conversation) -> Result<()> {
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
}

#[track_caller]
fn assert_session_failed(error: Error, cause: &str) {
    assert!(
        error.is_session_failed(),
        "expected SessionFailed, got {error:?}"
    );
    assert_eq!(error.cause().expect("cause").to_string(), cause);
}

async fn failure_of(harness: &Harness) -> String {
    match harness.session().closed().await {
        SessionEnd::Failed(error) => error.to_string(),
        SessionEnd::Closed => panic!("the session closed without failing"),
    }
}

#[tokio::test]
async fn ends_everything_with_the_first_error_the_call_later_calls_waits_and_running_tasks() {
    let storage = ControlledStorage::new();
    let s = started(storage.clone()).await;
    let waiting = s.waiting.clone();
    let id = s
        .root
        .commit(
            move |tx| async move {
                tx.create_task(
                    &waiting,
                    Value::Null,
                    TaskOptions::new(TaskOwnership::Conversation),
                )
                .await
            },
            ctx(),
        )
        .await
        .unwrap();
    s.harness.resume().unwrap();
    {
        let harness = s.harness.clone();
        wait_for(|| {
            let harness = harness.clone();
            async move {
                harness
                    .get_task(id, ctx())
                    .await
                    .unwrap()
                    .is_some_and(|task| {
                        task.state.status() == pi_durable::types::TaskStatus::Running
                    })
            }
        })
        .await;
    }
    let task = {
        let harness = s.harness.clone();
        spawn(async move { harness.wait_for_task(id, ctx()).await })
    };
    let idle = {
        let harness = s.harness.clone();
        spawn(async move { harness.wait_for_idle(ctx()).await })
    };
    storage.fail_next_commit(Error::msg("disk gone"));
    // The call that hit it gets the storage error itself.
    assert_eq!(note(&s.root).await.unwrap_err().to_string(), "disk gone");
    assert_session_failed(err_of(join(task).await), "disk gone");
    assert_session_failed(err_of(join(idle).await), "disk gone");
    // Every later call, and a wait that starts now.
    assert_session_failed(err_of(s.harness.get_task(id, ctx()).await), "disk gone");
    assert_session_failed(err_of(s.harness.wait_for_idle(ctx()).await), "disk gone");
    assert_session_failed(
        err_of(s.root.submit(SubmissionDraft::input("x"), ctx()).await),
        "disk gone",
    );
    assert_eq!(failure_of(&s.harness).await, "disk gone");
    // The running task saw its signal.
    wait_for(|| {
        let signals = s.signals.clone();
        async move { signals.lock().as_slice() == ["aborted"] }
    })
    .await;
    assert_eq!(*s.setup.reports.lock(), ["disk gone".to_owned()]);
    s.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn fails_it_from_a_read_off_the_session_line_as_a_context_read_makes() {
    let hooks = FailingCalls::new();
    let storage = HookStorage::new(hooks.clone());
    let s = started(storage).await;
    note(&s.root).await.unwrap();
    hooks.fail("scanRange");
    assert_eq!(
        err_of(s.root.context(ctx(), None).await).to_string(),
        "disk gone"
    );
    assert_eq!(failure_of(&s.harness).await, "disk gone");
    assert_eq!(*s.setup.reports.lock(), ["disk gone".to_owned()]);
    s.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn ends_storage_calls_underway_with_session_failed_and_closes_once_they_have_settled() {
    let hooks = FailingCalls::new();
    let storage = HookStorage::new(hooks.clone());
    let s = started(storage).await;
    note(&s.root).await.unwrap();
    hooks.hold_range.store(true, Ordering::SeqCst);
    let reading = {
        let root = s.root.clone();
        spawn(async move { root.context(ctx(), None).await })
    };
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        hooks.held_entered.notified(),
    )
    .await
    .expect("range scan held");
    // Another call fails the Session while the context read is underway.
    hooks.fail("mintId");
    assert_eq!(note(&s.root).await.unwrap_err().to_string(), "disk gone");
    let closed = {
        let harness = s.harness.clone();
        spawn(async move { harness.session().closed().await })
    };
    assert!(!settled(&closed).await);
    // The read succeeds at the backend, yet its caller gets the failure: nothing it read is used.
    hooks.held.send_replace(false);
    assert_session_failed(err_of(join(reading).await), "disk gone");
    assert!(matches!(join(closed).await, SessionEnd::Failed(_)));
    s.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn closes_the_backend_only_after_a_paged_read_underway_which_cannot_start_another_page() {
    let hooks = FailingCalls::new();
    let storage = HookStorage::new(hooks.clone());
    let s = started(storage).await;
    // More entries than one page of the context read.
    let id = s.root.id;
    s.root
        .commit(
            move |tx| async move {
                for _ in 0..300 {
                    tx.append_entry(id, EntryDraft::new("note")).await?;
                }
                Ok(())
            },
            ctx(),
        )
        .await
        .unwrap();
    hooks.log.lock().clear();
    hooks.hold_range.store(true, Ordering::SeqCst);
    let reading = {
        let root = s.root.clone();
        spawn(async move { root.context(ctx(), None).await })
    };
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        hooks.held_entered.notified(),
    )
    .await
    .expect("first page held");
    let closing = {
        let harness = s.harness.clone();
        spawn(async move { harness.close(ctx()).await })
    };
    // Let the close begin (and refuse new storage calls) before the first page returns.
    for _ in 0..5 {
        support::flush().await;
    }
    hooks.held.send_replace(false);
    expect_contains(join(reading).await, "is closed");
    join(closing).await.unwrap();
    assert_eq!(*hooks.log.lock(), ["first", "close"]);
    assert!(matches!(
        s.harness.session().closed().await,
        SessionEnd::Closed
    ));
}

#[tokio::test]
async fn fails_it_when_storage_cannot_close_and_an_earlier_failure_stays_the_cause() {
    let hooks = FailingCalls::new();
    hooks.fail_close.store(true, Ordering::SeqCst);
    let healthy = started(HookStorage::new(hooks.clone())).await;
    assert_eq!(
        healthy.harness.close(ctx()).await.unwrap_err().to_string(),
        "close failed"
    );
    assert_eq!(failure_of(&healthy.harness).await, "close failed");
    assert_eq!(*healthy.setup.reports.lock(), ["close failed".to_owned()]);

    let hooks = FailingCalls::new();
    hooks.fail_close.store(true, Ordering::SeqCst);
    let storage = HookStorage::new(hooks.clone());
    let failed = started(storage.clone()).await;
    storage.inner.fail_next_commit(Error::msg("disk gone"));
    assert_eq!(
        note(&failed.root).await.unwrap_err().to_string(),
        "disk gone"
    );
    assert_eq!(failure_of(&failed.harness).await, "disk gone");
    assert_eq!(*failed.setup.reports.lock(), ["disk gone".to_owned()]);
}

#[tokio::test]
async fn rejects_the_harnesss_own_calls_with_session_failed_after_a_failure() {
    let storage = ControlledStorage::new();
    let s = started(storage.clone()).await;
    storage.fail_next_commit(Error::msg("disk gone"));
    assert_eq!(note(&s.root).await.unwrap_err().to_string(), "disk gone");
    assert_session_failed(err_of(s.harness.resume()), "disk gone");
    assert_session_failed(err_of(s.harness.root(None, ctx()).await), "disk gone");
    assert_session_failed(
        err_of(s.harness.conversation(s.root.id, ctx()).await),
        "disk gone",
    );
    assert_session_failed(
        err_of(
            s.harness
                .create_conversation(
                    pi_durable::harness::ConversationCreateOptions::new(
                        ConversationOwnership::Ownerless,
                    ),
                    ctx(),
                )
                .await,
        ),
        "disk gone",
    );
    s.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn ends_what_a_task_holds_with_session_failed_not_as_cancelled_by_its_signal() {
    let ends: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let watching = Arc::new(tokio::sync::Notify::new());
    let watcher = {
        let (ends, watching) = (ends.clone(), watching.clone());
        define_task(
            "test.watcher",
            1,
            |_| Ok(json!({"phase": "work"})),
            |_task, _runtime, _context| async { Ok(()) },
        )
        .phase("work", move |_task, runtime, context| {
            let (ends, watching) = (ends.clone(), watching.clone());
            async move {
                let handle = runtime
                    .conversation(runtime.conversation_id(), &context)
                    .await?
                    .expect("conversation");
                let idle = {
                    let context = context.clone();
                    spawn(async move { handle.wait_for_idle(&context).await })
                };
                watching.notify_one();
                let end = match idle.await {
                    Ok(Ok(())) => "resolved".to_owned(),
                    Ok(Err(error)) if error.is_session_failed() => "SessionFailed".to_owned(),
                    other => format!("other: {other:?}"),
                };
                ends.lock().push(end);
                Err(Error::msg("session failed"))
            }
        })
        .build()
    };
    let storage = ControlledStorage::new();
    let setup = setup();
    install(
        &setup.registry,
        Extension::new("tasks").with_task(watcher.clone()),
    );
    let harness = open(storage.clone(), &setup).await;
    let root = harness.root(None, ctx()).await.unwrap();
    root.commit(
        move |tx| async move {
            tx.create_task(
                &watcher,
                Value::Null,
                TaskOptions::new(TaskOwnership::Conversation),
            )
            .await
        },
        ctx(),
    )
    .await
    .unwrap();
    harness.resume().unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), watching.notified())
        .await
        .expect("watching");
    storage.fail_next_commit(Error::msg("disk gone"));
    assert_eq!(note(&root).await.unwrap_err().to_string(), "disk gone");
    assert_eq!(failure_of(&harness).await, "disk gone");
    wait_for(|| {
        let ends = ends.clone();
        async move { !ends.lock().is_empty() }
    })
    .await;
    assert_eq!(*ends.lock(), ["SessionFailed".to_owned()]);
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn fails_it_from_a_failed_id_mint() {
    let hooks = FailingCalls::new();
    let s = started(HookStorage::new(hooks.clone())).await;
    hooks.fail("mintId");
    assert_eq!(note(&s.root).await.unwrap_err().to_string(), "disk gone");
    assert_eq!(failure_of(&s.harness).await, "disk gone");
    s.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn does_not_commit_what_a_callback_did_after_it_caught_a_failed_read() {
    let hooks = FailingCalls::new();
    let storage = HookStorage::new(hooks.clone());
    let s = started(storage.clone()).await;
    let written = storage.inner.commit_count();
    hooks.fail("task");
    let id = s.root.id;
    let result = s
        .root
        .commit(
            move |tx| async move {
                let _ = tx.task(TaskId::from(1)).await;
                tx.append_entry(id, EntryDraft::new("note"))
                    .await
                    .map(|_| ())
            },
            ctx(),
        )
        .await;
    assert_session_failed(err_of(result), "disk gone");
    assert_eq!(storage.inner.commit_count(), written);
    s.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn fails_it_for_a_storage_request_error_from_a_commit_whose_effect_is_unknown() {
    let storage = ControlledStorage::new();
    let s = started(storage.clone()).await;
    storage.fail_next_commit(Error::storage_request("bad batch"));
    let error = note(&s.root).await.unwrap_err();
    assert!(error.is_storage_request(), "{error:?}");
    match s.harness.session().closed().await {
        SessionEnd::Failed(error) => assert!(error.is_storage_request(), "{error:?}"),
        SessionEnd::Closed => panic!("the session closed without failing"),
    }
    s.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn fails_it_for_a_storage_error_during_a_host_close_before_the_backend_closes() {
    let storage = ControlledStorage::new();
    let s = started(storage.clone()).await;
    let held = storage.hold_commits();
    storage.fail_next_commit(Error::msg("disk gone"));
    let committing = {
        let root = s.root.clone();
        spawn(async move { note(&root).await })
    };
    held.entered().await;
    let closing = {
        let harness = s.harness.clone();
        spawn(async move { harness.close(ctx()).await })
    };
    held.release();
    assert_eq!(err_of(join(committing).await).to_string(), "disk gone");
    let _ = join(closing).await;
    assert_eq!(failure_of(&s.harness).await, "disk gone");
    assert_eq!(*s.setup.reports.lock(), ["disk gone".to_owned()]);
}

#[tokio::test]
async fn ends_an_abort_that_joins_a_run_ignoring_its_signal() {
    let release = Arc::new(tokio::sync::Notify::new());
    let entered = Arc::new(tokio::sync::Notify::new());
    let stubborn = {
        let (release, entered) = (release.clone(), entered.clone());
        define_task(
            "test.stubborn",
            1,
            |_| Ok(json!({"phase": "work"})),
            |_task, _runtime, _context| async { Ok(()) },
        )
        .phase("work", move |_task, runtime, context| {
            let (release, entered) = (release.clone(), entered.clone());
            async move {
                entered.notify_one();
                release.notified().await;
                runtime
                    .commit(|_, _| async { Ok(Some(aborted_next(None))) }, &context)
                    .await
            }
        })
        .build()
    };
    let storage = ControlledStorage::new();
    let setup = setup();
    install(
        &setup.registry,
        Extension::new("tasks").with_task(stubborn.clone()),
    );
    let harness = open(storage.clone(), &setup).await;
    let root = harness.root(None, ctx()).await.unwrap();
    let id = root
        .commit(
            move |tx| async move {
                tx.create_task(
                    &stubborn,
                    Value::Null,
                    TaskOptions::new(TaskOwnership::Conversation),
                )
                .await
            },
            ctx(),
        )
        .await
        .unwrap();
    harness.resume().unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), entered.notified())
        .await
        .expect("entered");
    let held = storage.hold_commits();
    let aborting = {
        let harness = harness.clone();
        spawn(async move { harness.abort_task(id, ctx()).await })
    };
    held.entered().await;
    held.release();
    // The abort mark commits and the abort joins the run, which ignores its signal; then the Session fails.
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    storage.fail_next_commit(Error::msg("disk gone"));
    assert_eq!(note(&root).await.unwrap_err().to_string(), "disk gone");
    assert_session_failed(err_of(join(aborting).await), "disk gone");
    assert_session_failed(err_of(harness.wait_for_idle(ctx()).await), "disk gone");
    release.notify_one();
    harness.close(ctx()).await.unwrap();
}
