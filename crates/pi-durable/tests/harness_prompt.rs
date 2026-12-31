//! Port of `test/harness-prompt.test.ts`. Section order is registration order, as in TypeScript. Planned section
//! patches are compared as JSON text, because `Value` equality ignores key order.

mod harness_support;

use std::sync::Arc;

use harness_support::*;
use pi_chord::context::{with_abort_signal, AbortSignal};
use pi_durable::harness::agent::{resolve_agent, resolve_settings};
use pi_durable::harness::messages::{
    get_current_tools, replay_sections, to_tool_declaration, Sections,
};
use pi_durable::harness::prompt::{plan_system_entries, render_sections};
use pi_durable::harness::{
    section, wrap_section, Conversation, Extension, HarnessSettings, PromptInput, PromptSection,
    ToolExecutionResult, ToolRegistration,
};
use pi_durable::ids::EntryId;
use pi_durable::types::{ContextEditAction, DraftHead, EntryDraft};
use pi_durable::Error;
use serde_json::{json, Value};

fn user(text: &str) -> Value {
    json!({"role": "user", "content": text, "timestamp": 1})
}

fn desired_of(pairs: &[(&str, &str)]) -> Sections {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

/// One planned entry: the section patch and the ids it omits.
#[derive(Debug, PartialEq)]
struct Planned {
    sections: String,
    omit: Option<Vec<EntryId>>,
}

fn planned(sections: Value) -> Planned {
    Planned {
        sections: sections.to_string(),
        omit: None,
    }
}

async fn root_conversation() -> Conversation {
    let setup = setup();
    let harness = open(memory(), &setup).await;
    // The conversation handle keeps the harness alive.
    harness.root(None, ctx()).await.unwrap()
}

async fn append_all(conversation: &Conversation, drafts: Vec<EntryDraft>) {
    let id = conversation.id;
    conversation
        .commit(
            move |tx| async move {
                for draft in drafts {
                    tx.append_entry(id, draft).await?;
                }
                Ok(())
            },
            ctx(),
        )
        .await
        .unwrap();
}

/// Plan against the current context, append the plan, and check that replay then yields `desired`.
async fn apply(conversation: &Conversation, desired: &[(&str, &str)]) -> Vec<Planned> {
    let desired = desired_of(desired);
    let view = conversation.context(ctx(), None).await.unwrap();
    let drafts = plan_system_entries(&view, &desired, &[], 7);
    let result: Vec<Planned> = drafts
        .iter()
        .map(|draft| {
            let message = &draft.model.as_ref().unwrap()[0];
            assert_eq!(message["role"], "system");
            assert_eq!(message["content"], "");
            assert_eq!(message["timestamp"], 7);
            let omit = draft.edits.as_ref().map(|edits| {
                edits
                    .iter()
                    .map(|edit| {
                        assert_eq!(edit.action, ContextEditAction::Omit);
                        edit.target
                    })
                    .collect()
            });
            Planned {
                sections: message["sections"].to_string(),
                omit,
            }
        })
        .collect();
    append_all(conversation, drafts).await;
    let replayed = replay_sections(&conversation.context(ctx(), None).await.unwrap().messages);
    assert_eq!(
        replayed.into_iter().collect::<Vec<_>>(),
        desired.into_iter().collect::<Vec<_>>()
    );
    result
}

async fn last_system_id(conversation: &Conversation) -> EntryId {
    let page = conversation
        .entries(
            pi_durable::types::EntryQuery::new(conversation.id),
            100,
            None,
            ctx(),
        )
        .await
        .unwrap();
    // Newest first: the first match is the latest system entry.
    page.items
        .iter()
        .find(|entry| entry.kind == "pi.system")
        .unwrap()
        .id
}

async fn marker(conversation: &Conversation, head: Option<EntryId>) -> EntryId {
    let id = conversation.id;
    conversation
        .commit(
            move |tx| async move {
                let mut draft = EntryDraft::new("summary");
                draft.head = Some(head.map(DraftHead::Entry).unwrap_or(DraftHead::SelfEntry));
                draft.model = Some(vec![user("summary")]);
                Ok(tx.append_entry(id, draft).await?.id)
            },
            ctx(),
        )
        .await
        .unwrap()
}

fn plain_section(
    key: &str,
    render: impl Fn() -> Result<Option<String>, &'static str> + Send + Sync + 'static,
) -> PromptSection {
    let render = Arc::new(render);
    section(key, move |_, _| {
        let render = render.clone();
        async move { render().map_err(Error::msg) }
    })
}

#[tokio::test]
async fn renders_sections_with_tags_omissions_wrappers_and_failures() {
    let setup = setup();
    let mut preamble = plain_section("preamble", || Ok(Some("You are helpful.".into())));
    preamble.tag = Some(false);
    install(
        &setup.registry,
        Extension::new("sections")
            .with_section(preamble)
            .with_section(plain_section("cwd", || Ok(Some("/repo".into()))))
            .with_section(plain_section("skipped", || Ok(None)))
            .with_section(plain_section("failing", || Err("render failed")))
            .with_section(plain_section("new-failing", || Err("also failed"))),
    );
    install(
        &setup.registry,
        Extension::new("git").with_wrap(wrap_section("cwd", |inner| {
            let render = inner.render.clone();
            let mut wrapped = inner.clone();
            wrapped.render = Arc::new(move |input, context| {
                let render = render.clone();
                Box::pin(async move {
                    Ok(render(input, context)
                        .await?
                        .map(|text| format!("{text} (git)")))
                })
            });
            Ok(wrapped)
        })),
    );
    let harness = open(memory(), &setup).await;
    let reports = Arc::new(parking_lot::Mutex::new(Vec::<String>::new()));
    let shown = Sections::from([
        (
            "failing".to_owned(),
            "<failing>\nold\n</failing>".to_owned(),
        ),
        ("cwd".to_owned(), "stale".to_owned()),
    ]);
    let agent = resolve_agent(
        None,
        &setup.registry.snapshot(),
        &resolve_settings(&HarnessSettings::default()),
        &|error| panic!("{error}"),
    );
    let input = PromptInput {
        conversation_id: pi_durable::ids::ROOT_CONVERSATION_ID,
        agent: agent.clone(),
        env: None,
        shown: shown.clone(),
        read: harness.session().clone(),
    };
    let sink = reports.clone();
    let desired = render_sections(
        &agent.sections,
        &input,
        &shown,
        &move |error| sink.lock().push(error.to_string()),
        ctx(),
    )
    .await
    .unwrap();
    assert_eq!(
        desired.into_iter().collect::<Vec<_>>(),
        desired_of(&[
            ("preamble", "You are helpful."),
            ("cwd", "<cwd>\n/repo (git)\n</cwd>"),
            ("failing", "<failing>\nold\n</failing>"),
        ])
        .into_iter()
        .collect::<Vec<_>>()
    );
    assert_eq!(reports.lock().clone(), ["render failed", "also failed"]);
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn propagates_section_errors_after_cancellation() {
    let setup = setup();
    let harness = open(memory(), &setup).await;
    let signal = AbortSignal::new();
    signal.abort("cancelled");
    let cancelled = with_abort_signal(signal, ctx());
    let failing = plain_section("a", || Err("cancelled"));
    let agent = resolve_agent(
        None,
        &setup.registry.snapshot(),
        &resolve_settings(&HarnessSettings::default()),
        &|_| {},
    );
    let input = PromptInput {
        conversation_id: pi_durable::ids::ROOT_CONVERSATION_ID,
        agent,
        env: None,
        shown: Sections::new(),
        read: harness.session().clone(),
    };
    let error = render_sections(&[failing], &input, &Sections::new(), &|_| {}, &cancelled)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("cancelled"), "{error}");
    harness.close(ctx()).await.unwrap();
}

#[test]
fn replays_sections_in_place_and_deletes_on_null() {
    let system = |sections: Value| json!({"role": "system", "content": "", "sections": sections, "timestamp": 1});
    let shown = replay_sections(&[
        system(json!({"a": "1", "b": "2", "c": "3"})),
        user("x"),
        system(json!({"b": "20", "a": null})),
        system(json!({"a": "10"})),
    ]);
    assert_eq!(
        shown.into_iter().collect::<Vec<_>>(),
        [
            ("b".into(), "20".into()),
            ("c".into(), "3".into()),
            ("a".into(), "10".into())
        ]
    );
}

#[tokio::test]
async fn emits_minimal_value_patches_removals_and_additions() {
    let conversation = root_conversation().await;
    assert_eq!(
        apply(&conversation, &[("a", "1"), ("b", "2"), ("c", "3")]).await,
        [planned(json!({"a": "1", "b": "2", "c": "3"}))]
    );
    assert_eq!(
        apply(
            &conversation,
            &[("a", "1"), ("b", "20"), ("c", "3"), ("d", "4")]
        )
        .await,
        [planned(json!({"b": "20", "d": "4"}))]
    );
    assert_eq!(
        apply(&conversation, &[("a", "1"), ("c", "3"), ("d", "4")]).await,
        [planned(json!({"b": null}))]
    );
    assert!(apply(&conversation, &[("a", "1"), ("c", "3"), ("d", "4")])
        .await
        .is_empty());
    assert_eq!(
        apply(&conversation, &[]).await,
        [planned(json!({"a": null, "c": null, "d": null}))]
    );
}

#[tokio::test]
async fn rewrites_order_only_changes_and_re_additions_as_two_entries() {
    let conversation = root_conversation().await;
    apply(&conversation, &[("a", "1"), ("b", "2")]).await;
    assert_eq!(
        apply(&conversation, &[("b", "2"), ("a", "1")]).await,
        [
            planned(json!({"a": null, "b": null})),
            planned(json!({"b": "2", "a": "1"}))
        ]
    );
    let readded = root_conversation().await;
    apply(&readded, &[("a", "1"), ("b", "2"), ("c", "3")]).await;
    assert_eq!(
        apply(&readded, &[("a", "1"), ("c", "3")]).await,
        [planned(json!({"b": null}))]
    );
    // Patching would append `b` after `c`.
    assert_eq!(
        apply(&readded, &[("a", "1"), ("b", "2"), ("c", "3")]).await,
        [
            planned(json!({"a": null, "c": null})),
            planned(json!({"a": "1", "b": "2", "c": "3"}))
        ]
    );
}

#[tokio::test]
async fn rebaselines_after_a_head_marker_omitting_retained_deltas_on_both_sides_of_it() {
    let conversation = root_conversation().await;
    apply(&conversation, &[("a", "1"), ("b", "2")]).await;
    let id = conversation.id;
    conversation
        .commit(
            move |tx| async move {
                let mut draft = EntryDraft::new("pi.user");
                draft.model = Some(vec![user("hi")]);
                tx.append_entry(id, draft).await
            },
            ctx(),
        )
        .await
        .unwrap();
    apply(&conversation, &[("a", "1"), ("b", "20")]).await;
    let delta = last_system_id(&conversation).await;
    // The head keeps the delta but cuts its baseline: replay alone would show only `b`.
    marker(&conversation, Some(delta)).await;
    assert_eq!(
        apply(&conversation, &[("a", "1"), ("b", "20")]).await,
        [Planned {
            sections: json!({"a": "1", "b": "20"}).to_string(),
            omit: Some(vec![delta])
        }]
    );
    let baseline = last_system_id(&conversation).await;
    // A system entry follows the marker now, so later changes are ordinary patches.
    assert_eq!(
        apply(&conversation, &[("a", "1"), ("b", "21")]).await,
        [planned(json!({"b": "21"}))]
    );
    let after = last_system_id(&conversation).await;
    // A second marker keeps deltas from both sides of the first one.
    marker(&conversation, Some(delta)).await;
    assert_eq!(
        apply(&conversation, &[("a", "1"), ("b", "21")]).await,
        [Planned {
            sections: json!({"a": "1", "b": "21"}).to_string(),
            omit: Some(vec![delta, baseline, after])
        }]
    );
}

#[tokio::test]
async fn writes_a_complete_post_head_baseline_even_when_replay_already_matches() {
    let conversation = root_conversation().await;
    apply(&conversation, &[("a", "1")]).await;
    let baseline = last_system_id(&conversation).await;
    marker(&conversation, Some(baseline)).await;
    assert_eq!(
        apply(&conversation, &[("a", "1")]).await,
        [Planned {
            sections: json!({"a": "1"}).to_string(),
            omit: Some(vec![baseline])
        }]
    );
    marker(&conversation, None).await;
    assert_eq!(apply(&conversation, &[]).await, [planned(json!({}))]);
    assert!(apply(&conversation, &[]).await.is_empty());
}

fn declaration(name: &str, description: &str) -> ToolRegistration {
    ToolRegistration::new(
        name,
        description,
        json!({"type": "object", "properties": {}}),
        |_, _, _| async { Ok(ToolExecutionResult::text("")) },
    )
}

#[derive(Debug, Default, PartialEq)]
struct ToolPlan {
    removed: Option<Vec<String>>,
    added: Option<Vec<String>>,
    sections: Option<String>,
}

fn plan(removed: &[&str], added: &[&str], sections: Option<Value>) -> ToolPlan {
    let names =
        |list: &[&str]| (!list.is_empty()).then(|| list.iter().map(|n| n.to_string()).collect());
    ToolPlan {
        removed: names(removed),
        added: names(added),
        sections: sections.map(|s| s.to_string()),
    }
}

/// Plan tools (and sections), append the plan, check that replay offers `tools` in order, and return each message's
/// changes.
async fn apply_tools(
    conversation: &Conversation,
    tools: &[ToolRegistration],
    sections: &[(&str, &str)],
) -> Vec<ToolPlan> {
    let view = conversation.context(ctx(), None).await.unwrap();
    let drafts = plan_system_entries(&view, &desired_of(sections), tools, 7);
    let names = |message: &Value, key: &str| {
        message.get(key).and_then(Value::as_array).map(|list| {
            list.iter()
                .map(|t| t["name"].as_str().unwrap().to_owned())
                .collect::<Vec<_>>()
        })
    };
    let result: Vec<ToolPlan> = drafts
        .iter()
        .map(|draft| {
            let message = &draft.model.as_ref().unwrap()[0];
            ToolPlan {
                removed: names(message, "toolsRemoved"),
                added: names(message, "toolsAdded"),
                sections: message.get("sections").map(|s| s.to_string()),
            }
        })
        .collect();
    append_all(conversation, drafts).await;
    let offered = get_current_tools(&conversation.context(ctx(), None).await.unwrap().messages);
    let wanted: Vec<Value> = tools
        .iter()
        .map(|tool| to_tool_declaration(&tool.declaration()))
        .collect();
    assert_eq!(offered, wanted);
    result
}

fn only_tools(plans: Vec<ToolPlan>) -> Vec<ToolPlan> {
    // Planning tools only: section patches are absent from these cases.
    plans
        .into_iter()
        .map(|plan| ToolPlan {
            sections: plan.sections.filter(|s| s != "{}"),
            ..plan
        })
        .collect()
}

#[tokio::test]
async fn adds_removes_replaces_changed_declarations_and_rewrites_the_order_when_needed() {
    let conversation = root_conversation().await;
    let (a, b, c) = (
        declaration("a", "a"),
        declaration("b", "b"),
        declaration("c", "c"),
    );
    assert_eq!(
        only_tools(apply_tools(&conversation, &[a.clone(), b.clone()], &[]).await),
        [plan(&[], &["a", "b"], None)]
    );
    assert!(apply_tools(&conversation, &[a.clone(), b.clone()], &[])
        .await
        .is_empty());
    assert_eq!(
        only_tools(apply_tools(&conversation, &[a.clone(), b.clone(), c.clone()], &[]).await),
        [plan(&[], &["c"], None)]
    );
    assert_eq!(
        only_tools(apply_tools(&conversation, &[a.clone(), c.clone()], &[]).await),
        [plan(&["b"], &[], None)]
    );
    // A changed declaration at the end is removed and re-added in place.
    let c2 = declaration("c", "changed");
    assert_eq!(
        only_tools(apply_tools(&conversation, &[a.clone(), c2.clone()], &[]).await),
        [plan(&["c"], &["c"], None)]
    );
    // A changed declaration in the middle would move to the end, so the whole order is rewritten.
    let a2 = declaration("a", "changed");
    assert_eq!(
        only_tools(apply_tools(&conversation, &[a2.clone(), c2.clone()], &[]).await),
        [plan(&["a", "c"], &["a", "c"], None)]
    );
    // Order-only change.
    assert_eq!(
        only_tools(apply_tools(&conversation, &[c2.clone(), a2.clone()], &[]).await),
        [plan(&["a", "c"], &["c", "a"], None)]
    );
    assert_eq!(
        only_tools(apply_tools(&conversation, &[], &[]).await),
        [plan(&["c", "a"], &[], None)]
    );
}

#[tokio::test]
async fn puts_tool_changes_on_the_section_entry_and_re_declares_every_tool_after_a_head_cut() {
    let conversation = root_conversation().await;
    let (a, b) = (declaration("a", "a"), declaration("b", "b"));
    assert_eq!(
        apply_tools(&conversation, &[a.clone()], &[("x", "1"), ("y", "2")]).await,
        [plan(&[], &["a"], Some(json!({"x": "1", "y": "2"})))]
    );
    // Section order changes need two entries; the tool change rides on the second.
    assert_eq!(
        apply_tools(
            &conversation,
            &[a.clone(), b.clone()],
            &[("y", "2"), ("x", "1")]
        )
        .await,
        [
            plan(&[], &[], Some(json!({"x": null, "y": null}))),
            plan(&[], &["b"], Some(json!({"y": "2", "x": "1"})))
        ]
    );
    marker(&conversation, None).await;
    assert_eq!(
        apply_tools(&conversation, &[a, b], &[("y", "2"), ("x", "1")]).await,
        [plan(&[], &["a", "b"], Some(json!({"y": "2", "x": "1"})))]
    );
}
