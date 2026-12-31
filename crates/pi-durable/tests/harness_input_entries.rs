//! Port of `test/harness-input-entries.test.ts`: inputs placed as application entries, and data-only writes appended at
//! once (#10407).
//!
//! Not ported or reduced:
//! - "rejects an input entry whose kind is not a non-empty string": the non-string kind (`123`) is a compile-time
//!   error in Rust; the empty, `pi.user` and `pi.compaction` kinds are ported.
//! - "takes only kind and data from an untyped caller's entry": `InputEntry` has only `kind` and `data`, so forged
//!   `model`/`head`/`edits` cannot be passed; the case is reduced to checking the queued inbox item and the placed
//!   entry carry exactly the kind and the content's one user message.
//! - "keeps a queued input's entry across reopen" runs over `MemoryStorage::reopen` instead of SQLite.
//! - The `setup.now` clock case uses a local `open_chat_at`.

mod harness_support;

use std::sync::Arc;

use harness_support::*;
use parking_lot::Mutex;
use pi_durable::harness::inbox::{inbox_doc, InboxState};
use pi_durable::harness::live::{live_doc, LiveState};
use pi_durable::harness::{
    section, AgentChange, AgentEvent, Change, Conversation, ConversationAbortOptions, Extension,
    Harness, HarnessOptions, InputEntry, ModelRef, Models, SubmissionDraft, ToolExecutionResult,
    ToolRegistration, WhenBusy,
};
use pi_durable::storage::MemoryStorage;
use pi_durable::types::{
    ContextEdit, ContextEditAction, EntryDraft, EntryRecord, Storage, SubmissionStatus,
};
use pi_durable::Error;
use serde_json::{json, Value};
use tokio::sync::Notify;

async fn open_chat_at(
    storage: Arc<dyn Storage>,
    setup: &Setup,
    now: u64,
) -> (Harness, Conversation) {
    let models: Models = setup.faux.clone();
    let settings = setup.settings.clone();
    let mut options = HarnessOptions::new(models, setup.registry.clone());
    options.settings = Some(Arc::new(move || settings.lock().clone()));
    options.now = Some(Arc::new(move || now));
    let harness = Harness::open(storage, options, ctx())
        .await
        .expect("open harness");
    let root = harness
        .root(
            Some(AgentChange {
                model: Change::Set(ModelRef::new("faux", "faux")),
                ..Default::default()
            }),
            ctx(),
        )
        .await
        .expect("root");
    (harness, root)
}

/// A faux response held until released; the run is busy once the model received its `n`th request.
fn gated(message: Value) -> (Step, Arc<Notify>) {
    let release = Arc::new(Notify::new());
    (Step::Gated(release.clone(), message), release)
}

async fn reached(setup: &Setup, n: usize) {
    wait_for(|| async { setup.faux.calls() >= n }).await;
}

/// Register a `hold` tool whose calls wait for `gate`.
fn hold_tool(setup: &Setup, gate: Arc<tokio::sync::watch::Sender<bool>>) {
    let tool = ToolRegistration::new(
        "hold",
        "Waits for the test",
        json!({"type": "object", "properties": {}}),
        move |_, _, _| {
            let mut receiver = gate.subscribe();
            async move {
                let _ = receiver.wait_for(|open| *open).await;
                Ok(ToolExecutionResult::text("held"))
            }
        },
    );
    install(&setup.registry, Extension::new("tool:hold").with_tool(tool));
}

fn hold_call() -> Value {
    assistant_calls("", &[("c1", "hold", json!({}))])
}

async fn live(harness: &Harness, root: &Conversation) -> LiveState {
    harness
        .session()
        .snapshot_as::<LiveState>(live_doc(), root.id, ctx())
        .await
        .unwrap()
        .unwrap()
}

async fn inbox_items(harness: &Harness, root: &Conversation) -> Vec<Value> {
    let state = harness
        .session()
        .snapshot_as::<InboxState>(inbox_doc(), root.id, ctx())
        .await
        .unwrap()
        .unwrap();
    state
        .items
        .iter()
        .map(|item| serde_json::to_value(item).unwrap())
        .collect()
}

async fn tool_running(harness: &Harness, root: &Conversation) {
    wait_for(|| async {
        live(harness, root)
            .await
            .tools
            .is_some_and(|tools| tools.first().is_some_and(|slot| slot.status == "running"))
    })
    .await;
}

/// Kind, application data, and model text of each entry, skipping system entries.
fn transcript(entries: &[EntryRecord]) -> Vec<Value> {
    entries
        .iter()
        .filter(|entry| entry.kind != "pi.system")
        .map(|entry| {
            let message = entry.model.as_ref().and_then(|model| model.first());
            // Upstream `textOf`: the first text block, or nothing for a message
            // without one (a tool-only assistant message).
            let text = message
                .filter(|message| message["role"] != "toolResult")
                .and_then(|message| match &message["content"] {
                    Value::String(text) => Some(text.clone()),
                    Value::Array(blocks) => blocks
                        .iter()
                        .find(|block| block["type"] == "text")
                        .and_then(|block| block["text"].as_str())
                        .map(str::to_string),
                    _ => None,
                });
            let mut row = vec![json!(entry.kind)];
            if let Some(data) = &entry.data {
                if !entry.kind.starts_with("pi.") {
                    row.push(data.clone());
                }
            }
            if let Some(text) = text {
                row.push(json!(text));
            }
            Value::Array(row)
        })
        .collect()
}

fn roles(requests: &[Vec<Value>]) -> Vec<Vec<String>> {
    requests
        .iter()
        .map(|messages| messages.iter().map(describe).collect())
        .collect()
}

fn mention(text: &str) -> InputEntry {
    InputEntry {
        kind: "chat.mention".into(),
        data: Some(json!({"author": "ann", "text": text})),
    }
}

fn data_write(kind: &str, data: Value) -> SubmissionDraft {
    let mut entry = EntryDraft::new(kind);
    entry.data = Some(data);
    SubmissionDraft::write(entry)
}

#[tokio::test]
async fn places_an_idle_input_as_its_entry_with_the_content_as_its_user_message() {
    let setup = setup();
    setup.faux.respond([assistant("hi ann")]);
    let (harness, root) = open_chat_at(memory(), &setup, 42).await;
    let submission = root
        .submit(
            SubmissionDraft::input("ann: hi").with_entry(mention("hi")),
            ctx(),
        )
        .await
        .unwrap();
    let settled = submission.wait(ctx()).await.unwrap();
    let entries = all_entries(&root).await;
    assert_eq!(
        transcript(&entries),
        [
            json!(["chat.mention", {"author": "ann", "text": "hi"}, "ann: hi"]),
            json!(["pi.assistant", "hi ann"])
        ]
    );
    let placed = entries
        .iter()
        .find(|entry| entry.kind == "chat.mention")
        .unwrap();
    assert_eq!(
        placed.model,
        Some(vec![
            json!({"role": "user", "content": "ann: hi", "timestamp": 42})
        ])
    );
    assert_eq!(settled.status, SubmissionStatus::Done);
    assert_eq!(settled.entry, Some(placed.id));
    assert_eq!(settled.answer, Some(entries.last().unwrap().id));
    assert_eq!(
        roles(&setup.faux.requests()),
        [vec!["user:ann: hi".to_owned()]]
    );
    // The context of a fork at the input is the same as for a pi.user entry.
    let view = root.context(ctx(), Some(placed.id)).await.unwrap();
    let non_system: Vec<Value> = view
        .messages
        .into_iter()
        .filter(|message| message["role"] != "system")
        .collect();
    assert_eq!(Some(non_system), placed.model);
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn rejects_an_input_entry_whose_kind_is_empty_or_starts_with_pi_writing_nothing() {
    let setup = setup();
    let (harness, root) = open_chat(memory(), &setup).await;
    let before = all_entries(&root).await.len();
    for kind in ["", "pi.user", "pi.compaction"] {
        let draft = SubmissionDraft::input("x").with_entry(InputEntry {
            kind: kind.into(),
            data: None,
        });
        let error = root.submit(draft, ctx()).await.map(|_| ()).unwrap_err();
        assert!(
            error.to_string().contains("An input entry's kind must be"),
            "{error}"
        );
        assert!(matches!(error, Error::Type(_)));
    }
    assert_eq!(all_entries(&root).await.len(), before);
    assert_eq!(live(&harness, &root).await, LiveState::default());
    // Writes keep their kinds: reset() writes pi.reset.
    root.reset(None, ctx()).await.unwrap();
    assert_eq!(all_entries(&root).await.last().unwrap().kind, "pi.reset");
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn an_input_entry_carries_only_its_kind_and_data_and_the_contents_user_message() {
    let setup = setup();
    let (first, release) = gated(assistant("first"));
    setup.faux.respond([assistant("idle")]);
    setup.faux.push(first);
    setup.faux.push(Step::Message(assistant("queued")));
    let (harness, root) = open_chat(memory(), &setup).await;
    let draft = |content: &str| {
        SubmissionDraft::input(content).with_entry(InputEntry {
            kind: "chat.mention".into(),
            data: None,
        })
    };
    root.submit(draft("idle"), ctx())
        .await
        .unwrap()
        .wait(ctx())
        .await
        .unwrap();
    root.submit(SubmissionDraft::input("a"), ctx())
        .await
        .unwrap();
    reached(&setup, 2).await;
    let queued = root.submit(draft("later"), ctx()).await.unwrap();
    assert_eq!(
        inbox_items(&harness, &root).await.last().unwrap(),
        &json!({"id": queued.id, "mode": "followUp", "content": "later", "entry": {"kind": "chat.mention"}})
    );
    release.notify_one();
    queued.wait(ctx()).await.unwrap();
    let mentions: Vec<EntryRecord> = all_entries(&root)
        .await
        .into_iter()
        .filter(|entry| entry.kind == "chat.mention")
        .collect();
    let summary: Vec<(Option<u64>, bool, String, usize)> = mentions
        .iter()
        .map(|entry| {
            (
                entry.head.map(|head| head.0),
                entry.edits.is_some(),
                text_of(&entry.model.as_ref().unwrap()[0]),
                entry.model.as_ref().unwrap().len(),
            )
        })
        .collect();
    assert_eq!(
        summary,
        [
            (None, false, "idle".to_owned(), 1),
            (None, false, "later".to_owned(), 1)
        ]
    );
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn queues_busy_inputs_with_their_entries_in_the_inbox_and_places_them_as_those_entries_at_boundaries(
) {
    let setup = setup();
    let gate = Arc::new(tokio::sync::watch::channel(false).0);
    hold_tool(&setup, gate.clone());
    setup.faux.respond([
        hold_call(),
        assistant("after tools"),
        assistant("follow-up"),
    ]);
    let (harness, root) = open_chat(memory(), &setup).await;
    let input = root
        .submit(SubmissionDraft::input("a"), ctx())
        .await
        .unwrap();
    tool_running(&harness, &root).await;
    let steer = root
        .submit(
            SubmissionDraft::input("s")
                .with_entry(mention("s"))
                .with_when_busy(WhenBusy::Steer)
                .with_request_id("r-s"),
            ctx(),
        )
        .await
        .unwrap();
    let follow_up = root
        .submit(
            SubmissionDraft::input("f")
                .with_entry(InputEntry {
                    kind: "p2.input".into(),
                    data: None,
                })
                .with_when_busy(WhenBusy::FollowUp),
            ctx(),
        )
        .await
        .unwrap();
    assert_eq!(
        inbox_items(&harness, &root).await,
        [
            json!({"id": steer.id, "mode": "steer", "content": "s", "entry": {"kind": "chat.mention", "data": {"author": "ann", "text": "s"}}}),
            json!({"id": follow_up.id, "mode": "followUp", "content": "f", "entry": {"kind": "p2.input"}}),
        ]
    );
    // The request ID deduplicates a queued input with an entry as any other.
    let again = root
        .submit(
            SubmissionDraft::input("other")
                .with_entry(mention("other"))
                .with_when_busy(WhenBusy::Steer)
                .with_request_id("r-s"),
            ctx(),
        )
        .await
        .unwrap();
    assert_eq!(again.id, steer.id);
    let rejected = root
        .submit(
            SubmissionDraft::input("x")
                .with_entry(mention("x"))
                .with_when_busy(WhenBusy::Reject),
            ctx(),
        )
        .await
        .map(|_| ());
    assert!(matches!(rejected, Err(Error::ConversationBusy(_))));
    assert_eq!(inbox_items(&harness, &root).await.len(), 2);

    gate.send_replace(true);
    follow_up.wait(ctx()).await.unwrap();
    let entries = all_entries(&root).await;
    assert_eq!(
        transcript(&entries),
        [
            json!(["pi.user", "a"]),
            json!(["pi.assistant"]),
            json!(["pi.tool-result"]),
            json!(["chat.mention", {"author": "ann", "text": "s"}, "s"]),
            json!(["pi.assistant", "after tools"]),
            json!(["p2.input", "f"]),
            json!(["pi.assistant", "follow-up"]),
        ]
    );
    let answers: Vec<&EntryRecord> = entries
        .iter()
        .filter(|entry| entry.kind == "pi.assistant")
        .collect();
    let placed = |kind: &str| entries.iter().find(|entry| entry.kind == kind).unwrap().id;
    let record = input.status(ctx()).await.unwrap();
    assert_eq!(
        (record.status, record.answer),
        (SubmissionStatus::Done, Some(answers[1].id))
    );
    let record = steer.status(ctx()).await.unwrap();
    assert_eq!(
        (record.status, record.entry, record.answer),
        (
            SubmissionStatus::Done,
            Some(placed("chat.mention")),
            Some(answers[1].id)
        )
    );
    let record = follow_up.status(ctx()).await.unwrap();
    assert_eq!(
        (record.status, record.entry, record.answer),
        (
            SubmissionStatus::Done,
            Some(placed("p2.input")),
            Some(answers[2].id)
        )
    );
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn withdraws_queued_inputs_with_entries_one_by_one_and_by_conversation_abort() {
    let setup = setup();
    let (first, _release) = gated(assistant("first"));
    setup.faux.push(first);
    let (harness, root) = open_chat(memory(), &setup).await;
    let input = root
        .submit(SubmissionDraft::input("a"), ctx())
        .await
        .unwrap();
    reached(&setup, 1).await;
    let withdrawn = root
        .submit(SubmissionDraft::input("w").with_entry(mention("w")), ctx())
        .await
        .unwrap();
    let aborted = root
        .submit(SubmissionDraft::input("x").with_entry(mention("x")), ctx())
        .await
        .unwrap();
    assert_eq!(
        withdrawn.abort(ctx()).await.unwrap(),
        pi_durable::harness::AbortResult::Aborted
    );
    let ids: Vec<Value> = inbox_items(&harness, &root)
        .await
        .iter()
        .map(|item| item["id"].clone())
        .collect();
    assert_eq!(ids, [json!(aborted.id)]);
    root.abort(ctx(), ConversationAbortOptions::default())
        .await
        .unwrap();
    for submission in [&withdrawn, &aborted, &input] {
        let settled = submission.wait(ctx()).await.unwrap();
        assert_eq!(settled.status, SubmissionStatus::Unanswered);
        assert_eq!(settled.reason.as_deref(), Some("aborted"));
    }
    assert!(inbox_items(&harness, &root).await.is_empty());
    assert!(all_entries(&root)
        .await
        .iter()
        .all(|entry| entry.kind != "chat.mention"));
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn appends_a_data_only_write_mid_run_in_time_order_leaving_the_models_messages_unchanged() {
    let setup = setup();
    let gate = Arc::new(tokio::sync::watch::channel(false).0);
    hold_tool(&setup, gate.clone());
    setup.faux.respond([hold_call(), assistant("done")]);
    let (harness, root) = open_chat(memory(), &setup).await;
    let events: Arc<Mutex<Vec<AgentEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let stream = root.watch_events(ctx()).await.unwrap();
    let sink = events.clone();
    stream
        .start(move |batch, _| {
            let sink = sink.clone();
            Box::pin(async move {
                sink.lock().extend(batch);
                Ok(())
            })
        })
        .unwrap();
    let input = root
        .submit(SubmissionDraft::input("a"), ctx())
        .await
        .unwrap();
    tool_running(&harness, &root).await;
    let chat = || {
        data_write("chat.message", json!({"author": "bob", "text": "lunch?"}))
            .with_request_id("bob:1")
    };
    let write = root.submit(chat(), ctx()).await.unwrap();
    // Settled and appended in its own commit, between the call and its still-running tool's result.
    let settled = write.status(ctx()).await.unwrap();
    assert_eq!(settled.status, SubmissionStatus::Done);
    assert!(inbox_items(&harness, &root).await.is_empty());
    assert_eq!(
        transcript(&all_entries(&root).await),
        [
            json!(["pi.user", "a"]),
            json!(["pi.assistant"]),
            json!(["chat.message", {"author": "bob", "text": "lunch?"}]),
        ]
    );
    wait_for(|| async {
        events.lock().iter().any(|event| {
            event["type"] == "entry_appended" && event["entry"]["kind"] == "chat.message"
        })
    })
    .await;
    let appended = events
        .lock()
        .iter()
        .find(|event| event["type"] == "entry_appended" && event["entry"]["kind"] == "chat.message")
        .cloned()
        .unwrap();
    assert_eq!(appended["entry"]["id"], json!(settled.entry.unwrap()));
    assert!(!events.lock().iter().any(|event| event["type"] == "run_end"));
    // A repeated request ID returns the same write without a second entry.
    assert_eq!(root.submit(chat(), ctx()).await.unwrap().id, write.id);

    gate.send_replace(true);
    input.wait(ctx()).await.unwrap();
    assert_eq!(
        transcript(&all_entries(&root).await),
        [
            json!(["pi.user", "a"]),
            json!(["pi.assistant"]),
            json!(["chat.message", {"author": "bob", "text": "lunch?"}]),
            json!(["pi.tool-result"]),
            json!(["pi.assistant", "done"]),
        ]
    );
    assert_eq!(
        roles(&setup.faux.requests()),
        [
            vec!["system:".to_owned(), "user:a".to_owned()],
            vec![
                "system:".to_owned(),
                "user:a".to_owned(),
                "assistant:".to_owned(),
                "result:c1:held".to_owned()
            ],
        ]
    );
    stream.stop().await;
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn queues_a_data_only_write_behind_a_queued_reset_so_it_lands_after_the_reset_and_stays_visible(
) {
    let setup = setup();
    let (first, release) = gated(assistant("first"));
    setup.faux.push(first);
    let (harness, root) = open_chat(memory(), &setup).await;
    let input = root
        .submit(SubmissionDraft::input("a"), ctx())
        .await
        .unwrap();
    reached(&setup, 1).await;
    root.reset(None, ctx()).await.unwrap();
    let chat = root
        .submit(data_write("chat.message", json!("hi")), ctx())
        .await
        .unwrap();
    assert_eq!(
        chat.status(ctx()).await.unwrap().status,
        SubmissionStatus::Queued
    );
    release.notify_one();
    input.wait(ctx()).await.unwrap();
    let settled = chat.wait(ctx()).await.unwrap();
    let entries = all_entries(&root).await;
    let reset = entries
        .iter()
        .find(|entry| entry.kind == "pi.reset")
        .unwrap();
    assert!(settled.entry.unwrap() > reset.id);
    let kinds: Vec<String> = root
        .context(ctx(), None)
        .await
        .unwrap()
        .entries
        .iter()
        .map(|entry| entry.kind.clone())
        .collect();
    assert_eq!(kinds, ["pi.reset", "chat.message"]);
    // Once the reset is placed, display-only writes go in at once again.
    let later = root
        .submit(data_write("chat.message", json!("again")), ctx())
        .await
        .unwrap();
    assert_eq!(
        later.status(ctx()).await.unwrap().status,
        SubmissionStatus::Done
    );
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn leaves_the_request_unchanged_by_a_data_only_write_that_lands_while_the_generation_prepares(
) {
    let setup = setup();
    let rendering = Arc::new(Notify::new());
    let render = Arc::new(Notify::new());
    let renders = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    {
        let (rendering, render, renders) = (rendering.clone(), render.clone(), renders.clone());
        install(
            &setup.registry,
            Extension::new("section:slow").with_section(section("slow", move |_, _| {
                let (rendering, render, renders) =
                    (rendering.clone(), render.clone(), renders.clone());
                async move {
                    if renders.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 1 {
                        rendering.notify_one();
                        render.notified().await;
                    }
                    Ok(Some("SLOW".to_owned()))
                }
            })),
        );
    }
    setup.faux.respond([assistant("one"), assistant("two")]);
    let (harness, root) = open_chat(memory(), &setup).await;
    root.submit(SubmissionDraft::input("a"), ctx())
        .await
        .unwrap()
        .wait(ctx())
        .await
        .unwrap();
    let second = root
        .submit(SubmissionDraft::input("b"), ctx())
        .await
        .unwrap();
    rendering.notified().await;
    root.submit(data_write("chat.message", json!("hi")), ctx())
        .await
        .unwrap();
    render.notify_one();
    second.wait(ctx()).await.unwrap();
    assert_eq!(
        roles(&setup.faux.requests())[1],
        ["system:slow", "user:a", "assistant:one", "user:b"].map(str::to_owned)
    );
    // The unchanged prompt adds no second pi.system entry.
    assert_eq!(
        kinds(&all_entries(&root).await),
        [
            "pi.user",
            "pi.system",
            "pi.assistant",
            "pi.user",
            "chat.message",
            "pi.assistant"
        ]
    );
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn appends_a_data_only_write_while_idle_after_a_failed_run_without_placing_the_queued_items()
{
    let setup = setup();
    let (failing, release) = gated(error_message("invalid request"));
    setup.faux.push(failing);
    setup.faux.push(Step::Message(assistant("for f")));
    let (harness, root) = open_chat(memory(), &setup).await;
    let input = root
        .submit(SubmissionDraft::input("a"), ctx())
        .await
        .unwrap();
    reached(&setup, 1).await;
    let f = root
        .submit(SubmissionDraft::input("f").with_entry(mention("f")), ctx())
        .await
        .unwrap();
    release.notify_one();
    let settled = input.wait(ctx()).await.unwrap();
    assert_eq!(
        (settled.status, settled.reason.as_deref()),
        (SubmissionStatus::Unanswered, Some("model_error"))
    );
    harness.wait_for_idle(ctx()).await.unwrap();
    let note = root
        .submit(data_write("note", json!("n")), ctx())
        .await
        .unwrap();
    assert_eq!(
        note.status(ctx()).await.unwrap().status,
        SubmissionStatus::Done
    );
    harness.wait_for_idle(ctx()).await.unwrap();
    assert_eq!(
        f.status(ctx()).await.unwrap().status,
        SubmissionStatus::Queued
    );
    let ids: Vec<Value> = inbox_items(&harness, &root)
        .await
        .iter()
        .map(|item| item["id"].clone())
        .collect();
    assert_eq!(ids, [json!(f.id)]);
    assert_eq!(live(&harness, &root).await, LiveState::default());
    assert_eq!(setup.faux.calls(), 1);
    // The next input places the waiting mention first.
    let g = root
        .submit(SubmissionDraft::input("g"), ctx())
        .await
        .unwrap();
    g.wait(ctx()).await.unwrap();
    let rows: Vec<Value> = transcript(&all_entries(&root).await)
        .into_iter()
        .filter(|row| row[0] != "pi.assistant")
        .collect();
    assert_eq!(
        rows,
        [
            json!(["pi.user", "a"]),
            json!(["note", "n"]),
            json!(["chat.mention", {"author": "ann", "text": "f"}, "f"]),
            json!(["pi.user", "g"]),
        ]
    );
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn keeps_a_queued_inputs_entry_across_reopen_and_places_it_as_that_entry() {
    let setup = setup();
    let reached_model = Arc::new(Notify::new());
    setup.faux.push(Step::Hang(reached_model.clone()));
    setup
        .faux
        .respond([assistant("first again"), assistant("for f")]);
    let storage = Arc::new(MemoryStorage::new());
    let (harness, root) = open_chat(storage.clone(), &setup).await;
    root.submit(SubmissionDraft::input("a"), ctx())
        .await
        .unwrap();
    reached_model.notified().await;
    let f = root
        .submit(SubmissionDraft::input("f").with_entry(mention("f")), ctx())
        .await
        .unwrap()
        .id;
    harness.close(ctx()).await.unwrap();

    storage.reopen();
    let (harness, root) = open_chat(storage.clone(), &setup).await;
    let items = inbox_items(&harness, &root).await;
    let item = items.iter().find(|item| item["id"] == json!(f)).unwrap();
    assert_eq!(
        item["entry"],
        json!({"kind": "chat.mention", "data": {"author": "ann", "text": "f"}})
    );
    let settled = harness
        .submission(f, ctx())
        .await
        .unwrap()
        .unwrap()
        .wait(ctx())
        .await
        .unwrap();
    let entries = all_entries(&root).await;
    let placed = entries
        .iter()
        .find(|entry| entry.kind == "chat.mention")
        .unwrap();
    assert_eq!(
        (settled.status, settled.entry),
        (SubmissionStatus::Done, Some(placed.id))
    );
    assert_eq!(placed.data, Some(json!({"author": "ann", "text": "f"})));
    assert_eq!(text_of(&placed.model.as_ref().unwrap()[0]), "f");
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn appends_a_data_only_write_at_once_behind_a_non_empty_inbox_and_still_queues_writes_with_model_or_edits(
) {
    let setup = setup();
    let (first, release) = gated(assistant("first"));
    setup.faux.push(first);
    setup.faux.push(Step::Message(assistant("second")));
    let (harness, root) = open_chat(memory(), &setup).await;
    let input = root
        .submit(SubmissionDraft::input("a"), ctx())
        .await
        .unwrap();
    reached(&setup, 1).await;
    let follow_up = root
        .submit(SubmissionDraft::input("f"), ctx())
        .await
        .unwrap();
    let mut with_model = EntryDraft::new("note");
    with_model.model = Some(vec![
        json!({"role": "user", "content": "m", "timestamp": 0}),
    ]);
    let model = root
        .submit(SubmissionDraft::write(with_model), ctx())
        .await
        .unwrap();
    let target = all_entries(&root)
        .await
        .into_iter()
        .find(|entry| entry.kind == "pi.user")
        .unwrap();
    let mut with_edits = EntryDraft::new("redact");
    with_edits.edits = Some(vec![ContextEdit {
        target: target.id,
        action: ContextEditAction::Omit,
        messages: None,
    }]);
    let edit = root
        .submit(SubmissionDraft::write(with_edits), ctx())
        .await
        .unwrap();
    let note = root
        .submit(data_write("note", json!("n")), ctx())
        .await
        .unwrap();
    assert_eq!(
        note.status(ctx()).await.unwrap().status,
        SubmissionStatus::Done
    );
    let queue: Vec<(Value, Value)> = inbox_items(&harness, &root)
        .await
        .iter()
        .map(|item| (item["id"].clone(), item["mode"].clone()))
        .collect();
    assert_eq!(
        queue,
        [
            (json!(follow_up.id), json!("followUp")),
            (json!(model.id), json!("write")),
            (json!(edit.id), json!("write"))
        ]
    );
    release.notify_one();
    follow_up.wait(ctx()).await.unwrap();
    assert_eq!(
        transcript(&all_entries(&root).await),
        [
            json!(["pi.user", "a"]),
            json!(["note", "n"]),
            json!(["pi.assistant", "first"]),
            json!(["note", "m"]),
            json!(["redact"]),
            json!(["pi.user", "f"]),
            json!(["pi.assistant", "second"]),
        ]
    );
    assert_eq!(
        input.status(ctx()).await.unwrap().status,
        SubmissionStatus::Done
    );
    harness.close(ctx()).await.unwrap();
}
