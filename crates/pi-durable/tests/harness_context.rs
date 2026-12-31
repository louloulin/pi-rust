//! Port of `test/harness-context.test.ts`.
//!
//! Skipped cases (no Rust counterpart):
//! - "extends a task's context read with only newer entries", "keeps a conversation's context read across its tasks
//!   and for the retention period once idle", "does not keep a read that finishes after its task ended", "drops an
//!   idle conversation's context read on a timer" and "drops ... with zero retention": they count scanned storage rows
//!   through a JS `Proxy` over `scanEntries` (and fake timers), which has no Rust equivalent. The equality half of
//!   the extended-read cases (`runtime.context` equals `conversation.context`) is kept in the tests below.
//! - "keeps returned views and kept ranges apart" and "freezes kept entries deeply even when storage freezes them
//!   shallowly": JS object freezing and mutation of returned arrays; Rust values are owned clones.

mod harness_support;

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use harness_support::*;
use parking_lot::Mutex;
use pi_chord::context::Context;
use pi_durable::harness::{
    define_task, ContextView, Conversation, ConversationCreateOptions, Extension, Harness,
    NextTaskState, TaskRuntime,
};
use pi_durable::ids::EntryId;
use pi_durable::types::{
    ContextEdit, ContextEditAction, ConversationOwnership, DraftHead, EntryDraft, EntryRecord,
    TaskOptions, TaskOutcome, TaskOwnership, TaskState,
};
use pi_durable::Result;
use serde_json::{json, Value};

fn user(text: &str) -> Value {
    json!({"role": "user", "content": text, "timestamp": 1})
}

/// An assistant message with tool calls `calls` (named `tool-<id>`) and an optional stop reason.
fn assistant_msg(text: &str, calls: &[&str], stop_reason: Option<&str>) -> Value {
    let mut content = vec![json!({"type": "text", "text": text})];
    for id in calls {
        content.push(
            json!({"type": "toolCall", "id": id, "name": format!("tool-{id}"), "arguments": {}}),
        );
    }
    json!({
        "role": "assistant", "content": content, "api": "faux", "provider": "faux", "model": "faux",
        "usage": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 0,
                  "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0}},
        "stopReason": stop_reason.unwrap_or(if calls.is_empty() { "stop" } else { "toolUse" }),
        "timestamp": 2
    })
}

fn tool_result(id: &str) -> Value {
    json!({
        "role": "toolResult", "toolCallId": id, "toolName": format!("tool-{id}"),
        "content": [{"type": "text", "text": format!("result {id}")}], "isError": false, "timestamp": 3
    })
}

/// A system message; `None` removes a section.
fn system(sections: &[(&str, Option<&str>)]) -> Value {
    let map: serde_json::Map<String, Value> = sections
        .iter()
        .map(|(key, value)| {
            (
                key.to_string(),
                value.map(|v| json!(v)).unwrap_or(Value::Null),
            )
        })
        .collect();
    json!({"role": "system", "content": "", "sections": map, "timestamp": 4})
}

fn describe_message(message: &Value) -> String {
    match message["role"].as_str().unwrap_or("") {
        "user" => format!("user:{}", message["content"].as_str().unwrap_or("")),
        "assistant" => format!("assistant:{}", text_of(message)),
        "toolResult" => {
            let shown = if message["isError"] == true {
                "error".to_owned()
            } else {
                text_of(message)
            };
            format!(
                "result:{}:{}",
                message["toolCallId"].as_str().unwrap_or(""),
                shown
            )
        }
        "system" => format!(
            "system:{}",
            message["sections"]
                .as_object()
                .map(|s| s.keys().cloned().collect::<Vec<_>>().join(","))
                .unwrap_or_default()
        ),
        other => other.to_owned(),
    }
}

fn described(messages: &[Value]) -> Vec<String> {
    messages.iter().map(describe_message).collect()
}

fn ids(entries: &[EntryRecord]) -> Vec<EntryId> {
    entries.iter().map(|entry| entry.id).collect()
}

fn assert_same_view(a: &ContextView, b: &ContextView) {
    assert_eq!(a.head, b.head);
    assert_eq!(a.entries, b.entries);
    assert_eq!(a.contributions, b.contributions);
    assert_eq!(a.messages, b.messages);
}

fn omit(target: EntryId) -> ContextEdit {
    ContextEdit {
        target,
        action: ContextEditAction::Omit,
        messages: None,
    }
}

fn replace(target: EntryId, messages: Vec<Value>) -> ContextEdit {
    ContextEdit {
        target,
        action: ContextEditAction::Replace,
        messages: Some(messages),
    }
}

struct Chat {
    harness: Harness,
    root: Conversation,
}

impl Chat {
    async fn new() -> Chat {
        let setup = setup();
        let harness = open(memory(), &setup).await;
        let root = harness.root(None, ctx()).await.expect("root");
        Chat { harness, root }
    }

    async fn append(&self, draft: EntryDraft) -> EntryRecord {
        append_to(&self.root, draft).await
    }

    async fn message(&self, model: Value, kind: &str) -> EntryRecord {
        let mut draft = EntryDraft::new(kind);
        draft.model = Some(vec![model]);
        self.append(draft).await
    }

    async fn msg(&self, model: Value) -> EntryRecord {
        self.message(model, "message").await
    }

    async fn view(&self) -> ContextView {
        self.root.context(ctx(), None).await.unwrap()
    }

    async fn fork(&self, at: EntryId) -> Conversation {
        self.root
            .fork(
                at,
                ConversationCreateOptions::new(ConversationOwnership::Ownerless),
                ctx(),
            )
            .await
            .unwrap()
    }
}

async fn append_to(conversation: &Conversation, draft: EntryDraft) -> EntryRecord {
    let id = conversation.id;
    conversation
        .commit(
            move |tx| async move { tx.append_entry(id, draft).await },
            ctx(),
        )
        .await
        .unwrap()
}

fn edit_draft(edits: Vec<ContextEdit>) -> EntryDraft {
    let mut draft = EntryDraft::new("edit");
    draft.edits = Some(edits);
    draft
}

fn head_draft(kind: &str, head: DraftHead, model: Option<Value>) -> EntryDraft {
    let mut draft = EntryDraft::new(kind);
    draft.head = Some(head);
    draft.model = model.map(|m| vec![m]);
    draft
}

#[tokio::test]
async fn returns_the_whole_transcript_without_a_head_and_excludes_model_less_entries_from_messages()
{
    let chat = Chat::new().await;
    let first = chat.msg(user("hi")).await;
    let mut note = EntryDraft::new("note");
    note.data = Some(json!({"text": "display only"}));
    let note = chat.append(note).await;
    let answer = chat.msg(assistant_msg("hello", &[], None)).await;
    let view = chat.view().await;
    assert!(view.head.is_none());
    assert_eq!(ids(&view.entries), [first.id, note.id, answer.id]);
    assert_eq!(described(&view.messages), ["user:hi", "assistant:hello"]);
}

#[tokio::test]
async fn excludes_aborted_error_and_deferred_assistant_messages_but_keeps_their_raw_entries() {
    let chat = Chat::new().await;
    chat.msg(user("q")).await;
    let aborted = chat
        .msg(assistant_msg("partial", &[], Some("aborted")))
        .await;
    chat.msg(assistant_msg("failed", &[], Some("error"))).await;
    chat.msg(assistant_msg("later", &[], Some("deferred")))
        .await;
    chat.msg(assistant_msg("done", &[], Some("length"))).await;
    let view = chat.view().await;
    assert_eq!(view.entries.len(), 5);
    assert_eq!(view.entries[1].id, aborted.id);
    assert_eq!(described(&view.messages), ["user:q", "assistant:done"]);
}

#[tokio::test]
async fn resolves_self_heads_and_uses_the_newest_head_marker() {
    let chat = Chat::new().await;
    chat.msg(user("old")).await;
    let reset = chat
        .append(head_draft(
            "reset",
            DraftHead::SelfEntry,
            Some(user("fresh start")),
        ))
        .await;
    assert_eq!(reset.head, Some(reset.id));
    let after = chat.msg(assistant_msg("after reset", &[], None)).await;
    let view = chat.view().await;
    assert_eq!(view.head.as_ref().map(|h| h.id), Some(reset.id));
    assert_eq!(ids(&view.entries), [reset.id, after.id]);
    assert_eq!(
        described(&view.messages),
        ["user:fresh start", "assistant:after reset"]
    );

    // A compaction summary heads an earlier kept entry; older head markers in range drop out.
    let summary = chat
        .append(head_draft(
            "summary",
            DraftHead::Entry(after.id),
            Some(user("summary")),
        ))
        .await;
    let tail = chat.msg(user("next")).await;
    let view = chat.view().await;
    assert_eq!(view.head.as_ref().map(|h| h.id), Some(summary.id));
    assert_eq!(ids(&view.entries), [summary.id, after.id, tail.id]);
    assert_eq!(
        described(&view.messages),
        ["user:summary", "assistant:after reset", "user:next"]
    );
}

#[tokio::test]
async fn applies_the_newest_edit_per_target_within_the_active_range() {
    let chat = Chat::new().await;
    let first = chat.msg(user("first")).await;
    let second = chat.msg(user("second")).await;
    chat.append(edit_draft(vec![replace(first.id, vec![user("first v2")])]))
        .await;
    chat.append(edit_draft(vec![replace(first.id, vec![user("first v3")])]))
        .await;
    chat.append(edit_draft(vec![omit(second.id)])).await;
    let view = chat.view().await;
    assert_eq!(view.entries.len(), 5);
    assert_eq!(described(&view.messages), ["user:first v3"]);

    // Edits before the active range no longer apply.
    let reset = chat
        .append(head_draft("reset", DraftHead::Entry(second.id), None))
        .await;
    let view = chat.view().await;
    assert_eq!(view.head.as_ref().map(|h| h.id), Some(reset.id));
    assert!(described(&view.messages).is_empty());
    chat.append(edit_draft(vec![replace(
        second.id,
        vec![user("second v2")],
    )]))
    .await;
    assert_eq!(described(&chat.view().await.messages), ["user:second v2"]);
}

#[tokio::test]
async fn keeps_positional_system_messages_and_orders_tool_results_by_call_order() {
    let chat = Chat::new().await;
    chat.message(system(&[("preamble", Some("You help."))]), "pi.system")
        .await;
    chat.msg(user("run tools")).await;
    chat.msg(assistant_msg("calling", &["b", "a"], None)).await;
    chat.msg(tool_result("a")).await;
    let mut draft = EntryDraft::new("pi.system");
    draft.model = Some(vec![system(&[("cwd", Some("/repo"))])]);
    chat.append(draft).await;
    chat.msg(tool_result("b")).await;
    chat.msg(tool_result("zz")).await;
    chat.msg(assistant_msg("done", &[], None)).await;
    let view = chat.view().await;
    assert_eq!(
        described(&view.messages),
        [
            "system:preamble",
            "user:run tools",
            "assistant:calling",
            "result:b:result b",
            "result:a:result a",
            "system:cwd",
            "assistant:done"
        ]
    );
}

// #10542
#[tokio::test]
async fn leads_with_a_system_message_that_only_user_messages_precede_and_keeps_later_ones_in_place()
{
    let chat = Chat::new().await;
    chat.msg(user("first")).await;
    chat.msg(user("steered")).await;
    chat.message(system(&[("preamble", Some("You help."))]), "pi.system")
        .await;
    chat.msg(assistant_msg("answer", &[], None)).await;
    chat.msg(user("next")).await;
    chat.message(system(&[("cwd", Some("/repo"))]), "pi.system")
        .await;
    let view = chat.view().await;
    assert_eq!(
        described(&view.messages),
        [
            "system:preamble",
            "user:first",
            "user:steered",
            "assistant:answer",
            "user:next",
            "system:cwd"
        ]
    );
    // Stored order and contributions stay as committed.
    let flat: Vec<Value> = view.contributions.iter().flatten().cloned().collect();
    assert_eq!(
        described(&flat)[..3],
        ["user:first", "user:steered", "system:preamble"]
    );

    // After a reset, the baseline written after the handoff leads too.
    chat.append(head_draft(
        "reset",
        DraftHead::SelfEntry,
        Some(user("handoff")),
    ))
    .await;
    chat.message(system(&[("preamble", Some("Baseline."))]), "pi.system")
        .await;
    assert_eq!(
        described(&chat.view().await.messages),
        ["system:preamble", "user:handoff"]
    );
}

// #10904
#[tokio::test]
async fn leads_with_the_baseline_after_a_compaction_that_keeps_assistant_messages() {
    let chat = Chat::new().await;
    chat.msg(user("old")).await;
    let kept = chat.msg(user("kept")).await;
    chat.msg(assistant_msg("calling", &["a"], None)).await;
    chat.msg(tool_result("a")).await;
    chat.msg(assistant_msg("answer", &[], None)).await;
    chat.append(head_draft(
        "summary",
        DraftHead::Entry(kept.id),
        Some(user("summary")),
    ))
    .await;
    chat.msg(user("next")).await;
    chat.message(system(&[("preamble", Some("Baseline."))]), "pi.system")
        .await;
    let view = chat.view().await;
    assert_eq!(
        described(&view.messages),
        [
            "system:preamble",
            "user:summary",
            "user:kept",
            "assistant:calling",
            "result:a:result a",
            "assistant:answer",
            "user:next"
        ]
    );

    // Later system messages stay in place.
    chat.msg(assistant_msg("done", &[], None)).await;
    chat.message(system(&[("cwd", Some("/repo"))]), "pi.system")
        .await;
    let all = described(&chat.view().await.messages);
    assert_eq!(all[..2], ["system:preamble", "user:summary"]);
    assert_eq!(all[all.len() - 2..], ["assistant:done", "system:cwd"]);
}

// #10904
#[tokio::test]
async fn leads_with_a_baseline_written_after_the_first_answers_when_the_agent_had_no_section_or_tool_before(
) {
    let chat = Chat::new().await;
    chat.message(user("first"), "pi.user").await;
    chat.message(assistant_msg("answer", &[], None), "pi.assistant")
        .await;
    chat.message(user("next"), "pi.user").await;
    chat.message(system(&[("plan", Some("Plan."))]), "pi.system")
        .await;
    assert_eq!(
        described(&chat.view().await.messages),
        ["system:plan", "user:first", "assistant:answer", "user:next"]
    );
}

// #10904
#[tokio::test]
async fn keeps_system_messages_other_than_the_baseline_in_place_once_an_assistant_message_precedes_them(
) {
    let chat = Chat::new().await;
    chat.msg(user("first")).await;
    chat.msg(assistant_msg("answer", &[], None)).await;
    // Another kind's system message is positional; the baseline after it is not the first system message.
    chat.message(system(&[("note", Some("From here on."))]), "host.note")
        .await;
    chat.message(system(&[("preamble", Some("Baseline."))]), "pi.system")
        .await;
    assert_eq!(
        described(&chat.view().await.messages),
        [
            "user:first",
            "assistant:answer",
            "system:note",
            "system:preamble"
        ]
    );

    // After a compaction that keeps the other kind's system message, the new baseline does not move ahead of it.
    let kept = chat.msg(user("kept")).await;
    chat.msg(assistant_msg("kept answer", &[], None)).await;
    chat.message(system(&[("mode", Some("plan"))]), "host.note")
        .await;
    chat.append(head_draft(
        "summary",
        DraftHead::Entry(kept.id),
        Some(user("summary")),
    ))
    .await;
    chat.msg(user("next")).await;
    chat.message(system(&[("preamble", Some("Baseline."))]), "pi.system")
        .await;
    assert_eq!(
        described(&chat.view().await.messages),
        [
            "user:summary",
            "user:kept",
            "assistant:kept answer",
            "system:mode",
            "user:next",
            "system:preamble"
        ]
    );
}

// #10904
#[tokio::test]
async fn does_not_lead_with_a_first_system_entry_written_after_another_system_message_even_once_that_is_omitted(
) {
    let chat = Chat::new().await;
    let host = chat
        .message(
            system(&[("legacy", Some("Use the legacy format."))]),
            "host.system",
        )
        .await;
    chat.msg(user("first")).await;
    chat.msg(assistant_msg("answer", &[], None)).await;
    // Generation wrote this entry against the host's message: it only removes a section, so it is no baseline.
    chat.message(system(&[("legacy", None)]), "pi.system").await;
    chat.append(edit_draft(vec![omit(host.id)])).await;
    assert_eq!(
        described(&chat.view().await.messages),
        ["user:first", "assistant:answer", "system:legacy"]
    );

    // The same holds for a system message an edit put before it.
    let other = Chat::new().await;
    let first = other.msg(user("first")).await;
    other
        .append(edit_draft(vec![replace(
            first.id,
            vec![user("first"), system(&[("note", Some("Note."))])],
        )]))
        .await;
    other.msg(assistant_msg("answer", &[], None)).await;
    other.message(system(&[("note", None)]), "pi.system").await;
    other
        .append(edit_draft(vec![replace(first.id, vec![user("first")])]))
        .await;
    assert_eq!(
        described(&other.view().await.messages),
        ["user:first", "assistant:answer", "system:note"]
    );
}

// #10904
#[tokio::test]
async fn does_not_lead_with_a_retained_edited_or_later_system_entry_in_place_of_the_baseline() {
    let chat = Chat::new().await;
    let kept = chat.msg(user("kept")).await;
    chat.msg(assistant_msg("answer", &[], None)).await;
    let retained = chat
        .message(system(&[("cwd", Some("/repo"))]), "pi.system")
        .await;
    // Before generation writes the baseline after the head marker, a retained system entry stays in place.
    chat.append(head_draft(
        "summary",
        DraftHead::Entry(kept.id),
        Some(user("summary")),
    ))
    .await;
    chat.msg(user("next")).await;
    assert_eq!(
        described(&chat.view().await.messages),
        [
            "user:summary",
            "user:kept",
            "assistant:answer",
            "system:cwd",
            "user:next"
        ]
    );

    // The baseline omits the retained entry, as generation writes it, and leads.
    let mut baseline = EntryDraft::new("pi.system");
    baseline.model = Some(vec![system(&[("preamble", Some("Baseline."))])]);
    baseline.edits = Some(vec![omit(retained.id)]);
    let baseline = chat.append(baseline).await;
    chat.msg(assistant_msg("done", &[], None)).await;
    chat.message(system(&[("preamble", None)]), "pi.system")
        .await;
    assert_eq!(
        described(&chat.view().await.messages),
        [
            "system:preamble",
            "user:summary",
            "user:kept",
            "assistant:answer",
            "user:next",
            "assistant:done",
            "system:preamble"
        ]
    );

    // An omitted baseline leaves no message to lead; the delta after it is not a baseline and stays in place.
    chat.append(edit_draft(vec![omit(baseline.id)])).await;
    assert_eq!(
        described(&chat.view().await.messages),
        [
            "user:summary",
            "user:kept",
            "assistant:answer",
            "user:next",
            "assistant:done",
            "system:preamble"
        ]
    );

    // A replacement of the baseline is not one either.
    chat.append(edit_draft(vec![replace(
        baseline.id,
        vec![system(&[("other", Some("Other."))])],
    )]))
    .await;
    assert_eq!(
        described(&chat.view().await.messages),
        [
            "user:summary",
            "user:kept",
            "assistant:answer",
            "user:next",
            "system:other",
            "assistant:done",
            "system:preamble"
        ]
    );
}

#[tokio::test]
async fn synthesizes_missing_tool_results_after_a_fork_and_drops_results_cut_from_their_call() {
    let chat = Chat::new().await;
    chat.msg(user("go")).await;
    let call = chat.msg(assistant_msg("calling", &["x", "y"], None)).await;
    chat.msg(tool_result("x")).await;
    let second = chat.msg(tool_result("y")).await;
    let child = chat.fork(call.id).await;
    let child_view = child.context(ctx(), None).await.unwrap();
    assert_eq!(
        described(&child_view.messages),
        [
            "user:go",
            "assistant:calling",
            "result:x:error",
            "result:y:error"
        ]
    );
    let missing = &child_view.messages[2];
    assert_eq!(missing["role"], "toolResult");
    assert_eq!(missing["toolName"], "tool-x");
    assert_eq!(missing["details"], json!({"reason": "missing_result"}));

    // A head between a call and its results leaves stray results that are not sent.
    chat.append(head_draft("reset", DraftHead::Entry(second.id), None))
        .await;
    let parent_view = chat.view().await;
    assert!(described(&parent_view.messages).is_empty());
    assert_eq!(
        parent_view
            .entries
            .iter()
            .map(|entry| entry.kind.as_str())
            .collect::<Vec<_>>(),
        ["reset", "message"]
    );
}

// #10512
#[tokio::test]
async fn reads_the_context_as_of_an_earlier_entry_as_a_fork_at_that_entry_starts() {
    let chat = Chat::new().await;
    let first = chat.msg(user("first")).await;
    let call = chat.msg(assistant_msg("calling", &["x", "y"], None)).await;
    let result = chat.msg(tool_result("x")).await;
    chat.msg(tool_result("y")).await;
    let edit = chat
        .append(edit_draft(vec![replace(first.id, vec![user("first v2")])]))
        .await;
    let reset = chat
        .append(head_draft(
            "reset",
            DraftHead::SelfEntry,
            Some(user("fresh start")),
        ))
        .await;
    let tail = chat.msg(assistant_msg("after reset", &[], None)).await;

    for at in [&first, &call, &result, &edit, &reset, &tail] {
        let fork = chat.fork(at.id).await;
        let as_of = chat.root.context(ctx(), Some(at.id)).await.unwrap();
        let forked = fork.context(ctx(), None).await.unwrap();
        assert_same_view(&as_of, &forked);
    }
    // Stepped back before the edit and the reset: neither applies, and a cut call gets synthesized results.
    let stepped = chat.root.context(ctx(), Some(call.id)).await.unwrap();
    assert_eq!(
        described(&stepped.messages),
        [
            "user:first",
            "assistant:calling",
            "result:x:error",
            "result:y:error"
        ]
    );
    assert_same_view(
        &chat.root.context(ctx(), Some(tail.id)).await.unwrap(),
        &chat.view().await,
    );

    let other = chat.fork(first.id).await;
    let error = other.context(ctx(), Some(tail.id)).await.unwrap_err();
    assert!(error.to_string().contains("is not visible"), "{error}");
}

type Body = Arc<
    dyn Fn(TaskRuntime, Context) -> Pin<Box<dyn Future<Output = Result<()>> + Send>> + Send + Sync,
>;

/// Run `body` inside a task of `chat.root` and fail the test with its error.
async fn in_task(chat: &Chat, name: &str, body: Body) {
    let failure = Arc::new(Mutex::new(None::<String>));
    let task = define_task(
        name,
        1,
        |_| Ok(json!({"phase": "run"})),
        |_task, runtime, context| async move {
            runtime
                .commit(
                    |_, _| async { Ok(Some(NextTaskState::aborted(None))) },
                    &context,
                )
                .await
        },
    )
    .phase("run", {
        let failure = failure.clone();
        move |_task, runtime, context| {
            let (failure, body) = (failure.clone(), body.clone());
            async move {
                if let Err(error) = body(runtime.clone(), context.clone()).await {
                    *failure.lock() = Some(error.to_string());
                }
                runtime
                    .commit(
                        |_, _| async { Ok(Some(NextTaskState::completed(&json!(null))?)) },
                        &context,
                    )
                    .await
            }
        }
    })
    .build();
    let setup_registry = chat.harness.registry().clone();
    setup_registry
        .install(Extension::new(format!("task:{name}")).with_task(task.clone()))
        .unwrap();
    let id = chat
        .root
        .commit(
            move |tx| async move {
                tx.create_task(
                    &task,
                    json!({}),
                    TaskOptions::new(TaskOwnership::Conversation),
                )
                .await
            },
            ctx(),
        )
        .await
        .unwrap();
    chat.harness.resume().unwrap();
    let settled = chat.harness.wait_for_task(id, ctx()).await.unwrap();
    assert_eq!(
        settled.state,
        TaskState::Terminal {
            outcome: TaskOutcome::Completed {
                result: json!(null)
            }
        }
    );
    let failed = failure.lock().take();
    if let Some(message) = failed {
        panic!("task body failed: {message}");
    }
}

/// Fail the task body when the condition is false.
macro_rules! ensure {
    ($cond:expr) => {
        if !$cond {
            return Err(pi_durable::Error::msg(format!("ensure failed: {}", stringify!($cond))));
        }
    };
    ($cond:expr, $($arg:tt)+) => {
        if !$cond {
            return Err(pi_durable::Error::msg(format!($($arg)+)));
        }
    };
}

async fn write_in_task(
    runtime: &TaskRuntime,
    context: &Context,
    conversation: pi_durable::ids::ConversationId,
    draft: EntryDraft,
) -> Result<EntryRecord> {
    let written = Arc::new(Mutex::new(None));
    let slot = written.clone();
    runtime
        .commit(
            move |tx, _| async move {
                *slot.lock() = Some(tx.append_entry(conversation, draft).await?);
                Ok(None)
            },
            context,
        )
        .await?;
    let record = written.lock().take().expect("written");
    Ok(record)
}

async fn same_as_whole(
    runtime: &TaskRuntime,
    context: &Context,
    conversation: &Conversation,
    at: Option<EntryId>,
) -> Result<ContextView> {
    let extended = runtime.context(conversation.id, context, at).await?;
    let whole = conversation.context(context, at).await?;
    ensure!(
        extended.head == whole.head && extended.entries == whole.entries,
        "entries differ"
    );
    ensure!(
        extended.contributions == whole.contributions && extended.messages == whole.messages,
        "messages differ"
    );
    Ok(extended)
}

/// A conversation with a 21-entry transcript: "first" and twenty assistant messages.
async fn transcript() -> (Chat, EntryRecord) {
    let chat = Chat::new().await;
    let first = chat.msg(user("first")).await;
    for index in 0..20 {
        chat.msg(assistant_msg(&format!("old {index}"), &[], None))
            .await;
    }
    (chat, first)
}

#[tokio::test]
async fn a_task_context_read_extends_with_newer_entries_and_matches_the_whole_read() {
    let (chat, first) = transcript().await;
    let root = chat.root.clone();
    let first_id = first.id;
    in_task(
        &chat,
        "test.context-reads",
        Arc::new(move |runtime, context| {
            let root = root.clone();
            Box::pin(async move {
                let root_id = root.id;
                same_as_whole(&runtime, &context, &root, None).await?;
                let mut note = EntryDraft::new("note");
                note.data = Some(json!({"text": "display only"}));
                let mut new = EntryDraft::new("message");
                new.model = Some(vec![user("new")]);
                let mut answer = EntryDraft::new("message");
                answer.model = Some(vec![assistant_msg("answer", &[], None)]);
                write_in_task(&runtime, &context, root_id, new).await?;
                write_in_task(&runtime, &context, root_id, note).await?;
                write_in_task(&runtime, &context, root_id, answer).await?;
                let extended = same_as_whole(&runtime, &context, &root, None).await?;

                // A newer edit of an older entry applies to the extended range.
                write_in_task(
                    &runtime,
                    &context,
                    root_id,
                    edit_draft(vec![omit(first_id)]),
                )
                .await?;
                let edited = same_as_whole(&runtime, &context, &root, None).await?;
                ensure!(!described(&edited.messages).contains(&"user:first".to_owned()));

                // An earlier cutoff reuses the range.
                let cutoff = same_as_whole(
                    &runtime,
                    &context,
                    &root,
                    Some(extended.entries.last().unwrap().id),
                )
                .await?;
                ensure!(cutoff.entries == extended.entries && cutoff.messages == extended.messages);

                // A new head marker changes the range: read it whole.
                write_in_task(
                    &runtime,
                    &context,
                    root_id,
                    head_draft("reset", DraftHead::SelfEntry, Some(user("fresh"))),
                )
                .await?;
                let reset = same_as_whole(&runtime, &context, &root, None).await?;
                ensure!(described(&reset.messages) == ["user:fresh"]);
                Ok(())
            })
        }),
    )
    .await;
    chat.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn extended_reads_find_the_baseline_among_the_entries_they_add() {
    // #10904
    let (chat, first) = transcript().await;
    let root = chat.root.clone();
    let first_id = first.id;
    in_task(
        &chat,
        "test.context-baseline",
        Arc::new(move |runtime, context| {
            let root = root.clone();
            Box::pin(async move {
                let root_id = root.id;
                let draft = |kind: &str, model: Option<Value>| {
                    let mut draft = EntryDraft::new(kind);
                    draft.model = model.map(|m| vec![m]);
                    draft
                };
                let fork_of = |conversation: Conversation| async move {
                    conversation
                        .fork(
                            first_id,
                            ConversationCreateOptions::new(ConversationOwnership::Ownerless),
                            ctx(),
                        )
                        .await
                };

                // The cached range has answers and no system message; the baseline arrives in a later read.
                let view = same_as_whole(&runtime, &context, &root, None).await?;
                ensure!(describe_message(&view.messages[0]) == "user:first");
                write_in_task(
                    &runtime,
                    &context,
                    root_id,
                    draft("pi.system", Some(system(&[("plan", Some("Plan."))]))),
                )
                .await?;
                let view = same_as_whole(&runtime, &context, &root, None).await?;
                ensure!(
                    described(&view.messages)[..3]
                        == ["system:plan", "user:first", "assistant:old 0"]
                );

                // A system message the cached range already has keeps a later first `pi.system` entry in place.
                let fork = fork_of(root.clone()).await?;
                write_in_task(
                    &runtime,
                    &context,
                    fork.id,
                    draft("message", Some(assistant_msg("answer", &[], None))),
                )
                .await?;
                write_in_task(
                    &runtime,
                    &context,
                    fork.id,
                    draft("host.system", Some(system(&[("note", Some("Note."))]))),
                )
                .await?;
                let view = same_as_whole(&runtime, &context, &fork, None).await?;
                ensure!(
                    described(&view.messages) == ["user:first", "assistant:answer", "system:note"]
                );
                write_in_task(
                    &runtime,
                    &context,
                    fork.id,
                    draft("pi.system", Some(system(&[("note", None)]))),
                )
                .await?;
                let view = same_as_whole(&runtime, &context, &fork, None).await?;
                ensure!(
                    described(&view.messages)
                        == [
                            "user:first",
                            "assistant:answer",
                            "system:note",
                            "system:note"
                        ]
                );

                // An omitted system message still rules out a later baseline; the extended read keeps that.
                let omitted = fork_of(root.clone()).await?;
                write_in_task(
                    &runtime,
                    &context,
                    omitted.id,
                    draft("message", Some(assistant_msg("answer", &[], None))),
                )
                .await?;
                let host = write_in_task(
                    &runtime,
                    &context,
                    omitted.id,
                    draft("host.system", Some(system(&[("legacy", Some("Legacy."))]))),
                )
                .await?;
                write_in_task(
                    &runtime,
                    &context,
                    omitted.id,
                    edit_draft(vec![omit(host.id)]),
                )
                .await?;
                let view = same_as_whole(&runtime, &context, &omitted, None).await?;
                ensure!(described(&view.messages) == ["user:first", "assistant:answer"]);
                write_in_task(
                    &runtime,
                    &context,
                    omitted.id,
                    draft("pi.system", Some(system(&[("legacy", None)]))),
                )
                .await?;
                let view = same_as_whole(&runtime, &context, &omitted, None).await?;
                ensure!(
                    described(&view.messages)
                        == ["user:first", "assistant:answer", "system:legacy"]
                );

                // A first `pi.system` entry without a system message leaves no baseline for a later one to take.
                let empty = fork_of(root.clone()).await?;
                write_in_task(&runtime, &context, empty.id, draft("pi.system", None)).await?;
                write_in_task(
                    &runtime,
                    &context,
                    empty.id,
                    draft("message", Some(assistant_msg("answer", &[], None))),
                )
                .await?;
                let view = same_as_whole(&runtime, &context, &empty, None).await?;
                ensure!(described(&view.messages) == ["user:first", "assistant:answer"]);
                write_in_task(
                    &runtime,
                    &context,
                    empty.id,
                    draft("pi.system", Some(system(&[("s", Some("Delta."))]))),
                )
                .await?;
                let view = same_as_whole(&runtime, &context, &empty, None).await?;
                ensure!(
                    described(&view.messages) == ["user:first", "assistant:answer", "system:s"]
                );
                Ok(())
            })
        }),
    )
    .await;
    chat.harness.close(ctx()).await.unwrap();
}

/// Deterministic pseudo-random state (32-bit LCG, high bits) of the randomized transcript test.
struct Script {
    seed: u32,
    written: Vec<EntryRecord>,
    calls: Vec<String>,
    next: u32,
    seen: HashMap<&'static str, u32>,
}

impl Script {
    fn random(&mut self, n: usize) -> usize {
        self.seed = self
            .seed
            .wrapping_mul(1_664_525)
            .wrapping_add(1_013_904_223);
        ((self.seed as f64 / 4_294_967_296.0) * n as f64).floor() as usize
    }

    fn pick_written(&mut self) -> EntryId {
        let index = self.random(self.written.len());
        self.written[index].id
    }

    fn count(&mut self, category: &'static str) {
        *self.seen.entry(category).or_insert(0) += 1;
    }

    fn id(&mut self, prefix: &str) -> String {
        let id = format!("{prefix}{}", self.next);
        self.next += 1;
        id
    }

    fn draft(&mut self) -> EntryDraft {
        let pick = self.random(14);
        let message = |kind: &str, model: Value| {
            let mut draft = EntryDraft::new(kind);
            draft.model = Some(vec![model]);
            draft
        };
        if pick < 3 {
            self.count("user");
            let id = self.id("u");
            return message("message", user(&id));
        }
        if pick < 5 {
            let length = self.random(3);
            let ids: Vec<String> = (0..length).map(|_| self.id("c")).collect();
            self.calls.extend(ids.iter().cloned());
            let stop = [
                Some("aborted"),
                Some("error"),
                Some("deferred"),
                None,
                None,
                None,
                None,
                None,
                None,
            ][self.random(9)];
            self.count(
                stop.map(|s| match s {
                    "aborted" => "aborted",
                    "error" => "error",
                    _ => "deferred",
                })
                .unwrap_or("assistant"),
            );
            let text = self.id("a");
            let refs: Vec<&str> = ids.iter().map(String::as_str).collect();
            return message("message", assistant_msg(&text, &refs, stop));
        }
        if pick < 8 {
            let matched = !self.calls.is_empty() && self.random(5) > 0;
            let id = if matched {
                self.count("result");
                let at = self.random(self.calls.len());
                self.calls.remove(at)
            } else {
                self.count("stray result");
                self.id("stray")
            };
            return message("message", tool_result(&id));
        }
        if pick < 9 {
            // `pi.system` entries can be the baseline that leads the context (#10904).
            let baseline = self.random(2) == 0;
            self.count(if baseline {
                "baseline system"
            } else {
                "system"
            });
            let value = format!("v{}", self.next);
            self.next += 1;
            return message(
                if baseline { "pi.system" } else { "message" },
                system(&[("s", Some(&value))]),
            );
        }
        if pick < 10 {
            self.count("note");
            let mut draft = EntryDraft::new("note");
            draft.data = Some(json!({"n": self.next}));
            self.next += 1;
            return draft;
        }
        let target = if self.written.is_empty() {
            None
        } else {
            Some(self.pick_written())
        };
        if let (true, Some(target)) = (pick < 12, target) {
            let omitted = self.random(2) == 0;
            self.count(if omitted { "omit" } else { "replace" });
            if omitted {
                return edit_draft(vec![omit(target)]);
            }
            let text = self.id("r");
            return edit_draft(vec![replace(target, vec![user(&text)])]);
        }
        if let (true, Some(target)) = (pick < 13, target) {
            self.count("head");
            let text = self.id("h");
            return head_draft("summary", DraftHead::Entry(target), Some(user(&text)));
        }
        self.count("user");
        let id = self.id("u");
        message("message", user(&id))
    }
}

async fn append_random(
    script: &Arc<Mutex<Script>>,
    runtime: &TaskRuntime,
    context: &Context,
    conversation: pi_durable::ids::ConversationId,
) -> Result<()> {
    let script = script.clone();
    runtime
        .commit(
            move |tx, _| async move {
                let added = 1 + script.lock().random(3);
                for _ in 0..added {
                    let draft = script.lock().draft();
                    let record = tx.append_entry(conversation, draft).await?;
                    script.lock().written.push(record);
                }
                Ok(None)
            },
            context,
        )
        .await
}

#[tokio::test]
async fn derives_the_same_view_from_extended_reads_as_from_whole_reads() {
    let (chat, _) = transcript().await;
    let root = chat.root.clone();
    let script = Arc::new(Mutex::new(Script {
        seed: 7,
        written: Vec::new(),
        calls: Vec::new(),
        next: 0,
        seen: HashMap::new(),
    }));
    let shared = script.clone();
    in_task(
        &chat,
        "test.context-steps",
        Arc::new(move |runtime, context| {
            let (root, script) = (root.clone(), shared.clone());
            Box::pin(async move {
                for step in 0..150 {
                    append_random(&script, &runtime, &context, root.id).await?;
                    let whole = same_as_whole(&runtime, &context, &root, None).await?;
                    let contributed: Vec<Value> =
                        whole.contributions.iter().flatten().cloned().collect();
                    if let Some(first) = contributed.iter().position(|m| m["role"] == "system") {
                        if first > 0
                            && whole.messages[0] == contributed[first]
                            && contributed[..first]
                                .iter()
                                .any(|m| m["role"] == "assistant")
                        {
                            script.lock().count("baseline past assistant");
                        }
                    }
                    if step % 10 == 9 {
                        // Reads with an earlier cutoff share the kept range.
                        let at = script.lock().pick_written();
                        same_as_whole(&runtime, &context, &root, Some(at)).await?;
                        same_as_whole(&runtime, &context, &root, None).await?;
                    }
                }
                // A fork sees its parent's entries through the fork point and extends with its own.
                let at = script.lock().pick_written();
                let fork = root
                    .fork(
                        at,
                        ConversationCreateOptions::new(ConversationOwnership::Ownerless),
                        &context,
                    )
                    .await?;
                for _ in 0..20 {
                    same_as_whole(&runtime, &context, &fork, None).await?;
                    append_random(&script, &runtime, &context, fork.id).await?;
                }
                Ok(())
            })
        }),
    )
    .await;
    let seen = script.lock().seen.clone();
    for category in [
        "user",
        "assistant",
        "aborted",
        "error",
        "deferred",
        "result",
        "stray result",
        "system",
        "baseline system",
        "baseline past assistant",
        "note",
        "omit",
        "replace",
        "head",
    ] {
        assert!(
            seen.get(category).copied().unwrap_or(0) > 0,
            "category {category} never generated: {seen:?}"
        );
    }
    chat.harness.close(ctx()).await.unwrap();
}
