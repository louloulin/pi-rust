//! Port of `test/session-checkpoints-migrations.test.ts`. Skipped (JS-only semantics or no Rust counterpart):
//! "calls checkpointWhen with its definition as the receiver" (`this`); the structural no-op half of "skips the
//! predicate for empty batches" (`shift`/`unshift`: Rust drafts are diffed, so a structural no-op is an empty
//! batch); "rolls every prepared document back when a checkpoint predicate throws" (the Rust predicate returns a
//! bool and cannot fail); the `Date` strict-JSON migration result (replaced by a migration that returns an error);
//! mutation of the object a migration callback retained (no aliasing in Rust); exact identity of the predicate's
//! value and ops with the published ones (the predicate borrows them, so equality is checked instead).
mod support;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use futures::FutureExt;
use parking_lot::Mutex;
use pi_chord::delta::Op;
use pi_durable::documents::{define_doc, define_doc_family, DocOwner, DocToken};
use pi_durable::session::Session;
use pi_durable::types::*;
use pi_durable::Error;
use serde_json::{json, Value};
use support::*;

fn session_doc(kind: &str, version: u32, initial: Value) -> pi_durable::documents::DocBuilder {
    define_doc(kind, version, DocumentSemantics::Session, move || {
        obj(initial.clone())
    })
}

fn rewindable(kind: &str, version: u32, initial: Value) -> pi_durable::documents::DocBuilder {
    define_doc(
        kind,
        version,
        DocumentSemantics::Conversation {
            history: HistoryPolicy::Rewindable,
            fork: ForkPolicy::AsOf,
        },
        move || obj(initial.clone()),
    )
}

/// The document writes of one commit (create, change, retire).
fn document_writes(writes: &[StorageWrite]) -> Vec<StorageWrite> {
    writes
        .iter()
        .filter(|write| {
            matches!(
                write,
                StorageWrite::DocumentCreate { .. }
                    | StorageWrite::DocumentChange { .. }
                    | StorageWrite::DocumentRetire { .. }
            )
        })
        .cloned()
        .collect()
}

fn content_kind(content: &DocumentContent) -> &'static str {
    match content {
        DocumentContent::Base { .. } => "base",
        DocumentContent::Delta { .. } => "delta",
    }
}

/// `document.change` content kinds of one commit, in write order.
fn change_kinds(writes: &[StorageWrite]) -> Vec<&'static str> {
    writes
        .iter()
        .filter_map(|write| match write {
            StorageWrite::DocumentChange { content, .. } => Some(content_kind(content)),
            _ => None,
        })
        .collect()
}

fn first_content(writes: &[StorageWrite]) -> DocumentContent {
    match &writes[0] {
        StorageWrite::DocumentChange { content, .. } => content.clone(),
        other => panic!("expected document.change, got {other:?}"),
    }
}

fn assert_base(content: &DocumentContent, expected_version: u32, expected: Value) {
    match content {
        DocumentContent::Base { version, value } => {
            assert_eq!(*version, expected_version);
            assert_eq!(Value::Object(value.clone()), expected);
        }
        other => panic!("expected base, got {other:?}"),
    }
}

async fn touch(session: &Session, token: &DocToken) {
    let token = token.clone();
    session
        .commit(
            move |tx| async move { tx.doc(&token, DocOwner::Session).await.map(|_| ()) },
            ctx(),
        )
        .await
        .unwrap();
}

async fn increment(session: &Session, token: &DocToken) {
    let token = token.clone();
    session
        .commit(
            move |tx| async move {
                tx.doc(&token, DocOwner::Session).await?.update(|value| {
                    value["count"] = json!(value["count"].as_i64().unwrap() + 1);
                })
            },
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

async fn snap_arc(session: &Session, token: &DocToken) -> Arc<Value> {
    session
        .snapshot(token, DocOwner::Session, ctx())
        .await
        .unwrap()
        .unwrap()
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

// ─── checkpoints ──────────────────────────────────────────────────────────────────────────────

#[tokio::test(flavor = "current_thread")]
async fn selects_bases_only_for_nonempty_ordinary_batches_and_passes_the_exact_prepared_revision_and_ops(
) {
    type Calls = Arc<Mutex<Vec<(Value, Vec<Op>)>>>;
    let calls: Calls = Arc::new(Mutex::new(Vec::new()));
    let false_calls: Calls = Arc::new(Mutex::new(Vec::new()));
    let sink = calls.clone();
    let base_doc = session_doc("checkpoint.base", 1, json!({"items": []}))
        .checkpoint_when(move |value, ops, _| {
            sink.lock()
                .push((Value::Object(value.clone()), ops.to_vec()));
            true
        })
        .build()
        .unwrap();
    let sink = false_calls.clone();
    let delta_doc = session_doc("checkpoint.delta", 1, json!({"count": 0}))
        .checkpoint_when(move |value, ops, _| {
            sink.lock()
                .push((Value::Object(value.clone()), ops.to_vec()));
            false
        })
        .build()
        .unwrap();
    let default_doc = session_doc("checkpoint.default", 1, json!({"count": 0}))
        .build()
        .unwrap();
    let harness = open_test_session();
    let session = &harness.session;

    let tokens = (base_doc.clone(), delta_doc.clone(), default_doc.clone());
    session
        .commit(
            move |tx| async move {
                tx.doc(&tokens.0, DocOwner::Session).await?;
                tx.doc(&tokens.1, DocOwner::Session).await?;
                tx.doc(&tokens.2, DocOwner::Session).await?;
                Ok(())
            },
            ctx(),
        )
        .await
        .unwrap();
    assert_eq!(calls.lock().len(), 0);
    assert_eq!(false_calls.lock().len(), 0);
    let writes = document_writes(&harness.storage.last_commit());
    assert!(writes.iter().all(|write| matches!(
        write,
        StorageWrite::DocumentCreate {
            content: DocumentContent::Base { .. },
            ..
        }
    )));

    let tokens = (base_doc.clone(), delta_doc.clone(), default_doc.clone());
    session
        .commit(
            move |tx| async move {
                tx.doc(&tokens.0, DocOwner::Session)
                    .await?
                    .update(|v| v["items"].as_array_mut().unwrap().push(json!("x")))?;
                tx.doc(&tokens.1, DocOwner::Session)
                    .await?
                    .update(|v| v["count"] = json!(1))?;
                tx.doc(&tokens.2, DocOwner::Session)
                    .await?
                    .update(|v| v["count"] = json!(1))?;
                Ok(())
            },
            ctx(),
        )
        .await
        .unwrap();
    flush().await;
    let writes: Vec<StorageWrite> = harness
        .storage
        .last_commit()
        .into_iter()
        .filter(|write| matches!(write, StorageWrite::DocumentChange { .. }))
        .collect();
    assert_eq!(change_kinds(&writes), vec!["base", "delta", "delta"]);
    assert_eq!(calls.lock().len(), 1);
    assert_eq!(false_calls.lock().len(), 1);
    let snapshot = snap(session, &base_doc, DocOwner::Session).await.unwrap();
    let delta_snapshot = snap(session, &delta_doc, DocOwner::Session).await.unwrap();
    let published = document_changes(&harness.last_publication());
    let ops_of = |kind: &str| -> Vec<Op> {
        published
            .iter()
            .find_map(|change| match change {
                DocumentCommitChange::Document { record, ops, .. } if record.kind == kind => {
                    Some(ops.clone())
                }
                _ => None,
            })
            .unwrap()
    };
    assert_eq!(calls.lock()[0].0, snapshot);
    assert_eq!(calls.lock()[0].1, ops_of("checkpoint.base"));
    assert_eq!(false_calls.lock()[0].0, delta_snapshot);
    assert_eq!(false_calls.lock()[0].1, ops_of("checkpoint.delta"));
    match &writes[1] {
        StorageWrite::DocumentChange {
            content: DocumentContent::Delta { ops, .. },
            ..
        } => {
            assert_eq!(*ops, false_calls.lock()[0].1);
        }
        other => panic!("expected ordinary delta, got {other:?}"),
    }
    match &writes[0] {
        StorageWrite::DocumentChange {
            content: DocumentContent::Base { value, .. },
            ..
        } => {
            assert_eq!(Value::Object(value.clone()), snapshot);
        }
        other => panic!("expected checkpoint base, got {other:?}"),
    }
}

#[tokio::test(flavor = "current_thread")]
async fn passes_the_stored_delta_count_since_the_newest_base_including_after_unload_and_version_bases(
) {
    let seen = Arc::new(Mutex::new(Vec::<usize>::new()));
    let sink = seen.clone();
    let v1 = session_doc("checkpoint.deltas-since-base", 1, json!({"count": 0}))
        .checkpoint_when(move |_, _, info| {
            sink.lock().push(info.deltas_since_base);
            info.deltas_since_base >= 2
        })
        .build()
        .unwrap();
    let sink = seen.clone();
    let v2 = session_doc("checkpoint.deltas-since-base", 2, json!({"count": 0}))
        .migrate(|value, _| Ok(obj(json!({"count": value["count"].clone()}))))
        .checkpoint_when(move |_, _, info| {
            sink.lock().push(info.deltas_since_base);
            false
        })
        .build()
        .unwrap();
    let harness = open_test_session();
    let session = &harness.session;
    touch(session, &v1).await;
    for _ in 0..3 {
        increment(session, &v1).await;
    }
    session.unload_documents().await.unwrap();
    increment(session, &v1).await;
    assert_eq!(*seen.lock(), vec![0, 1, 2, 0]);
    let commits = harness.storage.commits.lock().clone();
    let kinds: Vec<&str> = commits[commits.len() - 4..]
        .iter()
        .map(|writes| match &writes[0] {
            StorageWrite::DocumentChange { content, .. } => content_kind(content),
            _ => "other",
        })
        .collect();
    assert_eq!(kinds, vec!["delta", "delta", "base", "delta"]);

    // A required version base resets the count without calling the predicate.
    increment(session, &v2).await;
    increment(session, &v2).await;
    assert_eq!(*seen.lock(), vec![0, 1, 2, 0, 0]);
    let commits = harness.storage.commits.lock().clone();
    match &commits[commits.len() - 2][0] {
        StorageWrite::DocumentChange {
            content: DocumentContent::Base { version, .. },
            ..
        } => assert_eq!(*version, 2),
        other => panic!("expected version base, got {other:?}"),
    }
}

#[tokio::test(flavor = "current_thread")]
async fn skips_the_predicate_for_empty_batches() {
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let doc = session_doc("checkpoint.no-op", 1, json!({"items": ["a", "b"]}))
        .checkpoint_when(move |_, _, _| {
            counter.fetch_add(1, Ordering::SeqCst);
            false
        })
        .build()
        .unwrap();
    let harness = open_test_session();
    let session = &harness.session;
    touch(session, &doc).await;
    let commits = harness.storage.commit_count();
    let token = doc.clone();
    session
        .commit(
            move |tx| async move {
                tx.doc(&token, DocOwner::Session).await?.update(|value| {
                    let items = value["items"].as_array_mut().unwrap();
                    items.push(json!("x"));
                    items.pop();
                })
            },
            ctx(),
        )
        .await
        .unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(harness.storage.commit_count(), commits);
}

#[tokio::test(flavor = "current_thread")]
async fn persists_repeated_false_decisions_as_deltas_and_replays_the_complete_tail() {
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let doc = session_doc("checkpoint.tail", 1, json!({"values": []}))
        .checkpoint_when(move |_, _, _| {
            counter.fetch_add(1, Ordering::SeqCst);
            false
        })
        .build()
        .unwrap();
    let harness = open_test_session();
    let session = &harness.session;
    touch(session, &doc).await;
    for value in 1..=8 {
        let token = doc.clone();
        session
            .commit(
                move |tx| async move {
                    tx.doc(&token, DocOwner::Session)
                        .await?
                        .update(|v| v["values"].as_array_mut().unwrap().push(json!(value)))
                },
                ctx(),
            )
            .await
            .unwrap();
    }
    let changes: Vec<StorageWrite> = harness
        .storage
        .commits
        .lock()
        .iter()
        .flatten()
        .filter(|write| matches!(write, StorageWrite::DocumentChange { .. }))
        .cloned()
        .collect();
    assert_eq!(changes.len(), 8);
    assert!(change_kinds(&changes).iter().all(|kind| *kind == "delta"));
    assert_eq!(calls.load(Ordering::SeqCst), 8);
    session.unload_documents().await.unwrap();
    assert_eq!(
        snap(session, &doc, DocOwner::Session).await,
        Some(json!({"values": [1, 2, 3, 4, 5, 6, 7, 8]}))
    );
}

#[tokio::test(flavor = "current_thread")]
async fn keeps_a_prepared_root_replacement_as_a_delta_when_the_predicate_is_false() {
    let mut initial = serde_json::Map::new();
    for index in 0..4_100 {
        initial.insert(format!("field{index}"), json!(0));
    }
    let initial = Value::Object(initial);
    let doc = session_doc("checkpoint.root-replacement", 1, initial)
        .checkpoint_when(|_, _, _| false)
        .build()
        .unwrap();
    let harness = open_test_session();
    let session = &harness.session;
    touch(session, &doc).await;
    let token = doc.clone();
    session
        .commit(
            move |tx| async move {
                tx.doc(&token, DocOwner::Session).await?.update(|value| {
                    for index in 0..4_100 {
                        value.insert(format!("field{index}"), json!(1));
                    }
                })
            },
            ctx(),
        )
        .await
        .unwrap();
    match &harness.storage.last_commit()[0] {
        StorageWrite::DocumentChange {
            content: DocumentContent::Delta { ops, .. },
            ..
        } => {
            assert_eq!(ops.len(), 1);
            assert!(matches!(ops[0], Op::Replace(_)));
        }
        other => panic!("expected root replacement delta, got {other:?}"),
    }
    session.unload_documents().await.unwrap();
    assert_eq!(
        snap(session, &doc, DocOwner::Session).await.unwrap()["field4099"],
        json!(1)
    );
}

#[tokio::test(flavor = "current_thread")]
async fn uses_ordinary_checkpoint_selection_before_retirement() {
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let doc = session_doc("checkpoint.retire", 1, json!({"count": 0}))
        .checkpoint_when(move |_, _, _| {
            counter.fetch_add(1, Ordering::SeqCst);
            true
        })
        .build()
        .unwrap();
    let harness = open_test_session();
    let session = &harness.session;
    touch(session, &doc).await;
    let token = doc.clone();
    session
        .commit(
            move |tx| async move {
                tx.doc(&token, DocOwner::Session).await?.set("count", 1)?;
                tx.retire_doc(&token, DocOwner::Session).await
            },
            ctx(),
        )
        .await
        .unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let writes = document_writes(&harness.storage.last_commit());
    assert_eq!(writes.len(), 2);
    assert!(matches!(
        &writes[0],
        StorageWrite::DocumentChange {
            content: DocumentContent::Base { .. },
            ..
        }
    ));
    assert!(matches!(&writes[1], StorageWrite::DocumentRetire { .. }));
}

// ─── migrations ───────────────────────────────────────────────────────────────────────────────

#[tokio::test(flavor = "current_thread")]
async fn migrates_read_only_once_per_cold_load_and_writes_nothing() {
    let old = session_doc("migration.read-only", 1, json!({"count": 2}))
        .build()
        .unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let current = session_doc("migration.read-only", 3, json!({"count": 0, "labels": []}))
        .migrate(move |value, from_version| {
            assert_eq!(from_version, 1);
            counter.fetch_add(1, Ordering::SeqCst);
            Ok(obj(
                json!({"count": value["count"].clone(), "labels": ["migrated"]}),
            ))
        })
        .build()
        .unwrap();
    let harness = open_test_session();
    let session = &harness.session;
    touch(session, &old).await;
    session.unload_documents().await.unwrap();
    let commits = harness.storage.commit_count();

    let first = snap_arc(session, &current).await;
    assert!(Arc::ptr_eq(&snap_arc(session, &current).await, &first));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(harness.storage.commit_count(), commits);
    assert_eq!(*first, json!({"count": 2, "labels": ["migrated"]}));

    session.unload_documents().await.unwrap();
    let second = snap_arc(session, &current).await;
    assert!(!Arc::ptr_eq(&second, &first));
    assert_eq!(*second, *first);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_eq!(harness.storage.commit_count(), commits);
}

#[tokio::test(flavor = "current_thread")]
async fn writes_the_required_base_on_the_first_successful_transaction_then_writes_deltas() {
    let old = session_doc("migration.transition", 1, json!({"count": 4}))
        .build()
        .unwrap();
    let checkpoints = Arc::new(AtomicUsize::new(0));
    let counter = checkpoints.clone();
    let current = session_doc("migration.transition", 3, json!({"count": 0}))
        .migrate(|value, from_version| {
            Ok(obj(
                json!({"count": value["count"].as_i64().unwrap() + from_version as i64 - 1}),
            ))
        })
        .checkpoint_when(move |_, _, _| {
            counter.fetch_add(1, Ordering::SeqCst);
            false
        })
        .build()
        .unwrap();
    let harness = open_test_session();
    let session = &harness.session;
    touch(session, &old).await;
    session.unload_documents().await.unwrap();
    // An observer of the older shape.
    let watch = session
        .watch_doc(&old, DocOwner::Session, ctx())
        .await
        .unwrap()
        .unwrap();
    let frames = Arc::new(Mutex::new(Vec::<(Option<Arc<Value>>, Vec<Op>)>::new()));
    let sink = frames.clone();
    watch
        .start(move |value, ops, _| {
            sink.lock().push((value, ops));
            async { Ok(()) }.boxed()
        })
        .unwrap();
    assert_eq!(
        snap(session, &current, DocOwner::Session).await,
        Some(json!({"count": 4}))
    );
    let snapshot = snap_arc(session, &current).await;
    // An observer of the new shape: the migration changes nothing it sees.
    let current_watch = session
        .watch_doc(&current, DocOwner::Session, ctx())
        .await
        .unwrap()
        .unwrap();
    let current_frames = Arc::new(Mutex::new(Vec::<Option<Arc<Value>>>::new()));
    let sink = current_frames.clone();
    current_watch
        .start(move |value, _, _| {
            sink.lock().push(value);
            async { Ok(()) }.boxed()
        })
        .unwrap();

    touch(session, &current).await;
    flush().await;
    assert_base(
        &first_content(&harness.storage.last_commit()),
        3,
        json!({"count": 4}),
    );
    assert_eq!(checkpoints.load(Ordering::SeqCst), 0);
    // The migration-only base is published, so the older-shape watch receives the new value as a root replacement.
    let changes = document_changes(&harness.last_publication());
    assert_eq!(changes.len(), 1);
    match &changes[0] {
        DocumentCommitChange::Document {
            version,
            value,
            ops,
            ..
        } => {
            assert_eq!(*version, Some(3));
            assert_eq!(**value.as_ref().unwrap(), json!({"count": 4}));
            assert!(ops.is_empty());
        }
        other => panic!("unexpected {other:?}"),
    }
    {
        let frames = frames.lock();
        assert_eq!(frames.len(), 1);
        assert_eq!(**frames[0].0.as_ref().unwrap(), json!({"count": 4}));
        assert_eq!(frames[0].1, vec![Op::Replace(json!({"count": 4}))]);
    }
    assert!(current_frames.lock().is_empty());
    watch.stop().await;
    current_watch.stop().await;
    assert!(Arc::ptr_eq(&snap_arc(session, &current).await, &snapshot));

    let token = current.clone();
    session
        .commit(
            move |tx| async move { tx.doc(&token, DocOwner::Session).await?.set("count", 7) },
            ctx(),
        )
        .await
        .unwrap();
    match &harness.storage.last_commit()[0] {
        StorageWrite::DocumentChange {
            content: DocumentContent::Delta { version, .. },
            ..
        } => assert_eq!(*version, 3),
        other => panic!("expected delta, got {other:?}"),
    }
    assert_eq!(checkpoints.load(Ordering::SeqCst), 1);
    session.unload_documents().await.unwrap();
    assert_eq!(
        snap(session, &current, DocOwner::Session).await,
        Some(json!({"count": 7}))
    );
}

#[tokio::test(flavor = "current_thread")]
async fn rolls_migration_and_edits_back_with_the_callback_then_coalesces_later_edits_into_one_base()
{
    let old = session_doc("migration.rollback", 1, json!({"count": 1}))
        .build()
        .unwrap();
    let migrations = Arc::new(AtomicUsize::new(0));
    let counter = migrations.clone();
    let current = session_doc(
        "migration.rollback",
        2,
        json!({"count": 0, "migrated": false}),
    )
    .migrate(move |value, _| {
        counter.fetch_add(1, Ordering::SeqCst);
        Ok(obj(
            json!({"count": value["count"].clone(), "migrated": true}),
        ))
    })
    .build()
    .unwrap();
    let harness = open_test_session();
    let session = &harness.session;
    touch(session, &old).await;
    session.unload_documents().await.unwrap();
    let commits = harness.storage.commit_count();

    let token = current.clone();
    let result = session
        .commit(
            move |tx| async move {
                tx.doc(&token, DocOwner::Session).await?.set("count", 8)?;
                Err::<(), _>(Error::msg("rollback"))
            },
            ctx(),
        )
        .await;
    expect_err_contains(result, "rollback");
    assert_eq!(harness.storage.commit_count(), commits);
    assert_eq!(
        snap(session, &current, DocOwner::Session).await,
        Some(json!({"count": 1, "migrated": true}))
    );
    assert_eq!(migrations.load(Ordering::SeqCst), 1);

    let token = current.clone();
    session
        .commit(
            move |tx| async move {
                tx.doc(&token, DocOwner::Session).await?.update(|value| {
                    value.insert("count".into(), json!(9));
                    value.insert("migrated".into(), json!(false));
                })
            },
            ctx(),
        )
        .await
        .unwrap();
    let writes = document_writes(&harness.storage.last_commit());
    assert_eq!(writes.len(), 1);
    assert_base(
        &first_content(&writes),
        2,
        json!({"count": 9, "migrated": false}),
    );
    flush().await;
    let published = document_changes(&harness.last_publication()).remove(0);
    match published {
        DocumentCommitChange::Document { value, ops, .. } => {
            assert!(Arc::ptr_eq(
                value.as_ref().unwrap(),
                &snap_arc(session, &current).await
            ));
            assert!(!ops.is_empty());
        }
        other => panic!("unexpected {other:?}"),
    }
    assert_eq!(migrations.load(Ordering::SeqCst), 1);
}

#[tokio::test(flavor = "current_thread")]
async fn rejects_a_failing_migration_before_tracker_ownership_and_remains_usable() {
    let old = session_doc("migration.invalid", 1, json!({"count": 1}))
        .build()
        .unwrap();
    let invalid = session_doc("migration.invalid", 2, json!({}))
        .migrate(|_, _| Err(Error::msg("invalid migration")))
        .build()
        .unwrap();
    let other = session_doc("migration.invalid.other", 1, json!({"ok": true}))
        .build()
        .unwrap();
    let harness = open_test_session();
    let session = &harness.session;
    touch(session, &old).await;
    session.unload_documents().await.unwrap();
    let commits = harness.storage.commit_count();
    expect_err_contains(
        session.snapshot(&invalid, DocOwner::Session, ctx()).await,
        "invalid migration",
    );
    let token = invalid.clone();
    expect_err_contains(
        session
            .commit(
                move |tx| async move { tx.doc(&token, DocOwner::Session).await.map(|_| ()) },
                ctx(),
            )
            .await,
        "invalid migration",
    );
    assert_eq!(harness.storage.commit_count(), commits);
    touch(session, &other).await;
    assert_eq!(
        snap(session, &other, DocOwner::Session).await,
        Some(json!({"ok": true}))
    );
}

#[tokio::test(flavor = "current_thread")]
async fn rejects_newer_stored_versions_and_older_versions_without_migration_for_snapshots_and_transactions(
) {
    let v2 = session_doc("migration.compatibility", 2, json!({"count": 2}))
        .build()
        .unwrap();
    let v1 = session_doc("migration.compatibility", 1, json!({"count": 1}))
        .build()
        .unwrap();
    let v3 = session_doc("migration.compatibility", 3, json!({"count": 3}))
        .build()
        .unwrap();
    let harness = open_test_session();
    let session = &harness.session;
    touch(session, &v2).await;
    session.unload_documents().await.unwrap();
    let commits = harness.storage.commit_count();

    expect_err_contains(
        session.snapshot(&v1, DocOwner::Session, ctx()).await,
        "newer version 2 than 1",
    );
    let token = v1.clone();
    expect_err_contains(
        session
            .commit(
                move |tx| async move { tx.doc(&token, DocOwner::Session).await.map(|_| ()) },
                ctx(),
            )
            .await,
        "newer version 2 than 1",
    );
    expect_err_contains(
        session.snapshot(&v3, DocOwner::Session, ctx()).await,
        "requires migration from version 2",
    );
    let token = v3.clone();
    expect_err_contains(
        session
            .commit(
                move |tx| async move { tx.doc(&token, DocOwner::Session).await.map(|_| ()) },
                ctx(),
            )
            .await,
        "requires migration from version 2",
    );
    assert_eq!(harness.storage.commit_count(), commits);
}

#[tokio::test(flavor = "current_thread")]
async fn persists_a_required_migration_base_before_retirement_without_consulting_the_checkpoint_predicate(
) {
    let old = session_doc("migration.retire", 1, json!({"count": 1}))
        .build()
        .unwrap();
    let consulted = Arc::new(AtomicUsize::new(0));
    let counter = consulted.clone();
    let current = session_doc("migration.retire", 2, json!({"count": 0}))
        .migrate(|value, _| Ok(obj(json!({"count": value["count"].clone()}))))
        .checkpoint_when(move |_, _, _| {
            counter.fetch_add(1, Ordering::SeqCst);
            false
        })
        .build()
        .unwrap();
    let harness = open_test_session();
    let session = &harness.session;
    touch(session, &old).await;
    session.unload_documents().await.unwrap();
    let token = current.clone();
    session
        .commit(
            move |tx| async move {
                tx.doc(&token, DocOwner::Session).await?;
                tx.retire_doc(&token, DocOwner::Session).await
            },
            ctx(),
        )
        .await
        .unwrap();
    let writes = document_writes(&harness.storage.last_commit());
    assert_eq!(writes.len(), 2);
    assert_base(&first_content(&writes), 2, json!({"count": 1}));
    assert!(matches!(&writes[1], StorageWrite::DocumentRetire { .. }));
    assert_eq!(consulted.load(Ordering::SeqCst), 0);
}

#[tokio::test(flavor = "current_thread")]
async fn leaves_unaccessed_older_documents_and_unavailable_definitions_untouched() {
    let first_v1 = session_doc("migration.lazy.first", 1, json!({"count": 1}))
        .build()
        .unwrap();
    let second_v1 = session_doc("migration.lazy.second", 1, json!({"count": 2}))
        .build()
        .unwrap();
    let second_migrations = Arc::new(AtomicUsize::new(0));
    let first_v2 = session_doc("migration.lazy.first", 2, json!({"count": 0}))
        .migrate(|value, _| Ok(obj(json!({"count": value["count"].clone()}))))
        .build()
        .unwrap();
    let counter = second_migrations.clone();
    let _second_v2 = session_doc("migration.lazy.second", 2, json!({"count": 0}))
        .migrate(move |value, _| {
            counter.fetch_add(1, Ordering::SeqCst);
            Ok(obj(json!({"count": value["count"].clone()})))
        })
        .build()
        .unwrap();
    let harness = open_test_session();
    let session = &harness.session;
    let tokens = (first_v1.clone(), second_v1.clone());
    session
        .commit(
            move |tx| async move {
                tx.doc(&tokens.0, DocOwner::Session).await?;
                tx.doc(&tokens.1, DocOwner::Session).await?;
                Ok(())
            },
            ctx(),
        )
        .await
        .unwrap();
    session.unload_documents().await.unwrap();
    let commits = harness.storage.commit_count();
    assert_eq!(
        snap(session, &first_v2, DocOwner::Session).await,
        Some(json!({"count": 1}))
    );
    assert_eq!(harness.storage.commit_count(), commits);
    assert_eq!(second_migrations.load(Ordering::SeqCst), 0);
    let address = DocumentAddress {
        kind: "migration.lazy.second".into(),
        scope: DocumentScope::Session,
        key: None,
    };
    let record = harness
        .storage
        .find_document(&address, DocumentPoint::Current, ctx())
        .await
        .unwrap()
        .unwrap();
    let stored = harness
        .storage
        .document(record.id, DocumentPoint::Current, ctx())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.version, 1);
}

// ─── historical snapshots ─────────────────────────────────────────────────────────────────────

#[tokio::test(flavor = "current_thread")]
async fn migrates_current_and_historical_rewindable_values_independently_and_follows_fork_ancestry()
{
    let v1 = rewindable("history.migration", 1, json!({"count": 0}))
        .build()
        .unwrap();
    let family = define_doc_family(
        "history.family",
        1,
        DocumentSemantics::Conversation {
            history: HistoryPolicy::Rewindable,
            fork: ForkPolicy::AsOf,
        },
        |seed| obj(json!({"seed": seed.clone(), "count": 0})),
    )
    .build()
    .unwrap();
    let migrations = Arc::new(Mutex::new(Vec::<u32>::new()));
    let sink = migrations.clone();
    let v3 = rewindable("history.migration", 3, json!({"count": 0, "version": 3}))
        .migrate(move |value, from_version| {
            sink.lock().push(from_version);
            Ok(obj(json!({"count": value["count"].clone(), "version": 3})))
        })
        .build()
        .unwrap();
    let harness = open_test_session();
    let session = &harness.session;
    let conversation_id = create_conversation(session).await;
    let (t1, tf) = (v1.clone(), family.clone());
    let first_entry = session
        .commit(
            move |tx| async move {
                let entry = tx
                    .append_entry(conversation_id, EntryDraft::new("first"))
                    .await?
                    .id;
                tx.doc(&t1, conversation_id).await?.set("count", 1)?;
                tx.doc_family(&tf, conversation_id, "member", json!("seed"))
                    .await?
                    .set("count", 1)?;
                Ok(entry)
            },
            ctx(),
        )
        .await
        .unwrap();
    let t1 = v1.clone();
    let second_entry = session
        .commit(
            move |tx| async move {
                let entry = tx
                    .append_entry(conversation_id, EntryDraft::new("second"))
                    .await?
                    .id;
                tx.doc(&t1, conversation_id).await?.set("count", 2)?;
                Ok(entry)
            },
            ctx(),
        )
        .await
        .unwrap();
    session.unload_documents().await.unwrap();
    let commits = harness.storage.commit_count();
    assert_eq!(
        snap(session, &v3, conversation_id).await,
        Some(json!({"count": 2, "version": 3}))
    );
    assert_eq!(*migrations.lock(), vec![1]);
    assert_eq!(harness.storage.commit_count(), commits);

    let t3 = v3.clone();
    let third_entry = session
        .commit(
            move |tx| async move {
                let entry = tx
                    .append_entry(conversation_id, EntryDraft::new("third"))
                    .await?
                    .id;
                tx.doc(&t3, conversation_id).await?;
                Ok(entry)
            },
            ctx(),
        )
        .await
        .unwrap();
    assert!(harness.storage.last_commit().iter().any(|write| matches!(
        write,
        StorageWrite::DocumentChange {
            content: DocumentContent::Base { version: 3, .. },
            ..
        }
    )));

    let as_of = |token: &DocToken, owner: ConversationId, at: EntryId| {
        let session = session.clone();
        let token = token.clone();
        async move { session.snapshot_as_of(&token, owner, at, ctx()).await }
    };
    assert_eq!(
        as_of(&v3, conversation_id, first_entry).await.unwrap(),
        Some(json!({"count": 1, "version": 3}))
    );
    assert_eq!(
        as_of(&v3, conversation_id, second_entry).await.unwrap(),
        Some(json!({"count": 2, "version": 3}))
    );
    assert_eq!(
        as_of(&v3, conversation_id, third_entry).await.unwrap(),
        Some(json!({"count": 2, "version": 3}))
    );
    assert_eq!(*migrations.lock(), vec![1, 1, 1]);
    assert_eq!(
        session
            .snapshot_as_of_family(&family, conversation_id, "member", first_entry, ctx())
            .await
            .unwrap(),
        Some(json!({"seed": "seed", "count": 1}))
    );

    let child_id = session
        .commit(
            move |tx| async move {
                Ok(tx
                    .fork_conversation(
                        conversation_id,
                        second_entry,
                        ConversationOwnership::Ownerless,
                    )
                    .await?
                    .id)
            },
            ctx(),
        )
        .await
        .unwrap();
    assert_eq!(
        as_of(&v3, child_id, first_entry).await.unwrap(),
        Some(json!({"count": 1, "version": 3}))
    );
    assert_eq!(
        as_of(&v3, child_id, second_entry).await.unwrap(),
        Some(json!({"count": 2, "version": 3}))
    );
    assert_eq!(
        session
            .snapshot_as_of_family(&family, child_id, "member", first_entry, ctx())
            .await
            .unwrap(),
        Some(json!({"seed": "seed", "count": 1}))
    );
    expect_err_contains(
        as_of(&v3, child_id, third_entry).await,
        &format!("Entry {third_entry} is not visible"),
    );
}

#[tokio::test(flavor = "current_thread")]
async fn selects_the_incarnation_alive_at_the_entry_commit_across_retirement_and_recreation() {
    let doc = rewindable("history.incarnation", 1, json!({"value": "initial"}))
        .build()
        .unwrap();
    let harness = open_test_session();
    let session = &harness.session;
    let conversation_id = create_conversation(session).await;
    let before_creation = session
        .commit(
            move |tx| async move {
                Ok(tx
                    .append_entry(conversation_id, EntryDraft::new("before"))
                    .await?
                    .id)
            },
            ctx(),
        )
        .await
        .unwrap();
    let token = doc.clone();
    let created_at = session
        .commit(
            move |tx| async move {
                let entry = tx
                    .append_entry(conversation_id, EntryDraft::new("create"))
                    .await?
                    .id;
                tx.doc(&token, conversation_id).await?.set("value", "old")?;
                Ok(entry)
            },
            ctx(),
        )
        .await
        .unwrap();
    let token = doc.clone();
    let retired_at = session
        .commit(
            move |tx| async move {
                let entry = tx
                    .append_entry(conversation_id, EntryDraft::new("retire"))
                    .await?
                    .id;
                tx.retire_doc(&token, conversation_id).await?;
                Ok(entry)
            },
            ctx(),
        )
        .await
        .unwrap();
    let token = doc.clone();
    let recreated_at = session
        .commit(
            move |tx| async move {
                let entry = tx
                    .append_entry(conversation_id, EntryDraft::new("recreate"))
                    .await?
                    .id;
                tx.doc(&token, conversation_id).await?.set("value", "new")?;
                Ok(entry)
            },
            ctx(),
        )
        .await
        .unwrap();

    let at = |entry: EntryId| session.snapshot_as_of(&doc, conversation_id, entry, ctx());
    assert_eq!(at(before_creation).await.unwrap(), None);
    assert_eq!(at(created_at).await.unwrap(), Some(json!({"value": "old"})));
    assert_eq!(at(retired_at).await.unwrap(), None);
    assert_eq!(
        at(recreated_at).await.unwrap(),
        Some(json!({"value": "new"}))
    );
    session.close(ctx()).await.unwrap();
    expect_err_contains(at(recreated_at).await, "closed");
}

// ─── tracker cache across definition versions ─────────────────────────────────────────────────

fn cache_v1() -> DocToken {
    session_doc("cache.versioned", 1, json!({"name": "first"}))
        .build()
        .unwrap()
}

fn cache_v2() -> DocToken {
    session_doc("cache.versioned", 2, json!({"names": []}))
        .migrate(|value, _| Ok(obj(json!({"names": [value["name"].clone()]}))))
        .build()
        .unwrap()
}

async fn push_name(session: &Session, token: &DocToken, name: &'static str) {
    let token = token.clone();
    session
        .commit(
            move |tx| async move {
                tx.doc(&token, DocOwner::Session)
                    .await?
                    .update(|v| v["names"].as_array_mut().unwrap().push(json!(name)))
            },
            ctx(),
        )
        .await
        .unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn migrates_a_document_cached_by_an_older_token_without_unloading() {
    let (v1, v2) = (cache_v1(), cache_v2());
    let harness = open_test_session();
    let session = &harness.session;
    touch(session, &v1).await;
    assert_eq!(
        snap(session, &v1, DocOwner::Session).await,
        Some(json!({"name": "first"}))
    );

    // Reloaded extension code accesses the still-cached document with a newer token.
    assert_eq!(
        snap(session, &v2, DocOwner::Session).await,
        Some(json!({"names": ["first"]}))
    );
    push_name(session, &v2, "second").await;
    let writes = document_writes(&harness.storage.last_commit());
    assert_base(
        &first_content(&writes),
        2,
        json!({"names": ["first", "second"]}),
    );
    expect_err_contains(
        session.snapshot(&v1, DocOwner::Session, ctx()).await,
        "newer version 2",
    );
}

#[tokio::test(flavor = "current_thread")]
async fn sends_observers_of_an_older_shape_a_root_replacement_after_a_newer_token_writes() {
    let (v1, v2) = (cache_v1(), cache_v2());
    let harness = open_test_session();
    let session = &harness.session;
    touch(session, &v1).await;
    let state = session
        .document_state(&v1, DocOwner::Session, ctx())
        .await
        .unwrap()
        .unwrap();
    let watch = session
        .watch_doc(&v1, DocOwner::Session, ctx())
        .await
        .unwrap()
        .unwrap();
    let frames = Arc::new(Mutex::new(Vec::<Vec<Op>>::new()));
    let sink = frames.clone();
    watch
        .start(move |_, ops, _| {
            sink.lock().push(ops);
            async { Ok(()) }.boxed()
        })
        .unwrap();
    push_name(session, &v2, "second").await;
    eventually(|| !frames.lock().is_empty()).await;
    let expected = json!({"names": ["first", "second"]});
    assert_eq!(*state.value().unwrap(), expected);
    assert_eq!(*watch.value().unwrap(), expected);
    assert_eq!(*frames.lock(), vec![vec![Op::Replace(expected.clone())]]);
    state.dispose();
    watch.stop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn serves_an_older_token_from_storage_after_a_newer_token_migrated_only_in_memory() {
    let (v1, v2) = (cache_v1(), cache_v2());
    let harness = open_test_session();
    let session = &harness.session;
    touch(session, &v1).await;
    session.unload_documents().await.unwrap();
    assert_eq!(
        snap(session, &v2, DocOwner::Session).await,
        Some(json!({"names": ["first"]}))
    );
    assert_eq!(
        snap(session, &v1, DocOwner::Session).await,
        Some(json!({"name": "first"}))
    );
    let token = v1.clone();
    session
        .commit(
            move |tx| async move {
                tx.doc(&token, DocOwner::Session)
                    .await?
                    .set("name", "renamed")
            },
            ctx(),
        )
        .await
        .unwrap();
    assert_eq!(
        snap(session, &v2, DocOwner::Session).await,
        Some(json!({"names": ["renamed"]}))
    );
}
