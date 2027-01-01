//! The `tool_search` tool, a copy of the coding agent's: the model searches the deferred tools it is not offered yet,
//! and the matches are loaded with `control.add_tools`, so the next request offers them. Loading writes the
//! conversation's `modelTools` (its `add`), so loaded tools stay offered on that branch, also after a compaction.
//! Port of `tool-search/**`.

use pi_chord::context::Context;
use serde_json::{json, Map, Value};

use crate::error::{Error, Result};
use crate::harness::{
    Caller, Extension, Replay, ToolControl, ToolExecutionResult, ToolRegistration,
};
use crate::search::{rank_documents, SearchDocument};

/// Name of the tool.
pub const TOOL_SEARCH_TOOL_NAME: &str = "tool_search";
/// Matches loaded when the call gives no `limit`.
pub const DEFAULT_TOOL_SEARCH_LIMIT: usize = 8;

/// Fixed, so it does not change while deferred tools are registered, for example as MCP servers connect.
fn description() -> String {
    format!("# Tool discovery\n\nSearches over deferred tool metadata with BM25 and exposes matching tools for the next model call.\n\nSome of the tools, such as tools of MCP servers, may not have been provided to you upfront, and you should use this tool (`{TOOL_SEARCH_TOOL_NAME}`) to search for the required tools. For MCP tool discovery, always use `{TOOL_SEARCH_TOOL_NAME}`.")
}

/// Schema descriptions and property names, recursively.
fn schema_text(schema: &Value, parts: &mut Vec<String>) {
    let Some(object) = schema.as_object() else {
        return;
    };
    if let Some(description) = object.get("description").and_then(Value::as_str) {
        parts.push(description.to_owned());
    }
    if let Some(properties) = object.get("properties").and_then(Value::as_object) {
        for (name, property) in properties {
            parts.push(name.clone());
            schema_text(property, parts);
        }
    }
    if let Some(items) = object.get("items") {
        schema_text(items, parts);
    }
    for key in ["anyOf", "oneOf", "allOf"] {
        if let Some(variants) = object.get(key).and_then(Value::as_array) {
            for variant in variants {
                schema_text(variant, parts);
            }
        }
    }
}

/// Search text of a tool: its name, the name with `_` as spaces, its description, and its parameters' text.
fn search_text(tool: &ToolRegistration) -> String {
    let mut parts = vec![
        tool.name.clone(),
        tool.name.replace('_', " "),
        tool.description.clone(),
    ];
    schema_text(&tool.parameters, &mut parts);
    parts.retain(|part| !part.trim().is_empty());
    parts.join(" ")
}

/// Ranks `deferred` for `query` and answers with the loaded tools' names (the result's `details.loaded`) and the
/// `add_tools` control that loads them. `limit` is a JS number: it must be a positive integer.
pub fn tool_search(
    query: &str,
    limit: Option<f64>,
    deferred: &[ToolRegistration],
) -> Result<ToolExecutionResult> {
    if query.trim().is_empty() {
        return Err(Error::msg("query must not be empty"));
    }
    let max = limit.unwrap_or(DEFAULT_TOOL_SEARCH_LIMIT as f64);
    if !max.is_finite() || max != max.trunc() || max <= 0.0 {
        return Err(Error::msg("limit must be a positive integer"));
    }
    let documents: Vec<SearchDocument> = deferred
        .iter()
        .map(|tool| SearchDocument {
            name: tool.name.clone(),
            text: search_text(tool),
        })
        .collect();
    let loaded = rank_documents(query, &documents, max.min(usize::MAX as f64) as usize);
    let text = if loaded.is_empty() {
        "No matching tools found.".to_owned()
    } else {
        let lines: Vec<String> = loaded
            .iter()
            .map(|name| {
                let description = deferred
                    .iter()
                    .find(|tool| &tool.name == name)
                    .map_or("", |tool| tool.description.as_str());
                let first_line = description
                    .trim()
                    .split('\n')
                    .next()
                    .unwrap_or("")
                    .trim_end_matches('\r');
                format!("- {name}: {first_line}")
            })
            .collect();
        format!(
            "Loaded {} tool{}. They are available from your next call:\n{}",
            loaded.len(),
            if loaded.len() == 1 { "" } else { "s" },
            lines.join("\n")
        )
    };
    let control = (!loaded.is_empty()).then(|| ToolControl {
        add_tools: loaded.clone(),
        ..Default::default()
    });
    Ok(ToolExecutionResult {
        details: Some(json!({ "loaded": loaded })),
        control,
        ..ToolExecutionResult::text(text)
    })
}

/// The `tool_search` tool.
pub fn create_tool_search_tool() -> ToolRegistration {
    let parameters = json!({
        "type": "object",
        "properties": {
            "query": {"type": "string", "description": "Search query for deferred tools."},
            "limit": {"type": "number", "description": format!("Maximum number of tools to return. Defaults to {DEFAULT_TOOL_SEARCH_LIMIT}.")}
        },
        "required": ["query"]
    });
    let mut tool = ToolRegistration::new(
        TOOL_SEARCH_TOOL_NAME,
        description(),
        parameters,
        |args: Map<String, Value>, api, context: Context| async move {
            let query = args
                .get("query")
                .and_then(Value::as_str)
                .ok_or_else(|| Error::msg("tool_search: query must be a string"))?;
            let deferred = api.agent(&context).await?.deferred;
            tool_search(query, args.get("limit").and_then(Value::as_f64), &deferred)
        },
    );
    // Searching changes what the model is offered; scripts have their own `searchTools()`.
    tool.callers = Some(vec![Caller::Model]);
    tool.replay = Some(Replay::Safe);
    tool
}

/// The `tool_search` extension: install it and select it where the model should find deferred tools.
pub fn create_tool_search_extension() -> Extension {
    Extension::new("tool-search").with_tool(create_tool_search_tool())
}
