mod support;

use pi_durable::documents::{define_doc, define_doc_family, DocOwner, DocToken};
use pi_durable::session::Session;
use pi_durable::types::*;
use pi_durable::Error;
use serde_json::json;
use support::*;

fn work_task() -> TestTask {
    TestTask {
        name: "test.work",
        version: 1,
        initial: json!({"phase": "start"}),
    }
}

fn progress_doc() -> DocToken {
    define_doc("test.progress", 1, DocumentSemantics::Task, || {
        obj(json!({"lines": []}))
    })
    .build()
    .unwrap()
}

fn step_doc() -> DocToken {
    define_doc_family("test.step", 1, DocumentSemantics::Task, |_| {
        obj(json!({"lines": []}))
    })
    .build()
    .unwrap()
}

fn notes_doc() -> DocToken {
    define_doc(
        "test.notes",
        1,
        DocumentSemantics::Conversation {
            history: HistoryPolicy::Rewindable,
            fork: ForkPolicy::AsOf,
        },
        || obj(json!({"text": ""})),
    )
    .build()
    .unwrap()
}

fn terminal(task: &TaskRecord) -> TaskRecord {
    TaskRecord {
        state: completed(json!({"ok": true})),
        memos: None,
        ..task.clone()
    }
}

fn conversation_task_options(conversation_id: ConversationId) -> TaskOptions {
    TaskOptions {
        conversation_id: Some(conversation_id),
        ..TaskOptions::new(TaskOwnership::Conversation)
    }
}

async fn create_task(
    session: &Session,
    conversation_id: ConversationId,
    with_document: bool,
) -> TaskId {
    session
        .commit(
            move |tx| async move {
                let task_id = tx
                    .create_task(
                        &work_task(),
                        json!({"path": "a"}),
                        conversation_task_options(conversation_id),
                    )
                    .await?;
                if with_document {
                    tx.doc(&progress_doc(), task_id).await?.update(|doc| {
                        doc["lines"].as_array_mut().unwrap().push(json!("started"));
                    })?;
                }
                Ok(task_id)
            },
            ctx(),
        )
        .await
        .unwrap()
}

fn push_line(draft: &pi_durable::session::DocDraft, line: &str) {
    draft
        .update(|doc| doc["lines"].as_array_mut().unwrap().push(json!(line)))
        .unwrap();
}

#[tokio::test]
async fn allows_table_reads_only_before_the_first_table_write() {
    // "allows table reads only before the first table write"
    let harness = open_test_session();
    let session = &harness.session;
    let conversation_id = create_conversation(session).await;
    session
        .commit(
            move |tx| async move {
                assert_eq!(
                    tx.conversation(conversation_id).await?,
                    Some(ConversationRecord {
                        id: conversation_id,
                        parent: None,
                        owner: None
                    })
                );
                let page = tx
                    .scan_conversations(&ConversationQuery::default(), 1, None)
                    .await?;
                assert_eq!(
                    page.items,
                    vec![ConversationRecord {
                        id: conversation_id,
                        parent: None,
                        owner: None
                    }]
                );
                assert!(page.next.is_none());
                let tasks = tx
                    .scan_tasks(
                        &TaskQuery {
                            conversation_id: Some(conversation_id),
                            ..Default::default()
                        },
                        10,
                        None,
                    )
                    .await?;
                assert!(tasks.items.is_empty());
                let entries = tx
                    .scan_entries(&EntryQuery::new(conversation_id), 10, None)
                    .await?;
                assert!(entries.items.is_empty());
                tx.append_entry(conversation_id, EntryDraft::new("note"))
                    .await?;
                assert!(matches!(
                    tx.conversation(conversation_id).await,
                    Err(Error::ReadAfterWrite(_))
                ));
                expect_err_contains(
                    tx.task(TaskId(1)).await,
                    "Tx.task() cannot read tables after the first table write",
                );
                assert!(matches!(
                    tx.entry(EntryId(1)).await,
                    Err(Error::ReadAfterWrite(_))
                ));
                assert!(matches!(
                    tx.scan_conversations(&ConversationQuery::default(), 10, None)
                        .await,
                    Err(Error::ReadAfterWrite(_))
                ));
                assert!(matches!(
                    tx.scan_entries(&EntryQuery::new(conversation_id), 10, None)
                        .await,
                    Err(Error::ReadAfterWrite(_))
                ));
                // Document access remains available after table writes.
                tx.doc(&notes_doc(), conversation_id)
                    .await?
                    .set("text", "after write")?;
                Ok(())
            },
            ctx(),
        )
        .await
        .unwrap();
    let snapshot = session
        .snapshot(&notes_doc(), conversation_id, ctx())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(*snapshot, json!({"text": "after write"}));
}

#[tokio::test]
async fn passes_caller_selected_limits_and_cursors_through_table_scans() {
    // "passes caller-selected limits and cursors through table scans"
    let harness = open_test_session();
    let session = &harness.session;
    let ids = vec![
        create_conversation(session).await,
        create_conversation(session).await,
        create_conversation(session).await,
    ];
    session
        .commit(
            move |tx| async move {
                let first = tx
                    .scan_conversations(&ConversationQuery::default(), 2, None)
                    .await?;
                assert_eq!(
                    first.items.iter().map(|c| c.id).collect::<Vec<_>>(),
                    ids[..2].to_vec()
                );
                assert!(first.next.is_some());
                let second = tx
                    .scan_conversations(&ConversationQuery::default(), 2, first.next.as_ref())
                    .await?;
                assert_eq!(
                    second.items.iter().map(|c| c.id).collect::<Vec<_>>(),
                    ids[2..].to_vec()
                );
                assert!(second.next.is_none());
                Ok(())
            },
            ctx(),
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn treats_synchronous_set_task_as_the_first_table_write() {
    // "treats synchronous setTask as the first table write"
    let harness = open_test_session();
    let session = &harness.session;
    let conversation_id = create_conversation(session).await;
    let task_id = create_task(session, conversation_id, false).await;
    session
        .commit_with(
            move |tx| async move {
                let task = tx.task(task_id).await?.unwrap();
                tx.set_task(task)?;
                assert!(matches!(
                    tx.task(task_id).await,
                    Err(Error::ReadAfterWrite(_))
                ));
                Ok(())
            },
            ctx(),
            None,
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn creates_conversations_entries_and_tasks_with_minted_ids() {
    // "creates conversations, entries, and tasks with minted IDs"
    let harness = open_test_session();
    let session = &harness.session;
    let created = session
        .commit(
            |tx| async move {
                let conversation = tx
                    .create_conversation(ConversationOwnership::Ownerless)
                    .await?;
                let mut note = EntryDraft::new("note");
                note.data = Some(json!("one"));
                let first = tx.append_entry(conversation.id, note).await?;
                let mut summary = EntryDraft::new("summary");
                summary.head = Some(DraftHead::SelfEntry);
                let headed = tx.append_entry(conversation.id, summary).await?;
                let task = tx
                    .create_task(
                        &work_task(),
                        json!({"path": "x"}),
                        TaskOptions {
                            background: Some(true),
                            ..conversation_task_options(conversation.id)
                        },
                    )
                    .await?;
                Ok((conversation, first, headed, task))
            },
            ctx(),
        )
        .await
        .unwrap();
    let (conversation, first, headed, task) = created;
    let ids = [conversation.id.0, first.id.0, headed.id.0, task.0];
    assert_eq!(
        ids.iter().collect::<std::collections::HashSet<_>>().len(),
        4
    );
    assert_eq!(headed.head, Some(headed.id));
    assert_eq!(
        first,
        EntryRecord {
            id: first.id,
            conversation_id: conversation.id,
            kind: "note".into(),
            model: None,
            data: Some(json!("one")),
            head: None,
            edits: None,
            by_task_id: None
        }
    );
    assert_eq!(
        harness
            .storage
            .memory()
            .entry(headed.id, ctx())
            .await
            .unwrap()
            .unwrap()
            .entry,
        headed
    );
    let stored = harness
        .storage
        .memory()
        .task(task, ctx())
        .await
        .unwrap()
        .unwrap();
    let mut expected = task_record(
        task,
        conversation.id,
        "test.work",
        json!({"path": "x"}),
        pending(json!({"phase": "start"})),
    );
    expected.background = true;
    assert_eq!(stored, expected);
    flush().await;
    let publication = harness.last_publication();
    assert_eq!(publication.changes.len(), 4);
    let admitted = harness.storage.last_commit();
    let kinds: Vec<&str> = publication
        .changes
        .iter()
        .map(|change| match change {
            CommitChange::Conversation(_) => "conversation",
            CommitChange::Entry(_) => "entry",
            CommitChange::Task(_) => "task",
            _ => "other",
        })
        .collect();
    for expected in ["conversation", "entry", "entry", "task"] {
        assert!(kinds.contains(&expected));
    }
    for change in &publication.changes {
        let found = admitted.iter().any(|write| match (write, change) {
            (StorageWrite::Conversation { value }, CommitChange::Conversation(c)) => value == c,
            (StorageWrite::Entry { value }, CommitChange::Entry(e)) => value == e,
            (StorageWrite::Task { value }, CommitChange::Task(t)) => value == t,
            _ => false,
        });
        assert!(found);
    }
    assert!(publication
        .changes
        .iter()
        .any(|c| matches!(c, CommitChange::Conversation(v) if *v == conversation)));
    assert!(publication
        .changes
        .iter()
        .any(|c| matches!(c, CommitChange::Entry(v) if *v == first)));
    assert!(publication
        .changes
        .iter()
        .any(|c| matches!(c, CommitChange::Entry(v) if *v == headed)));
    expect_err_contains(
        session
            .commit(
                |tx| async move {
                    tx.create_task(
                        &work_task(),
                        json!({"path": "x"}),
                        TaskOptions::new(TaskOwnership::Conversation),
                    )
                    .await
                },
                ctx(),
            )
            .await,
        "requires options.conversationId",
    );
    expect_err_contains(
        session
            .commit(
                |tx| async move {
                    tx.append_entry(ConversationId(12345), EntryDraft::new("note"))
                        .await
                },
                ctx(),
            )
            .await,
        "Conversation 12345 does not exist",
    );
}

#[tokio::test]
async fn creates_a_conversation_with_an_explicitly_staged_task_owner() {
    // "creates a conversation with an explicitly staged task owner"
    let harness = open_test_session();
    let session = &harness.session;
    let parent_id = create_conversation(session).await;
    let (supervisor_id, child) = session
        .commit(
            move |tx| async move {
                let supervisor = tx
                    .create_task(
                        &work_task(),
                        json!({"path": "background"}),
                        TaskOptions {
                            background: Some(true),
                            ..conversation_task_options(parent_id)
                        },
                    )
                    .await?;
                let child = tx
                    .create_conversation(ConversationOwnership::Task(supervisor))
                    .await?;
                Ok((supervisor, child))
            },
            ctx(),
        )
        .await
        .unwrap();
    assert_eq!(
        child.owner,
        Some(ConversationOwner {
            conversation_id: parent_id,
            task_id: supervisor_id
        })
    );
    assert_eq!(
        harness
            .storage
            .memory()
            .conversation(child.id, ctx())
            .await
            .unwrap(),
        Some(child.clone())
    );

    let child_id = child.id;
    expect_err_contains(
        session
            .commit_with(
                move |tx| async move {
                    let supervisor = tx.task(supervisor_id).await?.unwrap();
                    tx.set_task(TaskRecord {
                        conversation_id: child_id,
                        ..supervisor
                    })?;
                    Ok(())
                },
                ctx(),
                None,
            )
            .await,
        &format!("Task {supervisor_id} cannot change conversations"),
    );
    let stored = harness
        .storage
        .memory()
        .task(supervisor_id, ctx())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.conversation_id, parent_id);
}

#[tokio::test]
async fn rejects_missing_terminal_and_abort_marked_conversation_owners_atomically() {
    // "rejects missing, terminal, and abort-marked conversation owners atomically"
    let harness = open_test_session();
    let session = &harness.session;
    let storage = harness.storage.memory();
    let parent_id = create_conversation(session).await;
    let moved = std::sync::Arc::new(parking_lot::Mutex::new(None));
    let moved_sink = moved.clone();
    expect_err_contains(
        session
            .commit_with(
                move |tx| async move {
                    let task_id = tx
                        .create_task(
                            &work_task(),
                            json!({"path": "move"}),
                            conversation_task_options(parent_id),
                        )
                        .await?;
                    *moved_sink.lock() = Some(task_id);
                    tx.set_task(task_record(
                        task_id,
                        ConversationId(998),
                        "test.work",
                        json!({"path": "move"}),
                        pending(json!({"phase": "start"})),
                    ))?;
                    Ok(())
                },
                ctx(),
                None,
            )
            .await,
        "cannot change conversations",
    );
    let moved_id = moved.lock().expect("a staged task id");
    assert!(storage.task(moved_id, ctx()).await.unwrap().is_none());

    expect_err_contains(
        session
            .commit(
                |tx| async move {
                    tx.create_conversation(ConversationOwnership::Task(TaskId(999)))
                        .await
                },
                ctx(),
            )
            .await,
        "Conversation owner task 999 does not exist",
    );

    let rejected_child = std::sync::Arc::new(parking_lot::Mutex::new(None));
    let sink = rejected_child.clone();
    expect_err_contains(
        session
            .commit_with(
                move |tx| async move {
                    let supervisor = tx
                        .create_task(
                            &work_task(),
                            json!({"path": "aborting"}),
                            conversation_task_options(parent_id),
                        )
                        .await?;
                    *sink.lock() = Some(
                        tx.create_conversation(ConversationOwnership::Task(supervisor))
                            .await?
                            .id,
                    );
                    let mut record = task_record(
                        supervisor,
                        parent_id,
                        "test.work",
                        json!({"path": "aborting"}),
                        pending(json!({"phase": "start"})),
                    );
                    record.abort_requested = true;
                    tx.set_task(record)?;
                    Ok(())
                },
                ctx(),
                None,
            )
            .await,
        "is abort-marked",
    );
    let rejected = rejected_child.lock().expect("a rejected child id");
    assert!(storage
        .conversation(rejected, ctx())
        .await
        .unwrap()
        .is_none());

    expect_err_contains(
        session
            .commit_with(
                move |tx| async move {
                    let supervisor = tx
                        .create_task(
                            &work_task(),
                            json!({"path": "terminal"}),
                            conversation_task_options(parent_id),
                        )
                        .await?;
                    tx.create_conversation(ConversationOwnership::Task(supervisor))
                        .await?;
                    tx.set_task(task_record(
                        supervisor,
                        parent_id,
                        "test.work",
                        json!({"path": "terminal"}),
                        completed(json!({"ok": true})),
                    ))?;
                    Ok(())
                },
                ctx(),
                None,
            )
            .await,
        "is terminal",
    );

    let terminal_owner_id = create_task(session, parent_id, false).await;
    session
        .commit_with(
            move |tx| async move {
                let task = tx.task(terminal_owner_id).await?.unwrap();
                tx.set_task(terminal(&task))?;
                Ok(())
            },
            ctx(),
            None,
        )
        .await
        .unwrap();
    expect_err_contains(
        session
            .commit(
                move |tx| async move {
                    tx.create_conversation(ConversationOwnership::Task(terminal_owner_id))
                        .await
                },
                ctx(),
            )
            .await,
        "is terminal",
    );
}

#[tokio::test]
async fn takes_ownership_of_table_json() {
    // "takes ownership of table JSON and rejects non-strict values" (the NaN half is JS-only: serde_json::Value cannot hold NaN)
    let harness = open_test_session();
    let session = &harness.session;
    let conversation_id = create_conversation(session).await;
    let entry = session
        .commit(
            move |tx| async move {
                let mut draft = EntryDraft::new("data");
                let mut payload = json!({"nested": {"value": 1}});
                draft.data = Some(payload.clone());
                let created = tx.append_entry(conversation_id, draft).await?;
                payload["nested"]["value"] = json!(2);
                Ok(created)
            },
            ctx(),
        )
        .await
        .unwrap();
    let stored = harness
        .storage
        .memory()
        .entry(entry.id, ctx())
        .await
        .unwrap()
        .unwrap()
        .entry;
    assert_eq!(stored.data, Some(json!({"nested": {"value": 1}})));
    let omitted = session
        .commit(
            move |tx| async move {
                tx.append_entry(conversation_id, EntryDraft::new("omitted"))
                    .await
            },
            ctx(),
        )
        .await
        .unwrap();
    assert!(omitted.data.is_none());
    assert!(harness
        .storage
        .memory()
        .entry(omitted.id, ctx())
        .await
        .unwrap()
        .unwrap()
        .entry
        .data
        .is_none());
}

#[tokio::test]
async fn replaces_task_records_completely() {
    // "replaces task records completely"
    let harness = open_test_session();
    let session = &harness.session;
    let conversation_id = create_conversation(session).await;
    let task_id = create_task(session, conversation_id, false).await;
    session
        .commit_with(
            move |tx| async move {
                let task = tx.task(task_id).await?.unwrap();
                tx.set_task(TaskRecord {
                    state: TaskState::Running {
                        checkpoint: json!({"phase": "next", "step": 2}),
                    },
                    memos: Some(obj(json!({"choice": "b"}))),
                    ..task
                })?;
                Ok(())
            },
            ctx(),
            None,
        )
        .await
        .unwrap();
    let stored = harness
        .storage
        .memory()
        .task(task_id, ctx())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        stored.state,
        TaskState::Running {
            checkpoint: json!({"phase": "next", "step": 2})
        }
    );
    assert_eq!(stored.memos, Some(obj(json!({"choice": "b"}))));
}

#[tokio::test]
async fn creates_a_task_and_then_its_document_in_one_transaction_without_read_after_write() {
    // "creates a task and then its document in one transaction without ReadAfterWrite"
    let harness = open_test_session();
    let session = &harness.session;
    let conversation_id = create_conversation(session).await;
    let task_id = session
        .commit(
            move |tx| async move {
                let created = tx
                    .create_task(
                        &work_task(),
                        json!({"path": "a"}),
                        conversation_task_options(conversation_id),
                    )
                    .await?;
                // Validation uses the candidate task record, not a caller table read.
                push_line(&tx.doc(&progress_doc(), created).await?, "created");
                push_line(
                    &tx.doc_family(&step_doc(), created, "one", json!(null))
                        .await?,
                    "step",
                );
                Ok(created)
            },
            ctx(),
        )
        .await
        .unwrap();
    let snapshot = session
        .snapshot(&progress_doc(), task_id, ctx())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(*snapshot, json!({"lines": ["created"]}));
    flush().await;
    let publication = harness.last_publication();
    let documents = document_changes(&publication);
    assert!(publication
        .changes
        .iter()
        .any(|c| matches!(c, CommitChange::Task(t) if t.id == task_id)));
    assert_eq!(documents.len(), 2);
    // Task documents derive their conversation from the task record.
    for document in &documents {
        let DocumentCommitChange::Document {
            conversation_id: published,
            ..
        } = document
        else {
            panic!()
        };
        assert_eq!(*published, Some(conversation_id));
    }

    session
        .commit(
            move |tx| async move {
                tx.create_conversation(ConversationOwnership::Ownerless)
                    .await?;
                push_line(&tx.doc(&progress_doc(), task_id).await?, "committed task");
                Ok(())
            },
            ctx(),
        )
        .await
        .unwrap();
    flush().await;
    let DocumentCommitChange::Document {
        conversation_id: published,
        ..
    } = &document_changes(&harness.last_publication())[0]
    else {
        panic!()
    };
    assert_eq!(*published, Some(conversation_id));
}

#[tokio::test]
async fn rejects_task_documents_after_a_terminal_candidate() {
    // "rejects task documents after a terminal candidate"
    let harness = open_test_session();
    let session = &harness.session;
    let conversation_id = create_conversation(session).await;
    let task_id = create_task(session, conversation_id, true).await;
    session
        .commit_with(
            move |tx| async move {
                let task = tx.task(task_id).await?.unwrap();
                let progress = tx.doc(&progress_doc(), task_id).await?;
                tx.set_task(terminal(&task))?;
                expect_err_contains(
                    tx.doc(&progress_doc(), task_id).await,
                    &format!("Task {task_id} is terminal"),
                );
                expect_err_contains(
                    tx.doc_family(&step_doc(), task_id, "late", json!(null))
                        .await,
                    &format!("Task {task_id} is terminal"),
                );
                expect_err_contains(tx.set_task(task).map(|_| 0), "terminal candidate");
                push_line(&progress, "final");
                Ok(())
            },
            ctx(),
            None,
        )
        .await
        .unwrap();
    expect_err_contains(
        session
            .commit(
                move |tx| async move { tx.doc(&progress_doc(), task_id).await.map(|_| ()) },
                ctx(),
            )
            .await,
        &format!("Task {task_id} is terminal"),
    );
}

#[tokio::test]
async fn retires_task_documents_at_terminal_settlement_including_documents_created_in_the_same_transaction(
) {
    // "retires task documents at terminal settlement, including documents created in the same transaction"
    let harness = open_test_session();
    let session = &harness.session;
    let conversation_id = create_conversation(session).await;
    let task_id = create_task(session, conversation_id, true).await;
    session
        .commit(
            move |tx| async move {
                push_line(
                    &tx.doc_family(&step_doc(), task_id, "committed", json!(null))
                        .await?,
                    "x",
                );
                Ok(())
            },
            ctx(),
        )
        .await
        .unwrap();
    flush().await;
    let published = harness.publications.lock().len();
    session
        .commit_with(
            move |tx| async move {
                let task = tx.task(task_id).await?.unwrap();
                push_line(
                    &tx.doc_family(&step_doc(), task_id, "new", json!(null))
                        .await?,
                    "created then retired",
                );
                tx.set_task(terminal(&task))?;
                Ok(())
            },
            ctx(),
            None,
        )
        .await
        .unwrap();
    let writes = harness.storage.last_commit();
    assert_eq!(writes.len(), 5);
    assert_eq!(
        writes
            .iter()
            .filter(|w| matches!(w, StorageWrite::Task { .. }))
            .count(),
        1
    );
    let creations: Vec<_> = writes
        .iter()
        .filter_map(|w| match w {
            StorageWrite::DocumentCreate { record, .. } => Some(record.id),
            _ => None,
        })
        .collect();
    let retirements: Vec<_> = writes
        .iter()
        .filter_map(|w| match w {
            StorageWrite::DocumentRetire { id } => Some(*id),
            _ => None,
        })
        .collect();
    assert_eq!(creations.len(), 1);
    assert_eq!(retirements.len(), 3);
    assert!(retirements.contains(&creations[0]));
    flush().await;
    assert_eq!(harness.publications.lock().len(), published + 1);
    let publication = harness.last_publication();
    let documents = document_changes(&publication);
    assert_eq!(
        publication
            .changes
            .iter()
            .filter(|c| matches!(c, CommitChange::Task(_)))
            .count(),
        1
    );
    assert_eq!(documents.len(), 3);
    for document in &documents {
        let DocumentCommitChange::Document {
            value,
            ops,
            conversation_id: published,
            ..
        } = document
        else {
            panic!()
        };
        assert!(value.is_none());
        assert!(ops.is_empty());
        assert_eq!(*published, Some(conversation_id));
    }
    assert!(session
        .snapshot(&progress_doc(), task_id, ctx())
        .await
        .unwrap()
        .is_none());
    assert!(session
        .snapshot_family(&step_doc(), task_id, "committed", ctx())
        .await
        .unwrap()
        .is_none());
    let alive = harness
        .storage
        .memory()
        .scan_documents(
            &DocumentQuery {
                scope: DocumentScope::Task { task_id },
                at: DocumentPoint::Current,
                kind: None,
            },
            10,
            None,
            ctx(),
        )
        .await
        .unwrap();
    assert!(alive.items.is_empty());
    expect_err_contains(
        session
            .commit_with(
                move |tx| async move {
                    let task = tx.task(task_id).await?.unwrap();
                    tx.set_task(terminal(&task))?;
                    Ok(())
                },
                ctx(),
                None,
            )
            .await,
        &format!("Task {task_id} is already terminal"),
    );
}

#[tokio::test]
async fn validates_document_owners() {
    // "validates document owners"
    let harness = open_test_session();
    let session = &harness.session;
    expect_err_contains(
        session
            .commit(
                |tx| async move { tx.doc(&progress_doc(), TaskId(4242)).await.map(|_| ()) },
                ctx(),
            )
            .await,
        "Task 4242 does not exist",
    );
    expect_err_contains(
        session
            .commit(
                |tx| async move { tx.doc(&notes_doc(), ConversationId(4242)).await.map(|_| ()) },
                ctx(),
            )
            .await,
        "Conversation 4242 does not exist",
    );
    let _ = DocOwner::Session;
}
