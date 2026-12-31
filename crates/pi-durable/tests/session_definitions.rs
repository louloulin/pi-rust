//! Port of `test/session-definitions.test.ts` and `test/types.test.ts`. Most of the TypeScript content is
//! compile-time only (`expectTypeOf`, `@ts-expect-error`: branded IDs, `Draft<T>` overloads, discriminated
//! unions, `SubmissionDraft`, task and hook typing); Rust enforces what it can with its types, so this file
//! ports the runtime counterparts: definition validation, owner and key checks, every owner/key combination of
//! document access, historical reads, states and watches, typed entries, and the JSON shape of the persisted
//! vocabulary. Not ported: the Harness/task/extension/hook typing of `types.test.ts` (no Harness in this crate),
//! `@ts-expect-error` cases that the Rust API cannot express (a typed seed, an owner on a Session document: the
//! Rust Session document ignores the owner).
mod support;

use pi_chord::delta::{ops_from_json, ops_to_json, Op};
use pi_durable::documents::{define_doc, define_doc_family, DocOwner, DocToken};
use pi_durable::entries::define_entry;
use pi_durable::types::*;
use pi_durable::Error;
use serde_json::{json, Value};
use support::*;

fn state() -> JsonObject {
    obj(json!({"value": 0}))
}

fn conversation(history: HistoryPolicy, fork: ForkPolicy) -> DocumentSemantics {
    DocumentSemantics::Conversation { history, fork }
}

fn seeded(seed: &Value) -> JsonObject {
    obj(json!({"value": seed.clone()}))
}

struct Defs {
    session: DocToken,
    latest: DocToken,
    rewindable: DocToken,
    task: DocToken,
    session_family: DocToken,
    conversation_family: DocToken,
    task_family: DocToken,
}

fn defs() -> Defs {
    Defs {
        session: define_doc("t.session", 1, DocumentSemantics::Session, state)
            .build()
            .unwrap(),
        latest: define_doc(
            "t.latest",
            1,
            conversation(HistoryPolicy::Latest, ForkPolicy::Current),
            state,
        )
        .build()
        .unwrap(),
        rewindable: define_doc(
            "t.rewindable",
            1,
            conversation(HistoryPolicy::Rewindable, ForkPolicy::AsOf),
            state,
        )
        .build()
        .unwrap(),
        task: define_doc("t.task", 1, DocumentSemantics::Task, state)
            .build()
            .unwrap(),
        session_family: define_doc_family(
            "t.session-family",
            1,
            DocumentSemantics::Session,
            seeded,
        )
        .build()
        .unwrap(),
        conversation_family: define_doc_family(
            "t.conversation-family",
            1,
            conversation(HistoryPolicy::Rewindable, ForkPolicy::Initial),
            seeded,
        )
        .build()
        .unwrap(),
        task_family: define_doc_family("t.task-family", 1, DocumentSemantics::Task, seeded)
            .build()
            .unwrap(),
    }
}

// ─── session-definitions.test.ts ──────────────────────────────────────────────────────────────

#[test]
fn validates_persisted_version_semantics() {
    // Rust versions are `u32`, so `1.5` cannot be expressed; zero is the remaining invalid case.
    let error = define_doc("k", 0, DocumentSemantics::Session, state)
        .build()
        .unwrap_err();
    assert!(error.to_string().contains("positive integer"), "{error}");
    let error = define_doc_family("k", 0, DocumentSemantics::Session, seeded)
        .build()
        .unwrap_err();
    assert!(error.to_string().contains("positive integer"), "{error}");
    assert_eq!(
        define_doc("", 1, DocumentSemantics::Session, state)
            .build()
            .unwrap()
            .definition
            .kind,
        ""
    );
    assert_eq!(defs().session.definition.kind, "t.session");
    // A latest-only document cannot fork as of a cutoff.
    let error = define_doc(
        "k",
        1,
        conversation(HistoryPolicy::Latest, ForkPolicy::AsOf),
        state,
    )
    .build()
    .unwrap_err();
    assert!(
        error.to_string().contains("cannot fork as of a cutoff"),
        "{error}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn accesses_every_owner_key_and_seed_combination_and_retires_each() {
    let d = defs();
    let harness = open_test_session();
    let session = &harness.session;
    let conversation_id = create_conversation(session).await;
    let work = TestTask {
        name: "t.work",
        version: 1,
        initial: json!({"phase": "start"}),
    };
    let task_id = session
        .commit(
            move |tx| async move {
                tx.create_task(
                    &work,
                    Value::Null,
                    TaskOptions {
                        conversation_id: Some(conversation_id),
                        ..TaskOptions::new(TaskOwnership::Conversation)
                    },
                )
                .await
            },
            ctx(),
        )
        .await
        .unwrap();
    let t = (
        d.session.clone(),
        d.latest.clone(),
        d.rewindable.clone(),
        d.task.clone(),
        d.session_family.clone(),
        d.conversation_family.clone(),
        d.task_family.clone(),
    );
    session
        .commit(
            move |tx| async move {
                let drafts = [
                    tx.doc(&t.0, DocOwner::Session).await?,
                    tx.doc(&t.1, conversation_id).await?,
                    tx.doc(&t.2, conversation_id).await?,
                    tx.doc(&t.3, task_id).await?,
                    tx.doc_family(&t.4, DocOwner::Session, "k", json!(1))
                        .await?,
                    tx.doc_family(&t.5, conversation_id, "k", json!(1)).await?,
                    tx.doc_family(&t.6, task_id, "k", json!(1)).await?,
                ];
                for draft in &drafts {
                    assert!(draft.get()?.contains_key("value"));
                }
                Ok(())
            },
            ctx(),
        )
        .await
        .unwrap();

    // Snapshots read each back, with the family seed as its initial value.
    let snapshot = |token: &DocToken, owner: DocOwner| {
        let (session, token) = (session.clone(), token.clone());
        async move {
            session
                .snapshot(&token, owner, ctx())
                .await
                .unwrap()
                .map(|value| (*value).clone())
        }
    };
    let family = |token: &DocToken, owner: DocOwner, key: &'static str| {
        let (session, token) = (session.clone(), token.clone());
        async move {
            session
                .snapshot_family(&token, owner, key, ctx())
                .await
                .unwrap()
                .map(|value| (*value).clone())
        }
    };
    assert_eq!(
        snapshot(&d.session, DocOwner::Session).await,
        Some(json!({"value": 0}))
    );
    assert_eq!(
        snapshot(&d.latest, conversation_id.into()).await,
        Some(json!({"value": 0}))
    );
    assert_eq!(
        snapshot(&d.task, task_id.into()).await,
        Some(json!({"value": 0}))
    );
    assert_eq!(
        family(&d.session_family, DocOwner::Session, "k").await,
        Some(json!({"value": 1}))
    );
    assert_eq!(
        family(&d.conversation_family, conversation_id.into(), "k").await,
        Some(json!({"value": 1}))
    );
    assert_eq!(
        family(&d.task_family, task_id.into(), "k").await,
        Some(json!({"value": 1}))
    );
    assert!(family(&d.task_family, task_id.into(), "other")
        .await
        .is_none());

    let t = (
        d.session.clone(),
        d.latest.clone(),
        d.task.clone(),
        d.session_family.clone(),
        d.conversation_family.clone(),
        d.task_family.clone(),
    );
    session
        .commit(
            move |tx| async move {
                tx.retire_doc(&t.0, DocOwner::Session).await?;
                tx.retire_doc(&t.1, conversation_id).await?;
                tx.retire_doc(&t.2, task_id).await?;
                tx.retire_doc_family(&t.3, DocOwner::Session, "k").await?;
                tx.retire_doc_family(&t.4, conversation_id, "k").await?;
                tx.retire_doc_family(&t.5, task_id, "k").await
            },
            ctx(),
        )
        .await
        .unwrap();
    assert!(snapshot(&d.session, DocOwner::Session).await.is_none());
    assert!(snapshot(&d.latest, conversation_id.into()).await.is_none());
    assert!(snapshot(&d.task, task_id.into()).await.is_none());
    assert!(family(&d.session_family, DocOwner::Session, "k")
        .await
        .is_none());
    assert!(family(&d.conversation_family, conversation_id.into(), "k")
        .await
        .is_none());
    assert!(family(&d.task_family, task_id.into(), "k").await.is_none());
    // The rewindable document was never retired.
    assert_eq!(
        snapshot(&d.rewindable, conversation_id.into()).await,
        Some(json!({"value": 0}))
    );
}

#[tokio::test(flavor = "current_thread")]
async fn rejects_a_wrong_owner_kind_and_a_missing_key_at_runtime() {
    // The runtime counterpart of the `@ts-expect-error` owner/key overload cases.
    let d = defs();
    let harness = open_test_session();
    let session = &harness.session;
    let conversation_id = create_conversation(session).await;
    let commits = harness.storage.commit_count();
    let t = (d.latest.clone(), d.task.clone(), d.session_family.clone());
    let result = session
        .commit(
            move |tx| async move { tx.doc(&t.0, DocOwner::Session).await.map(|_| ()) },
            ctx(),
        )
        .await;
    expect_err_contains(result, "requires a conversation ID");
    let t2 = d.task.clone();
    let result = session
        .commit(
            move |tx| async move { tx.doc(&t2, conversation_id).await.map(|_| ()) },
            ctx(),
        )
        .await;
    expect_err_contains(result, "requires a task ID");
    let t3 = t.2.clone();
    let result = session
        .commit(
            move |tx| async move { tx.doc(&t3, DocOwner::Session).await.map(|_| ()) },
            ctx(),
        )
        .await;
    expect_err_contains(result, "requires a key");
    let result = session
        .commit(
            move |tx| async move { tx.retire_doc(&t.1, conversation_id).await },
            ctx(),
        )
        .await;
    expect_err_contains(result, "requires a task ID");
    assert_eq!(harness.storage.commit_count(), commits);
    expect_err_contains(
        session.snapshot(&d.latest, DocOwner::Session, ctx()).await,
        "requires a conversation ID",
    );
    expect_err_contains(
        session.snapshot(&d.task, conversation_id, ctx()).await,
        "requires a task ID",
    );
    expect_err_contains(
        session
            .snapshot(&d.session_family, DocOwner::Session, ctx())
            .await,
        "requires a key",
    );
}

#[tokio::test(flavor = "current_thread")]
async fn reads_history_states_and_watches_for_every_owner_and_rejects_history_the_document_does_not_keep(
) {
    let d = defs();
    let harness = open_test_session();
    let session = &harness.session;
    let conversation_id = create_conversation(session).await;
    let work = TestTask {
        name: "t.work",
        version: 1,
        initial: json!({"phase": "start"}),
    };
    let t = (
        d.session.clone(),
        d.rewindable.clone(),
        d.conversation_family.clone(),
    );
    let (task_id, at) = session
        .commit(
            move |tx| async move {
                let task_id = tx
                    .create_task(
                        &work,
                        Value::Null,
                        TaskOptions {
                            conversation_id: Some(conversation_id),
                            ..TaskOptions::new(TaskOwnership::Conversation)
                        },
                    )
                    .await?;
                let at = tx
                    .append_entry(conversation_id, EntryDraft::new("t.raw"))
                    .await?
                    .id;
                tx.doc(&t.0, DocOwner::Session).await?;
                tx.doc(&t.1, conversation_id).await?;
                tx.doc_family(&t.2, conversation_id, "k", json!(5)).await?;
                Ok((task_id, at))
            },
            ctx(),
        )
        .await
        .unwrap();
    let t = (
        d.latest.clone(),
        d.task.clone(),
        d.session_family.clone(),
        d.task_family.clone(),
    );
    session
        .commit(
            move |tx| async move {
                tx.doc(&t.0, conversation_id).await?;
                tx.doc(&t.1, task_id).await?;
                tx.doc_family(&t.2, DocOwner::Session, "k", json!(1))
                    .await?;
                tx.doc_family(&t.3, task_id, "k", json!(1)).await?;
                Ok(())
            },
            ctx(),
        )
        .await
        .unwrap();

    assert_eq!(
        session
            .snapshot_as_of(&d.rewindable, conversation_id, at, ctx())
            .await
            .unwrap(),
        Some(json!({"value": 0}))
    );
    assert_eq!(
        session
            .snapshot_as_of_family(&d.conversation_family, conversation_id, "k", at, ctx())
            .await
            .unwrap(),
        Some(json!({"value": 5}))
    );
    // Documents that keep no history are refused at compile time in TypeScript; at runtime Rust refuses the scopes
    // that are not conversation documents (a `latest` document is not checked by the Session API itself).
    expect_err_contains(
        session
            .snapshot_as_of(&d.session, conversation_id, at, ctx())
            .await,
        "requires a conversation document",
    );
    expect_err_contains(
        session
            .snapshot_as_of(&d.task, conversation_id, at, ctx())
            .await,
        "requires a task ID",
    );

    // States and watches exist for every owner and key shape.
    let mut states = vec![
        session
            .document_state(&d.session, DocOwner::Session, ctx())
            .await
            .unwrap()
            .unwrap(),
        session
            .document_state(&d.latest, conversation_id, ctx())
            .await
            .unwrap()
            .unwrap(),
        session
            .document_state(&d.task, task_id, ctx())
            .await
            .unwrap()
            .unwrap(),
    ];
    states.push(
        session
            .document_state_family(&d.session_family, DocOwner::Session, "k", ctx())
            .await
            .unwrap()
            .unwrap(),
    );
    states.push(
        session
            .document_state_family(&d.conversation_family, conversation_id, "k", ctx())
            .await
            .unwrap()
            .unwrap(),
    );
    states.push(
        session
            .document_state_family(&d.task_family, task_id, "k", ctx())
            .await
            .unwrap()
            .unwrap(),
    );
    for state in &states {
        assert!(state.value().is_some());
        state.dispose();
    }
    let mut watches = vec![
        session
            .watch_doc(&d.session, DocOwner::Session, ctx())
            .await
            .unwrap()
            .unwrap(),
        session
            .watch_doc(&d.latest, conversation_id, ctx())
            .await
            .unwrap()
            .unwrap(),
        session
            .watch_doc(&d.task, task_id, ctx())
            .await
            .unwrap()
            .unwrap(),
    ];
    watches.push(
        session
            .watch_doc_family(&d.session_family, DocOwner::Session, "k", ctx())
            .await
            .unwrap()
            .unwrap(),
    );
    watches.push(
        session
            .watch_doc_family(&d.conversation_family, conversation_id, "k", ctx())
            .await
            .unwrap()
            .unwrap(),
    );
    watches.push(
        session
            .watch_doc_family(&d.task_family, task_id, "k", ctx())
            .await
            .unwrap()
            .unwrap(),
    );
    for watch in &watches {
        assert!(watch.value().is_some());
        watch.stop().await;
    }
    // A watch of a Session document with a conversation-only token is refused.
    expect_err_contains(
        session
            .watch_doc(&d.latest, DocOwner::Session, ctx())
            .await
            .map(|_| ()),
        "requires a conversation ID",
    );
    session.close(ctx()).await.unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn types_entries_by_kind() {
    let note = define_entry("t.note").unwrap();
    let marker = define_entry("t.marker").unwrap();
    assert!(matches!(define_entry(""), Err(Error::Type(_))));
    let harness = open_test_session();
    let session = &harness.session;
    let conversation_id = create_conversation(session).await;
    let (note_kind, marker_kind) = (note.clone(), marker.clone());
    let (raw_id, note_id, marker_id) = session
        .commit(
            move |tx| async move {
                let raw = tx
                    .append_entry(conversation_id, EntryDraft::new("t.raw"))
                    .await?;
                assert_eq!(raw.kind, "t.raw");
                let mut draft = note_kind.draft();
                draft.data = Some(json!({"text": "x"}));
                let appended = tx.append_entry(conversation_id, draft).await?;
                assert_eq!(appended.kind, "t.note");
                assert_eq!(
                    note_kind.data::<Value>(&appended)?,
                    Some(json!({"text": "x"}))
                );
                let marker_entry = tx
                    .append_entry(conversation_id, marker_kind.draft())
                    .await?;
                assert!(marker_entry.data.is_none());
                assert_eq!(marker_kind.data::<Value>(&marker_entry)?, None);
                Ok((raw.id, appended.id, marker_entry.id))
            },
            ctx(),
        )
        .await
        .unwrap();
    session
        .commit(
            move |tx| async move {
                assert_eq!(tx.entry(raw_id).await?.unwrap().kind, "t.raw");
                let typed = tx.entry_of(&note, note_id).await?.expect("a note");
                assert_eq!(typed.data, Some(json!({"text": "x"})));
                assert!(note.is(Some(&typed)));
                assert_eq!(
                    note.data::<serde_json::Map<String, Value>>(&typed)?
                        .unwrap()["text"],
                    json!("x")
                );
                // Another kind, or an absent entry, narrows to nothing.
                assert!(tx.entry_of(&note, marker_id).await?.is_none());
                assert!(tx.entry_of(&marker, note_id).await?.is_none());
                assert!(tx.entry_of(&note, EntryId(999_999)).await?.is_none());
                assert!(!note.is(None));
                Ok(())
            },
            ctx(),
        )
        .await
        .unwrap();
}

// ─── types.test.ts ────────────────────────────────────────────────────────────────────────────

fn roundtrip<T: serde::Serialize + serde::de::DeserializeOwned + PartialEq + std::fmt::Debug>(
    value: &T,
    expected: Value,
) {
    assert_eq!(serde_json::to_value(value).unwrap(), expected);
    assert_eq!(&serde_json::from_value::<T>(expected).unwrap(), value);
}

#[test]
fn numeric_ids_serialize_as_plain_numbers() {
    assert_eq!(serde_json::to_string(&TaskId(4)).unwrap(), "4");
    assert_eq!(serde_json::to_string(&ConversationId(1)).unwrap(), "1");
    assert_eq!(serde_json::from_str::<EntryId>("2").unwrap(), EntryId(2));
    assert_eq!(serde_json::to_value(Seq(1)).unwrap(), json!(1));
    assert_eq!(ROOT_CONVERSATION_ID, ConversationId(1));
}

#[test]
fn encodes_discriminator_dependent_fields() {
    let entry = EntryId(2);
    roundtrip(
        &ContextEdit {
            target: entry,
            action: ContextEditAction::Omit,
            messages: None,
        },
        json!({"target": 2, "action": "omit"}),
    );
    roundtrip(
        &ContextEdit {
            target: entry,
            action: ContextEditAction::Replace,
            messages: Some(vec![]),
        },
        json!({"target": 2, "action": "replace", "messages": []}),
    );
    roundtrip(
        &pending(json!({"phase": "ready"})),
        json!({"status": "pending", "checkpoint": {"phase": "ready"}}),
    );
    roundtrip(
        &completed(json!({"value": 1})),
        json!({"status": "terminal", "outcome": {"status": "completed", "result": {"value": 1}}}),
    );
    let completed_input = SubmissionRecord {
        id: SubmissionId(5),
        conversation_id: ConversationId(1),
        request_id: None,
        kind: SubmissionKind::Input,
        status: SubmissionStatus::Done,
        entry: Some(entry),
        answer: Some(EntryId(3)),
        reason: None,
        detail: None,
    };
    roundtrip(
        &completed_input,
        json!({"id": 5, "conversationId": 1, "type": "input", "status": "done", "entry": 2, "answer": 3}),
    );
    let completed_write = SubmissionRecord {
        kind: SubmissionKind::Write,
        answer: None,
        ..completed_input
    };
    roundtrip(
        &completed_write,
        json!({"id": 5, "conversationId": 1, "type": "write", "status": "done", "entry": 2}),
    );

    let base = DocumentContent::Base {
        version: 1,
        value: obj(json!({"count": 1})),
    };
    roundtrip(
        &base,
        json!({"version": 1, "kind": "base", "value": {"count": 1}}),
    );
    let ops = ops_from_json(&json!([["s", ["count"], 2]])).unwrap();
    assert!(matches!(ops[0], Op::Set(..)));
    assert_eq!(ops_to_json(&ops), json!([["s", ["count"], 2]]));
    roundtrip(
        &DocumentContent::Delta { version: 1, ops },
        json!({"version": 1, "kind": "delta", "ops": [["s", ["count"], 2]]}),
    );

    let conversation_document = DocumentCreate {
        id: DocumentId(6),
        kind: "test".into(),
        key: None,
        scope: DocumentScope::Conversation {
            conversation_id: ConversationId(1),
        },
        history: Some(HistoryPolicy::Rewindable),
        fork: Some(ForkPolicy::AsOf),
    };
    roundtrip(
        &conversation_document,
        json!({"id": 6, "kind": "test", "scope": {"kind": "conversation", "conversationId": 1}, "history": "rewindable", "fork": "asOf"}),
    );
    let session_document = DocumentCreate {
        scope: DocumentScope::Session,
        history: None,
        fork: None,
        ..conversation_document.clone()
    };
    roundtrip(
        &session_document,
        json!({"id": 6, "kind": "test", "scope": {"kind": "session"}}),
    );
    // A document creation always starts from a complete base.
    let write = StorageWrite::DocumentCreate {
        record: session_document,
        content: base,
    };
    assert_eq!(
        serde_json::to_value(&write).unwrap()["type"],
        json!("document.create")
    );
}

#[test]
fn rejects_malformed_document_content() {
    // A base needs its value, a delta its ops, and no other kind exists.
    assert!(
        serde_json::from_value::<DocumentContent>(json!({"version": 1, "kind": "base"})).is_err()
    );
    assert!(
        serde_json::from_value::<DocumentContent>(json!({"version": 1, "kind": "delta"})).is_err()
    );
    assert!(serde_json::from_value::<DocumentContent>(
        json!({"version": 1, "kind": "other", "value": {}})
    )
    .is_err());
    assert!(serde_json::from_value::<DocumentContent>(
        json!({"version": 1, "kind": "delta", "ops": [["x"]]})
    )
    .is_err());
}

#[test]
fn terminal_task_records_drop_live_state_on_the_wire() {
    // `TaskRecord` carries `memos` only while the task can run; a terminal record built without them omits the key.
    let record = task_record(
        TaskId(4),
        ConversationId(1),
        "test",
        json!(null),
        completed(json!(1)),
    );
    let wire = serde_json::to_value(&record).unwrap();
    assert!(wire.get("memos").is_none());
    assert_eq!(
        wire["state"],
        json!({"status": "terminal", "outcome": {"status": "completed", "result": 1}})
    );
    assert_eq!(serde_json::from_value::<TaskRecord>(wire).unwrap(), record);
}
