//! Port of `test/session-forks.test.ts`. Differences: the "rolls every copied base back" case cannot make
//! `checkpoint_when` fail (the Rust predicate returns a bool), so it fails the callback with a fallible
//! `initial` instead (pre-admission failure after the fork was staged).
mod support;

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use pi_durable::documents::{define_doc, define_doc_family, DocOwner, DocToken};
use pi_durable::session::Session;
use pi_durable::types::*;
use pi_durable::Error;
use serde_json::{json, Value};
use support::*;

fn conv(
    kind: &str,
    version: u32,
    history: HistoryPolicy,
    fork: ForkPolicy,
    initial: &'static str,
) -> DocToken {
    define_doc(
        kind,
        version,
        DocumentSemantics::Conversation { history, fork },
        move || obj(json!({"value": initial})),
    )
    .build()
    .unwrap()
}

fn as_of(kind: &str, initial: &'static str) -> DocToken {
    conv(
        kind,
        1,
        HistoryPolicy::Rewindable,
        ForkPolicy::AsOf,
        initial,
    )
}

fn current(kind: &str, initial: &'static str) -> DocToken {
    conv(kind, 1, HistoryPolicy::Latest, ForkPolicy::Current, initial)
}

fn family(kind: &str, history: HistoryPolicy, fork: ForkPolicy) -> DocToken {
    define_doc_family(
        kind,
        1,
        DocumentSemantics::Conversation { history, fork },
        |seed| obj(json!({"value": seed.clone()})),
    )
    .build()
    .unwrap()
}

fn copies(writes: &[StorageWrite]) -> Vec<(DocumentCreate, DocumentCopySource)> {
    writes
        .iter()
        .filter_map(|write| match write {
            StorageWrite::DocumentCopy { record, source } => Some((record.clone(), *source)),
            _ => None,
        })
        .collect()
}

fn count(writes: &[StorageWrite], pick: fn(&StorageWrite) -> bool) -> usize {
    writes.iter().filter(|write| pick(write)).count()
}

async fn set(session: &Session, token: &DocToken, owner: impl Into<DocOwner>, value: &'static str) {
    let (token, owner) = (token.clone(), owner.into());
    session
        .commit(
            move |tx| async move { tx.doc(&token, owner).await?.set("value", value) },
            ctx(),
        )
        .await
        .unwrap();
}

async fn append(session: &Session, conversation_id: ConversationId, kind: &'static str) -> EntryId {
    session
        .commit(
            move |tx| async move {
                Ok(tx
                    .append_entry(conversation_id, EntryDraft::new(kind))
                    .await?
                    .id)
            },
            ctx(),
        )
        .await
        .unwrap()
}

async fn fork(session: &Session, parent: ConversationId, at: EntryId) -> ConversationId {
    session
        .commit(
            move |tx| async move {
                Ok(tx
                    .fork_conversation(parent, at, ConversationOwnership::Ownerless)
                    .await?
                    .id)
            },
            ctx(),
        )
        .await
        .unwrap()
}

async fn snap(session: &Session, token: &DocToken, owner: impl Into<DocOwner>) -> Option<Value> {
    session
        .snapshot(token, owner, ctx())
        .await
        .unwrap()
        .map(|value| (*value).clone())
}

async fn snap_family(
    session: &Session,
    token: &DocToken,
    owner: ConversationId,
    key: &str,
) -> Option<Value> {
    session
        .snapshot_family(token, owner, key, ctx())
        .await
        .unwrap()
        .map(|value| (*value).clone())
}

async fn find(
    harness: &TestSession,
    token: &DocToken,
    conversation_id: ConversationId,
) -> Option<DocumentRecord> {
    let address = DocumentAddress {
        kind: token.definition.kind.clone(),
        scope: DocumentScope::Conversation { conversation_id },
        key: None,
    };
    harness
        .storage
        .find_document(&address, DocumentPoint::Current, ctx())
        .await
        .unwrap()
}

#[tokio::test(flavor = "current_thread")]
async fn copies_as_of_and_current_singleton_and_family_bases_while_leaving_initial_documents_absent(
) {
    let as_of_doc = as_of("fork.policies.as-of", "as-initial");
    let current_doc = current("fork.policies.current", "current-initial");
    let initial_doc = conv(
        "fork.policies.initial",
        1,
        HistoryPolicy::Latest,
        ForkPolicy::Initial,
        "fresh",
    );
    let as_of_family = family(
        "fork.policies.as-of-family",
        HistoryPolicy::Rewindable,
        ForkPolicy::AsOf,
    );
    let current_family = family(
        "fork.policies.current-family",
        HistoryPolicy::Latest,
        ForkPolicy::Current,
    );
    let harness = open_test_session();
    let session = &harness.session;
    let parent_id = create_conversation(session).await;
    let tokens = (
        as_of_doc.clone(),
        current_doc.clone(),
        initial_doc.clone(),
        as_of_family.clone(),
        current_family.clone(),
    );
    let fork_at = session
        .commit(
            move |tx| async move {
                let (a, c, i, af, cf) = tokens;
                let fork_at = tx
                    .append_entry(parent_id, EntryDraft::new("fork-point"))
                    .await?
                    .id;
                tx.doc(&a, parent_id).await?.set("value", "as-at-fork")?;
                tx.doc(&c, parent_id)
                    .await?
                    .set("value", "current-at-fork")?;
                tx.doc(&i, parent_id).await?.set("value", "parent-only")?;
                tx.doc_family(&af, parent_id, "a", json!("unused"))
                    .await?
                    .set("value", "family-as-a")?;
                tx.doc_family(&af, parent_id, "b", json!("unused"))
                    .await?
                    .set("value", "family-as-b")?;
                tx.doc_family(&cf, parent_id, "a", json!("unused"))
                    .await?
                    .set("value", "family-current-a")?;
                Ok(fork_at)
            },
            ctx(),
        )
        .await
        .unwrap();
    let tokens = (
        as_of_doc.clone(),
        current_doc.clone(),
        as_of_family.clone(),
        current_family.clone(),
    );
    session
        .commit(
            move |tx| async move {
                let (a, c, af, cf) = tokens;
                tx.doc(&a, parent_id).await?.set("value", "as-after-fork")?;
                tx.doc(&c, parent_id)
                    .await?
                    .set("value", "current-when-copied")?;
                tx.doc_family(&af, parent_id, "a", json!("unused"))
                    .await?
                    .set("value", "family-as-after")?;
                tx.doc_family(&cf, parent_id, "a", json!("unused"))
                    .await?
                    .set("value", "family-current-when-copied")?;
                Ok(())
            },
            ctx(),
        )
        .await
        .unwrap();
    flush().await;
    let reads = harness.storage.document_reads();

    let child = fork(session, parent_id, fork_at).await;
    flush().await;
    assert_eq!(harness.storage.document_reads(), reads);

    assert_eq!(
        snap(session, &as_of_doc, child).await,
        Some(json!({"value": "as-at-fork"}))
    );
    assert_eq!(
        snap(session, &current_doc, child).await,
        Some(json!({"value": "current-when-copied"}))
    );
    assert_eq!(snap(session, &initial_doc, child).await, None);
    assert_eq!(
        snap_family(session, &as_of_family, child, "a").await,
        Some(json!({"value": "family-as-a"}))
    );
    assert_eq!(
        snap_family(session, &as_of_family, child, "b").await,
        Some(json!({"value": "family-as-b"}))
    );
    assert_eq!(
        snap_family(session, &current_family, child, "a").await,
        Some(json!({"value": "family-current-when-copied"}))
    );

    let admitted = harness.storage.last_commit();
    let written = copies(&admitted);
    assert_eq!(written.len(), 5);
    assert!(written.iter().all(|(record, _)| record.scope
        == DocumentScope::Conversation {
            conversation_id: child
        }));
    let publication = harness.last_publication();
    let copied = document_copy_changes(&publication);
    assert_eq!(copied.len(), 5);
    for change in copied {
        let DocumentCommitChange::Copy {
            record,
            conversation_id,
            source,
        } = change
        else {
            panic!()
        };
        assert_eq!(record.created_at, publication.seq);
        assert_eq!(conversation_id, child);
        let (_, write_source) = written
            .iter()
            .find(|(candidate, _)| candidate.id == record.id)
            .unwrap();
        assert_eq!(source, *write_source);
    }

    let parent_record = find(&harness, &as_of_doc, parent_id).await.unwrap();
    let child_record = find(&harness, &as_of_doc, child).await.unwrap();
    assert_ne!(child_record.id, parent_record.id);

    set(session, &as_of_doc, child, "child-independent").await;
    assert_eq!(
        snap(session, &as_of_doc, parent_id).await,
        Some(json!({"value": "as-after-fork"}))
    );
    assert_eq!(
        snap(session, &as_of_doc, child).await,
        Some(json!({"value": "child-independent"}))
    );
    set(session, &initial_doc, child, "child-created").await;
    assert_eq!(
        snap(session, &initial_doc, child).await,
        Some(json!({"value": "child-created"}))
    );
}

#[tokio::test(flavor = "current_thread")]
async fn uses_final_document_state_from_the_fork_entry_commit_while_excluding_later_same_commit_entries(
) {
    let doc = as_of("fork.same-commit", "initial");
    let harness = open_test_session();
    let session = &harness.session;
    let parent_id = create_conversation(session).await;
    let token = doc.clone();
    let (fork_at, excluded) = session
        .commit(
            move |tx| async move {
                let fork_at = tx
                    .append_entry(parent_id, EntryDraft::new("included"))
                    .await?
                    .id;
                tx.doc(&token, parent_id)
                    .await?
                    .set("value", "final-state-of-commit")?;
                let excluded = tx
                    .append_entry(parent_id, EntryDraft::new("excluded"))
                    .await?
                    .id;
                Ok((fork_at, excluded))
            },
            ctx(),
        )
        .await
        .unwrap();
    let child = fork(session, parent_id, fork_at).await;
    assert_eq!(
        snap(session, &doc, child).await,
        Some(json!({"value": "final-state-of-commit"}))
    );
    let visible = session
        .commit(
            move |tx| async move { tx.scan_entries(&EntryQuery::new(child), 10, None).await },
            ctx(),
        )
        .await
        .unwrap();
    let ids: Vec<EntryId> = visible.items.iter().map(|entry| entry.id).collect();
    assert!(ids.contains(&fork_at));
    assert!(!ids.contains(&excluded));
}

#[tokio::test(flavor = "current_thread")]
async fn selects_the_entry_owning_ancestor_for_as_of_copies_and_the_immediate_parent_for_current_copies(
) {
    let as_of_doc = as_of("fork.ancestry.as-of", "initial");
    let current_doc = current("fork.ancestry.current", "initial");
    let harness = open_test_session();
    let session = &harness.session;
    let root_id = create_conversation(session).await;
    let (a, c) = (as_of_doc.clone(), current_doc.clone());
    let inherited = session
        .commit(
            move |tx| async move {
                let inherited = tx.append_entry(root_id, EntryDraft::new("root")).await?.id;
                tx.doc(&a, root_id).await?.set("value", "root-at-entry")?;
                tx.doc(&c, root_id).await?.set("value", "root-current")?;
                Ok(inherited)
            },
            ctx(),
        )
        .await
        .unwrap();
    let parent = fork(session, root_id, inherited).await;
    let (a, c) = (as_of_doc.clone(), current_doc.clone());
    let parent_entry = session
        .commit(
            move |tx| async move {
                let entry = tx.append_entry(parent, EntryDraft::new("parent")).await?.id;
                tx.doc(&a, parent)
                    .await?
                    .set("value", "parent-at-own-entry")?;
                tx.doc(&c, parent).await?.set("value", "parent-current")?;
                Ok(entry)
            },
            ctx(),
        )
        .await
        .unwrap();

    let inherited_fork = fork(session, parent, inherited).await;
    assert_eq!(
        snap(session, &as_of_doc, inherited_fork).await,
        Some(json!({"value": "root-at-entry"}))
    );
    assert_eq!(
        snap(session, &current_doc, inherited_fork).await,
        Some(json!({"value": "parent-current"}))
    );

    let own_entry_fork = fork(session, parent, parent_entry).await;
    assert_eq!(
        snap(session, &as_of_doc, own_entry_fork).await,
        Some(json!({"value": "parent-at-own-entry"}))
    );
    assert_eq!(
        snap(session, &current_doc, own_entry_fork).await,
        Some(json!({"value": "parent-current"}))
    );
}

#[tokio::test(flavor = "current_thread")]
async fn copies_the_stored_value_and_version_without_consulting_migration_definitions_or_migrated_caches(
) {
    let v1 = define_doc(
        "fork.stored-version",
        1,
        DocumentSemantics::Conversation {
            history: HistoryPolicy::Rewindable,
            fork: ForkPolicy::AsOf,
        },
        || obj(json!({"count": 1})),
    )
    .build()
    .unwrap();
    let migrations = Arc::new(AtomicUsize::new(0));
    let counter = migrations.clone();
    let v3 = define_doc(
        "fork.stored-version",
        3,
        DocumentSemantics::Conversation {
            history: HistoryPolicy::Rewindable,
            fork: ForkPolicy::AsOf,
        },
        || obj(json!({"count": 0, "migrated": false})),
    )
    .migrate(move |value, from_version| {
        assert_eq!(from_version, 1);
        counter.fetch_add(1, Ordering::SeqCst);
        Ok(obj(
            json!({"count": value["count"].clone(), "migrated": true}),
        ))
    })
    .build()
    .unwrap();
    let harness = open_test_session();
    let session = &harness.session;
    let parent_id = create_conversation(session).await;
    let token = v1.clone();
    let fork_at = session
        .commit(
            move |tx| async move {
                let at = tx
                    .append_entry(parent_id, EntryDraft::new("point"))
                    .await?
                    .id;
                tx.doc(&token, parent_id).await?;
                Ok(at)
            },
            ctx(),
        )
        .await
        .unwrap();
    session.unload_documents().await.unwrap();
    assert_eq!(
        snap(session, &v3, parent_id).await,
        Some(json!({"count": 1, "migrated": true}))
    );
    assert_eq!(migrations.load(Ordering::SeqCst), 1);

    let child = fork(session, parent_id, fork_at).await;
    assert_eq!(migrations.load(Ordering::SeqCst), 1);
    let child_record = find(&harness, &v1, child).await.unwrap();
    let stored = harness
        .storage
        .document(child_record.id, DocumentPoint::Current, ctx())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.version, 1);
    assert_eq!(stored.value, obj(json!({"count": 1})));
    assert_eq!(
        snap(session, &v3, child).await,
        Some(json!({"count": 1, "migrated": true}))
    );
    assert_eq!(migrations.load(Ordering::SeqCst), 2);
}

#[tokio::test(flavor = "current_thread")]
async fn coalesces_a_typed_migration_and_override_into_the_copied_creation_base() {
    let semantics = DocumentSemantics::Conversation {
        history: HistoryPolicy::Rewindable,
        fork: ForkPolicy::AsOf,
    };
    let v1 = define_doc("fork.override", 1, semantics, || obj(json!({"count": 2})))
        .build()
        .unwrap();
    let checkpoints = Arc::new(AtomicUsize::new(0));
    let counter = checkpoints.clone();
    let v2 = define_doc("fork.override", 2, semantics, || {
        obj(json!({"count": 0, "migrated": false}))
    })
    .migrate(|value, _| {
        Ok(obj(
            json!({"count": value["count"].clone(), "migrated": true}),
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
    let parent_id = create_conversation(session).await;
    let token = v1.clone();
    let fork_at = session
        .commit(
            move |tx| async move {
                let at = tx
                    .append_entry(parent_id, EntryDraft::new("point"))
                    .await?
                    .id;
                tx.doc(&token, parent_id).await?;
                Ok(at)
            },
            ctx(),
        )
        .await
        .unwrap();

    let reads = harness.storage.document_reads();
    let token = v2.clone();
    let child = session
        .commit(
            move |tx| async move {
                let created = tx
                    .fork_conversation(parent_id, fork_at, ConversationOwnership::Ownerless)
                    .await?;
                tx.doc(&token, created.id).await?.set("count", 9)?;
                Ok(created.id)
            },
            ctx(),
        )
        .await
        .unwrap();
    flush().await;
    assert_eq!(harness.storage.document_reads(), reads + 1);
    let creates: Vec<_> = harness
        .storage
        .last_commit()
        .into_iter()
        .filter_map(|write| match write {
            StorageWrite::DocumentCreate { content, .. } => Some(content),
            _ => None,
        })
        .collect();
    assert_eq!(creates.len(), 1);
    match &creates[0] {
        DocumentContent::Base { version, value } => {
            assert_eq!(*version, 2);
            assert_eq!(
                Value::Object(value.clone()),
                json!({"count": 9, "migrated": true})
            );
        }
        other => panic!("expected base, got {other:?}"),
    }
    assert_eq!(checkpoints.load(Ordering::SeqCst), 0);
    let changes = document_changes(&harness.last_publication());
    assert_eq!(changes.len(), 1);
    assert!(matches!(
        &changes[0],
        DocumentCommitChange::Document {
            version: Some(2),
            ..
        }
    ));
    assert_eq!(
        snap(session, &v2, child).await,
        Some(json!({"count": 9, "migrated": true}))
    );
    let parent_record = find(&harness, &v1, parent_id).await.unwrap();
    let stored = harness
        .storage
        .document(parent_record.id, DocumentPoint::Current, ctx())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.version, 1);
}

#[tokio::test(flavor = "current_thread")]
async fn copies_the_incarnation_alive_at_the_fork_point_across_retirement_and_recreation() {
    let doc = as_of("fork.incarnations", "initial");
    let harness = open_test_session();
    let session = &harness.session;
    let parent_id = create_conversation(session).await;
    let token = doc.clone();
    let old_at = session
        .commit(
            move |tx| async move {
                let at = tx.append_entry(parent_id, EntryDraft::new("old")).await?.id;
                tx.doc(&token, parent_id).await?.set("value", "old")?;
                Ok(at)
            },
            ctx(),
        )
        .await
        .unwrap();
    let token = doc.clone();
    let retired_at = session
        .commit(
            move |tx| async move {
                let at = tx
                    .append_entry(parent_id, EntryDraft::new("retired"))
                    .await?
                    .id;
                tx.retire_doc(&token, parent_id).await?;
                Ok(at)
            },
            ctx(),
        )
        .await
        .unwrap();
    let token = doc.clone();
    let new_at = session
        .commit(
            move |tx| async move {
                let at = tx.append_entry(parent_id, EntryDraft::new("new")).await?.id;
                tx.doc(&token, parent_id).await?.set("value", "new")?;
                Ok(at)
            },
            ctx(),
        )
        .await
        .unwrap();

    let old_child = fork(session, parent_id, old_at).await;
    let empty_child = fork(session, parent_id, retired_at).await;
    let new_child = fork(session, parent_id, new_at).await;
    assert_eq!(
        snap(session, &doc, old_child).await,
        Some(json!({"value": "old"}))
    );
    assert_eq!(snap(session, &doc, empty_child).await, None);
    assert_eq!(
        snap(session, &doc, new_child).await,
        Some(json!({"value": "new"}))
    );
}

#[tokio::test(flavor = "current_thread")]
async fn rejects_invisible_fork_points_before_admission_and_remains_usable() {
    let harness = open_test_session();
    let session = &harness.session;
    let root_id = create_conversation(session).await;
    let (visible, hidden) = session
        .commit(
            move |tx| async move {
                let visible = tx
                    .append_entry(root_id, EntryDraft::new("visible"))
                    .await?
                    .id;
                let hidden = tx
                    .append_entry(root_id, EntryDraft::new("hidden"))
                    .await?
                    .id;
                Ok((visible, hidden))
            },
            ctx(),
        )
        .await
        .unwrap();
    let parent = fork(session, root_id, visible).await;
    flush().await;
    let commits = harness.storage.commit_count();
    let published = harness.publications.lock().len();
    let result = session
        .commit(
            move |tx| async move {
                tx.fork_conversation(parent, hidden, ConversationOwnership::Ownerless)
                    .await
                    .map(|_| ())
            },
            ctx(),
        )
        .await;
    expect_err_contains(result, &format!("Entry {hidden} is not visible"));
    flush().await;
    assert_eq!(harness.storage.commit_count(), commits);
    assert_eq!(harness.publications.lock().len(), published);
    let independent = create_conversation(session).await;
    assert!(harness
        .storage
        .conversation(independent, ctx())
        .await
        .unwrap()
        .is_some());
}

#[tokio::test(flavor = "current_thread")]
async fn rejects_duplicate_as_of_and_current_selections_for_one_child_address_before_admission() {
    let as_of_doc = as_of("fork.duplicate-policy", "as-of");
    let current_doc = current("fork.duplicate-policy", "current");
    let harness = open_test_session();
    let session = &harness.session;
    let parent_id = create_conversation(session).await;
    let token = as_of_doc.clone();
    let old_at = session
        .commit(
            move |tx| async move {
                let at = tx.append_entry(parent_id, EntryDraft::new("old")).await?.id;
                tx.doc(&token, parent_id).await?;
                Ok(at)
            },
            ctx(),
        )
        .await
        .unwrap();
    let token = as_of_doc.clone();
    session
        .commit(
            move |tx| async move { tx.retire_doc(&token, parent_id).await },
            ctx(),
        )
        .await
        .unwrap();
    let token = current_doc.clone();
    session
        .commit(
            move |tx| async move { tx.doc(&token, parent_id).await.map(|_| ()) },
            ctx(),
        )
        .await
        .unwrap();
    let commits = harness.storage.commit_count();
    let result = session
        .commit(
            move |tx| async move {
                tx.fork_conversation(parent_id, old_at, ConversationOwnership::Ownerless)
                    .await
                    .map(|_| ())
            },
            ctx(),
        )
        .await;
    expect_err_contains(result, "Fork selects multiple source documents");
    assert_eq!(harness.storage.commit_count(), commits);
    let independent = create_conversation(session).await;
    assert!(harness
        .storage
        .conversation(independent, ctx())
        .await
        .unwrap()
        .is_some());
}

#[tokio::test(flavor = "current_thread")]
async fn rejects_current_and_as_of_source_writes_in_the_fork_transaction() {
    let current_doc = current("fork.same-transaction-current", "committed");
    let as_of_doc = as_of("fork.same-transaction-as-of", "committed");
    let harness = open_test_session();
    let session = &harness.session;
    let parent_id = create_conversation(session).await;
    let (c, a) = (current_doc.clone(), as_of_doc.clone());
    let fork_at = session
        .commit(
            move |tx| async move {
                let at = tx
                    .append_entry(parent_id, EntryDraft::new("point"))
                    .await?
                    .id;
                tx.doc(&c, parent_id).await?;
                tx.doc(&a, parent_id).await?;
                Ok(at)
            },
            ctx(),
        )
        .await
        .unwrap();
    let commits = harness.storage.commit_count();
    let token = current_doc.clone();
    let result = session
        .commit(
            move |tx| async move {
                tx.doc(&token, parent_id)
                    .await?
                    .set("value", "before-fork")?;
                tx.fork_conversation(parent_id, fork_at, ConversationOwnership::Ownerless)
                    .await
                    .map(|_| ())
            },
            ctx(),
        )
        .await;
    expect_err_contains(result, "Cannot change fork source document");
    let token = current_doc.clone();
    let result = session
        .commit(
            move |tx| async move {
                tx.fork_conversation(parent_id, fork_at, ConversationOwnership::Ownerless)
                    .await?;
                tx.doc(&token, parent_id).await?.set("value", "after-fork")
            },
            ctx(),
        )
        .await;
    expect_err_contains(result, "Cannot change fork source document");
    let token = as_of_doc.clone();
    let result = session
        .commit(
            move |tx| async move {
                tx.doc(&token, parent_id)
                    .await?
                    .set("value", "as-of-write")?;
                tx.fork_conversation(parent_id, fork_at, ConversationOwnership::Ownerless)
                    .await
                    .map(|_| ())
            },
            ctx(),
        )
        .await;
    expect_err_contains(result, "Cannot change fork source document");
    assert_eq!(harness.storage.commit_count(), commits);
    assert_eq!(
        snap(session, &current_doc, parent_id).await,
        Some(json!({"value": "committed"}))
    );
    let child = fork(session, parent_id, fork_at).await;
    assert_eq!(
        snap(session, &current_doc, child).await,
        Some(json!({"value": "committed"}))
    );
}

#[tokio::test(flavor = "current_thread")]
async fn rolls_every_copied_base_back_when_later_pre_admission_assembly_fails() {
    let copied = as_of("fork.rollback.copied", "copied");
    let fail = Arc::new(AtomicBool::new(true));
    let flag = fail.clone();
    let failure = define_doc(
        "fork.rollback.failure",
        1,
        DocumentSemantics::Session,
        || obj(json!({"count": 0})),
    )
    .try_initial(move |_| {
        if flag.load(Ordering::SeqCst) {
            Err(Error::msg("initial failed"))
        } else {
            Ok(obj(json!({"count": 0})))
        }
    })
    .build()
    .unwrap();
    let harness = open_test_session();
    let session = &harness.session;
    let parent_id = create_conversation(session).await;
    let token = copied.clone();
    let fork_at = session
        .commit(
            move |tx| async move {
                let at = tx
                    .append_entry(parent_id, EntryDraft::new("point"))
                    .await?
                    .id;
                tx.doc(&token, parent_id).await?;
                Ok(at)
            },
            ctx(),
        )
        .await
        .unwrap();
    flush().await;
    let commits = harness.storage.commit_count();
    let published = harness.publications.lock().len();
    let child_id = Arc::new(parking_lot::Mutex::new(None));
    let sink = child_id.clone();
    let token = failure.clone();
    let result = session
        .commit(
            move |tx| async move {
                *sink.lock() = Some(
                    tx.fork_conversation(parent_id, fork_at, ConversationOwnership::Ownerless)
                        .await?
                        .id,
                );
                tx.doc(&token, DocOwner::Session).await?.set("count", 1)
            },
            ctx(),
        )
        .await;
    expect_err_contains(result, "initial failed");
    flush().await;
    assert_eq!(harness.storage.commit_count(), commits);
    assert_eq!(harness.publications.lock().len(), published);
    let child_id = child_id.lock().expect("fork ran");
    assert!(harness
        .storage
        .conversation(child_id, ctx())
        .await
        .unwrap()
        .is_none());
    fail.store(false, Ordering::SeqCst);
    let token = failure.clone();
    session
        .commit(
            move |tx| async move { tx.doc(&token, DocOwner::Session).await?.set("count", 2) },
            ctx(),
        )
        .await
        .unwrap();
    assert_eq!(
        snap(session, &failure, DocOwner::Session).await,
        Some(json!({"count": 2}))
    );
    assert_eq!(
        snap(session, &copied, parent_id).await,
        Some(json!({"value": "copied"}))
    );
}

#[tokio::test(flavor = "current_thread")]
async fn fails_the_session_on_a_rejected_fork_commit_which_leaves_no_effect() {
    let doc = as_of("fork.storage-rejected", "source");
    let harness = open_test_session();
    let session = &harness.session;
    let parent_id = create_conversation(session).await;
    let token = doc.clone();
    let fork_at = session
        .commit(
            move |tx| async move {
                let at = tx
                    .append_entry(parent_id, EntryDraft::new("point"))
                    .await?
                    .id;
                tx.doc(&token, parent_id).await?;
                Ok(at)
            },
            ctx(),
        )
        .await
        .unwrap();
    let rejected = Arc::new(parking_lot::Mutex::new(None));
    let sink = rejected.clone();
    harness
        .storage
        .fail_next_commit(Error::msg("copy rejected"));
    let result = session
        .commit(
            move |tx| async move {
                *sink.lock() = Some(
                    tx.fork_conversation(parent_id, fork_at, ConversationOwnership::Ownerless)
                        .await?
                        .id,
                );
                Ok(())
            },
            ctx(),
        )
        .await;
    expect_err_contains(result, "copy rejected");
    let error = session
        .commit(
            |tx| async move {
                tx.create_conversation(ConversationOwnership::Ownerless)
                    .await
                    .map(|_| ())
            },
            ctx(),
        )
        .await
        .unwrap_err();
    assert!(error.is_session_failed(), "{error}");
    assert_eq!(
        error.cause().map(|cause| cause.to_string()).as_deref(),
        Some("copy rejected")
    );
    // The failed Session closed its Storage; reopened, it holds nothing of the batch.
    match session.closed().await {
        SessionEnd::Failed(error) => assert_eq!(error.to_string(), "copy rejected"),
        SessionEnd::Closed => panic!("expected failed"),
    }
    harness.storage.reopen();
    let rejected_id = rejected.lock().expect("fork ran");
    assert!(harness
        .storage
        .conversation(rejected_id, ctx())
        .await
        .unwrap()
        .is_none());
}

#[tokio::test(flavor = "current_thread")]
async fn retires_a_copied_document_and_can_recreate_the_address_in_the_fork_transaction() {
    let doc = as_of("fork.retire-recreate", "fresh");
    let harness = open_test_session();
    let session = &harness.session;
    let parent_id = create_conversation(session).await;
    let token = doc.clone();
    let fork_at = session
        .commit(
            move |tx| async move {
                let at = tx
                    .append_entry(parent_id, EntryDraft::new("point"))
                    .await?
                    .id;
                tx.doc(&token, parent_id).await?.set("value", "copied")?;
                Ok(at)
            },
            ctx(),
        )
        .await
        .unwrap();
    let token = doc.clone();
    let child = session
        .commit(
            move |tx| async move {
                let created = tx
                    .fork_conversation(parent_id, fork_at, ConversationOwnership::Ownerless)
                    .await?;
                tx.retire_doc(&token, created.id).await?;
                tx.doc(&token, created.id)
                    .await?
                    .set("value", "replacement")?;
                Ok(created.id)
            },
            ctx(),
        )
        .await
        .unwrap();
    let writes = harness.storage.last_commit();
    assert_eq!(
        count(&writes, |w| matches!(w, StorageWrite::DocumentCopy { .. })),
        1
    );
    assert_eq!(
        count(&writes, |w| matches!(
            w,
            StorageWrite::DocumentCreate { .. }
        )),
        1
    );
    assert_eq!(
        count(&writes, |w| matches!(
            w,
            StorageWrite::DocumentRetire { .. }
        )),
        1
    );
    assert_eq!(
        snap(session, &doc, child).await,
        Some(json!({"value": "replacement"}))
    );
}

#[tokio::test(flavor = "current_thread")]
async fn copies_only_conversation_documents_leaving_session_and_task_documents_in_their_original_scopes(
) {
    let copied = current("fork.scope.conversation", "conversation");
    let session_only = define_doc("fork.scope.session", 1, DocumentSemantics::Session, || {
        obj(json!({"value": "session"}))
    })
    .build()
    .unwrap();
    let task_only = define_doc("fork.scope.task", 1, DocumentSemantics::Task, || {
        obj(json!({"value": "task"}))
    })
    .build()
    .unwrap();
    let work = TestTask {
        name: "fork.scope.work",
        version: 1,
        initial: json!({"phase": "start"}),
    };
    let harness = open_test_session();
    let session = &harness.session;
    let parent_id = create_conversation(session).await;
    let (c, s, t) = (copied.clone(), session_only.clone(), task_only.clone());
    let (fork_at, task_id) = session
        .commit(
            move |tx| async move {
                let at = tx
                    .append_entry(parent_id, EntryDraft::new("point"))
                    .await?
                    .id;
                let options = TaskOptions {
                    conversation_id: Some(parent_id),
                    ..TaskOptions::new(TaskOwnership::Conversation)
                };
                let task_id = tx.create_task(&work, Value::Null, options).await?;
                tx.doc(&c, parent_id).await?;
                tx.doc(&s, DocOwner::Session).await?;
                tx.doc(&t, task_id).await?;
                Ok((at, task_id))
            },
            ctx(),
        )
        .await
        .unwrap();
    let child = fork(session, parent_id, fork_at).await;
    flush().await;
    let written = copies(&harness.storage.last_commit());
    assert_eq!(
        written
            .iter()
            .map(|(record, _)| record.kind.clone())
            .collect::<Vec<_>>(),
        vec![copied.definition.kind.clone()]
    );
    let changes = document_copy_changes(&harness.last_publication());
    let kinds: Vec<String> = changes
        .iter()
        .map(|change| match change {
            DocumentCommitChange::Copy { record, .. } => record.kind.clone(),
            other => panic!("unexpected {other:?}"),
        })
        .collect();
    assert_eq!(kinds, vec![copied.definition.kind.clone()]);
    assert_eq!(
        snap(session, &copied, child).await,
        Some(json!({"value": "conversation"}))
    );
    assert_eq!(
        snap(session, &session_only, DocOwner::Session).await,
        Some(json!({"value": "session"}))
    );
    assert_eq!(
        snap(session, &task_only, task_id).await,
        Some(json!({"value": "task"}))
    );
}

#[tokio::test(flavor = "current_thread")]
async fn copies_every_family_member_across_storage_scan_pages() {
    let fam = family(
        "fork.pagination",
        HistoryPolicy::Latest,
        ForkPolicy::Current,
    );
    let harness = open_test_session();
    let session = &harness.session;
    let parent_id = create_conversation(session).await;
    let fork_at = append(session, parent_id, "point").await;
    let token = fam.clone();
    session
        .commit(
            move |tx| async move {
                for index in 0..260 {
                    tx.doc_family(&token, parent_id, &format!("member-{index}"), json!(index))
                        .await?;
                }
                Ok(())
            },
            ctx(),
        )
        .await
        .unwrap();
    let child = fork(session, parent_id, fork_at).await;
    assert_eq!(copies(&harness.storage.last_commit()).len(), 260);
    assert_eq!(
        snap_family(session, &fam, child, "member-0").await,
        Some(json!({"value": 0}))
    );
    assert_eq!(
        snap_family(session, &fam, child, "member-259").await,
        Some(json!({"value": 259}))
    );
}
