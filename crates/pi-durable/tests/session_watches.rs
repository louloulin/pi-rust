mod support;

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use futures::FutureExt;
use parking_lot::Mutex;
use pi_chord::context::{
    background_context, create_context_key, with_abort_signal, with_cancel, with_context_value,
    AbortController, Context,
};
use pi_chord::delta::{apply_immutable, Op};
use pi_durable::documents::{define_doc, DocOwner, DocToken};
use pi_durable::session::{CommittedWatch, ObservedValue, Session};
use pi_durable::types::*;
use pi_durable::Error;
use serde_json::{json, Value};
use support::*;

fn state_doc() -> DocToken {
    define_doc("watch.state", 1, DocumentSemantics::Session, || {
        obj(json!({"value": 0, "items": ["a", "b"], "retained": {"label": "stable"}}))
    })
    .build()
    .unwrap()
}

async fn create_state() -> TestSession {
    let harness = open_test_session();
    harness
        .session
        .commit(
            |tx| async move { tx.doc(&state_doc(), DocOwner::Session).await.map(|_| ()) },
            ctx(),
        )
        .await
        .unwrap();
    harness
}

async fn set_value(session: &Session, value: i64) {
    session
        .commit(
            move |tx| async move {
                tx.doc(&state_doc(), DocOwner::Session)
                    .await?
                    .set("value", value)?;
                Ok(())
            },
            ctx(),
        )
        .await
        .unwrap();
}

async fn watch_of(session: &Session) -> CommittedWatch {
    session
        .watch_doc(&state_doc(), DocOwner::Session, ctx())
        .await
        .unwrap()
        .unwrap()
}

fn value_of(value: &ObservedValue) -> i64 {
    value
        .as_ref()
        .map_or(-1, |value| value["value"].as_i64().unwrap())
}

type Deliveries = Arc<Mutex<Vec<(ObservedValue, Vec<Op>)>>>;

fn start_recording(watch: &CommittedWatch) -> Deliveries {
    let deliveries: Deliveries = Arc::new(Mutex::new(Vec::new()));
    let sink = deliveries.clone();
    watch
        .start(move |value, ops, _| {
            sink.lock().push((value, ops));
            async { Ok(()) }.boxed()
        })
        .unwrap();
    deliveries
}

#[tokio::test]
async fn never_creates_an_absent_document() {
    // "never creates an absent document"
    let harness = open_test_session();
    let commits = harness.storage.commit_count();
    assert!(harness
        .session
        .watch_doc(&state_doc(), DocOwner::Session, ctx())
        .await
        .unwrap()
        .is_none());
    assert_eq!(harness.storage.commit_count(), commits);
    assert_eq!(harness.storage.mints(), 0);
}

#[tokio::test]
async fn keeps_the_acquisition_revision_until_start_and_delivers_exact_committed_frames() {
    // "keeps the acquisition revision until start and delivers exact committed frames"
    let harness = create_state().await;
    let session = &harness.session;
    let watch = watch_of(session).await;
    let initial = watch.value().unwrap();
    set_value(session, 1).await;
    flush().await;
    let first = document_changes(&harness.last_publication()).remove(0);
    set_value(session, 2).await;
    flush().await;
    let second = document_changes(&harness.last_publication()).remove(0);
    assert!(Arc::ptr_eq(&watch.value().unwrap(), &initial));

    let inline = Arc::new(AtomicBool::new(true));
    let deliveries: Deliveries = Arc::new(Mutex::new(Vec::new()));
    let (sink, flag) = (deliveries.clone(), inline.clone());
    watch
        .start(move |value, ops, _| {
            assert!(!flag.load(Ordering::SeqCst), "listener ran inline");
            sink.lock().push((value, ops));
            async { Ok(()) }.boxed()
        })
        .unwrap();
    inline.store(false, Ordering::SeqCst);
    assert!(deliveries.lock().is_empty());
    flush().await;
    let seen = deliveries.lock().clone();
    assert_eq!(
        seen.iter().map(|(v, _)| value_of(v)).collect::<Vec<_>>(),
        vec![1, 2]
    );
    let (
        DocumentCommitChange::Document {
            value: v1, ops: o1, ..
        },
        DocumentCommitChange::Document {
            value: v2, ops: o2, ..
        },
    ) = (&first, &second)
    else {
        panic!()
    };
    assert!(Arc::ptr_eq(
        seen[0].0.as_ref().unwrap(),
        v1.as_ref().unwrap()
    ));
    assert_eq!(&seen[0].1, o1);
    assert!(Arc::ptr_eq(
        seen[1].0.as_ref().unwrap(),
        v2.as_ref().unwrap()
    ));
    assert_eq!(&seen[1].1, o2);
    assert_eq!(initial["value"], json!(0));
    watch.stop().await;
}

#[tokio::test]
async fn serializes_callbacks_and_buffers_exact_frames_committed_while_one_is_in_flight() {
    // "serializes callbacks and buffers exact frames committed while one is in flight"
    let harness = create_state().await;
    let session = &harness.session;
    let watch = watch_of(session).await;
    let entered = Deferred::new();
    let release = Deferred::new();
    let values = Arc::new(Mutex::new(Vec::new()));
    let active = Arc::new(AtomicUsize::new(0));
    let max_active = Arc::new(AtomicUsize::new(0));
    {
        let (entered, release, values, active, max_active) = (
            entered.clone(),
            release.clone(),
            values.clone(),
            active.clone(),
            max_active.clone(),
        );
        watch
            .start(move |value, _, _| {
                let (entered, release, values, active, max_active) = (
                    entered.clone(),
                    release.clone(),
                    values.clone(),
                    active.clone(),
                    max_active.clone(),
                );
                async move {
                    let now = active.fetch_add(1, Ordering::SeqCst) + 1;
                    max_active.fetch_max(now, Ordering::SeqCst);
                    let first = {
                        let mut values = values.lock();
                        values.push(value_of(&value));
                        values.len() == 1
                    };
                    if first {
                        entered.resolve();
                        release.wait().await;
                    }
                    active.fetch_sub(1, Ordering::SeqCst);
                    Ok(())
                }
                .boxed()
            })
            .unwrap();
    }
    set_value(session, 1).await;
    entered.wait().await;
    for value in 2..=20 {
        set_value(session, value).await;
    }
    assert_eq!(*values.lock(), vec![1]);
    release.resolve();
    flush().await;
    assert_eq!(max_active.load(Ordering::SeqCst), 1);
    assert_eq!(*values.lock(), (1..=20).collect::<Vec<i64>>());
    watch.stop().await;
}

#[tokio::test]
async fn allows_a_listener_to_initiate_a_later_session_commit() {
    // "allows a listener to initiate a later Session commit"
    let harness = create_state().await;
    let session = harness.session.clone();
    let watch = watch_of(&session).await;
    let completed = Deferred::new();
    let values = Arc::new(Mutex::new(Vec::new()));
    {
        let (completed, values, session) = (completed.clone(), values.clone(), session.clone());
        watch
            .start(move |value, _, _| {
                let (completed, values, session) =
                    (completed.clone(), values.clone(), session.clone());
                async move {
                    let current = value_of(&value);
                    values.lock().push(current);
                    if current == 1 {
                        set_value(&session, 2).await;
                    } else {
                        completed.resolve();
                    }
                    Ok(())
                }
                .boxed()
            })
            .unwrap();
    }
    set_value(&session, 1).await;
    completed.wait().await;
    assert_eq!(*values.lock(), vec![1, 2]);
    watch.stop().await;
}

#[tokio::test]
async fn collapses_101_pending_commits_to_one_root_replacement() {
    // "collapses 101 pending commits to one root replacement"
    let harness = create_state().await;
    let session = &harness.session;
    let watch = watch_of(session).await;
    for value in 1..=101 {
        set_value(session, value).await;
    }
    let deliveries = start_recording(&watch);
    flush().await;
    let seen = deliveries.lock().clone();
    assert_eq!(seen.len(), 1);
    assert_eq!(value_of(&seen[0].0), 101);
    assert_eq!(
        seen[0].1,
        vec![Op::Replace((*watch.value().unwrap()).clone())]
    );
    watch.stop().await;
}

#[tokio::test]
async fn never_folds_the_in_flight_frame_into_an_overflow_reset() {
    // "never folds the in-flight frame into an overflow reset"
    let harness = create_state().await;
    let session = &harness.session;
    let watch = watch_of(session).await;
    let entered = Deferred::new();
    let release = Deferred::new();
    let deliveries: Deliveries = Arc::new(Mutex::new(Vec::new()));
    {
        let (entered, release, deliveries) = (entered.clone(), release.clone(), deliveries.clone());
        watch
            .start(move |value, ops, _| {
                let (entered, release, deliveries) =
                    (entered.clone(), release.clone(), deliveries.clone());
                async move {
                    let first = {
                        let mut deliveries = deliveries.lock();
                        deliveries.push((value, ops));
                        deliveries.len() == 1
                    };
                    if first {
                        entered.resolve();
                        release.wait().await;
                    }
                    Ok(())
                }
                .boxed()
            })
            .unwrap();
    }
    set_value(session, 1).await;
    entered.wait().await;
    for value in 2..=102 {
        set_value(session, value).await;
    }
    release.resolve();
    flush().await;
    let seen = deliveries.lock().clone();
    assert_eq!(value_of(&seen[0].0), 1);
    assert_eq!(value_of(&seen[1].0), 102);
    assert_eq!(
        seen[1].1,
        vec![Op::Replace((*watch.value().unwrap()).clone())]
    );
    assert_eq!(seen.len(), 2);
    watch.stop().await;
}

#[tokio::test]
async fn folds_retirement_into_an_overflow_reset_and_then_closes() {
    // "folds retirement into an overflow reset and then closes"
    let harness = create_state().await;
    let session = &harness.session;
    let watch = watch_of(session).await;
    for value in 1..=100 {
        set_value(session, value).await;
    }
    session
        .commit(
            |tx| async move { tx.retire_doc(&state_doc(), DocOwner::Session).await },
            ctx(),
        )
        .await
        .unwrap();
    let deliveries = start_recording(&watch);
    assert!(matches!(watch.closed().await, WatchEnd::Retired));
    let seen = deliveries.lock().clone();
    assert_eq!(seen.len(), 1);
    assert!(seen[0].0.is_none());
    assert_eq!(seen[0].1, vec![Op::Replace(Value::Null)]);
}

#[tokio::test]
async fn delivers_structural_no_op_commits_only_when_the_value_changes() {
    // "delivers replayable structural no-op commits instead of suppressing them".
    // Deviation: the TypeScript tracker records `shift(); unshift(first)` as operations and commits them. The Rust
    // draft is a value copy diffed against the base (see session/tracker.rs), so an edit that leaves the value
    // deeply equal produces no operations, no write and no publication.
    let harness = create_state().await;
    let session = &harness.session;
    let watch = watch_of(session).await;
    let commits = harness.storage.commit_count();
    session
        .commit(
            |tx| async move {
                tx.doc(&state_doc(), DocOwner::Session)
                    .await?
                    .update(|doc| {
                        let items = doc["items"].as_array_mut().unwrap();
                        let first = items.remove(0);
                        items.insert(0, first);
                    })?;
                Ok(())
            },
            ctx(),
        )
        .await
        .unwrap();
    assert_eq!(harness.storage.commit_count(), commits);
    let deliveries = start_recording(&watch);
    flush().await;
    assert!(deliveries.lock().is_empty());
    watch.stop().await;
}

#[tokio::test]
async fn preserves_commit_context_values_without_inheriting_producer_cancellation() {
    // "preserves commit Context values without inheriting producer cancellation"
    let harness = create_state().await;
    let session = &harness.session;
    let watch = watch_of(session).await;
    let key = create_context_key::<String>("watch-test");
    let parent = AbortController::new();
    let commit_context = with_context_value(
        key,
        "newest-commit".to_owned(),
        &with_abort_signal(parent.signal(), background_context()),
    );
    let entered = Deferred::new();
    let release = Deferred::new();
    let delivered: Arc<Mutex<Option<Context>>> = Arc::new(Mutex::new(None));
    {
        let (entered, release, delivered) = (entered.clone(), release.clone(), delivered.clone());
        watch
            .start(move |_, _, context| {
                let (entered, release, delivered) =
                    (entered.clone(), release.clone(), delivered.clone());
                async move {
                    *delivered.lock() = Some(context);
                    entered.resolve();
                    release.wait().await;
                    Ok(())
                }
                .boxed()
            })
            .unwrap();
    }
    session
        .commit(
            |tx| async move {
                tx.doc(&state_doc(), DocOwner::Session)
                    .await?
                    .set("value", 1)?;
                Ok(())
            },
            &commit_context,
        )
        .await
        .unwrap();
    entered.wait().await;
    let delivery_context = delivered.lock().clone().unwrap();
    assert_eq!(
        delivery_context.value(&key),
        Some(&"newest-commit".to_owned())
    );
    assert!(delivery_context.abort_signal().is_none());
    parent.abort("caller finished");
    assert!(matches!(watch.stop().await, WatchEnd::Stopped));
    assert!(delivery_context.abort_signal().is_none());
    release.resolve();
}

#[tokio::test]
async fn keeps_earlier_immutable_revisions_stable() {
    // "keeps earlier immutable revisions stable"
    let harness = create_state().await;
    let session = &harness.session;
    let watch = watch_of(session).await;
    let initial = watch.value().unwrap();
    let deliveries = start_recording(&watch);
    set_value(session, 1).await;
    flush().await;
    let delivered = deliveries.lock()[0].0.clone().unwrap();
    assert!(Arc::ptr_eq(&delivered, &watch.value().unwrap()));
    assert!(!Arc::ptr_eq(&delivered, &initial));
    assert_eq!(delivered["retained"], initial["retained"]);
    assert_eq!(initial["value"], json!(0));
    watch.stop().await;
}

#[tokio::test]
async fn delivers_retirement_and_does_not_follow_recreation() {
    // "delivers retirement and does not follow recreation"
    let harness = create_state().await;
    let session = &harness.session;
    let old_watch = watch_of(session).await;
    let deliveries = start_recording(&old_watch);
    session
        .commit(
            |tx| async move {
                tx.retire_doc(&state_doc(), DocOwner::Session).await?;
                tx.doc(&state_doc(), DocOwner::Session)
                    .await?
                    .set("value", 10)?;
                Ok(())
            },
            ctx(),
        )
        .await
        .unwrap();
    assert!(matches!(old_watch.closed().await, WatchEnd::Retired));
    assert!(deliveries
        .lock()
        .iter()
        .map(|(v, _)| v.is_none())
        .eq([true]));
    assert!(old_watch.value().is_none());

    let replacement = watch_of(session).await;
    assert_eq!(replacement.value().unwrap()["value"], json!(10));
    set_value(session, 11).await;
    flush().await;
    assert!(old_watch.value().is_none());
    replacement.stop().await;
}

#[tokio::test]
async fn session_close_discards_retirement_buffered_before_start() {
    // "Session close discards retirement buffered before start"
    let harness = create_state().await;
    let session = &harness.session;
    let watch = watch_of(session).await;
    let baseline = watch.value().unwrap();
    session
        .commit(
            |tx| async move { tx.retire_doc(&state_doc(), DocOwner::Session).await },
            ctx(),
        )
        .await
        .unwrap();
    session.close(ctx()).await.unwrap();
    assert!(matches!(watch.closed().await, WatchEnd::SessionClosed));
    assert!(Arc::ptr_eq(&watch.value().unwrap(), &baseline));
    expect_err_contains(
        watch.start(|_, _, _| async { Ok(()) }.boxed()).map(|_| 0),
        "stopped",
    );
}

#[tokio::test]
async fn session_close_discards_retirement_behind_an_in_flight_callback() {
    // "Session close discards retirement behind an in-flight callback"
    let harness = create_state().await;
    let session = &harness.session;
    let watch = watch_of(session).await;
    let entered = Deferred::new();
    let release = Deferred::new();
    let values = Arc::new(Mutex::new(Vec::new()));
    {
        let (entered, release, values) = (entered.clone(), release.clone(), values.clone());
        watch
            .start(move |value, _, _| {
                let (entered, release, values) = (entered.clone(), release.clone(), values.clone());
                async move {
                    values
                        .lock()
                        .push(value.as_ref().map(|v| v["value"].as_i64().unwrap()));
                    entered.resolve();
                    release.wait().await;
                    Ok(())
                }
                .boxed()
            })
            .unwrap();
    }
    set_value(session, 1).await;
    entered.wait().await;
    session
        .commit(
            |tx| async move { tx.retire_doc(&state_doc(), DocOwner::Session).await },
            ctx(),
        )
        .await
        .unwrap();
    session.close(ctx()).await.unwrap();
    assert!(matches!(watch.closed().await, WatchEnd::SessionClosed));
    release.resolve();
    flush().await;
    assert_eq!(*values.lock(), vec![Some(1)]);
}

#[tokio::test]
async fn supports_idempotent_stop_and_rejects_repeated_or_late_start() {
    // "supports idempotent stop and rejects repeated or late start"
    let harness = create_state().await;
    let session = &harness.session;
    let started = watch_of(session).await;
    started.start(|_, _, _| async { Ok(()) }.boxed()).unwrap();
    expect_err_contains(
        started.start(|_, _, _| async { Ok(()) }.boxed()).map(|_| 0),
        "already started",
    );
    let first = started.stop().await;
    let second = started.stop().await;
    assert!(matches!(first, WatchEnd::Stopped) && matches!(second, WatchEnd::Stopped));

    let stopped = watch_of(session).await;
    stopped.stop().await;
    expect_err_contains(
        stopped.start(|_, _, _| async { Ok(()) }.boxed()).map(|_| 0),
        "stopped",
    );
}

#[tokio::test]
async fn cancels_acquisition_without_leaking_a_registered_watch() {
    // "cancels acquisition without leaking a registered watch"
    let harness = create_state().await;
    let session = &harness.session;
    session.unload_documents().await.unwrap();
    let gate = harness.storage.hold_find_document();
    let (child, cancel) = with_cancel(ctx());
    let acquisition = {
        let session = session.clone();
        tokio::spawn(async move {
            session
                .watch_doc(&state_doc(), DocOwner::Session, &child)
                .await
        })
    };
    gate.entered().await;
    cancel.cancel("cancel acquisition");
    gate.release();
    expect_err_contains(acquisition.await.unwrap().map(|_| 0), "cancel acquisition");
    session.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn cancels_future_delivery_without_aborting_an_in_flight_callback() {
    // "cancels future delivery without aborting an in-flight callback"
    let harness = create_state().await;
    let session = &harness.session;
    let (child, cancel) = with_cancel(ctx());
    let watch = session
        .watch_doc(&state_doc(), DocOwner::Session, &child)
        .await
        .unwrap()
        .unwrap();
    let entered = Deferred::new();
    let release = Deferred::new();
    let delivered: Arc<Mutex<Option<Context>>> = Arc::new(Mutex::new(None));
    {
        let (entered, release, delivered) = (entered.clone(), release.clone(), delivered.clone());
        watch
            .start(move |_, _, context| {
                let (entered, release, delivered) =
                    (entered.clone(), release.clone(), delivered.clone());
                async move {
                    *delivered.lock() = Some(context);
                    entered.resolve();
                    release.wait().await;
                    Ok(())
                }
                .boxed()
            })
            .unwrap();
    }
    set_value(session, 1).await;
    entered.wait().await;
    cancel.cancel("cancel");
    assert!(matches!(watch.closed().await, WatchEnd::Cancelled));
    assert!(delivered.lock().clone().unwrap().abort_signal().is_none());
    release.resolve();
}

#[tokio::test]
async fn session_close_stops_future_delivery_without_joining_an_in_flight_callback() {
    // "Session close stops future delivery without joining an in-flight callback"
    let harness = create_state().await;
    let session = &harness.session;
    let watch = watch_of(session).await;
    let entered = Deferred::new();
    let release = Deferred::new();
    let delivered: Arc<Mutex<Option<Context>>> = Arc::new(Mutex::new(None));
    {
        let (entered, release, delivered) = (entered.clone(), release.clone(), delivered.clone());
        watch
            .start(move |_, _, context| {
                let (entered, release, delivered) =
                    (entered.clone(), release.clone(), delivered.clone());
                async move {
                    *delivered.lock() = Some(context);
                    entered.resolve();
                    release.wait().await;
                    Ok(())
                }
                .boxed()
            })
            .unwrap();
    }
    set_value(session, 1).await;
    entered.wait().await;
    session.close(ctx()).await.unwrap();
    assert!(delivered.lock().clone().unwrap().abort_signal().is_none());
    assert!(matches!(watch.closed().await, WatchEnd::SessionClosed));
    release.resolve();
}

#[tokio::test]
async fn settles_listener_failure_on_only_the_affected_watch() {
    // "settles listener failure on only the affected watch"
    let harness = create_state().await;
    let session = &harness.session;
    let failed = watch_of(session).await;
    let healthy = watch_of(session).await;
    failed
        .start(|_, _, _| async { Err(Error::msg("listener failed")) }.boxed())
        .unwrap();
    let healthy_calls = Arc::new(AtomicUsize::new(0));
    let counter = healthy_calls.clone();
    healthy
        .start(move |_, _, _| {
            counter.fetch_add(1, Ordering::SeqCst);
            async { Ok(()) }.boxed()
        })
        .unwrap();
    set_value(session, 1).await;
    match failed.closed().await {
        WatchEnd::ListenerError(error) => assert_eq!(error.to_string(), "listener failed"),
        other => panic!("unexpected end {other:?}"),
    }
    flush().await;
    assert_eq!(healthy_calls.load(Ordering::SeqCst), 1);
    healthy.stop().await;
}

#[tokio::test]
async fn hydrates_migration_without_writing_and_observes_the_later_exact_edit() {
    // "hydrates migration without writing and observes the later exact edit"
    let old = define_doc("watch.migration", 1, DocumentSemantics::Session, || {
        obj(json!({"value": 3}))
    })
    .build()
    .unwrap();
    let current = define_doc("watch.migration", 2, DocumentSemantics::Session, || {
        obj(json!({"value": 0, "migrated": false}))
    })
    .migrate(|value, _| {
        Ok(obj(
            json!({"value": value["value"].clone(), "migrated": true}),
        ))
    })
    .build()
    .unwrap();
    let harness = open_test_session();
    let session = &harness.session;
    let o = old.clone();
    session
        .commit(
            move |tx| async move { tx.doc(&o, DocOwner::Session).await.map(|_| ()) },
            ctx(),
        )
        .await
        .unwrap();
    session.unload_documents().await.unwrap();
    let commits = harness.storage.commit_count();
    let watch = session
        .watch_doc(&current, DocOwner::Session, ctx())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        *watch.value().unwrap(),
        json!({"value": 3, "migrated": true})
    );
    assert_eq!(harness.storage.commit_count(), commits);
    let deliveries = start_recording(&watch);
    let c = current.clone();
    session
        .commit(
            move |tx| async move { tx.doc(&c, DocOwner::Session).await.map(|_| ()) },
            ctx(),
        )
        .await
        .unwrap();
    flush().await;
    assert!(deliveries.lock().is_empty());
    let c = current.clone();
    session
        .commit(
            move |tx| async move {
                tx.doc(&c, DocOwner::Session).await?.set("value", 4)?;
                Ok(())
            },
            ctx(),
        )
        .await
        .unwrap();
    flush().await;
    let seen: Vec<i64> = deliveries.lock().iter().map(|(v, _)| value_of(v)).collect();
    assert_eq!(seen, vec![4]);
    watch.stop().await;
}

#[tokio::test]
async fn can_replay_every_delivered_exact_operation_batch_from_the_acquisition_revision() {
    // "can replay every delivered exact operation batch from the acquisition revision"
    let harness = create_state().await;
    let session = &harness.session;
    let watch = watch_of(session).await;
    let replica = Arc::new(Mutex::new(Some((*watch.value().unwrap()).clone())));
    {
        let replica = replica.clone();
        watch
            .start(move |value, ops, _| {
                let mut replica = replica.lock();
                let next = apply_immutable(replica.take(), &ops).unwrap();
                assert_eq!(Some(&next), value.as_deref());
                *replica = Some(next);
                async { Ok(()) }.boxed()
            })
            .unwrap();
    }
    session
        .commit(
            |tx| async move {
                tx.doc(&state_doc(), DocOwner::Session)
                    .await?
                    .update(|doc| {
                        doc.insert("value".into(), json!(3));
                        doc["items"].as_array_mut().unwrap().remove(0);
                    })?;
                Ok(())
            },
            ctx(),
        )
        .await
        .unwrap();
    flush().await;
    assert_eq!(
        replica.lock().clone(),
        Some((*watch.value().unwrap()).clone())
    );
    watch.stop().await;
}

#[tokio::test]
async fn continues_after_the_tracker_cache_unloads() {
    // "continues after the tracker cache unloads"
    let harness = create_state().await;
    let session = &harness.session;
    let watch = watch_of(session).await;
    let baseline = watch.value().unwrap();
    let reads = harness.storage.document_reads();
    session.unload_documents().await.unwrap();
    let reloaded = session
        .snapshot(&state_doc(), DocOwner::Session, ctx())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(*reloaded, *baseline);
    assert!(!Arc::ptr_eq(&reloaded, &baseline));
    assert!(harness.storage.document_reads() > reads);
    watch.start(|_, _, _| async { Ok(()) }.boxed()).unwrap();
    set_value(session, 7).await;
    flush().await;
    assert_eq!(watch.value().unwrap()["value"], json!(7));
    watch.stop().await;
}
