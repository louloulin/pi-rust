//! Port of `test/harness-conversations.test.ts`: root and conversation creation, forks, the `pi.agent` change API,
//! `conversationCreated`, lifecycle.
//!
//! Not ported or reduced:
//! - "creates the root lazily with its agent change and init in one commit": `Harness::root` takes no `init` (only
//!   `create_conversation` and `fork` do); the init ordering is covered through `create_conversation` in the
//!   `conversationCreated` case. The exact write-type list of the root commit is checked as "one commit that creates
//!   the conversation and its built-in documents".
//! - "keeps root and conversation identity across reopen" runs over `MemoryStorage::reopen` instead of SQLite, and
//!   the UUID v7 check is a hand-written shape check (no regex crate).
//! - In "paginates fork-aware history" the bounded scan cannot name another `conversationId` (`Conversation::entries`
//!   always scans its own history), so it bounds `min_entry_id`/`max_entry_id` only.
//! - `Message.is(...)` typed guards and compile-time token typing are covered by `harness_submissions`.

mod harness_support;
mod support;

use std::sync::{Arc, LazyLock};

use harness_support::*;
use parking_lot::Mutex;
use pi_durable::documents::{define_doc, DocToken};
use pi_durable::entries::define_entry;
use pi_durable::harness::agent::{agent_doc, configure};
use pi_durable::harness::live::live_doc;
use pi_durable::harness::provider::{provider_doc, ProviderState};
use pi_durable::harness::types::{AgentState, NameSelection};
use pi_durable::harness::{
    define_task, AgentChange, Change, Conversation, ConversationCreateOptions, Extension, Harness,
    HarnessOptions, ModelRef, Models, NamesChange, NextTaskState, ToolExecutionResult,
    ToolRegistration,
};
use pi_durable::ids::{ConversationId, EntryId, ROOT_CONVERSATION_ID};
use pi_durable::session::{create_session, SessionOptions};
use pi_durable::types::{
    ConversationOwnership, DocumentSemantics, EntryDraft, EntryQuery, ForkPolicy, HistoryPolicy,
    JsonObject, ScanOrder, StorageWrite, TaskOptions, TaskOwnership,
};
use serde_json::{json, Value};
use support::ControlledStorage;

static NOTE_DOC: LazyLock<DocToken> = LazyLock::new(|| {
    define_doc(
        "test.note",
        1,
        DocumentSemantics::Conversation {
            history: HistoryPolicy::Rewindable,
            fork: ForkPolicy::AsOf,
        },
        || {
            let mut object = JsonObject::new();
            object.insert("text".into(), json!(""));
            object
        },
    )
    .build()
    .unwrap()
});

async fn set_note(
    tx: &pi_durable::session::Tx,
    id: ConversationId,
    text: &str,
) -> pi_durable::Result<()> {
    let draft = tx.doc(&NOTE_DOC, id).await?;
    let mut object = draft.get()?;
    object.insert("text".into(), json!(text));
    draft.replace(object)
}

async fn snapshot(harness: &Harness, token: &DocToken, id: ConversationId) -> Option<Value> {
    harness
        .session()
        .snapshot(token, id, ctx())
        .await
        .unwrap()
        .map(|value| (*value).clone())
}

async fn stored_agent(harness: &Harness, id: ConversationId) -> Value {
    snapshot(harness, agent_doc(), id).await.expect("pi.agent")
}

fn tool(name: &'static str) -> ToolRegistration {
    ToolRegistration::new(
        name,
        name,
        json!({"type": "object", "properties": {}}),
        move |_, _, _| async move { Ok(ToolExecutionResult::text(format!("{name} ran"))) },
    )
}

fn install_tools(setup: &Setup, names: &[&'static str]) {
    let mut extension = Extension::new("tools");
    for name in names {
        extension = extension.with_tool(tool(name));
    }
    install(&setup.registry, extension);
}

fn names(list: &[&str]) -> Vec<String> {
    list.iter().map(|name| (*name).to_owned()).collect()
}

fn ownerless() -> ConversationCreateOptions {
    ConversationCreateOptions::new(ConversationOwnership::Ownerless)
}

async fn append(conversation: &Conversation, text: &str) -> pi_durable::types::EntryRecord {
    let id = conversation.id;
    let text = text.to_owned();
    conversation
        .commit(
            move |tx| async move {
                let mut draft = EntryDraft::new("message");
                draft.model = Some(vec![
                    json!({"role": "user", "content": text, "timestamp": 1}),
                ]);
                tx.append_entry(id, draft).await
            },
            ctx(),
        )
        .await
        .unwrap()
}

/// Message texts of the visible history, two entries per page.
async fn history(conversation: &Conversation, order: Option<ScanOrder>) -> Vec<String> {
    let mut texts = Vec::new();
    let mut cursor = None;
    loop {
        let query = EntryQuery {
            order,
            ..EntryQuery::new(conversation.id)
        };
        let page = conversation.entries(query, 2, cursor, ctx()).await.unwrap();
        for entry in &page.items {
            texts.push(
                entry.model.as_ref().unwrap()[0]["content"]
                    .as_str()
                    .unwrap()
                    .to_owned(),
            );
        }
        cursor = page.next;
        if cursor.is_none() {
            return texts;
        }
    }
}

fn is_uuid_v7(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() == 36
        && [8, 13, 18, 23].iter().all(|&at| bytes[at] == b'-')
        && bytes[14] == b'7'
        && matches!(bytes[19], b'8' | b'9' | b'a' | b'b')
        && text.chars().enumerate().all(|(at, c)| {
            [8, 13, 18, 23].contains(&at) || c.is_ascii_hexdigit() && !c.is_ascii_uppercase()
        })
}

async fn session_id(harness: &Harness, id: ConversationId) -> String {
    harness
        .session()
        .snapshot_as::<ProviderState>(provider_doc(), id, ctx())
        .await
        .unwrap()
        .expect("pi.provider")
        .session_id
}

fn never_task(name: &str) -> pi_durable::harness::Task {
    define_task(
        name,
        1,
        |_| Ok(json!({"phase": "never"})),
        |_task, runtime, context| async move {
            runtime
                .commit(
                    |_, _| async { Ok(Some(NextTaskState::aborted(None))) },
                    &context,
                )
                .await
        },
    )
    .phase("never", |_task, _runtime, _context| async { Ok(()) })
    .build()
}

// ---- Harness root and conversations ----

#[tokio::test]
async fn creates_the_root_lazily_with_its_agent_change_in_one_commit() {
    let setup = setup();
    install_tools(&setup, &["read", "bash"]);
    let storage = ControlledStorage::new();
    let harness = open(storage.clone(), &setup).await;
    assert_eq!(storage.commit_count(), 0);
    let root = harness
        .root(
            Some(AgentChange {
                thinking_level: Change::Set("high".into()),
                ..Default::default()
            }),
            ctx(),
        )
        .await
        .unwrap();
    assert_eq!(root.id, ROOT_CONVERSATION_ID);
    assert_eq!(storage.commit_count(), 1);
    // The conversation, then its built-in documents, all in one commit.
    let writes = storage.last_commit();
    assert!(matches!(
        writes
            .iter()
            .find(|write| !matches!(write, StorageWrite::DocumentCreate { .. })),
        Some(StorageWrite::Conversation { .. })
    ));
    assert!(
        writes
            .iter()
            .filter(|write| matches!(write, StorageWrite::DocumentCreate { .. }))
            .count()
            >= 5
    );
    assert_eq!(
        snapshot(&harness, live_doc(), root.id).await,
        Some(json!({}))
    );
    assert!(is_uuid_v7(&session_id(&harness, root.id).await));
    assert_eq!(
        stored_agent(&harness, root.id).await,
        json!({"thinkingLevel": "high"})
    );
    let agent = root.agent(ctx()).await.unwrap();
    assert_eq!(agent.thinking_level, "high");
    assert_eq!(
        agent
            .tools
            .iter()
            .map(|tool| tool.name.clone())
            .collect::<Vec<_>>(),
        names(&["read", "bash"])
    );

    let again = harness
        .root(
            Some(AgentChange {
                thinking_level: Change::Set("low".into()),
                ..Default::default()
            }),
            ctx(),
        )
        .await
        .unwrap();
    assert_eq!(again.id, root.id);
    assert_eq!(storage.commit_count(), 1);
    assert_eq!(
        stored_agent(&harness, root.id).await,
        json!({"thinkingLevel": "high"})
    );
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn keeps_root_and_conversation_identity_and_state_across_reopen() {
    let first_setup = setup();
    install_tools(&first_setup, &["read"]);
    let storage = memory();
    let harness = open(storage.clone(), &first_setup).await;
    let root = harness.root(None, ctx()).await.unwrap();
    root.configure(
        AgentChange {
            model: Change::Set(ModelRef::new("anthropic", "claude")),
            cwd: Change::Set("/repo".into()),
            ..Default::default()
        },
        ctx(),
    )
    .await
    .unwrap();
    let entry = append(&root, "hello").await;
    let child = harness
        .create_conversation(ownerless(), ctx())
        .await
        .unwrap();
    let fork = root.fork(entry.id, ownerless(), ctx()).await.unwrap();
    let mut provider_ids = Vec::new();
    for conversation in [&root, &child, &fork] {
        provider_ids.push(session_id(&harness, conversation.id).await);
    }
    // Regression coverage for #10424: a fork must not inherit its parent's provider identity.
    assert!(provider_ids.iter().all(|id| is_uuid_v7(id)));
    assert_eq!(
        provider_ids
            .iter()
            .collect::<std::collections::HashSet<_>>()
            .len(),
        3
    );
    harness.close(ctx()).await.unwrap();
    assert!(root.agent(ctx()).await.is_err());

    // The new process installs nothing: the stored choices survive, the tools do not resolve.
    storage.reopen();
    let second_setup = setup();
    let harness = open(storage.clone(), &second_setup).await;
    let reopened = harness.root(None, ctx()).await.unwrap();
    assert_eq!(reopened.id, ROOT_CONVERSATION_ID);
    let agent = reopened.agent(ctx()).await.unwrap();
    assert_eq!(agent.model, Some(ModelRef::new("anthropic", "claude")));
    assert_eq!(agent.cwd.as_deref(), Some("/repo"));
    assert!(agent.tools.is_empty());
    assert_eq!(history(&reopened, None).await, ["hello"]);
    assert_eq!(
        harness
            .conversation(child.id, ctx())
            .await
            .unwrap()
            .unwrap()
            .id,
        child.id
    );
    let mut again = Vec::new();
    for id in [root.id, child.id, fork.id] {
        again.push(session_id(&harness, id).await);
    }
    assert_eq!(again, provider_ids);
    let reopened_fork = harness.conversation(fork.id, ctx()).await.unwrap().unwrap();
    assert_eq!(history(&reopened_fork, None).await, ["hello"]);
    assert_eq!(
        reopened_fork.agent(ctx()).await.unwrap().model,
        Some(ModelRef::new("anthropic", "claude"))
    );
    assert!(harness
        .conversation(ConversationId(999), ctx())
        .await
        .unwrap()
        .is_none());
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn creates_independent_conversations_atomically_with_init_and_rolls_back_failures() {
    let setup = setup();
    install_tools(&setup, &["read"]);
    let storage = ControlledStorage::new();
    let harness = open(storage.clone(), &setup).await;
    let mut options = ownerless();
    options.init = Some(Box::new(|tx, id| {
        Box::pin(async move {
            let mut draft = EntryDraft::new("message");
            draft.model = Some(vec![
                json!({"role": "user", "content": "seed", "timestamp": 1}),
            ]);
            tx.append_entry(id, draft).await?;
            Ok(())
        })
    }));
    let created = harness.create_conversation(options, ctx()).await.unwrap();
    assert_eq!(storage.commit_count(), 1);
    assert_eq!(history(&created, None).await, ["seed"]);

    let before = storage.commit_count();
    let mut failing = ownerless();
    failing.agent = Some(AgentChange {
        thinking_level: Change::Set("high".into()),
        ..Default::default()
    });
    failing.init = Some(Box::new(|_, _| {
        Box::pin(async { Err(pi_durable::Error::msg("init failed")) })
    }));
    support::expect_err_contains(
        harness
            .create_conversation(failing, ctx())
            .await
            .map(|c| c.id),
        "init failed",
    );
    assert_eq!(storage.commit_count(), before);

    // A conversation on the default selection follows installs live.
    install(
        &setup.registry,
        Extension::new("more").with_tool(tool("bash")),
    );
    assert_eq!(agent_tools(&created).await, names(&["read", "bash"]));
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn forks_at_a_concrete_entry_with_the_as_of_agent_and_applies_agent_and_init_overrides() {
    let setup = setup();
    install_tools(&setup, &["read"]);
    install(
        &setup.registry,
        Extension::new("legacy").with_tool(tool("legacy")),
    );
    let harness = open(memory(), &setup).await;
    let root = harness.root(None, ctx()).await.unwrap();
    root.configure(
        AgentChange {
            thinking_level: Change::Set("low".into()),
            ..Default::default()
        },
        ctx(),
    )
    .await
    .unwrap();
    let at = append(&root, "one").await;
    root.configure(
        AgentChange {
            thinking_level: Change::Set("high".into()),
            tools: Change::Set(NamesChange::List(names(&["read"]))),
            ..Default::default()
        },
        ctx(),
    )
    .await
    .unwrap();
    append(&root, "two").await;

    let child = root.fork(at.id, ownerless(), ctx()).await.unwrap();
    assert_eq!(
        stored_agent(&harness, child.id).await,
        json!({"thinkingLevel": "low"})
    );
    assert_eq!(history(&child, None).await, ["one"]);

    let seen = Arc::new(Mutex::new(Value::Null));
    let mut options = ownerless();
    options.agent = Some(AgentChange {
        thinking_level: Change::Set("minimal".into()),
        tools: Change::Set(NamesChange::List(names(&["legacy"]))),
        ..Default::default()
    });
    {
        let seen = seen.clone();
        options.init = Some(Box::new(move |tx, id| {
            Box::pin(async move {
                let state =
                    pi_durable::harness::docs::read_doc::<AgentState>(&tx, agent_doc(), id).await?;
                *seen.lock() = json!(state.thinking_level);
                Ok(())
            })
        }));
    }
    let overridden = root.fork(at.id, options, ctx()).await.unwrap();
    // The agent change applied before init.
    assert_eq!(*seen.lock(), json!("minimal"));
    assert_eq!(
        stored_agent(&harness, overridden.id).await,
        json!({"thinkingLevel": "minimal", "tools": ["legacy"]})
    );
    assert_eq!(
        stored_agent(&harness, root.id).await,
        json!({"thinkingLevel": "high", "tools": ["read"]})
    );

    let unrelated = harness
        .create_conversation(ownerless(), ctx())
        .await
        .unwrap();
    root.fork(at.id, ownerless(), ctx()).await.unwrap();
    support::expect_err_contains(
        unrelated
            .fork(at.id, ownerless(), ctx())
            .await
            .map(|c| c.id),
        "is not visible",
    );
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn paginates_fork_aware_history_through_deep_ancestor_caps_and_same_commit_prefixes() {
    let setup = setup();
    let harness = open(memory(), &setup).await;
    let root = harness.root(None, ctx()).await.unwrap();
    append(&root, "r1").await;
    let root_id = root.id;
    let r = root
        .commit(
            move |tx| async move {
                let mut ids = Vec::new();
                for text in ["r2", "r3"] {
                    let mut draft = EntryDraft::new("message");
                    draft.model = Some(vec![
                        json!({"role": "user", "content": text, "timestamp": 1}),
                    ]);
                    ids.push(tx.append_entry(root_id, draft).await?);
                }
                Ok(ids)
            },
            ctx(),
        )
        .await
        .unwrap();
    let r2 = &r[0];
    let child = root.fork(r2.id, ownerless(), ctx()).await.unwrap();
    let c1 = append(&child, "c1").await;
    append(&child, "c2").await;
    let grandchild = child.fork(c1.id, ownerless(), ctx()).await.unwrap();
    append(&grandchild, "g1").await;

    assert_eq!(history(&root, None).await, ["r3", "r2", "r1"]);
    assert_eq!(history(&child, None).await, ["c2", "c1", "r2", "r1"]);
    assert_eq!(history(&grandchild, None).await, ["g1", "c1", "r2", "r1"]);
    // #10546
    assert_eq!(
        history(&grandchild, Some(ScanOrder::Ascending)).await,
        ["r1", "r2", "c1", "g1"]
    );
    let query = EntryQuery {
        min_entry_id: Some(r2.id),
        max_entry_id: Some(c1.id),
        ..EntryQuery::new(grandchild.id)
    };
    let bounded = grandchild.entries(query, 10, None, ctx()).await.unwrap();
    assert_eq!(
        bounded
            .items
            .iter()
            .map(|entry| entry.id)
            .collect::<Vec<_>>(),
        [c1.id, r2.id]
    );
    let message = define_entry("message").unwrap();
    assert!(message.is(Some(&bounded.items[0])));
    assert!(!message.is(None));
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn binds_commits_and_task_creation_to_the_conversation() {
    let setup = setup();
    let harness = open(memory(), &setup).await;
    let conversation = harness
        .create_conversation(ownerless(), ctx())
        .await
        .unwrap();
    let task = never_task("test.work");
    let task_id = {
        let task = task.clone();
        conversation
            .commit(
                move |tx| async move {
                    tx.create_task(
                        &task,
                        json!({"n": 1}),
                        TaskOptions::new(TaskOwnership::Conversation),
                    )
                    .await
                },
                ctx(),
            )
            .await
            .unwrap()
    };
    let record = harness
        .commit(move |tx| async move { tx.task(task_id).await }, ctx())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(record.conversation_id, conversation.id);
    let error = harness
        .commit(
            move |tx| async move {
                tx.create_task(
                    &task,
                    json!({"n": 2}),
                    TaskOptions::new(TaskOwnership::Conversation),
                )
                .await
            },
            ctx(),
        )
        .await;
    support::expect_err_contains(error, "requires options.conversationId");
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn runs_conversation_created_in_every_creating_commit_after_the_built_ins_and_before_agent_and_init(
) {
    let setup = setup();
    let seen: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let models: Models = setup.faux.clone();
    let mut options = HarnessOptions::new(models, setup.registry.clone());
    {
        let seen = seen.clone();
        options.conversation_created = Some(Arc::new(move |tx, conversation| {
            let seen = seen.clone();
            Box::pin(async move {
                let agent = pi_durable::harness::docs::read_doc::<AgentState>(
                    &tx,
                    agent_doc(),
                    conversation.id,
                )
                .await?;
                let cwd = agent.cwd.clone();
                seen.lock().push(format!(
                    "{}:{}:{}",
                    conversation.id,
                    if conversation.parent.is_none() {
                        "new"
                    } else {
                        "fork"
                    },
                    cwd.as_deref().unwrap_or("undefined")
                ));
                let draft = tx.doc(&NOTE_DOC, conversation.id).await?;
                let mut object = draft.get()?;
                if object["text"] == json!("") {
                    object.insert("text".into(), json!("created"));
                    draft.replace(object)?;
                }
                if cwd.as_deref() == Some("/fail") {
                    return Err(pi_durable::Error::msg("no"));
                }
                Ok(())
            })
        }));
    }
    let harness = Harness::open(memory(), options, ctx()).await.unwrap();
    let root = harness
        .root(
            Some(AgentChange {
                cwd: Change::Set("/root".into()),
                ..Default::default()
            }),
            ctx(),
        )
        .await
        .unwrap();
    // A creation with agent and init: the hook ran first, the agent change next, init last.
    let mut with_init = ownerless();
    with_init.agent = Some(AgentChange {
        cwd: Change::Set("/made".into()),
        ..Default::default()
    });
    {
        let seen = seen.clone();
        with_init.init = Some(Box::new(move |tx, id| {
            Box::pin(async move {
                let note = pi_durable::harness::docs::read_doc::<Value>(&tx, &NOTE_DOC, id).await?;
                let agent =
                    pi_durable::harness::docs::read_doc::<AgentState>(&tx, agent_doc(), id).await?;
                seen.lock().push(format!(
                    "init:{}:{}",
                    note["text"].as_str().unwrap(),
                    agent.cwd.unwrap()
                ));
                Ok(())
            })
        }));
    }
    let made = harness.create_conversation(with_init, ctx()).await.unwrap();
    // A raw creation in a commit, as in a tool, and a fork, which already has the asOf copies.
    let raw = harness
        .commit(
            move |tx| async move {
                Ok(tx
                    .create_conversation(ConversationOwnership::Ownerless)
                    .await?
                    .id)
            },
            ctx(),
        )
        .await
        .unwrap();
    let entry = append(&root, "hello").await;
    let fork = root.fork(entry.id, ownerless(), ctx()).await.unwrap();
    assert_eq!(
        *seen.lock(),
        [
            format!("{}:new:undefined", root.id),
            format!("{}:new:undefined", made.id),
            "init:created:/made".to_owned(),
            format!("{raw}:new:undefined"),
            format!("{}:fork:/root", fork.id),
        ]
    );
    assert_eq!(
        snapshot(&harness, &NOTE_DOC, raw).await,
        Some(json!({"text": "created"}))
    );
    // A throw fails the creating commit.
    root.configure(
        AgentChange {
            cwd: Change::Set("/fail".into()),
            ..Default::default()
        },
        ctx(),
    )
    .await
    .unwrap();
    root.fork(entry.id, ownerless(), ctx()).await.unwrap();
    let failing = append(&root, "after").await;
    support::expect_err_contains(
        root.fork(failing.id, ownerless(), ctx())
            .await
            .map(|c| c.id),
        "no",
    );
    harness.close(ctx()).await.unwrap();
}

// ---- Harness agent ----

#[tokio::test]
async fn replaces_whole_fields_clears_them_and_leaves_kept_fields_alone() {
    let setup = setup();
    install_tools(&setup, &["read", "bash", "edit"]);
    let harness = open(memory(), &setup).await;
    let root = harness.root(None, ctx()).await.unwrap();
    let offered = || agent_tools(&root);
    let agent = root.agent(ctx()).await.unwrap();
    assert_eq!(agent.thinking_level, "off");
    assert_eq!(offered().await, names(&["read", "bash", "edit"]));
    assert!(agent.model.is_none());

    root.configure(
        AgentChange {
            model: Change::Set(ModelRef::new("openai", "gpt")),
            thinking_level: Change::Set("medium".into()),
            ..Default::default()
        },
        ctx(),
    )
    .await
    .unwrap();
    root.configure(
        AgentChange {
            instructions: Change::Set("Be terse.".into()),
            ..Default::default()
        },
        ctx(),
    )
    .await
    .unwrap();
    assert_eq!(
        stored_agent(&harness, root.id).await,
        json!({"model": {"provider": "openai", "modelId": "gpt"}, "thinkingLevel": "medium", "instructions": "Be terse."})
    );
    root.configure(
        AgentChange {
            model: Change::Clear,
            instructions: Change::Clear,
            ..Default::default()
        },
        ctx(),
    )
    .await
    .unwrap();
    assert_eq!(
        stored_agent(&harness, root.id).await,
        json!({"thinkingLevel": "medium"})
    );

    let remove = |list: &[&str]| NamesChange::Edit {
        add: None,
        remove: Some(names(list)),
    };
    root.configure(
        AgentChange {
            tools: Change::Set(remove(&["edit"])),
            ..Default::default()
        },
        ctx(),
    )
    .await
    .unwrap();
    assert_eq!(offered().await, names(&["read", "bash"]));
    // A new filter replaces the old one: edit is offered again.
    root.configure(
        AgentChange {
            tools: Change::Set(remove(&["bash"])),
            ..Default::default()
        },
        ctx(),
    )
    .await
    .unwrap();
    assert_eq!(offered().await, names(&["read", "edit"]));
    root.configure(
        AgentChange {
            tools: Change::Set(NamesChange::List(names(&["edit", "read"]))),
            ..Default::default()
        },
        ctx(),
    )
    .await
    .unwrap();
    assert_eq!(offered().await, names(&["edit", "read"]));
    root.configure(
        AgentChange {
            tools: Change::Clear,
            ..Default::default()
        },
        ctx(),
    )
    .await
    .unwrap();
    assert_eq!(offered().await, names(&["read", "bash", "edit"]));
    // Names are stored without checking the registry.
    root.configure(
        AgentChange {
            tools: Change::Set(NamesChange::List(names(&["missing", "read"]))),
            ..Default::default()
        },
        ctx(),
    )
    .await
    .unwrap();
    let state: AgentState = serde_json::from_value(stored_agent(&harness, root.id).await).unwrap();
    assert_eq!(
        state.tools,
        Some(NameSelection::List(names(&["missing", "read"])))
    );
    assert_eq!(offered().await, names(&["read"]));
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn gives_conversations_created_through_tx_their_documents_empty_an_owner_copy_or_the_forks_as_of_copy(
) {
    let setup = setup();
    install_tools(&setup, &["read"]);
    let harness = open(memory(), &setup).await;
    let root = harness
        .root(
            Some(AgentChange {
                model: Change::Set(ModelRef::new("faux", "m")),
                instructions: Change::Set("Main role.".into()),
                cwd: Change::Set("/repo".into()),
                ..Default::default()
            }),
            ctx(),
        )
        .await
        .unwrap();
    let owner = never_task("test.owner");
    let ids = root
        .commit(
            move |tx| async move {
                let task_id = tx
                    .create_task(
                        &owner,
                        json!({}),
                        TaskOptions::new(TaskOwnership::Conversation),
                    )
                    .await?;
                let plain = tx
                    .create_conversation(ConversationOwnership::Ownerless)
                    .await?;
                let owned = tx
                    .create_conversation(ConversationOwnership::Task(task_id))
                    .await?;
                // The copy exists when create_conversation() returns, so a configure() in the same callback overrides it.
                let copy =
                    pi_durable::harness::docs::read_doc::<AgentState>(&tx, agent_doc(), owned.id)
                        .await?;
                assert_eq!(copy.cwd.as_deref(), Some("/repo"));
                configure(
                    &tx,
                    owned.id,
                    &AgentChange {
                        cwd: Change::Set("/worktree".into()),
                        ..Default::default()
                    },
                )
                .await?;
                Ok((task_id, plain.id, owned.id))
            },
            ctx(),
        )
        .await
        .unwrap();
    let (task_id, plain, owned) = ids;
    assert_eq!(stored_agent(&harness, plain).await, json!({}));
    assert_eq!(snapshot(&harness, live_doc(), plain).await, Some(json!({})));
    assert!(is_uuid_v7(&session_id(&harness, plain).await));
    assert_ne!(
        session_id(&harness, owned).await,
        session_id(&harness, root.id).await
    );
    assert_eq!(
        stored_agent(&harness, owned).await,
        json!({"model": {"provider": "faux", "modelId": "m"}, "instructions": "Main role.", "cwd": "/worktree"})
    );

    // A later owner change does not reach the child.
    root.configure(
        AgentChange {
            thinking_level: Change::Set("high".into()),
            ..Default::default()
        },
        ctx(),
    )
    .await
    .unwrap();
    assert!(stored_agent(&harness, owned)
        .await
        .get("thinkingLevel")
        .is_none());

    // A task-owned fork keeps its as-of copy of its fork parent, not its owner's agent.
    let at = root
        .commit(
            move |tx| async move { Ok(tx.append_entry(plain, EntryDraft::new("note")).await?.id) },
            ctx(),
        )
        .await
        .unwrap();
    let fork = root
        .commit(
            move |tx| async move {
                Ok(tx
                    .fork_conversation(plain, at, ConversationOwnership::Task(task_id))
                    .await?
                    .id)
            },
            ctx(),
        )
        .await
        .unwrap();
    assert_eq!(stored_agent(&harness, fork).await, json!({}));
    assert_eq!(snapshot(&harness, live_doc(), fork).await, Some(json!({})));
    assert_ne!(
        session_id(&harness, fork).await,
        session_id(&harness, plain).await
    );
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn reads_an_absent_agent_for_conversations_a_plain_session_created_without_writing() {
    let setup = setup();
    install_tools(&setup, &["read"]);
    let storage = ControlledStorage::new();
    let id = create_session(storage.clone(), SessionOptions::default())
        .commit(
            |tx| async move {
                Ok(tx
                    .create_conversation(ConversationOwnership::Ownerless)
                    .await?
                    .id)
            },
            ctx(),
        )
        .await
        .unwrap();
    let harness = open(storage.clone(), &setup).await;
    let raw = harness.conversation(id, ctx()).await.unwrap().unwrap();
    assert_eq!(snapshot(&harness, live_doc(), id).await, None);
    let commits = storage.commit_count();
    let agent = raw.agent(ctx()).await.unwrap();
    assert_eq!(agent.thinking_level, "off");
    assert_eq!(
        agent
            .tools
            .iter()
            .map(|tool| tool.name.clone())
            .collect::<Vec<_>>(),
        names(&["read"])
    );
    assert_eq!(storage.commit_count(), commits);
    raw.configure(
        AgentChange {
            thinking_level: Change::Set("low".into()),
            ..Default::default()
        },
        ctx(),
    )
    .await
    .unwrap();
    assert_eq!(
        stored_agent(&harness, id).await,
        json!({"thinkingLevel": "low"})
    );
    harness.close(ctx()).await.unwrap();
}

// ---- Harness lifecycle ----

#[tokio::test]
async fn returns_stateless_handles_and_rejects_operations_after_close() {
    let setup = setup();
    let harness = open(memory(), &setup).await;
    let root = harness.root(None, ctx()).await.unwrap();
    let again = harness.root(None, ctx()).await.unwrap();
    assert_eq!(again.id, root.id);
    harness.close(ctx()).await.unwrap();
    support::expect_err_contains(harness.root(None, ctx()).await.map(|c| c.id), "is closed");
    support::expect_err_contains(
        harness
            .create_conversation(ownerless(), ctx())
            .await
            .map(|c| c.id),
        "is closed",
    );
    support::expect_err_contains(
        harness
            .conversation(root.id, ctx())
            .await
            .map(|c| c.map(|c| c.id)),
        "is closed",
    );
}

#[tokio::test]
async fn forwards_generic_session_document_apis() {
    let setup = setup();
    let harness = open(memory(), &setup).await;
    let root = harness.root(None, ctx()).await.unwrap();
    let root_id = root.id;
    let entry = root
        .commit(
            move |tx| async move {
                set_note(&tx, root_id, "first").await?;
                let mut draft = EntryDraft::new("message");
                draft.model = Some(vec![
                    json!({"role": "user", "content": "m", "timestamp": 1}),
                ]);
                tx.append_entry(root_id, draft).await
            },
            ctx(),
        )
        .await
        .unwrap();
    harness
        .commit(
            move |tx| async move { set_note(&tx, root_id, "second").await },
            ctx(),
        )
        .await
        .unwrap();
    assert_eq!(
        snapshot(&harness, &NOTE_DOC, root.id).await,
        Some(json!({"text": "second"}))
    );
    let as_of = harness
        .session()
        .snapshot_as_of(&NOTE_DOC, root.id, entry.id, ctx())
        .await
        .unwrap();
    assert_eq!(as_of, Some(json!({"text": "first"})));
    let state = harness
        .session()
        .document_state(&NOTE_DOC, root.id, ctx())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        state.value().map(|value| (*value).clone()),
        Some(json!({"text": "second"}))
    );
    state.dispose();
    let _ = EntryId(0);
    harness.close(ctx()).await.unwrap();
}

#[allow(dead_code)]
fn unused(_: ToolRegistration) {}
