mod support;

use std::sync::Arc;

use pi_durable::documents::{define_doc, define_doc_family, DocOwner};
use pi_durable::session::DeliveryKind;
use pi_durable::types::*;
use serde_json::{json, Value};
use support::*;

fn obj(value: Value) -> JsonObject {
    match value {
        Value::Object(map) => map,
        other => panic!("not an object: {other}"),
    }
}

fn state_doc() -> pi_durable::documents::DocToken {
    define_doc("state.state", 1, DocumentSemantics::Session, || {
        obj(json!({"value": 0, "retained": {"label": "stable"}}))
    })
    .build()
    .unwrap()
}

fn family_doc() -> pi_durable::documents::DocToken {
    define_doc_family("state.family", 1, DocumentSemantics::Session, |seed| {
        obj(json!({"value": seed.as_str().map_or(0, str::len)}))
    })
    .build()
    .unwrap()
}

async fn create_state(token: &pi_durable::documents::DocToken) -> TestSession {
    let harness = open_test_session();
    let token = token.clone();
    harness
        .session
        .commit(
            move |tx| async move { tx.doc(&token, DocOwner::Session).await.map(|_| ()) },
            ctx(),
        )
        .await
        .unwrap();
    flush().await;
    harness
}

async fn set_value(
    session: &pi_durable::session::Session,
    token: &pi_durable::documents::DocToken,
    value: i64,
) {
    let token = token.clone();
    session
        .commit(
            move |tx| async move {
                tx.doc(&token, DocOwner::Session)
                    .await?
                    .set("value", value)?;
                Ok(())
            },
            ctx(),
        )
        .await
        .unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn never_creates_an_absent_document() {
    // "never creates an absent document"
    let harness = open_test_session();
    let commits = harness.storage.commit_count();
    let token = state_doc();
    assert!(harness
        .session
        .document_state(&token, DocOwner::Session, ctx())
        .await
        .unwrap()
        .is_none());
    assert!(harness
        .session
        .document_state_family(&family_doc(), DocOwner::Session, "missing", ctx())
        .await
        .unwrap()
        .is_none());
    assert_eq!(harness.storage.commit_count(), commits);
    assert_eq!(harness.storage.mints(), 0);
}

#[tokio::test(flavor = "current_thread")]
async fn returns_an_immediately_hydrated_read_only_state_with_contiguous_deliveries() {
    // "returns an immediately hydrated read-only state with contiguous Chord deliveries"
    let token = state_doc();
    let harness = create_state(&token).await;
    let session = &harness.session;
    let baseline = session
        .snapshot(&token, DocOwner::Session, ctx())
        .await
        .unwrap()
        .unwrap();
    let state = session
        .document_state(&token, DocOwner::Session, ctx())
        .await
        .unwrap()
        .unwrap();
    let deliveries = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let sink = deliveries.clone();
    let _unsubscribe = state.subscribe(move |value, _, delivery| {
        sink.lock().push((
            value.as_ref().map(|v| v["value"].clone()),
            delivery.sequence,
        ));
    });
    assert!(Arc::ptr_eq(&state.value().unwrap(), &baseline));

    set_value(session, &token, 1).await;
    set_value(session, &token, 2).await;
    flush().await;

    let seen = deliveries.lock().clone();
    assert_eq!(
        seen.iter().map(|(_, s)| *s).collect::<Vec<_>>(),
        vec![0, 1, 2]
    );
    assert_eq!(
        seen.iter()
            .map(|(v, _)| v.clone().unwrap())
            .collect::<Vec<_>>(),
        vec![json!(0), json!(1), json!(2)]
    );
    let latest = session
        .snapshot(&token, DocOwner::Session, ctx())
        .await
        .unwrap()
        .unwrap();
    assert!(Arc::ptr_eq(&state.value().unwrap(), &latest));
    state.dispose();
}

#[tokio::test(flavor = "current_thread")]
async fn creates_independent_disposable_states_for_one_incarnation() {
    // "creates independent disposable states for one incarnation"
    let token = state_doc();
    let harness = create_state(&token).await;
    let session = &harness.session;
    let first = session
        .document_state(&token, DocOwner::Session, ctx())
        .await
        .unwrap()
        .unwrap();
    let second = session
        .document_state(&token, DocOwner::Session, ctx())
        .await
        .unwrap()
        .unwrap();
    set_value(session, &token, 1).await;
    flush().await;
    assert_eq!(first.value().unwrap()["value"], json!(1));
    assert_eq!(second.value().unwrap()["value"], json!(1));

    first.dispose();
    set_value(session, &token, 2).await;
    flush().await;
    assert_eq!(first.value().unwrap()["value"], json!(1));
    assert_eq!(second.value().unwrap()["value"], json!(2));
    second.dispose();
}

#[tokio::test(flavor = "current_thread")]
async fn shares_exact_committed_value_references() {
    // "shares exact committed value references with Chord"
    let token = state_doc();
    let harness = create_state(&token).await;
    let session = &harness.session;
    let state = session
        .document_state(&token, DocOwner::Session, ctx())
        .await
        .unwrap()
        .unwrap();
    set_value(session, &token, 4).await;
    flush().await;
    let changes = document_changes(&harness.last_publication());
    let DocumentCommitChange::Document {
        value: published, ..
    } = &changes[0]
    else {
        panic!()
    };
    assert!(Arc::ptr_eq(
        &state.value().unwrap(),
        published.as_ref().unwrap()
    ));
    let snapshot = session
        .snapshot(&token, DocOwner::Session, ctx())
        .await
        .unwrap()
        .unwrap();
    assert!(Arc::ptr_eq(&state.value().unwrap(), &snapshot));
    state.dispose();
}

#[tokio::test(flavor = "current_thread")]
async fn captures_a_late_baseline_without_redelivering_a_covered_commit() {
    // "captures a late baseline without redelivering an already covered commit"
    let token = state_doc();
    let harness = create_state(&token).await;
    let session = &harness.session;
    set_value(session, &token, 1).await;
    let state = session
        .document_state(&token, DocOwner::Session, ctx())
        .await
        .unwrap()
        .unwrap();
    let deliveries = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let sink = deliveries.clone();
    let _unsubscribe = state.subscribe(move |_, _, delivery| sink.lock().push(delivery.sequence));
    flush().await;
    assert_eq!(state.value().unwrap()["value"], json!(1));
    assert_eq!(*deliveries.lock(), vec![0]);
    state.dispose();
}

#[tokio::test(flavor = "current_thread")]
async fn publishes_null_retirement_and_never_follows_a_replacement_incarnation() {
    // "publishes null retirement and never follows a replacement incarnation"
    let token = state_doc();
    let harness = create_state(&token).await;
    let session = &harness.session;
    let old_state = session
        .document_state(&token, DocOwner::Session, ctx())
        .await
        .unwrap()
        .unwrap();
    let t = token.clone();
    session
        .commit(
            move |tx| async move {
                tx.retire_doc(&t, DocOwner::Session).await?;
                tx.doc(&t, DocOwner::Session).await?.set("value", 10)?;
                Ok(())
            },
            ctx(),
        )
        .await
        .unwrap();
    flush().await;
    assert!(old_state.value().is_none());

    let replacement = session
        .document_state(&token, DocOwner::Session, ctx())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(replacement.value().unwrap()["value"], json!(10));
    set_value(session, &token, 11).await;
    flush().await;
    assert!(old_state.value().is_none());
    assert_eq!(replacement.value().unwrap()["value"], json!(11));
    old_state.dispose();
    replacement.dispose();
}

#[tokio::test(flavor = "current_thread")]
async fn cold_loads_a_definition_free_fork_copy() {
    // "cold-loads a definition-free fork copy"
    let copied = define_doc(
        "state.copied",
        1,
        DocumentSemantics::Conversation {
            history: HistoryPolicy::Latest,
            fork: ForkPolicy::Current,
        },
        || obj(json!({"value": 0})),
    )
    .build()
    .unwrap();
    let harness = open_test_session();
    let session = &harness.session;
    let parent_id = create_conversation(session).await;
    let t = copied.clone();
    let entry = session
        .commit(
            move |tx| async move {
                let created = tx.append_entry(parent_id, EntryDraft::new("point")).await?;
                tx.doc(&t, parent_id).await?.set("value", 7)?;
                Ok(created)
            },
            ctx(),
        )
        .await
        .unwrap();
    let child_id = session
        .commit(
            move |tx| async move {
                Ok(tx
                    .fork_conversation(parent_id, entry.id, ConversationOwnership::Ownerless)
                    .await?
                    .id)
            },
            ctx(),
        )
        .await
        .unwrap();
    let reads = harness.storage.document_reads();
    let state = session
        .document_state(&copied, child_id, ctx())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(*state.value().unwrap(), json!({"value": 7}));
    assert!(harness.storage.document_reads() > reads);
    state.dispose();
}

#[tokio::test(flavor = "current_thread")]
async fn hydrates_a_migrated_tracker_without_writing_and_skips_an_equal_version_base_update() {
    // "hydrates a migrated tracker without writing and skips an equal version-base update"
    let old = define_doc("state.migration", 1, DocumentSemantics::Session, || {
        obj(json!({"value": 3}))
    })
    .build()
    .unwrap();
    let current = define_doc("state.migration", 2, DocumentSemantics::Session, || {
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
    let state = session
        .document_state(&current, DocOwner::Session, ctx())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        *state.value().unwrap(),
        json!({"value": 3, "migrated": true})
    );
    assert_eq!(harness.storage.commit_count(), commits);
    let baseline = state.value().unwrap();

    let c = current.clone();
    session
        .commit(
            move |tx| async move { tx.doc(&c, DocOwner::Session).await.map(|_| ()) },
            ctx(),
        )
        .await
        .unwrap();
    flush().await;
    assert_eq!(harness.storage.commit_count(), commits + 1);
    assert!(Arc::ptr_eq(&state.value().unwrap(), &baseline));
    set_value(session, &current, 4).await;
    flush().await;
    assert_eq!(
        *state.value().unwrap(),
        json!({"value": 4, "migrated": true})
    );
    state.dispose();
}

#[tokio::test(flavor = "current_thread")]
async fn continues_from_exact_committed_values_after_the_tracker_cache_unloads() {
    // "continues from exact committed values after the tracker cache unloads"
    let token = state_doc();
    let harness = create_state(&token).await;
    let session = &harness.session;
    let state = session
        .document_state(&token, DocOwner::Session, ctx())
        .await
        .unwrap()
        .unwrap();
    let baseline = state.value().unwrap();
    let reads = harness.storage.document_reads();
    session.unload_documents().await.unwrap();
    let reloaded = session
        .snapshot(&token, DocOwner::Session, ctx())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(*reloaded, *baseline);
    assert!(!Arc::ptr_eq(&reloaded, &baseline));
    assert!(harness.storage.document_reads() > reads);
    set_value(session, &token, 6).await;
    flush().await;
    assert_eq!(state.value().unwrap()["value"], json!(6));
    state.dispose();
}

#[tokio::test(flavor = "current_thread")]
async fn exposes_trusted_shared_immutable_values() {
    // "exposes trusted shared immutable values without freezing" (freezing is JS-only; identity is checked)
    let token = state_doc();
    let harness = create_state(&token).await;
    let snapshot = harness
        .session
        .snapshot(&token, DocOwner::Session, ctx())
        .await
        .unwrap()
        .unwrap();
    let state = harness
        .session
        .document_state(&token, DocOwner::Session, ctx())
        .await
        .unwrap()
        .unwrap();
    assert!(Arc::ptr_eq(&state.value().unwrap(), &snapshot));
    state.dispose();
    let _ = DeliveryKind::Hydrate;
}
