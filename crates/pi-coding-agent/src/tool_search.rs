//! The `tool_search` tool: a BM25 ranker over the metadata of tools that
//! are not declared to the model yet, which loads the matches so the next
//! model call declares them. Port of `extensions/tool-search/*`.
//!
//! Upstream registers the tool inactive (`defaultActive: false`): it is not
//! in `DEFAULT_TOOL_NAMES`, so it only becomes active when `--tools` / the
//! `defaultTools` setting names it, or when the MCP integration activates
//! it for servers whose tools are deferred.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{json, Value};

use crate::tools::{AbortLike, AgentTool, ToolContext, ToolError, ToolOutput};

/// The tool's name.
pub const TOOL_SEARCH_TOOL_NAME: &str = "tool_search";
/// Matches returned when `limit` is omitted.
pub const DEFAULT_TOOL_SEARCH_LIMIT: usize = 8;

/// The tool description. It does not list the searchable tools, so it stays
/// the same while servers connect.
pub const TOOL_SEARCH_DESCRIPTION: &str = "# Tool discovery\n\nSearches over deferred tool metadata with BM25 and exposes matching tools for the next model call.\n\nSome of the tools, such as tools of MCP servers, may not have been provided to you upfront, and you should use this tool (`tool_search`) to search for the required tools. For MCP tool discovery, always use `tool_search`.";

/// A tool `tool_search` can load.
#[derive(Debug, Clone)]
pub struct SearchCandidate {
    /// Tool name.
    pub name: String,
    /// Description.
    pub description: String,
    /// JSON Schema of the parameters.
    pub parameters: Value,
    /// Namespace text (name, description, instructions of the server).
    pub namespace: Option<String>,
}

/// Where `tool_search` finds tools and loads them.
#[async_trait]
pub trait ToolSearchHost: Send + Sync {
    /// Wait until the sources of searchable tools are ready (servers
    /// connected or failed).
    async fn wait_ready(&self);
    /// Searchable tools that are not active yet.
    fn candidates(&self) -> Vec<SearchCandidate>;
    /// Make tools active for the next model call.
    fn load(&self, names: &[String]);
}

const STOP_WORDS: [&str; 22] = [
    "a", "an", "and", "are", "as", "at", "be", "by", "for", "from", "in", "is", "it", "of", "on",
    "or", "that", "the", "this", "to", "with", "",
];

/// Naive singular form, so `issues` matches `issue`.
fn stem(term: &str) -> String {
    let len = term.len();
    if len > 4 && term.ends_with("ies") {
        return format!("{}y", &term[..len - 3]);
    }
    if len > 4
        && ["ches", "shes", "sses", "xes", "zes"]
            .iter()
            .any(|suffix| term.ends_with(suffix))
    {
        return term[..len - 2].to_string();
    }
    if len > 3 && term.ends_with('s') && !term.ends_with("ss") {
        return term[..len - 1].to_string();
    }
    term.to_string()
}

/// Lowercase terms, split at camelCase boundaries and non-alphanumerics,
/// without stop words.
pub fn tokenize(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut spaced = String::with_capacity(text.len() + 8);
    for (index, &c) in chars.iter().enumerate() {
        if index > 0 && c.is_ascii_uppercase() {
            let prev = chars[index - 1];
            let next_lower = chars.get(index + 1).is_some_and(|n| n.is_ascii_lowercase());
            if prev.is_ascii_lowercase()
                || prev.is_ascii_digit()
                || (prev.is_ascii_uppercase() && next_lower)
            {
                spaced.push(' ');
            }
        }
        spaced.push(c);
    }
    spaced
        .to_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|term| !term.is_empty() && !STOP_WORDS.contains(term))
        .map(stem)
        .collect()
}

fn schema_text(schema: &Value, parts: &mut Vec<String>) {
    let Value::Object(map) = schema else { return };
    if let Some(Value::String(description)) = map.get("description") {
        parts.push(description.clone());
    }
    if let Some(Value::Object(properties)) = map.get("properties") {
        for (name, property) in properties {
            parts.push(name.clone());
            schema_text(property, parts);
        }
    }
    if let Some(items) = map.get("items") {
        schema_text(items, parts);
    }
    for key in ["anyOf", "oneOf", "allOf"] {
        if let Some(Value::Array(variants)) = map.get(key) {
            for variant in variants {
                schema_text(variant, parts);
            }
        }
    }
}

/// Search text of a tool.
pub fn search_document(candidate: &SearchCandidate) -> String {
    let mut parts = vec![
        candidate.name.clone(),
        candidate.name.replace('_', " "),
        candidate.description.clone(),
    ];
    schema_text(&candidate.parameters, &mut parts);
    if let Some(namespace) = &candidate.namespace {
        parts.push(namespace.clone());
    }
    parts
        .into_iter()
        .filter(|p| !p.trim().is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Okapi BM25 (k1 = 1.2, b = 0.75). Ties keep document order.
pub fn bm25_rank(query: &str, documents: &[String], limit: usize) -> Vec<(usize, f64)> {
    let mut seen = HashSet::new();
    let query_terms: Vec<String> = tokenize(query)
        .into_iter()
        .filter(|t| seen.insert(t.clone()))
        .collect();
    if query_terms.is_empty() || documents.is_empty() || limit == 0 {
        return Vec::new();
    }
    let (k1, b) = (1.2, 0.75);
    let counts: Vec<HashMap<String, usize>> = documents
        .iter()
        .map(|doc| {
            let mut counts = HashMap::new();
            for term in tokenize(doc) {
                *counts.entry(term).or_insert(0) += 1;
            }
            counts
        })
        .collect();
    let lengths: Vec<f64> = counts
        .iter()
        .map(|c| c.values().sum::<usize>() as f64)
        .collect();
    let average = {
        let avg = lengths.iter().sum::<f64>() / documents.len() as f64;
        if avg == 0.0 {
            1.0
        } else {
            avg
        }
    };
    let n = documents.len() as f64;
    let idf: HashMap<&str, f64> = query_terms
        .iter()
        .map(|term| {
            let frequency = counts.iter().filter(|c| c.contains_key(term)).count() as f64;
            (
                term.as_str(),
                (1.0 + (n - frequency + 0.5) / (frequency + 0.5)).ln(),
            )
        })
        .collect();
    let mut matches: Vec<(usize, f64)> = Vec::new();
    for (index, doc_counts) in counts.iter().enumerate() {
        let mut score = 0.0;
        for term in &query_terms {
            let Some(&count) = doc_counts.get(term) else {
                continue;
            };
            let count = count as f64;
            let norm = k1 * (1.0 - b + b * lengths[index] / average);
            score += idf[term.as_str()] * (count * (k1 + 1.0)) / (count + norm);
        }
        if score > 0.0 {
            matches.push((index, score));
        }
    }
    matches.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    matches.truncate(limit);
    matches
}

/// The `tool_search` tool.
pub struct ToolSearchTool {
    host: Arc<dyn ToolSearchHost>,
    description: String,
}

impl ToolSearchTool {
    /// The tool over `host`. `extra_description` (for example the list of
    /// MCP servers whose tools are deferred) is appended to the description.
    pub fn new(host: Arc<dyn ToolSearchHost>, extra_description: Option<&str>) -> Self {
        let description = match extra_description {
            Some(extra) if !extra.is_empty() => format!("{TOOL_SEARCH_DESCRIPTION}\n\n{extra}"),
            _ => TOOL_SEARCH_DESCRIPTION.to_string(),
        };
        Self { host, description }
    }
}

#[async_trait]
impl AgentTool for ToolSearchTool {
    fn name(&self) -> &str {
        TOOL_SEARCH_TOOL_NAME
    }

    fn label(&self) -> &str {
        TOOL_SEARCH_TOOL_NAME
    }

    fn description(&self) -> &str {
        &self.description
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "query": { "type": "string", "description": "Search query for deferred tools." },
                "limit": {
                    "type": "number",
                    "description": format!("Maximum number of tools to return. Defaults to {DEFAULT_TOOL_SEARCH_LIMIT}."),
                },
            },
            "required": ["query"],
        })
    }

    fn prompt_snippet(&self) -> Option<&str> {
        Some("Search for tools that are not loaded yet and load the matches")
    }

    async fn execute(&self, args: Value, _abort: AbortLike) -> Result<ToolOutput, ToolError> {
        let query = args
            .get("query")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::InvalidArguments("query must be a string".to_string()))?;
        if query.trim().is_empty() {
            return Err(ToolError::InvalidArguments(
                "query must not be empty".to_string(),
            ));
        }
        let limit = match args.get("limit") {
            None | Some(Value::Null) => DEFAULT_TOOL_SEARCH_LIMIT,
            Some(value) => value
                .as_f64()
                .filter(|v| v.fract() == 0.0 && *v > 0.0)
                .map(|v| v as usize)
                .ok_or_else(|| {
                    ToolError::InvalidArguments("limit must be a positive integer".to_string())
                })?,
        };
        self.host.wait_ready().await;
        let candidates = self.host.candidates();
        let documents: Vec<String> = candidates.iter().map(search_document).collect();
        let matches = bm25_rank(query, &documents, limit);
        let loaded: Vec<&SearchCandidate> = matches.iter().map(|(i, _)| &candidates[*i]).collect();
        let names: Vec<String> = loaded.iter().map(|c| c.name.clone()).collect();
        if !names.is_empty() {
            self.host.load(&names);
        }
        let text = if loaded.is_empty() {
            "No matching tools found.".to_string()
        } else {
            format!(
                "Loaded {} tool{}. They are available from your next call:\n{}",
                loaded.len(),
                if loaded.len() == 1 { "" } else { "s" },
                loaded
                    .iter()
                    .map(|c| format!(
                        "- {}: {}",
                        c.name,
                        c.description.trim().lines().next().unwrap_or_default()
                    ))
                    .collect::<Vec<_>>()
                    .join("\n")
            )
        };
        Ok(ToolOutput::text(text).with_details(json!({ "loaded": names })))
    }

    async fn execute_with_context(
        &self,
        args: Value,
        ctx: ToolContext,
    ) -> Result<ToolOutput, ToolError> {
        self.execute(args, ctx.abort).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokenizes_camel_case_and_stems() {
        assert_eq!(
            tokenize("listIssues for the HTTPServer"),
            ["list", "issue", "http", "server"]
        );
    }

    #[test]
    fn ranks_matching_documents() {
        let docs = vec![
            "mcp__github__list_issues list issues of a repository".to_string(),
            "mcp__fs__read_file read a file".to_string(),
        ];
        let ranked = bm25_rank("github issues", &docs, 8);
        assert_eq!(ranked.first().map(|r| r.0), Some(0));
        assert!(bm25_rank("", &docs, 8).is_empty());
    }
}
