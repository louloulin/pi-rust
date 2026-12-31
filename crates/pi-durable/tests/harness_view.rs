//! Port of `test/harness-view.test.ts`: conversation view mounts (`Conversation::view_state` / `watch`).
//!
//! Not ported: the reference-identity assertions of "shares unchanged parts between revisions" (`toBe` on `entries` and
//! document objects: revisions are `serde_json::Value`s rebuilt along the changed path, deviation H8); the rest of that
//! case (operations, skipping commits that touch nothing mounted) is kept.

mod harness_support;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use harness_support::*;
use parking_lot::Mutex;
use pi_chord::context::{with_abort_signal, AbortController, Context};
use pi_chord::delta::{apply_immutable, Op};
use pi_durable::documents::define_doc;
use pi_durable::harness::agent::agent_doc;
use pi_durable::harness::inbox::inbox_doc;
use pi_durable::harness::live::live_doc;
use pi_durable::harness::provider::provider_doc;
use pi_durable::harness::usage::usage_doc;
use pi_durable::harness::{
    AgentChange, Change, Conversation, ConversationCreateOptions, ConversationView, Harness,
    SubmissionDraft,
};
use pi_durable::session::CommittedWatch;
use pi_durable::types::{
    ConversationOwnership, DocumentSemantics, EntryDraft, ForkPolicy, HistoryPolicy, JsonObject,
    WatchEnd,
};
use serde_json::{json, Value};

const MOUNTED: [&str; 5] = ["pi.agent", "pi.inbox", "pi.live", "pi.provider", "pi.usage"];

type Frames = Arc<Mutex<Vec<(Arc<Value>, Vec<Value>, Vec<Op>)>>>;

struct Recording {
    watch: CommittedWatch,
    initial: Arc<Value>,
    frames: Frames,
}

/// Start a watch of `conversation` that records its acquisition revision and every delivered frame.
async fn record(conversation: &Conversation) -> Recording {
    let watch = conversation.watch(ctx()).await.unwrap();
    let initial = watch.value().unwrap();
    let frames: Frames = Arc::new(Mutex::new(Vec::new()));
    let sink = frames.clone();
    watch
        .start(move |value, ops, _| {
            let sink = sink.clone();
            Box::pin(async move {
                sink.lock()
                    .push((value.unwrap(), ops.iter().map(Op::to_json).collect(), ops));
                Ok(())
            })
        })
        .unwrap();
    Recording {
        watch,
        initial,
        frames,
    }
}

/// A freshly built view of `conversation`, for comparing with an advanced one.
async fn fresh(conversation: &Conversation) -> Arc<Value> {
    let state = conversation.view_state(ctx()).await.unwrap();
    let value = state.value().unwrap();
    state.dispose();
    value
}

/// The view as committed state defines it, read without any mount.
async fn committed(harness: &Harness, conversation: &Conversation, record: &Value) -> Value {
    let mut docs = serde_json::Map::new();
    for token in [
        agent_doc(),
        live_doc(),
        inbox_doc(),
        provider_doc(),
        usage_doc(),
    ] {
        let value = harness
            .session()
            .snapshot(token, conversation.id, ctx())
            .await
            .unwrap();
        if let Some(value) = value {
            docs.insert(token.definition.kind.clone(), (*value).clone());
        }
    }
    json!({
        "conversation": record,
        "entries": serde_json::to_value(conversation.context(ctx(), None).await.unwrap().entries).unwrap(),
        "docs": docs,
    })
}

/// Replay every frame's operations from `initial`, checking each delivered revision on the way.
fn replay(initial: &Value, frames: &[(Arc<Value>, Vec<Value>, Vec<Op>)]) -> Value {
    let mut value = initial.clone();
    for (frame, _, ops) in frames {
        value = apply_immutable(Some(value), ops).unwrap();
        assert_eq!(&value, &**frame);
    }
    value
}

/// Let watch callbacks, which run after the commit, catch up.
async fn drained() {
    tokio::time::sleep(Duration::from_millis(20)).await;
}

fn entry_kinds(value: &Value) -> Vec<String> {
    value["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["kind"].as_str().unwrap().to_owned())
        .collect()
}

async fn note(conversation: &Conversation, kind: &'static str) -> pi_durable::types::EntryRecord {
    let id = conversation.id;
    conversation
        .commit(
            move |tx| async move { tx.append_entry(id, EntryDraft::new(kind)).await },
            ctx(),
        )
        .await
        .unwrap()
}

fn touches(harness: &Harness, conversation: &Conversation) -> Arc<AtomicUsize> {
    let counter = Arc::new(AtomicUsize::new(0));
    let count = counter.clone();
    let id = conversation.id;
    let _ = harness
        .session()
        .subscribe_commits(move |publication, _| {
            let touched = publication.changes.iter().any(|change| match change {
                pi_durable::types::CommitChange::Entry(entry) => entry.conversation_id == id,
                pi_durable::types::CommitChange::Document(
                    pi_durable::types::DocumentCommitChange::Document {
                        record,
                        conversation_id,
                        ops,
                        ..
                    },
                ) => {
                    *conversation_id == Some(id)
                        && MOUNTED.contains(&record.kind.as_str())
                        && !ops.is_empty()
                }
                _ => false,
            });
            if touched {
                count.fetch_add(1, Ordering::SeqCst);
            }
        })
        .unwrap();
    counter
}

#[tokio::test]
async fn hydrates_the_active_entries_and_the_built_in_documents() {
    let setup = setup();
    setup.faux.respond([assistant("hello")]);
    let (harness, root) = open_chat(memory(), &setup).await;
    root.submit(SubmissionDraft::input("hi"), ctx())
        .await
        .unwrap()
        .wait(ctx())
        .await
        .unwrap();
    let view = fresh(&root).await;
    assert_eq!(view["conversation"], json!({"id": root.id}));
    assert_eq!(
        view["entries"],
        serde_json::to_value(all_entries(&root).await).unwrap()
    );
    let mut keys: Vec<String> = view["docs"].as_object().unwrap().keys().cloned().collect();
    keys.sort();
    assert_eq!(keys, MOUNTED);
    assert_eq!(view["docs"]["pi.live"], json!({}));
    assert_eq!(view["docs"]["pi.inbox"], json!({"items": []}));
    let typed = ConversationView::from_value(&view).unwrap();
    assert_eq!(typed.entries.len(), 2);
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn publishes_one_frame_per_touching_commit_whose_operations_rebuild_every_revision() {
    let setup = setup();
    setup.faux.respond([assistant("a longer answer")]);
    let (harness, root) = open_chat(memory(), &setup).await;
    let recording = record(&root).await;
    let touching = touches(&harness, &root);
    let submission = root
        .submit(SubmissionDraft::input("hi"), ctx())
        .await
        .unwrap();
    submission.wait(ctx()).await.unwrap();
    harness.wait_for_idle(ctx()).await.unwrap();
    drained().await;
    let frames = recording.frames.lock().clone();
    assert_eq!(frames.len(), touching.load(Ordering::SeqCst));
    let rebuilt = replay(&recording.initial, &frames);
    assert_eq!(
        rebuilt,
        committed(&harness, &root, &recording.initial["conversation"]).await
    );
    assert!(frames[0].1.iter().any(|op| op[0] == "p"
        && op[1] == json!(["entries"])
        && op[2] == 0
        && op[3] == 0
        && op[4][0]["kind"] == "pi.user"));
    // Document operations keep their exact shape under the mount path.
    let all: Vec<&Value> = frames.iter().flat_map(|frame| frame.1.iter()).collect();
    assert!(all.contains(&&json!(["s", ["docs", "pi.live", "generation"], {"attempt": 1}])));
    recording.watch.stop().await;
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn skips_commits_that_touch_nothing_mounted() {
    let setup = setup();
    let (harness, root) = open_chat(memory(), &setup).await;
    let other = harness
        .create_conversation(
            ConversationCreateOptions::new(ConversationOwnership::Ownerless),
            ctx(),
        )
        .await
        .unwrap();
    let recording = record(&root).await;
    note(&other, "note").await;
    root.configure(
        AgentChange {
            thinking_level: Change::Set("high".into()),
            ..Default::default()
        },
        ctx(),
    )
    .await
    .unwrap();
    note(&root, "note").await;
    drained().await;
    let frames = recording.frames.lock().clone();
    assert_eq!(frames.len(), 2);
    assert_eq!(
        frames[0].1,
        vec![json!(["s", ["docs", "pi.agent", "thinkingLevel"], "high"])]
    );
    assert_eq!(frames[0].0["entries"], recording.initial["entries"]);
    assert_eq!(
        frames[0].0["docs"]["pi.live"],
        recording.initial["docs"]["pi.live"]
    );
    assert_eq!(frames[1].0["docs"], frames[0].0["docs"]);
    recording.watch.stop().await;
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn cuts_the_entries_at_a_head_marker_keeping_the_entries_from_its_head() {
    let (harness, root) = open_chat(memory(), &setup()).await;
    note(&root, "a").await;
    let b = note(&root, "b").await;
    note(&root, "c").await;
    let recording = record(&root).await;
    let id = root.id;
    let summary = root
        .commit(
            move |tx| async move {
                let mut draft = EntryDraft::new("summary");
                draft.head = Some(pi_durable::types::DraftHead::Entry(b.id));
                tx.append_entry(id, draft).await
            },
            ctx(),
        )
        .await
        .unwrap();
    note(&root, "d").await;
    root.reset(None, ctx()).await.unwrap();
    drained().await;
    let frames = recording.frames.lock().clone();
    let kinds: Vec<Vec<String>> = frames.iter().map(|frame| entry_kinds(&frame.0)).collect();
    assert_eq!(
        kinds,
        vec![
            vec!["summary", "b", "c"],
            vec!["summary", "b", "c", "d"],
            vec!["pi.reset"]
        ]
    );
    assert_eq!(
        frames[0].1,
        vec![json!([
            "p",
            ["entries"],
            0,
            1,
            [serde_json::to_value(&summary).unwrap()]
        ])]
    );
    assert_eq!(
        replay(&recording.initial, &frames),
        committed(&harness, &root, &recording.initial["conversation"]).await
    );
    recording.watch.stop().await;
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn keeps_only_mounted_entries_for_a_raw_head_write_that_targets_before_the_active_range() {
    let (harness, root) = open_chat(memory(), &setup()).await;
    let old = note(&root, "old").await;
    root.reset(None, ctx()).await.unwrap();
    let recording = record(&root).await;
    let id = root.id;
    root.commit(
        move |tx| async move {
            let mut draft = EntryDraft::new("summary");
            draft.head = Some(pi_durable::types::DraftHead::Entry(old.id));
            tx.append_entry(id, draft).await
        },
        ctx(),
    )
    .await
    .unwrap();
    drained().await;
    // Model context now starts at `old` again, but the mount never held it; a rebuilt mount shows it.
    assert_eq!(entry_kinds(&recording.frames.lock()[0].0), vec!["summary"]);
    recording.watch.stop().await;
    assert_eq!(entry_kinds(&*fresh(&root).await), vec!["summary", "old"]);
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn cuts_a_forks_view_into_its_inherited_entries() {
    let (harness, root) = open_chat(memory(), &setup()).await;
    let a = note(&root, "a").await;
    let b = note(&root, "b").await;
    let fork = root
        .fork(
            b.id,
            ConversationCreateOptions::new(ConversationOwnership::Ownerless),
            ctx(),
        )
        .await
        .unwrap();
    let recording = record(&fork).await;
    let id = fork.id;
    fork.commit(
        move |tx| async move {
            let mut draft = EntryDraft::new("summary");
            draft.head = Some(pi_durable::types::DraftHead::Entry(b.id));
            tx.append_entry(id, draft).await
        },
        ctx(),
    )
    .await
    .unwrap();
    drained().await;
    let ids: Vec<u64> = recording.initial["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["id"].as_u64().unwrap())
        .collect();
    assert_eq!(ids, vec![a.id.0 as u64, b.id.0 as u64]);
    let frames = recording.frames.lock().clone();
    assert_eq!(entry_kinds(&frames[0].0), vec!["summary", "b"]);
    assert_eq!(
        *frames[0].0,
        committed(&harness, &fork, &recording.initial["conversation"]).await
    );
    recording.watch.stop().await;
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn shows_a_forks_inherited_entries_and_follows_only_the_forks_own_commits() {
    let (harness, root) = open_chat(memory(), &setup()).await;
    let first = note(&root, "first").await;
    let fork = root
        .fork(
            first.id,
            ConversationCreateOptions::new(ConversationOwnership::Ownerless),
            ctx(),
        )
        .await
        .unwrap();
    let recording = record(&fork).await;
    assert_eq!(entry_kinds(&recording.initial), vec!["first"]);
    assert_eq!(
        recording.initial["conversation"]["parent"],
        json!({"conversationId": root.id, "at": first.id})
    );
    note(&root, "parent").await;
    note(&fork, "child").await;
    drained().await;
    let frames = recording.frames.lock().clone();
    assert_eq!(
        frames
            .iter()
            .map(|frame| entry_kinds(&frame.0))
            .collect::<Vec<_>>(),
        vec![vec!["first", "child"]]
    );
    recording.watch.stop().await;
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn unmounts_a_retired_document_and_mounts_its_recreation_whole() {
    let (harness, root) = open_chat(memory(), &setup()).await;
    let recording = record(&root).await;
    let id = root.id;
    root.commit(
        move |tx| async move { tx.retire_doc(live_doc(), id).await },
        ctx(),
    )
    .await
    .unwrap();
    root.commit(
        move |tx| async move {
            let draft = tx.doc(live_doc(), id).await?;
            let mut value = draft.get()?;
            value.insert("tools".into(), json!([]));
            draft.replace(value)
        },
        ctx(),
    )
    .await
    .unwrap();
    drained().await;
    let frames = recording.frames.lock().clone();
    assert_eq!(
        frames
            .iter()
            .map(|frame| frame.1.clone())
            .collect::<Vec<_>>(),
        vec![
            vec![json!(["d", ["docs", "pi.live"]])],
            vec![json!(["s", ["docs", "pi.live"], {"tools": []}])]
        ]
    );
    assert!(frames[0].0["docs"].get("pi.live").is_none());
    recording.watch.stop().await;
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn replaces_undelivered_frames_with_the_newest_view_after_100_pending_frames() {
    let (harness, root) = open_chat(memory(), &setup()).await;
    let watch = root.watch(ctx()).await.unwrap();
    for _ in 0..101 {
        note(&root, "note").await;
    }
    let frames: Frames = Arc::new(Mutex::new(Vec::new()));
    let sink = frames.clone();
    watch
        .start(move |value, ops, _| {
            let sink = sink.clone();
            Box::pin(async move {
                sink.lock()
                    .push((value.unwrap(), ops.iter().map(Op::to_json).collect(), ops));
                Ok(())
            })
        })
        .unwrap();
    drained().await;
    let frames = frames.lock().clone();
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0].1, vec![json!(["r", &*frames[0].0])]);
    assert_eq!(frames[0].0["entries"].as_array().unwrap().len(), 101);
    watch.stop().await;
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn keeps_states_and_watches_independent_and_remounts_after_the_last_one_detaches() {
    let (harness, root) = open_chat(memory(), &setup()).await;
    let state = root.view_state(ctx()).await.unwrap();
    let recording = record(&root).await;
    note(&root, "one").await;
    drained().await;
    assert_eq!(entry_kinds(&state.value().unwrap()), vec!["one"]);
    recording.watch.stop().await;
    assert_eq!(recording.frames.lock().len(), 1);
    note(&root, "two").await;
    drained().await;
    assert_eq!(entry_kinds(&state.value().unwrap()), vec!["one", "two"]);
    let last = state.value().unwrap();
    state.dispose();
    // No observer is left, so the mount was dropped: a new observer builds a new revision from committed state.
    let rebuilt = fresh(&root).await;
    assert_eq!(*rebuilt, *last);
    assert!(!Arc::ptr_eq(&rebuilt, &last));
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn ends_states_and_watches_at_close_and_rejects_later_acquisition() {
    let (harness, root) = open_chat(memory(), &setup()).await;
    let watch = root.watch(ctx()).await.unwrap();
    let state = root.view_state(ctx()).await.unwrap();
    harness.close(ctx()).await.unwrap();
    assert!(matches!(watch.closed().await, WatchEnd::SessionClosed));
    assert_eq!(state.value().unwrap()["entries"], json!([]));
    assert!(root.watch(ctx()).await.is_err());
    assert!(root.view_state(ctx()).await.is_err());
}

#[tokio::test]
async fn rejects_an_acquisition_cancelled_while_it_waits_for_the_session_line() {
    let (harness, root) = open_chat(memory(), &setup()).await;
    let release = Arc::new(tokio::sync::Notify::new());
    let gate = release.clone();
    let blocking = tokio::spawn({
        let root = root.clone();
        async move {
            root.commit(
                move |_tx| async move {
                    gate.notified().await;
                    Ok(())
                },
                ctx(),
            )
            .await
        }
    });
    tokio::time::sleep(Duration::from_millis(20)).await;
    let controller = AbortController::new();
    let cancelled_context: Context = with_abort_signal(controller.signal(), ctx());
    let acquisition = tokio::spawn({
        let root = root.clone();
        async move { root.watch(&cancelled_context).await.map(|_| ()) }
    });
    tokio::time::sleep(Duration::from_millis(20)).await;
    controller.abort("cancelled");
    release.notify_one();
    blocking.await.unwrap().unwrap();
    assert!(acquisition.await.unwrap().is_err());
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn shares_one_mount_between_concurrent_observers_and_isolates_a_failing_listener() {
    let (harness, root) = open_chat(memory(), &setup()).await;
    let failing = root.watch(ctx()).await.unwrap();
    let recording = record(&root).await;
    let shared = root.view_state(ctx()).await.unwrap();
    assert!(Arc::ptr_eq(
        &failing.value().unwrap(),
        &shared.value().unwrap()
    ));
    shared.dispose();
    failing
        .start(|_, _, _| Box::pin(async { Err(pi_durable::Error::msg("listener failed")) }))
        .unwrap();
    note(&root, "one").await;
    note(&root, "two").await;
    drained().await;
    assert!(matches!(failing.closed().await, WatchEnd::ListenerError(_)));
    assert_eq!(recording.frames.lock().len(), 2);
    recording.watch.stop().await;
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn publishes_one_frame_for_a_commit_that_appends_several_entries_and_edits_a_document() {
    let (harness, root) = open_chat(memory(), &setup()).await;
    let other = define_doc(
        "app.other",
        1,
        DocumentSemantics::Conversation {
            history: HistoryPolicy::Latest,
            fork: ForkPolicy::Initial,
        },
        || {
            let mut object = JsonObject::new();
            object.insert("n".into(), json!(0));
            object
        },
    )
    .build()
    .unwrap();
    let recording = record(&root).await;
    let id = root.id;
    root.commit(
        move |tx| async move {
            tx.append_entry(id, EntryDraft::new("a")).await?;
            let draft = tx.doc(live_doc(), id).await?;
            let mut value = draft.get()?;
            value.insert("tools".into(), json!([]));
            draft.replace(value)?;
            tx.append_entry(id, EntryDraft::new("b")).await?;
            Ok(())
        },
        ctx(),
    )
    .await
    .unwrap();
    // A document that is not mounted publishes nothing.
    root.commit(
        move |tx| async move {
            let draft = tx.doc(&other, id).await?;
            let mut value = draft.get()?;
            value.insert("n".into(), json!(1));
            draft.replace(value)
        },
        ctx(),
    )
    .await
    .unwrap();
    drained().await;
    let frames = recording.frames.lock().clone();
    assert_eq!(frames.len(), 1);
    assert_eq!(entry_kinds(&frames[0].0), vec!["a", "b"]);
    assert_eq!(
        replay(&recording.initial, &frames),
        committed(&harness, &root, &recording.initial["conversation"]).await
    );
    recording.watch.stop().await;
    harness.close(ctx()).await.unwrap();
}
