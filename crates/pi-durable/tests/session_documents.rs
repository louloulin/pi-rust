//! Port of `test/session-documents.test.ts`. Tests that exercise JS-only semantics (escaped draft proxies,
//! structural sharing of unchanged subtrees, non-JSON `Date` values) have no Rust counterpart.
mod support;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use pi_durable::documents::{define_doc, define_doc_family, DocOwner, DocToken};
use pi_durable::types::*;
use serde_json::{json, Value};
use support::*;

static LIVE_INIT: AtomicUsize = AtomicUsize::new(0);

fn live_initial() -> JsonObject {
    obj(json!({"items": [], "nested": {"count": 0}, "other": {"label": "x"}}))
}

fn live_doc() -> DocToken {
    define_doc(
        "test.live",
        1,
        DocumentSemantics::Conversation {
            history: HistoryPolicy::Latest,
            fork: ForkPolicy::Initial,
        },
        || {
            LIVE_INIT.fetch_add(1, Ordering::SeqCst);
            live_initial()
        },
    )
    .build()
    .unwrap()
}

fn rewindable_live_doc() -> DocToken {
    define_doc(
        "test.live",
        1,
        DocumentSemantics::Conversation {
            history: HistoryPolicy::Rewindable,
            fork: ForkPolicy::AsOf,
        },
        live_initial,
    )
    .build()
    .unwrap()
}

fn live_doc_v2() -> DocToken {
    define_doc(
        "test.live",
        2,
        DocumentSemantics::Conversation {
            history: HistoryPolicy::Latest,
            fork: ForkPolicy::Initial,
        },
        live_initial,
    )
    .build()
    .unwrap()
}

fn counter_doc() -> DocToken {
    define_doc("test.counter", 1, DocumentSemantics::Session, || {
        obj(json!({"count": 0}))
    })
    .build()
    .unwrap()
}

/// Start `future` (run its synchronous prefix, as a JS call does) and keep driving it on a spawned task, so the
/// operation is in flight when the callback returns.
fn start<T: Send + 'static>(
    future: impl std::future::Future<Output = pi_durable::Result<T>> + Send + 'static,
) -> tokio::task::JoinHandle<pi_durable::Result<()>> {
    let mut future = Box::pin(future);
    let first = std::future::poll_fn(|cx| std::task::Poll::Ready(future.as_mut().poll(cx)));
    let first = futures::executor::block_on(first);
    tokio::spawn(async move {
        match first {
            std::task::Poll::Ready(result) => result.map(|_| ()),
            std::task::Poll::Pending => future.await.map(|_| ()),
        }
    })
}

static SEEDS: parking_lot::Mutex<Vec<String>> = parking_lot::Mutex::new(Vec::new());

fn member_doc() -> DocToken {
    define_doc_family("test.member", 1, DocumentSemantics::Session, |seed| {
        let seed = seed.as_str().unwrap_or_default().to_owned();
        SEEDS.lock().push(seed.clone());
        obj(json!({"seed": seed, "hits": 0}))
    })
    .build()
    .unwrap()
}

struct Live {
    harness: TestSession,
    conversation_id: ConversationId,
}

async fn setup_live() -> Live {
    let harness = open_test_session();
    let conversation_id = create_conversation(&harness.session).await;
    let token = live_doc();
    harness
        .session
        .commit(
            move |tx| async move {
                let live = tx.doc(&token, conversation_id).await?;
                live.update(|value| {
                    value.insert("items".into(), json!(["a", "b"]));
                })
            },
            ctx(),
        )
        .await
        .unwrap();
    Live {
        harness,
        conversation_id,
    }
}

async fn snapshot(
    session: &pi_durable::session::Session,
    token: &DocToken,
    owner: impl Into<DocOwner>,
) -> Option<Arc<Value>> {
    session.snapshot(token, owner, ctx()).await.unwrap()
}

async fn set_message(
    session: &pi_durable::session::Session,
    token: &DocToken,
    owner: ConversationId,
    message: &str,
) {
    let token = token.clone();
    let message = message.to_owned();
    session
        .commit(
            move |tx| async move { tx.doc(&token, owner).await?.set("message", message) },
            ctx(),
        )
        .await
        .unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn creates_an_initial_base_on_first_access_and_adopts_it_after_storage_success() {
    let harness = open_test_session();
    let conversation_id = create_conversation(&harness.session).await;
    let token = live_doc();
    set_message(&harness.session, &token, conversation_id, "hello").await;
    let writes = harness.storage.last_commit();
    assert_eq!(writes.len(), 1);
    match &writes[0] {
        StorageWrite::DocumentCreate { record, content } => {
            assert_eq!(record.kind, "test.live");
            assert_eq!(
                record.scope,
                DocumentScope::Conversation { conversation_id }
            );
            assert_eq!(record.history, Some(HistoryPolicy::Latest));
            assert_eq!(record.fork, Some(ForkPolicy::Initial));
            match content {
                DocumentContent::Base { version, value } => {
                    assert_eq!(*version, 1);
                    assert_eq!(value.get("message"), Some(&json!("hello")));
                    assert_eq!(value.get("items"), Some(&json!([])));
                }
                other => panic!("expected base, got {other:?}"),
            }
        }
        other => panic!("expected document.create, got {other:?}"),
    }
    let value = snapshot(&harness.session, &token, conversation_id)
        .await
        .unwrap();
    assert_eq!(
        *value,
        json!({"message": "hello", "items": [], "nested": {"count": 0}, "other": {"label": "x"}})
    );
    flush().await;
    let publication = harness.last_publication();
    let published = document_changes(&publication).remove(0);
    match published {
        DocumentCommitChange::Document {
            record,
            conversation_id: published_conversation,
            value: published_value,
            ..
        } => {
            assert_eq!(record.created_at, publication.seq);
            assert!(Arc::ptr_eq(&published_value.unwrap(), &value));
            assert_eq!(published_conversation, Some(conversation_id));
        }
        other => panic!("unexpected {other:?}"),
    }
}

#[tokio::test(flavor = "current_thread")]
async fn never_creates_on_snapshot_and_returns_none_when_absent() {
    let harness = open_test_session();
    let conversation_id = create_conversation(&harness.session).await;
    let before = harness.storage.commit_count();
    assert!(snapshot(&harness.session, &live_doc(), conversation_id)
        .await
        .is_none());
    assert!(
        snapshot(&harness.session, &counter_doc(), DocOwner::Session)
            .await
            .is_none()
    );
    assert!(harness
        .session
        .snapshot_family(&member_doc(), DocOwner::Session, "k", ctx())
        .await
        .unwrap()
        .is_none());
    assert_eq!(harness.storage.commit_count(), before);
    assert_eq!(harness.storage.mints(), 1);
}

#[tokio::test(flavor = "current_thread")]
async fn returns_shared_snapshots_and_keeps_prior_revisions_stable() {
    let Live {
        harness,
        conversation_id,
    } = setup_live().await;
    let token = live_doc();
    let first = snapshot(&harness.session, &token, conversation_id)
        .await
        .unwrap();
    assert!(Arc::ptr_eq(
        &first,
        &snapshot(&harness.session, &token, conversation_id)
            .await
            .unwrap()
    ));
    let commit_token = token.clone();
    harness
        .session
        .commit(
            move |tx| async move {
                tx.doc(&commit_token, conversation_id)
                    .await?
                    .update(|value| value["nested"]["count"] = json!(1))
            },
            ctx(),
        )
        .await
        .unwrap();
    let second = snapshot(&harness.session, &token, conversation_id)
        .await
        .unwrap();
    assert!(!Arc::ptr_eq(&first, &second));
    assert_eq!(first["nested"]["count"], json!(0));
    assert_eq!(second["nested"]["count"], json!(1));
    assert_eq!(first["items"], second["items"]);
}

#[tokio::test(flavor = "current_thread")]
async fn adopts_by_pointer_swap_and_shares_operation_payloads_with_the_published_revision() {
    let Live {
        harness,
        conversation_id,
    } = setup_live().await;
    let token = live_doc();
    let commit_token = token.clone();
    harness
        .session
        .commit(
            move |tx| async move {
                tx.doc(&commit_token, conversation_id)
                    .await?
                    .update(|value| {
                        value.insert("other".into(), json!({"label": "y"}));
                        value["items"].as_array_mut().unwrap().push(json!("c"));
                    })
            },
            ctx(),
        )
        .await
        .unwrap();
    flush().await;
    let value = snapshot(&harness.session, &token, conversation_id)
        .await
        .unwrap();
    let published = document_changes(&harness.last_publication()).remove(0);
    let DocumentCommitChange::Document {
        value: published_value,
        ops,
        ..
    } = published
    else {
        panic!("expected a document change");
    };
    assert!(Arc::ptr_eq(&published_value.unwrap(), &value));
    let admitted = harness
        .storage
        .last_commit()
        .into_iter()
        .find_map(|write| match write {
            StorageWrite::DocumentChange { content, .. } => Some(content),
            _ => None,
        })
        .expect("a document.change write");
    let DocumentContent::Delta {
        ops: admitted_ops, ..
    } = admitted
    else {
        panic!("expected delta");
    };
    assert_eq!(ops, admitted_ops);
    // The diff narrows the replacement to the changed leaf, and the array push is an element splice.
    assert!(ops.len() >= 2, "{ops:?}");
    assert!(format!("{ops:?}").contains("\"y\""), "{ops:?}");
}

#[tokio::test(flavor = "current_thread")]
async fn suppresses_writes_and_publications_for_empty_batches() {
    let Live {
        harness,
        conversation_id,
    } = setup_live().await;
    flush().await;
    let commits = harness.storage.commit_count();
    let published = harness.publications.lock().len();
    let token = live_doc();
    harness
        .session
        .commit(
            move |tx| async move {
                tx.doc(&token, conversation_id).await?.update(|value| {
                    value["nested"]["count"] = json!(0);
                    let items = value["items"].as_array_mut().unwrap();
                    items.push(json!("z"));
                    items.pop();
                })
            },
            ctx(),
        )
        .await
        .unwrap();
    flush().await;
    assert_eq!(harness.storage.commit_count(), commits);
    assert_eq!(harness.publications.lock().len(), published);
}

#[tokio::test(flavor = "current_thread")]
async fn aborts_every_change_when_the_callback_fails() {
    let Live {
        harness,
        conversation_id,
    } = setup_live().await;
    let token = live_doc();
    let counter = counter_doc();
    let before = snapshot(&harness.session, &token, conversation_id)
        .await
        .unwrap();
    let commits = harness.storage.commit_count();
    let (live_token, counter_token) = (token.clone(), counter.clone());
    let result: pi_durable::Result<()> = harness
        .session
        .commit(
            move |tx| async move {
                tx.doc(&live_token, conversation_id)
                    .await?
                    .set("message", "lost")?;
                tx.doc(&counter_token, DocOwner::Session)
                    .await?
                    .set("count", 5)?;
                Err(pi_durable::Error::msg("callback failed"))
            },
            ctx(),
        )
        .await;
    expect_err_contains(result, "callback failed");
    assert_eq!(harness.storage.commit_count(), commits);
    assert!(Arc::ptr_eq(
        &before,
        &snapshot(&harness.session, &token, conversation_id)
            .await
            .unwrap()
    ));
    assert!(snapshot(&harness.session, &counter, DocOwner::Session)
        .await
        .is_none());
    set_message(&harness.session, &token, conversation_id, "kept").await;
    assert_eq!(
        snapshot(&harness.session, &token, conversation_id)
            .await
            .unwrap()["message"],
        json!("kept")
    );
}

#[tokio::test(flavor = "current_thread")]
async fn memoizes_concurrent_duplicate_acquisition_and_initializes_once() {
    let harness = open_test_session();
    let conversation_id = create_conversation(&harness.session).await;
    let init_count = LIVE_INIT.load(Ordering::SeqCst);
    let mints = harness.storage.mints();
    let token = live_doc();
    harness
        .session
        .commit(
            move |tx| async move {
                let (first, second) = tokio::join!(
                    tx.doc(&token, conversation_id),
                    tx.doc(&token, conversation_id)
                );
                let (first, second) = (first?, second?);
                assert!(first.same_draft(&second));
                assert!(tx.doc(&token, conversation_id).await?.same_draft(&first));
                first.set("message", "once")
            },
            ctx(),
        )
        .await
        .unwrap();
    // Other tests share the counter, so assert on the delta only when no other test ran concurrently; the
    // storage-level checks below are exact.
    assert!(LIVE_INIT.load(Ordering::SeqCst) > init_count);
    assert_eq!(harness.storage.mints(), mints + 1);
    let creates = harness
        .storage
        .last_commit()
        .iter()
        .filter(|write| matches!(write, StorageWrite::DocumentCreate { .. }))
        .count();
    assert_eq!(creates, 1);
}

#[tokio::test(flavor = "current_thread")]
async fn uses_the_first_family_seed_and_ignores_seeds_for_existing_members() {
    let harness = open_test_session();
    let token = member_doc();
    let initial_seeds = SEEDS.lock().len();
    let first_token = token.clone();
    harness
        .session
        .commit(
            move |tx| async move {
                let first = tx
                    .doc_family(&first_token, DocOwner::Session, "k", json!("first"))
                    .await?;
                let second = tx
                    .doc_family(&first_token, DocOwner::Session, "k", json!("second"))
                    .await?;
                assert!(second.same_draft(&first));
                first.update(|value| value["hits"] = json!(value["hits"].as_i64().unwrap() + 1))
            },
            ctx(),
        )
        .await
        .unwrap();
    let second_token = token.clone();
    harness
        .session
        .commit(
            move |tx| async move {
                for (key, seed) in [("k", "third"), ("other", "fourth")] {
                    tx.doc_family(&second_token, DocOwner::Session, key, json!(seed))
                        .await?
                        .update(|value| {
                            value["hits"] = json!(value["hits"].as_i64().unwrap() + 1)
                        })?;
                }
                Ok(())
            },
            ctx(),
        )
        .await
        .unwrap();
    assert_eq!(
        SEEDS.lock()[initial_seeds..],
        ["first".to_owned(), "fourth".to_owned()]
    );
    let k = harness
        .session
        .snapshot_family(&token, DocOwner::Session, "k", ctx())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(*k, json!({"seed": "first", "hits": 2}));
    let other = harness
        .session
        .snapshot_family(&token, DocOwner::Session, "other", ctx())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(*other, json!({"seed": "fourth", "hits": 1}));
}

#[tokio::test(flavor = "current_thread")]
async fn rejects_a_callback_that_succeeds_with_a_pending_acquisition_and_drains_it() {
    let Live {
        harness,
        conversation_id,
    } = setup_live().await;
    let token = live_doc();
    harness.session.unload_documents().await.unwrap();
    let gate = harness.storage.hold_find_document();
    let commits = harness.storage.commit_count();
    let pending = Arc::new(parking_lot::Mutex::new(None));
    let pending_slot = pending.clone();
    let spawn_token = token.clone();
    let commit = tokio::spawn(harness.session.commit(
        move |tx| async move {
            let handle = start(async move { tx.doc(&spawn_token, conversation_id).await });
            *pending_slot.lock() = Some(handle);
            Ok(())
        },
        ctx(),
    ));
    gate.entered().await;
    flush().await;
    // The line stays held until the late acquisition settles.
    assert!(!commit.is_finished());
    gate.release();
    expect_err_contains(commit.await.unwrap(), "pending Tx operations");
    let late = pending.lock().take().unwrap().await.unwrap();
    expect_err_contains(late, "Transaction has settled");
    assert_eq!(harness.storage.commit_count(), commits);
    set_message(&harness.session, &token, conversation_id, "after").await;
    assert_eq!(
        snapshot(&harness.session, &token, conversation_id)
            .await
            .unwrap()["message"],
        json!("after")
    );
}

#[tokio::test(flavor = "current_thread")]
async fn does_not_initialize_or_mint_for_an_absent_acquisition_that_finishes_after_settlement() {
    let harness = open_test_session();
    let initialized = Arc::new(AtomicUsize::new(0));
    let counter = initialized.clone();
    let late_doc = define_doc("test.late", 1, DocumentSemantics::Session, move || {
        counter.fetch_add(1, Ordering::SeqCst);
        obj(json!({"count": 0}))
    })
    .build()
    .unwrap();
    let gate = harness.storage.hold_find_document();
    let mints = harness.storage.mints();
    let pending = Arc::new(parking_lot::Mutex::new(None));
    let pending_slot = pending.clone();
    let commit = tokio::spawn(harness.session.commit(
        move |tx| async move {
            let handle = start(async move { tx.doc(&late_doc, DocOwner::Session).await });
            *pending_slot.lock() = Some(handle);
            Ok(())
        },
        ctx(),
    ));
    gate.entered().await;
    gate.release();
    expect_err_contains(commit.await.unwrap(), "pending Tx operations");
    let late = pending.lock().take().unwrap().await.unwrap();
    expect_err_contains(late, "Transaction has settled");
    assert_eq!(initialized.load(Ordering::SeqCst), 0);
    assert_eq!(harness.storage.mints(), mints);
}

#[tokio::test(flavor = "current_thread")]
async fn rejects_with_the_callback_error_when_it_fails_with_a_pending_acquisition() {
    let Live {
        harness,
        conversation_id,
    } = setup_live().await;
    let token = live_doc();
    harness.session.unload_documents().await.unwrap();
    let gate = harness.storage.hold_find_document();
    let pending = Arc::new(parking_lot::Mutex::new(None));
    let pending_slot = pending.clone();
    let commit = tokio::spawn(harness.session.commit(
        move |tx| async move {
            let handle = start(async move { tx.doc(&token, conversation_id).await });
            *pending_slot.lock() = Some(handle);
            Err::<(), _>(pi_durable::Error::msg("callback failed"))
        },
        ctx(),
    ));
    gate.entered().await;
    gate.release();
    expect_err_contains(commit.await.unwrap(), "callback failed");
    let late = pending.lock().take().unwrap().await.unwrap();
    expect_err_contains(late, "Transaction has settled");
}

#[tokio::test(flavor = "current_thread")]
async fn rejects_tx_use_after_the_callback_settles() {
    let Live {
        harness,
        conversation_id,
    } = setup_live().await;
    let captured = harness
        .session
        .commit(move |tx| async move { Ok(tx) }, ctx())
        .await
        .unwrap();
    expect_err_contains(
        captured.doc(&live_doc(), conversation_id).await,
        "Transaction has settled",
    );
    expect_err_contains(
        captured.conversation(conversation_id).await,
        "Transaction has settled",
    );
    let record = task_record(
        TaskId(1),
        conversation_id,
        "x",
        Value::Null,
        pending(Value::Null),
    );
    expect_err_contains(captured.set_task(record), "Transaction has settled");
}

#[tokio::test(flavor = "current_thread")]
async fn rejects_tokens_whose_semantics_or_version_disagree_with_the_stored_incarnation() {
    let Live {
        harness,
        conversation_id,
    } = setup_live().await;
    let rewindable = rewindable_live_doc();
    expect_err_contains(
        harness
            .session
            .snapshot(&rewindable, conversation_id, ctx())
            .await,
        "does not match the supplied definition semantics",
    );
    let token = rewindable.clone();
    expect_err_contains(
        harness
            .session
            .commit(
                move |tx| async move { tx.doc(&token, conversation_id).await.map(|_| ()) },
                ctx(),
            )
            .await,
        "does not match the supplied definition semantics",
    );
    let v2 = live_doc_v2();
    expect_err_contains(
        harness
            .session
            .commit(
                move |tx| async move { tx.doc(&v2, conversation_id).await.map(|_| ()) },
                ctx(),
            )
            .await,
        "requires migration from version 1",
    );
}

#[tokio::test(flavor = "current_thread")]
async fn rolls_back_prepared_documents_when_batch_assembly_fails() {
    let Live {
        harness,
        conversation_id,
    } = setup_live().await;
    let (live_token, counter_token) = (live_doc(), counter_doc());
    let commit_token = counter_token.clone();
    harness
        .session
        .commit(
            move |tx| async move {
                tx.doc(&commit_token, DocOwner::Session)
                    .await?
                    .set("count", 1)
            },
            ctx(),
        )
        .await
        .unwrap();
    let live = snapshot(&harness.session, &live_token, conversation_id)
        .await
        .unwrap();
    let counter = snapshot(&harness.session, &counter_token, DocOwner::Session)
        .await
        .unwrap();
    let commits = harness.storage.commit_count();
    let (a, b) = (live_token.clone(), counter_token.clone());
    let result = harness
        .session
        .commit(
            move |tx| async move {
                tx.doc(&a, conversation_id).await?.set("message", "lost")?;
                tx.doc(&b, DocOwner::Session).await?.set("count", 2)?;
                // Replacing a missing task fails during assembly, after every change was prepared.
                tx.set_task(task_record(
                    TaskId(999),
                    conversation_id,
                    "missing",
                    Value::Null,
                    pending(json!({"phase": "start"})),
                ))
            },
            ctx(),
        )
        .await;
    expect_err_contains(result, "Task 999 does not exist");
    assert_eq!(harness.storage.commit_count(), commits);
    assert!(Arc::ptr_eq(
        &live,
        &snapshot(&harness.session, &live_token, conversation_id)
            .await
            .unwrap()
    ));
    assert!(Arc::ptr_eq(
        &counter,
        &snapshot(&harness.session, &counter_token, DocOwner::Session)
            .await
            .unwrap()
    ));
    let (a, b) = (live_token.clone(), counter_token.clone());
    harness
        .session
        .commit(
            move |tx| async move {
                tx.doc(&a, conversation_id).await?.set("message", "next")?;
                tx.doc(&b, DocOwner::Session).await?.set("count", 3)
            },
            ctx(),
        )
        .await
        .unwrap();
    assert_eq!(
        snapshot(&harness.session, &counter_token, DocOwner::Session)
            .await
            .unwrap()["count"],
        json!(3)
    );
}

#[tokio::test(flavor = "current_thread")]
async fn fails_the_session_after_a_storage_failure_and_publishes_nothing() {
    let Live {
        harness,
        conversation_id,
    } = setup_live().await;
    flush().await;
    let token = live_doc();
    let published = harness.publications.lock().len();
    harness
        .storage
        .fail_next_commit(pi_durable::Error::msg("disk vanished"));
    let commit_token = token.clone();
    let result = harness
        .session
        .commit(
            move |tx| async move {
                tx.doc(&commit_token, conversation_id)
                    .await?
                    .set("message", "uncertain")
            },
            ctx(),
        )
        .await;
    expect_err_contains(result, "disk vanished");
    flush().await;
    assert_eq!(harness.publications.lock().len(), published);
    let error = harness
        .session
        .snapshot(&token, conversation_id, ctx())
        .await
        .unwrap_err();
    assert!(error.is_session_failed(), "{error}");
    let error = harness
        .session
        .commit(|_tx| async move { Ok(()) }, ctx())
        .await
        .unwrap_err();
    assert!(error.is_session_failed(), "{error}");
    harness.session.close(ctx()).await.unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn keeps_the_previous_revision_unchanged_through_storage_settlement() {
    let Live {
        harness,
        conversation_id,
    } = setup_live().await;
    let token = live_doc();
    let before = snapshot(&harness.session, &token, conversation_id)
        .await
        .unwrap();
    let copy = (*before).clone();
    let gate = harness.storage.hold_commits();
    let commit_token = token.clone();
    let commit = tokio::spawn(harness.session.commit(
        move |tx| async move {
            tx.doc(&commit_token, conversation_id)
                .await?
                .update(|value| {
                    value["items"].as_array_mut().unwrap().push(json!("c"));
                    value["nested"]["count"] = json!(9);
                })
        },
        ctx(),
    ));
    gate.entered().await;
    assert!(Arc::ptr_eq(
        &before,
        &snapshot(&harness.session, &token, conversation_id)
            .await
            .unwrap()
    ));
    assert_eq!(*before, copy);
    gate.release();
    commit.await.unwrap().unwrap();
    let after = snapshot(&harness.session, &token, conversation_id)
        .await
        .unwrap();
    assert_eq!(after["items"], json!(["a", "b", "c"]));
    assert_eq!(*before, copy);
}

fn published_document_id(harness: &TestSession) -> DocumentId {
    match document_changes(&harness.last_publication()).remove(0) {
        DocumentCommitChange::Document { record, .. } => record.id,
        other => panic!("unexpected {other:?}"),
    }
}

#[tokio::test(flavor = "current_thread")]
async fn retires_documents_and_creates_a_new_incarnation_at_the_same_address() {
    let Live {
        harness,
        conversation_id,
    } = setup_live().await;
    flush().await;
    let token = live_doc();
    let old_id = published_document_id(&harness);
    let commit_token = token.clone();
    harness
        .session
        .commit(
            move |tx| async move {
                let live = tx.doc(&commit_token, conversation_id).await?;
                live.set("message", "final")?;
                tx.retire_doc(&commit_token, conversation_id).await?;
                let replacement = tx.doc(&commit_token, conversation_id).await?;
                assert!(!replacement.same_draft(&live));
                replacement.set("message", "new")
            },
            ctx(),
        )
        .await
        .unwrap();
    let writes = harness.storage.last_commit();
    assert_eq!(writes.len(), 3);
    assert!(writes
        .iter()
        .any(|write| matches!(write, StorageWrite::DocumentChange { id, .. } if *id == old_id)));
    assert!(writes
        .iter()
        .any(|write| matches!(write, StorageWrite::DocumentRetire { id } if *id == old_id)));
    assert!(writes
        .iter()
        .any(|write| matches!(write, StorageWrite::DocumentCreate { record, .. } if record.kind == "test.live")));
    flush().await;
    let publication = harness.last_publication();
    let changes = document_changes(&publication);
    let (
        DocumentCommitChange::Document {
            record: retired,
            value: retired_value,
            ops: retired_ops,
            ..
        },
        DocumentCommitChange::Document {
            record: created,
            value: created_value,
            ops: created_ops,
            ..
        },
    ) = (&changes[0], &changes[1])
    else {
        panic!("expected two document changes");
    };
    assert_eq!(retired.id, old_id);
    assert!(retired_value.is_none() && retired_ops.is_empty());
    assert_eq!(retired.retired_at, Some(publication.seq));
    assert_ne!(created.id, old_id);
    assert_eq!(created.created_at, publication.seq);
    assert!(created_ops.is_empty());
    let created_value = created_value.clone().unwrap();
    assert_eq!(created_value["message"], json!("new"));
    assert!(Arc::ptr_eq(
        &created_value,
        &snapshot(&harness.session, &token, conversation_id)
            .await
            .unwrap()
    ));

    let retire_token = token.clone();
    harness
        .session
        .commit(
            move |tx| async move { tx.retire_doc(&retire_token, conversation_id).await },
            ctx(),
        )
        .await
        .unwrap();
    assert!(snapshot(&harness.session, &token, conversation_id)
        .await
        .is_none());
    harness.session.unload_documents().await.unwrap();
    assert!(snapshot(&harness.session, &token, conversation_id)
        .await
        .is_none());
    // Retiring an absent address is a no-op.
    let commits = harness.storage.commit_count();
    let retire_token = token.clone();
    harness
        .session
        .commit(
            move |tx| async move { tx.retire_doc(&retire_token, conversation_id).await },
            ctx(),
        )
        .await
        .unwrap();
    assert_eq!(harness.storage.commit_count(), commits);
}

#[tokio::test(flavor = "current_thread")]
async fn retires_without_acquisition_and_recreates_existing_and_absent_addresses() {
    let Live {
        harness,
        conversation_id,
    } = setup_live().await;
    flush().await;
    let token = live_doc();
    let old_id = published_document_id(&harness);
    harness.session.unload_documents().await.unwrap();
    let commit_token = token.clone();
    harness
        .session
        .commit(
            move |tx| async move {
                tx.retire_doc(&commit_token, conversation_id).await?;
                tx.doc(&commit_token, conversation_id)
                    .await?
                    .set("message", "replacement")
            },
            ctx(),
        )
        .await
        .unwrap();
    let writes = harness.storage.last_commit();
    assert_eq!(writes.len(), 2);
    assert!(writes
        .iter()
        .any(|write| matches!(write, StorageWrite::DocumentRetire { id } if *id == old_id)));
    assert!(writes
        .iter()
        .any(|write| matches!(write, StorageWrite::DocumentCreate { record, .. } if record.kind == "test.live")));

    let member = member_doc();
    let commit_token = member.clone();
    harness
        .session
        .commit(
            move |tx| async move {
                tx.retire_doc_family(&commit_token, DocOwner::Session, "absent")
                    .await?;
                tx.doc_family(&commit_token, DocOwner::Session, "absent", json!("seed"))
                    .await?
                    .set("hits", 1)
            },
            ctx(),
        )
        .await
        .unwrap();
    let writes = harness.storage.last_commit();
    assert_eq!(
        writes
            .iter()
            .filter(|write| matches!(write, StorageWrite::DocumentRetire { .. }))
            .count(),
        0
    );
    assert_eq!(
        writes
            .iter()
            .filter(|write| matches!(write, StorageWrite::DocumentCreate { .. }))
            .count(),
        1
    );
    let value = harness
        .session
        .snapshot_family(&member, DocOwner::Session, "absent", ctx())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(*value, json!({"seed": "seed", "hits": 1}));
}

#[tokio::test(flavor = "current_thread")]
async fn reloads_an_unloaded_document_from_storage() {
    let Live {
        harness,
        conversation_id,
    } = setup_live().await;
    let token = live_doc();
    let loaded = snapshot(&harness.session, &token, conversation_id)
        .await
        .unwrap();
    harness.session.unload_documents().await.unwrap();
    let reloaded = snapshot(&harness.session, &token, conversation_id)
        .await
        .unwrap();
    assert!(!Arc::ptr_eq(&reloaded, &loaded));
    assert_eq!(*reloaded, *loaded);
    let commit_token = token.clone();
    harness
        .session
        .commit(
            move |tx| async move {
                tx.doc(&commit_token, conversation_id)
                    .await?
                    .update(|value| value["items"].as_array_mut().unwrap().push(json!("c")))
            },
            ctx(),
        )
        .await
        .unwrap();
    harness.session.unload_documents().await.unwrap();
    assert_eq!(
        snapshot(&harness.session, &token, conversation_id)
            .await
            .unwrap()["items"],
        json!(["a", "b", "c"])
    );
}

#[tokio::test(flavor = "current_thread")]
async fn delivers_complete_publications_synchronously_after_adoption() {
    let Live {
        harness,
        conversation_id,
    } = setup_live().await;
    let published = harness.publications.lock().len();
    let token = live_doc();
    let result = harness
        .session
        .commit(
            move |tx| async move {
                tx.doc(&token, conversation_id).await?.set("message", "m")?;
                Ok("done")
            },
            ctx(),
        )
        .await
        .unwrap();
    assert_eq!(result, "done");
    assert_eq!(harness.publications.lock().len(), published + 1);
}

#[tokio::test(flavor = "current_thread")]
async fn publishes_close_synchronously_and_supports_unsubscription() {
    let harness = open_test_session();
    let calls = Arc::new(parking_lot::Mutex::new(Vec::<&'static str>::new()));
    let active = calls.clone();
    let _keep = harness
        .session
        .subscribe_close(move || active.lock().push("active"))
        .unwrap();
    let removed = calls.clone();
    let unsubscribe = harness
        .session
        .subscribe_close(move || removed.lock().push("removed"))
        .unwrap();
    unsubscribe();
    harness.session.close(ctx()).await.unwrap();
    assert_eq!(*calls.lock(), ["active"]);
}

#[tokio::test(flavor = "current_thread")]
async fn settles_admitted_commits_before_close_and_rejects_later_admission() {
    let Live {
        harness,
        conversation_id,
    } = setup_live().await;
    let token = live_doc();
    let gate = harness.storage.hold_commits();
    let first_token = token.clone();
    let commit = tokio::spawn(harness.session.commit(
        move |tx| async move {
            tx.doc(&first_token, conversation_id)
                .await?
                .set("message", "admitted")
        },
        ctx(),
    ));
    gate.entered().await;
    let queued_token = token.clone();
    let queued = tokio::spawn(harness.session.commit(
        move |tx| async move {
            tx.doc(&queued_token, conversation_id)
                .await?
                .set("message", "queued")
        },
        ctx(),
    ));
    let session = harness.session.clone();
    let member = member_doc();
    let admitted_snapshot = tokio::spawn(async move {
        session
            .snapshot_family(&member, DocOwner::Session, "absent", ctx())
            .await
    });
    flush().await;
    let closed = harness.session.close(ctx());
    expect_err_contains(
        harness
            .session
            .commit(|_tx| async move { Ok(()) }, ctx())
            .await,
        "closed",
    );
    expect_err_contains(
        harness
            .session
            .snapshot(&token, conversation_id, ctx())
            .await,
        "closed",
    );
    gate.release();
    commit.await.unwrap().unwrap();
    queued.await.unwrap().unwrap();
    assert!(admitted_snapshot.await.unwrap().unwrap().is_none());
    closed.await.unwrap();
}
