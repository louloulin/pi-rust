//! Port of `test/tool-search.test.ts` (deferred tools and the `tool_search` tool over the Harness) and the ranking
//! of `src/search.ts`. Not ported: the fork-and-reset case and the "extension gone for a while" case, which
//! depend on the TypeScript conversation API (`fork` at an entry with the agent document rewound) beyond what the
//! Rust `Conversation` offers in these tests; the load itself is covered by the `modelTools` assertions.

mod harness_support;

use harness_support::*;
use pi_durable::harness::agent::agent_doc;
use pi_durable::harness::docs::read_doc;
use pi_durable::harness::{
    AgentChange, AgentState, Change, Extension, NameSelection, NamesChange, SubmissionDraft,
    ToolControl, ToolExecutionResult, ToolRegistration,
};
use pi_durable::search::{rank_documents, tokenize, SearchDocument};
use pi_durable::tool_search::{create_tool_search_extension, tool_search};
use pi_durable::types::EntryRecord;
use serde_json::{json, Value};

fn tool(name: &str, description: &str, deferred: bool) -> ToolRegistration {
    let text = format!("{name} ran");
    let mut tool = ToolRegistration::new(
        name,
        description,
        json!({"type": "object", "properties": {"number": {"type": "number", "description": "Issue number"}}}),
        move |_, _, _| {
            let text = text.clone();
            async move { Ok(ToolExecutionResult::text(text)) }
        },
    );
    tool.deferred = deferred;
    tool
}

fn add_tool(setup: &Setup, tool: ToolRegistration) {
    install(
        &setup.registry,
        Extension::new(format!("tool:{}", tool.name)).with_tool(tool),
    );
}

/// `alpha`, the deferred `github_get_issue` and `github_list_repos`, then `omega`, and `tool_search` last.
fn tool_search_setup() -> Setup {
    let setup = setup();
    add_tool(&setup, tool("alpha", "Alpha tool", false));
    add_tool(
        &setup,
        tool("github_get_issue", "Get a GitHub issue by number", true),
    );
    add_tool(
        &setup,
        tool("github_list_repos", "List the repositories of a user", true),
    );
    add_tool(&setup, tool("omega", "Omega tool", false));
    install(&setup.registry, create_tool_search_extension());
    setup
}

fn call(name: &str, args: Value, id: &str) -> Value {
    assistant_calls("", &[(id, name, args)])
}

async fn offered(root: &pi_durable::harness::Conversation) -> Vec<String> {
    root.agent(ctx())
        .await
        .unwrap()
        .tools
        .into_iter()
        .map(|tool| tool.name)
        .collect()
}

async fn deferred_names(root: &pi_durable::harness::Conversation) -> Vec<String> {
    root.agent(ctx())
        .await
        .unwrap()
        .deferred
        .into_iter()
        .map(|tool| tool.name)
        .collect()
}

/// The model messages of the `pi.system` entries, oldest first.
fn system_messages(entries: &[EntryRecord]) -> Vec<Value> {
    entries
        .iter()
        .filter(|entry| entry.kind == "pi.system")
        .map(|entry| entry.model.as_ref().unwrap()[0].clone())
        .collect()
}

fn tool_result_texts(entries: &[EntryRecord]) -> Vec<String> {
    entries
        .iter()
        .filter(|entry| entry.kind == "pi.tool-result")
        .map(|entry| text_of(&entry.model.as_ref().unwrap()[0]))
        .collect()
}

fn names(message: &Value, key: &str) -> Option<Vec<String>> {
    message.get(key).map(|tools| {
        tools
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["name"].as_str().unwrap().to_owned())
            .collect()
    })
}

async fn model_tools(root: &pi_durable::harness::Conversation) -> Option<NameSelection> {
    let id = root.id;
    root.commit(
        move |tx| async move {
            Ok(read_doc::<AgentState>(&tx, agent_doc(), id)
                .await?
                .model_tools)
        },
        ctx(),
    )
    .await
    .unwrap()
}

async fn go(root: &pi_durable::harness::Conversation, text: &str) {
    root.submit(SubmissionDraft::input(text), ctx())
        .await
        .unwrap()
        .wait(ctx())
        .await
        .unwrap();
}

fn add_only(names: &[&str]) -> Option<NameSelection> {
    Some(NameSelection::Edit {
        add: Some(names.iter().map(|name| (*name).to_owned()).collect()),
        remove: None,
    })
}

// "offers a deferred tool only once tool_search loads it, by appending its declaration"
#[tokio::test]
async fn offers_a_deferred_tool_only_once_tool_search_loads_it() {
    let setup = tool_search_setup();
    setup.faux.respond([
        call(
            "tool_search",
            json!({"query": "github issue", "limit": 1}),
            "c1",
        ),
        call("github_get_issue", json!({"number": 42}), "c2"),
        assistant("done"),
    ]);
    let (harness, root) = open_chat(memory(), &setup).await;
    harness.resume().unwrap();
    assert_eq!(offered(&root).await, ["alpha", "omega", "tool_search"]);
    assert_eq!(
        deferred_names(&root).await,
        ["github_get_issue", "github_list_repos"]
    );
    // Deferred tools stay callable by other tools, such as code mode scripts.
    let agent = root.agent(ctx()).await.unwrap();
    assert!(agent
        .callable
        .iter()
        .any(|tool| tool.name == "github_get_issue"));
    go(&root, "go").await;
    let entries = all_entries(&root).await;
    let texts = tool_result_texts(&entries);
    assert_eq!(
        texts[0],
        "Loaded 1 tool. They are available from your next call:\n- github_get_issue: Get a GitHub issue by number"
    );
    assert_eq!(texts[1], "github_get_issue ran");
    assert_eq!(model_tools(&root).await, add_only(&["github_get_issue"]));
    assert_eq!(
        offered(&root).await,
        ["alpha", "omega", "tool_search", "github_get_issue"]
    );
    // A later search sees only the tools not loaded yet.
    assert_eq!(deferred_names(&root).await, ["github_list_repos"]);
    // The load appended the declaration: no tool was removed and declared again, so the cached prefix holds.
    let messages = system_messages(&entries);
    assert_eq!(
        names(&messages[0], "toolsAdded").unwrap(),
        ["alpha", "omega", "tool_search"]
    );
    assert_eq!(
        names(&messages[1], "toolsAdded").unwrap(),
        ["github_get_issue"]
    );
    assert!(messages[1].get("toolsRemoved").is_none());
    harness.close(ctx()).await.unwrap();
}

// "appends each loaded tool in load order, not registry order"
#[tokio::test]
async fn appends_each_loaded_tool_in_load_order() {
    let setup = tool_search_setup();
    setup.faux.respond([
        call(
            "tool_search",
            json!({"query": "repositories", "limit": 1}),
            "c1",
        ),
        call("tool_search", json!({"query": "issue", "limit": 1}), "c2"),
        assistant("done"),
    ]);
    let (harness, root) = open_chat(memory(), &setup).await;
    harness.resume().unwrap();
    go(&root, "go").await;
    assert_eq!(
        offered(&root).await,
        [
            "alpha",
            "omega",
            "tool_search",
            "github_list_repos",
            "github_get_issue"
        ]
    );
    let messages = system_messages(&all_entries(&root).await);
    let loads: Vec<Option<Vec<String>>> = messages[1..]
        .iter()
        .map(|message| names(message, "toolsAdded"))
        .collect();
    assert_eq!(
        loads,
        [
            Some(vec!["github_list_repos".to_owned()]),
            Some(vec!["github_get_issue".to_owned()])
        ]
    );
    assert!(messages[1..]
        .iter()
        .all(|message| message.get("toolsRemoved").is_none()));
    harness.close(ctx()).await.unwrap();
}

// "records loads by name: unknown and non-deferred names change nothing, remove wins, and a load lifts it"
#[tokio::test]
async fn records_loads_by_name() {
    let setup = tool_search_setup();
    let mut grow = ToolRegistration::new(
        "grow",
        "grow",
        json!({"type": "object", "properties": {}}),
        |_, _, _| async {
            Ok(ToolExecutionResult {
                output: Some(vec![]),
                control: Some(ToolControl {
                    add_tools: vec!["github_get_issue".into(), "alpha".into(), "ghost".into()],
                    ..Default::default()
                }),
                ..Default::default()
            })
        },
    );
    grow.deferred = false;
    add_tool(&setup, grow);
    setup.faux.respond([
        call("grow", json!({}), "c1"),
        assistant("done"),
        call("grow", json!({}), "c1"),
        assistant("done"),
    ]);
    let (harness, root) = open_chat(memory(), &setup).await;
    harness.resume().unwrap();
    go(&root, "go").await;
    let all = add_only(&["github_get_issue", "alpha", "ghost"]);
    assert_eq!(model_tools(&root).await, all);
    assert_eq!(
        offered(&root).await,
        ["alpha", "omega", "tool_search", "grow", "github_get_issue"]
    );
    // A name in both remove and add is not offered.
    root.configure(
        AgentChange {
            model_tools: Change::Set(NamesChange::Edit {
                remove: Some(vec!["github_get_issue".into()]),
                add: Some(vec!["github_get_issue".into()]),
            }),
            ..Default::default()
        },
        ctx(),
    )
    .await
    .unwrap();
    assert!(!offered(&root)
        .await
        .contains(&"github_get_issue".to_owned()));
    // Loading it again drops it from remove.
    go(&root, "again").await;
    assert_eq!(model_tools(&root).await, all);
    assert!(offered(&root)
        .await
        .contains(&"github_get_issue".to_owned()));
    harness.close(ctx()).await.unwrap();
}

// "finds nothing for an unrelated query and loads nothing"
#[tokio::test]
async fn finds_nothing_for_an_unrelated_query_and_loads_nothing() {
    let setup = tool_search_setup();
    setup.faux.respond([
        call("tool_search", json!({"query": "weather forecast"}), "c1"),
        assistant("done"),
    ]);
    let (harness, root) = open_chat(memory(), &setup).await;
    harness.resume().unwrap();
    go(&root, "go").await;
    assert_eq!(
        tool_result_texts(&all_entries(&root).await),
        ["No matching tools found."]
    );
    assert_eq!(model_tools(&root).await, None);
    harness.close(ctx()).await.unwrap();
}

// Not in the TypeScript test: the arguments `tool_search` refuses, and what it loads.
#[test]
fn tool_search_validates_its_arguments_and_reports_what_it_loads() {
    let deferred = vec![
        tool(
            "github_get_issue",
            "Get a GitHub issue by number\nsecond line",
            true,
        ),
        tool("github_list_repos", "List repositories", true),
    ];
    assert_eq!(
        tool_search("  ", None, &deferred).unwrap_err().to_string(),
        "query must not be empty"
    );
    for limit in [0.0, -1.0, 1.5, f64::NAN] {
        assert_eq!(
            tool_search("issue", Some(limit), &deferred)
                .unwrap_err()
                .to_string(),
            "limit must be a positive integer"
        );
    }
    // Both tools have a parameter described as "Issue number"; the name and description rank `github_get_issue` first.
    let result = tool_search("issue", Some(1.0), &deferred).unwrap();
    assert_eq!(
        result.details,
        Some(json!({"loaded": ["github_get_issue"]}))
    );
    assert_eq!(
        result.output,
        Some(vec![
            json!({"type": "text", "text": "Loaded 1 tool. They are available from your next call:\n- github_get_issue: Get a GitHub issue by number"})
        ])
    );
    assert_eq!(result.control.unwrap().add_tools, ["github_get_issue"]);
    let both = tool_search("issue", None, &deferred).unwrap();
    assert_eq!(
        both.details,
        Some(json!({"loaded": ["github_get_issue", "github_list_repos"]}))
    );
    let none = tool_search("weather", None, &deferred).unwrap();
    assert!(none.control.is_none());
    assert_eq!(none.details, Some(json!({"loaded": []})));
}

// ─── search.ts ──────────────────────────────────────────────────────────────────────────────────

fn docs(entries: &[(&str, &str)]) -> Vec<SearchDocument> {
    entries
        .iter()
        .map(|(name, text)| SearchDocument {
            name: (*name).into(),
            text: (*text).into(),
        })
        .collect()
}

// Not in the TypeScript tests (the ranking is covered there only through tool_search and code mode).
#[test]
fn tokenizes_camel_case_drops_stop_words_and_stems() {
    assert_eq!(tokenize("getIssueByNumber"), ["get", "issue", "number"]);
    assert_eq!(tokenize("HTMLParser parses"), ["html", "parser", "parse"]);
    assert_eq!(
        tokenize("the issues of a repository"),
        ["issue", "repository"]
    );
    assert_eq!(
        tokenize("searches, boxes and entries"),
        ["search", "box", "entry"]
    );
    assert_eq!(
        tokenize("mcp__github__get_issue 42"),
        ["mcp", "github", "get", "issue", "42"]
    );
    assert_eq!(tokenize("class glass"), ["class", "glass"]);
}

#[test]
fn ranks_documents_by_bm25_with_ties_in_document_order() {
    let documents = docs(&[
        ("a", "list repositories of a user"),
        ("b", "get a github issue by number"),
        ("c", "github issue tracker github issue"),
        ("d", "weather"),
    ]);
    assert_eq!(rank_documents("github issue", &documents, 8), ["c", "b"]);
    assert_eq!(rank_documents("github issue", &documents, 1), ["c"]);
    assert_eq!(
        rank_documents("forecast", &documents, 8),
        Vec::<String>::new()
    );
    assert_eq!(rank_documents("", &documents, 8), Vec::<String>::new());
    assert_eq!(rank_documents("issue", &documents, 0), Vec::<String>::new());
    let twins = docs(&[("first", "same words"), ("second", "same words")]);
    assert_eq!(rank_documents("words", &twins, 8), ["first", "second"]);
}
