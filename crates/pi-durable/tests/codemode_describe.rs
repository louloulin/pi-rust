//! Port of `test/codemode-describe.test.ts`: the code mode description and the `codemode` prompt section.
//!
//! Not ported: the assertion that the `codemode` tool declaration carries `constrainedSampling` with the script
//! grammar. `ToolRegistration` has no such field in this harness (reported in `docs/DURABLE_PORT.md`).

mod harness_support;

use std::sync::Arc;

use harness_support::*;
use pi_codemode::{CodemodeSandbox, HostOptions, SandboxOptions};
use pi_durable::codemode::{
    codemode_description, codemode_section, create_codemode_extension, CodemodeNamespace,
    CodemodeToolOptions,
};
use pi_durable::harness::{
    Caller, Extension, SubmissionDraft, ToolExecutionResult, ToolRegistration,
};
use serde_json::json;

fn tool(name: &str, description: &str) -> ToolRegistration {
    ToolRegistration::new(
        name,
        description,
        json!({
            "type": "object",
            "properties": {"path": {"type": "string", "description": "File path"}},
            "required": ["path"]
        }),
        |_, _, _| async {
            Ok(ToolExecutionResult {
                output: Some(Vec::new()),
                ..Default::default()
            })
        },
    )
}

fn github() -> CodemodeNamespace {
    CodemodeNamespace::new("github", "mcp__github__").with_description("GitHub MCP server")
}

#[test]
fn keeps_the_tool_description_the_same_for_every_conversation() {
    let text = codemode_description(false);
    assert!(text.contains("`await tools.<name>({ ...args })`"));
    assert!(text.contains("searchTools(query"));
    assert!(text
        .contains("The `codemode` section of the system prompt lists the tools scripts can call"));
    assert!(!text.contains("`models`"));
    assert!(codemode_description(true).contains("`models`"));
}

#[test]
fn lists_callable_tools_as_declarations_grouped_by_namespace_with_namespace_descriptions() {
    let section = codemode_section(
        &[
            tool("read", "Read a file."),
            tool("mcp__github__list_issues", "List issues."),
        ],
        &[github()],
        3000,
    )
    .unwrap();
    assert!(section.contains("### `read`\nRead a file."));
    assert!(section.contains("read(args: {"));
    assert!(section.contains("## github\nGitHub MCP server"));
    // Tools before namespaces; a namespace's tools after its heading.
    assert!(section.find("### `read`").unwrap() < section.find("## github").unwrap());
    assert!(
        section.find("## github").unwrap()
            < section.find("### `mcp__github__list_issues`").unwrap()
    );
    assert!(section.contains("Promise<string>"));
}

#[test]
fn lists_what_fits_the_budget_every_namespace_before_any_is_complete_and_says_what_is_left_out() {
    let github_tools: Vec<ToolRegistration> = (0..30)
        .map(|index| tool(&format!("mcp__github__tool{index}"), &"x".repeat(200)))
        .collect();
    let mut all = vec![tool("read", "Read a file.")];
    all.extend(github_tools.clone());
    let section = codemode_section(&all, &[github()], 400).unwrap();
    assert!(section.contains("### `read`"));
    assert!(section.contains("## github (some tools not listed)"));
    assert!(!section.contains("tool29"));
    assert!(codemode_section(&github_tools, &[github()], 10)
        .unwrap()
        .contains("## github (tools not listed)"));
    assert_eq!(codemode_section(&[], &[github()], 3000), None);
}

#[test]
fn uses_the_longest_matching_namespace_prefix() {
    let section = codemode_section(
        &[tool("mcp__github__x", "x")],
        &[CodemodeNamespace::new("git", "mcp__git"), github()],
        3000,
    )
    .unwrap();
    assert!(section.contains("## github"));
    assert!(!section.contains("## git\n"));
}

#[tokio::test]
async fn renders_the_section_from_the_conversations_callable_tools_into_the_system_prompt() {
    let setup = setup();
    let sandbox =
        Arc::new(CodemodeSandbox::host(SandboxOptions::default(), HostOptions::default()).unwrap());
    install(
        &setup.registry,
        create_codemode_extension(
            CodemodeToolOptions::new(sandbox).with_namespaces(vec![github()]),
        ),
    );
    let mut listed = tool("mcp__github__list_issues", "List issues.");
    listed.callers = Some(vec![Caller::Tools]);
    let mut deferred = tool("mcp__github__get_issue", "Get an issue.");
    deferred.deferred = true;
    install(
        &setup.registry,
        Extension::new("tools")
            .with_tool(tool("read", "Read a file."))
            .with_tool(listed)
            .with_tool(deferred),
    );
    setup.faux.respond([assistant("hi")]);
    let (harness, root) = open_chat(memory(), &setup).await;
    harness.resume().unwrap();
    root.submit(SubmissionDraft::input("go"), ctx())
        .await
        .unwrap()
        .wait(ctx())
        .await
        .unwrap();
    let entries = all_entries(&root).await;
    let system = entries
        .iter()
        .find(|entry| entry.kind == "pi.system")
        .unwrap();
    let sections = &system.model.as_ref().unwrap()[0]["sections"];
    let codemode = sections["codemode"].as_str().unwrap();
    assert!(codemode.contains("### `read`"));
    assert!(codemode.contains("### `mcp__github__list_issues`"));
    // Deferred tools are found with searchTools(), not listed.
    assert!(!codemode.contains("mcp__github__get_issue"));
    // The code mode tool itself is not callable from scripts.
    assert!(!codemode.contains("### `codemode`"));
    harness.close(ctx()).await.unwrap();
}
