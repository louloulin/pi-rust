//! Port of `test/session-document-retention.test.ts`. Not ported (no Rust counterpart): the cases that build
//! on a Harness (`openChat`: settings change, event equivalence), a retention or clock that is a throwing or
//! changing callback (`SessionOptions` takes a fixed retention and a plain clock), a checkpoint predicate that
//! throws (the Rust predicate returns a bool), and the no-`unref` timer case (JS timers only).
mod support;

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use futures::FutureExt;
use pi_durable::documents::{define_doc, define_doc_family, DocOwner, DocToken};
use pi_durable::session::{
    create_session, set_default_document_retention, Session, SessionOptions,
};
use pi_durable::types::*;
use serde_json::{json, Value};
use support::*;

fn counter() -> DocToken {
    define_doc(
        "test.retention.counter",
        1,
        DocumentSemantics::Conversation {
            history: HistoryPolicy::Latest,
            fork: ForkPolicy::Initial,
        },
        || obj(json!({"count": 0})),
    )
    .build()
    .unwrap()
}

fn rewindable() -> DocToken {
    define_doc(
        "test.retention.rewindable",
        1,
        DocumentSemantics::Conversation {
            history: HistoryPolicy::Rewindable,
            fork: ForkPolicy::AsOf,
        },
        || obj(json!({"count": 0})),
    )
    .build()
    .unwrap()
}

/// A third-party conversation family: one member per event.
fn event_doc() -> DocToken {
    define_doc_family(
        "test.retention.event",
        1,
        DocumentSemantics::Conversation {
            history: HistoryPolicy::Latest,
            fork: ForkPolicy::Initial,
        },
        |seq| obj(json!({"seq": seq.clone()})),
    )
    .build()
    .unwrap()
}

fn session_counter() -> DocToken {
    define_doc(
        "test.retention.session-counter",
        1,
        DocumentSemantics::Session,
        || obj(json!({"count": 0})),
    )
    .build()
    .unwrap()
}

struct Open {
    storage: Arc<ControlledStorage>,
    session: Session,
    clock: Arc<AtomicU64>,
}

impl Open {
    fn advance(&self, ms: u64) {
        self.clock.fetch_add(ms, Ordering::SeqCst);
    }

    fn cached(&self) -> usize {
        self.session.document_cache_sizes().cached
    }
}

/// A Session with a controllable clock and retention.
fn open(retention_ms: f64) -> Open {
    let clock = Arc::new(AtomicU64::new(1_000));
    let storage = ControlledStorage::new();
    let now = clock.clone();
    let session = create_session(
        storage.clone(),
        SessionOptions {
            now: Some(Arc::new(move || now.load(Ordering::SeqCst))),
            document_retention_ms: Some(retention_ms),
            hooks: None,
        },
    );
    Open {
        storage,
        session,
        clock,
    }
}

/// Let the line run what is queued on it: an eviction job, then return.
async fn settle_line(session: &Session) {
    session
        .read_on_line(|_line| async { Ok(()) }.boxed())
        .await
        .unwrap();
}

async fn eventually_cached_zero(open: &Open) {
    for _ in 0..400 {
        settle_line(&open.session).await;
        if open.cached() == 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!(
        "cache never emptied: {:?}",
        open.session.document_cache_sizes()
    );
}

async fn eventually(mut check: impl FnMut() -> bool) {
    for _ in 0..400 {
        if check() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("condition never held");
}

async fn bump(session: &Session, conversation_id: ConversationId, by: i64) {
    let token = counter();
    session
        .commit(
            move |tx| async move {
                let doc = tx.doc(&token, conversation_id).await?;
                doc.update(|value| {
                    let count = value["count"].as_i64().unwrap();
                    value["count"] = json!(count + by);
                })
            },
            ctx(),
        )
        .await
        .unwrap();
}

async fn touch_session_doc(session: &Session) {
    let token = session_counter();
    session
        .commit(
            move |tx| async move { tx.doc(&token, DocOwner::Session).await.map(|_| ()) },
            ctx(),
        )
        .await
        .unwrap();
}

async fn snap(session: &Session, token: &DocToken, owner: impl Into<DocOwner>) -> Option<Value> {
    session
        .snapshot(token, owner, ctx())
        .await
        .unwrap()
        .map(|value| (*value).clone())
}

#[tokio::test(flavor = "current_thread")]
async fn evicts_an_unattached_document_once_its_retention_passed_and_loads_it_again_with_the_same_value(
) {
    let o = open(60_000.0);
    let conversation_id = create_conversation(&o.session).await;
    bump(&o.session, conversation_id, 3).await;
    assert!(o.cached() > 0);
    // Not yet: inside the retention period.
    o.advance(59_000);
    bump(&o.session, conversation_id, 0).await;
    settle_line(&o.session).await;
    assert!(o.cached() > 0);
    // Past it, with no use since: the next commit evicts it.
    o.advance(61_000);
    o.session
        .commit(|_tx| async move { Ok(()) }, ctx())
        .await
        .unwrap();
    touch_session_doc(&o.session).await;
    settle_line(&o.session).await;
    let reads = o.storage.document_reads();
    assert_eq!(
        snap(&o.session, &counter(), conversation_id).await,
        Some(json!({"count": 3}))
    );
    assert!(o.storage.document_reads() > reads);
    o.session.close(ctx()).await.unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn evicts_with_retention_0_right_after_use_on_the_line() {
    let o = open(0.0);
    let conversation_id = create_conversation(&o.session).await;
    bump(&o.session, conversation_id, 1).await;
    eventually_cached_zero(&o).await;
    assert_eq!(
        snap(&o.session, &counter(), conversation_id).await,
        Some(json!({"count": 1}))
    );
    o.session.close(ctx()).await.unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn never_evicts_a_document_a_watch_or_a_document_state_observes_and_evicts_it_once_the_last_detaches(
) {
    let o = open(1_000.0);
    let token = counter();
    let conversation_id = create_conversation(&o.session).await;
    bump(&o.session, conversation_id, 1).await;
    let watch = o
        .session
        .watch_doc(&token, conversation_id, ctx())
        .await
        .unwrap()
        .unwrap();
    let state = o
        .session
        .document_state(&token, conversation_id, ctx())
        .await
        .unwrap()
        .unwrap();
    let seen = Arc::new(parking_lot::Mutex::new(Vec::<i64>::new()));
    let sink = seen.clone();
    watch
        .start(move |value, _, _| {
            sink.lock()
                .push(value.as_ref().map_or(-1, |v| v["count"].as_i64().unwrap()));
            async { Ok(()) }.boxed()
        })
        .unwrap();
    o.advance(1_000_000);
    bump(&o.session, conversation_id, 1).await;
    settle_line(&o.session).await;
    // Still cached: a read long after its retention passed loads nothing from Storage.
    assert_eq!(state.value().unwrap()["count"], json!(2));
    eventually(|| seen.lock().contains(&2)).await;
    let reads = o.storage.document_reads();
    o.advance(1_000_000);
    touch_session_doc(&o.session).await;
    settle_line(&o.session).await;
    assert_eq!(
        snap(&o.session, &token, conversation_id).await,
        Some(json!({"count": 2}))
    );
    assert_eq!(o.storage.document_reads(), reads);
    watch.stop().await;
    o.advance(1_000_000);
    bump(&o.session, conversation_id, 1).await;
    settle_line(&o.session).await;
    assert_eq!(state.value().unwrap()["count"], json!(3));
    state.dispose();
    o.advance(1_000_000);
    o.session
        .commit(|_tx| async move { Ok(()) }, ctx())
        .await
        .unwrap();
    touch_session_doc(&o.session).await;
    settle_line(&o.session).await;
    // The session document was just used; the counter is gone.
    assert_eq!(o.cached(), 1);
    o.session.close(ctx()).await.unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn never_takes_a_tracker_from_a_transaction_that_holds_it() {
    let o = open(0.0);
    let token = counter();
    let conversation_id = create_conversation(&o.session).await;
    bump(&o.session, conversation_id, 1).await;
    let inside = Deferred::new();
    let release = Deferred::new();
    let (entered, held, doc) = (inside.clone(), release.clone(), token.clone());
    let commit = tokio::spawn(o.session.commit(
        move |tx| async move {
            let draft = tx.doc(&doc, conversation_id).await?;
            entered.resolve();
            held.wait().await;
            draft.update(|value| value["count"] = json!(value["count"].as_i64().unwrap() + 10))
        },
        ctx(),
    ));
    inside.wait().await;
    // Retention passes while the transaction holds the document; eviction waits on the line behind it.
    o.advance(1_000_000);
    release.resolve();
    commit.await.unwrap().unwrap();
    assert_eq!(
        snap(&o.session, &token, conversation_id).await,
        Some(json!({"count": 11}))
    );
    bump(&o.session, conversation_id, 1).await;
    assert_eq!(
        snap(&o.session, &token, conversation_id).await,
        Some(json!({"count": 12}))
    );
    o.session.close(ctx()).await.unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn writes_after_a_reload_continue_the_stored_deltas_and_bases() {
    let o = open(0.0);
    let token = counter();
    let conversation_id = create_conversation(&o.session).await;
    let before = o.storage.commit_count();
    for _ in 0..5 {
        bump(&o.session, conversation_id, 1).await;
        settle_line(&o.session).await;
    }
    assert_eq!(
        snap(&o.session, &token, conversation_id).await,
        Some(json!({"count": 5}))
    );
    // Every bump after the first is a change of the same incarnation, never a second creation.
    let creations = o.storage.commits.lock()[before..]
        .iter()
        .flatten()
        .filter(|write| matches!(write, StorageWrite::DocumentCreate { record, .. } if record.kind == token.definition.kind))
        .count();
    assert_eq!(creations, 1);
    o.session.close(ctx()).await.unwrap();
    // And a fresh Session over the same storage reads the same value.
    o.storage.reopen();
    let reopened = create_session(
        o.storage.clone(),
        SessionOptions {
            document_retention_ms: Some(0.0),
            ..Default::default()
        },
    );
    assert_eq!(
        snap(&reopened, &token, conversation_id).await,
        Some(json!({"count": 5}))
    );
    reopened.close(ctx()).await.unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn keeps_history_and_forks_of_rewindable_documents_after_eviction() {
    let o = open(0.0);
    let token = rewindable();
    let conversation_id = create_conversation(&o.session).await;
    let mut entries = Vec::new();
    for count in [1, 2] {
        let doc = token.clone();
        entries.push(
            o.session
                .commit(
                    move |tx| async move {
                        tx.doc(&doc, conversation_id).await?.set("count", count)?;
                        Ok(tx
                            .append_entry(conversation_id, EntryDraft::new("note"))
                            .await?
                            .id)
                    },
                    ctx(),
                )
                .await
                .unwrap(),
        );
        settle_line(&o.session).await;
    }
    let (first, second) = (entries[0], entries[1]);
    assert_eq!(
        o.session
            .snapshot_as_of(&token, conversation_id, first, ctx())
            .await
            .unwrap(),
        Some(json!({"count": 1}))
    );
    assert_eq!(
        o.session
            .snapshot_as_of(&token, conversation_id, second, ctx())
            .await
            .unwrap(),
        Some(json!({"count": 2}))
    );
    let fork = o
        .session
        .commit(
            move |tx| async move {
                Ok(tx
                    .fork_conversation(conversation_id, first, ConversationOwnership::Ownerless)
                    .await?
                    .id)
            },
            ctx(),
        )
        .await
        .unwrap();
    settle_line(&o.session).await;
    assert_eq!(
        snap(&o.session, &token, fork).await,
        Some(json!({"count": 1}))
    );
    assert_eq!(
        snap(&o.session, &token, conversation_id).await,
        Some(json!({"count": 2}))
    );
    o.session.close(ctx()).await.unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn bounds_a_third_party_family_with_a_member_per_event() {
    let o = open(0.0);
    let token = event_doc();
    let conversation_id = create_conversation(&o.session).await;
    for seq in 0..200 {
        let doc = token.clone();
        o.session
            .commit(
                move |tx| async move {
                    tx.doc_family(&doc, conversation_id, &seq.to_string(), json!(seq))
                        .await
                        .map(|_| ())
                },
                ctx(),
            )
            .await
            .unwrap();
    }
    eventually_cached_zero(&o).await;
    let value = o
        .session
        .snapshot_family(&token, conversation_id, "123", ctx())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(*value, json!({"seq": 123}));
    o.session.close(ctx()).await.unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn keeps_the_cache_of_a_long_lived_session_bounded_across_many_conversations() {
    let o = open(10_000.0);
    for _ in 0..300 {
        let conversation_id = create_conversation(&o.session).await;
        bump(&o.session, conversation_id, 1).await;
        o.advance(1_000);
    }
    settle_line(&o.session).await;
    // Only what was used in the last 10 s, about ten conversations' worth.
    assert!(o.cached() <= 12, "cached {}", o.cached());
    o.session.close(ctx()).await.unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn does_not_keep_a_replacement_cached_for_an_observer_of_the_retired_incarnation() {
    let o = open(0.0);
    let token = counter();
    let conversation_id = create_conversation(&o.session).await;
    bump(&o.session, conversation_id, 1).await;
    let state = o
        .session
        .document_state(&token, conversation_id, ctx())
        .await
        .unwrap()
        .unwrap();
    let doc = token.clone();
    o.session
        .commit(
            move |tx| async move { tx.retire_doc(&doc, conversation_id).await },
            ctx(),
        )
        .await
        .unwrap();
    assert!(state.value().is_none());
    bump(&o.session, conversation_id, 5).await;
    eventually_cached_zero(&o).await;
    assert_eq!(
        snap(&o.session, &token, conversation_id).await,
        Some(json!({"count": 5}))
    );
    state.dispose();
    o.session.close(ctx()).await.unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn leaves_no_pin_behind_when_an_observers_load_loses_a_race_with_close() {
    let o = open(0.0);
    let token = counter();
    let conversation_id = create_conversation(&o.session).await;
    bump(&o.session, conversation_id, 1).await;
    eventually_cached_zero(&o).await;
    let gate = o.storage.hold_find_document();
    let attaching = {
        let session = o.session.clone();
        tokio::spawn(async move {
            session
                .document_state(&token, conversation_id, ctx())
                .await
                .map(|_| ())
        })
    };
    gate.entered().await;
    let closing = o.session.close(ctx());
    gate.release();
    assert!(attaching.await.unwrap().is_err());
    closing.await.unwrap();
    let sizes = o.session.document_cache_sizes();
    assert_eq!((sizes.cached, sizes.idle, sizes.attached), (0, 0, 0));
}

#[tokio::test(flavor = "current_thread")]
async fn evicts_on_its_timer_without_a_commit_and_tolerates_a_detach_called_twice() {
    let storage = ControlledStorage::new();
    let session = create_session(
        storage.clone(),
        SessionOptions {
            document_retention_ms: Some(20.0),
            ..Default::default()
        },
    );
    let token = counter();
    let conversation_id = create_conversation(&session).await;
    bump(&session, conversation_id, 1).await;
    let state = session
        .document_state(&token, conversation_id, ctx())
        .await
        .unwrap()
        .unwrap();
    state.dispose();
    state.dispose();
    let until = std::time::Instant::now() + Duration::from_secs(2);
    while session.document_cache_sizes().cached > 0 && std::time::Instant::now() < until {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(session.document_cache_sizes().cached, 0);
    session.close(ctx()).await.unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn migrates_a_document_again_after_its_eviction() {
    let v1 = define_doc(
        "test.retention.migrating",
        1,
        DocumentSemantics::Session,
        || obj(json!({"count": 1})),
    )
    .build()
    .unwrap();
    let migrations = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter_ref = migrations.clone();
    let v2 = define_doc(
        "test.retention.migrating",
        2,
        DocumentSemantics::Session,
        || obj(json!({"count": 0, "migrated": true})),
    )
    .migrate(move |value, _| {
        counter_ref.fetch_add(1, Ordering::SeqCst);
        Ok(obj(
            json!({"count": value["count"].clone(), "migrated": true}),
        ))
    })
    .build()
    .unwrap();
    let o = open(0.0);
    let doc = v1.clone();
    o.session
        .commit(
            move |tx| async move { tx.doc(&doc, DocOwner::Session).await.map(|_| ()) },
            ctx(),
        )
        .await
        .unwrap();
    settle_line(&o.session).await;
    assert_eq!(
        snap(&o.session, &v2, DocOwner::Session).await,
        Some(json!({"count": 1, "migrated": true}))
    );
    settle_line(&o.session).await;
    assert_eq!(
        snap(&o.session, &v2, DocOwner::Session).await,
        Some(json!({"count": 1, "migrated": true}))
    );
    // Not written back, so each cold load migrates again.
    assert_eq!(migrations.load(Ordering::SeqCst), 2);
    o.session.close(ctx()).await.unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn treats_a_retention_that_is_not_a_number_of_milliseconds_as_the_default_and_infinity_as_never(
) {
    // The default as shipped.
    set_default_document_retention(600_000.0);
    for retention in [f64::NAN, -5.0] {
        let o = open(retention);
        let conversation_id = create_conversation(&o.session).await;
        bump(&o.session, conversation_id, 1).await;
        o.advance(60_000);
        o.session
            .commit(|_tx| async move { Ok(()) }, ctx())
            .await
            .unwrap();
        settle_line(&o.session).await;
        // Not dropped at once, as a retention of 0 would: the ten-minute default holds it.
        assert_eq!(o.cached(), 1);
        o.session.close(ctx()).await.unwrap();
    }
    let o = open(f64::INFINITY);
    let conversation_id = create_conversation(&o.session).await;
    bump(&o.session, conversation_id, 1).await;
    o.advance(1_000_000_000_000_000);
    o.session
        .commit(|_tx| async move { Ok(()) }, ctx())
        .await
        .unwrap();
    settle_line(&o.session).await;
    assert_eq!(o.cached(), 1);
    o.session.close(ctx()).await.unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn keeps_a_reloaded_newer_version_cached_while_an_observer_of_the_older_one_is_attached() {
    let v1 = define_doc(
        "test.retention.versioned",
        1,
        DocumentSemantics::Session,
        || obj(json!({"count": 3})),
    )
    .build()
    .unwrap();
    let v2 = define_doc(
        "test.retention.versioned",
        2,
        DocumentSemantics::Session,
        || obj(json!({"count": 0, "v2": true})),
    )
    .migrate(|value, _| Ok(obj(json!({"count": value["count"].clone(), "v2": true}))))
    .build()
    .unwrap();
    let o = open(0.0);
    let doc = v1.clone();
    o.session
        .commit(
            move |tx| async move { tx.doc(&doc, DocOwner::Session).await.map(|_| ()) },
            ctx(),
        )
        .await
        .unwrap();
    let state = o
        .session
        .document_state(&v1, DocOwner::Session, ctx())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        snap(&o.session, &v2, DocOwner::Session).await,
        Some(json!({"count": 3, "v2": true}))
    );
    settle_line(&o.session).await;
    assert_eq!(o.cached(), 1);
    state.dispose();
    eventually_cached_zero(&o).await;
    o.session.close(ctx()).await.unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn queues_one_sweep_job_not_one_per_document_while_a_commit_holds_the_line() {
    let o = open(0.0);
    let token = counter();
    let mut ids = Vec::new();
    for _ in 0..50 {
        let id = create_conversation(&o.session).await;
        bump(&o.session, id, 1).await;
        ids.push(id);
    }
    eventually_cached_zero(&o).await;
    let before = o.session.document_cache_sizes().sweeps;
    // One commit loads 50 evicted documents from storage, each touched as it loads; the sweep job stays pending
    // while the line is held.
    let doc = token.clone();
    o.session
        .commit(
            move |tx| async move {
                for id in ids {
                    tx.doc(&doc, id).await?.update(|value| {
                        value["count"] = json!(value["count"].as_i64().unwrap() + 1)
                    })?;
                    tokio::time::sleep(Duration::from_millis(0)).await;
                }
                Ok(())
            },
            ctx(),
        )
        .await
        .unwrap();
    settle_line(&o.session).await;
    assert_eq!(o.cached(), 0);
    assert!(o.session.document_cache_sizes().sweeps - before <= 2);
    o.session.close(ctx()).await.unwrap();
}
