//! `LsTool` — list a directory's contents.
//!
//! Port of `createLsTool` (`core/tools/ls.ts`): one level, dotfiles
//! included, case-insensitive alphabetical order, a `/` suffix for entries
//! that are directories (following symlinks), entries that cannot be
//! `stat`ed skipped, and at most `limit` (default 500) entries with upstream's
//! `N entries limit reached. Use limit=2N for more` notice. `path` resolves
//! against the session cwd and may be absolute or contain `..`.

#![cfg(not(target_arch = "wasm32"))]

use std::fs;

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::json;

use super::fs_errors::node_fs_message;
use super::path_utils::resolve_to_cwd;
use super::truncate::{format_size, truncate_head, TruncationOptions, DEFAULT_MAX_BYTES};
use super::{AbortLike, AgentTool, ToolContext, ToolError, ToolOutput};

/// `ls` tool — list a single directory.
#[derive(Debug, Default)]
pub struct LsTool;

const DEFAULT_LIMIT: usize = 500;

#[derive(Debug, Deserialize)]
struct LsArgs {
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    limit: Option<f64>,
}

#[async_trait]
impl AgentTool for LsTool {
    fn name(&self) -> &str {
        "ls"
    }

    fn label(&self) -> &str {
        "ls"
    }

    fn description(&self) -> &str {
        "List directory contents. Returns entries sorted alphabetically, with '/' suffix for \
         directories. Includes dotfiles. Output is truncated to 500 entries or 50KB (whichever is \
         hit first)."
    }

    fn parameters(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": "Directory to list (default: current directory)"
                },
                "limit": {
                    "type": "number",
                    "description": "Maximum number of entries to return (default: 500)"
                }
            }
        })
    }

    fn prompt_snippet(&self) -> Option<&str> {
        Some("List directory contents")
    }

    async fn execute(
        &self,
        args: serde_json::Value,
        abort: AbortLike,
    ) -> Result<ToolOutput, ToolError> {
        self.execute_with_context(args, ToolContext::from_process(abort))
            .await
    }

    async fn execute_with_context(
        &self,
        args: serde_json::Value,
        ctx: ToolContext,
    ) -> Result<ToolOutput, ToolError> {
        if ctx.abort.is_cancelled() {
            return Err(ToolError::Aborted);
        }
        let parsed: LsArgs =
            serde_json::from_value(args).map_err(|e| ToolError::InvalidArguments(e.to_string()))?;
        let dir = resolve_to_cwd(
            parsed
                .path
                .as_deref()
                .filter(|p| !p.is_empty())
                .unwrap_or("."),
            &ctx.cwd,
        );
        let limit = parsed
            .limit
            .filter(|limit| limit.is_finite())
            .map(|limit| limit.max(0.0) as usize)
            .unwrap_or(DEFAULT_LIMIT);

        if !dir.exists() {
            return Err(ToolError::Execution(format!(
                "Path not found: {}",
                dir.display()
            )));
        }
        let metadata = fs::metadata(&dir)
            .map_err(|e| ToolError::Execution(node_fs_message(&e, "stat", &dir)))?;
        if !metadata.is_dir() {
            return Err(ToolError::Execution(format!(
                "Not a directory: {}",
                dir.display()
            )));
        }
        let reader = fs::read_dir(&dir).map_err(|e| {
            ToolError::Execution(format!(
                "Cannot read directory: {}",
                node_fs_message(&e, "scandir", &dir)
            ))
        })?;

        let mut names: Vec<String> = reader
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort_by_cached_key(|name| name.to_lowercase());

        let mut results: Vec<String> = Vec::new();
        let mut limit_reached = false;
        for name in names {
            if ctx.abort.is_cancelled() {
                return Err(ToolError::Aborted);
            }
            if results.len() >= limit {
                limit_reached = true;
                break;
            }
            // `stat` follows symlinks, so a link to a directory gets `/`; an
            // entry that cannot be stat'ed (a dangling link) is skipped.
            let Ok(entry_meta) = fs::metadata(dir.join(&name)) else {
                continue;
            };
            let suffix = if entry_meta.is_dir() { "/" } else { "" };
            results.push(format!("{name}{suffix}"));
        }

        if results.is_empty() {
            return Ok(ToolOutput::text("(empty directory)"));
        }

        let raw = results.join("\n");
        let truncation = truncate_head(&raw, TruncationOptions::bytes_only(DEFAULT_MAX_BYTES));
        let mut text = truncation.content.clone();
        let mut notices: Vec<String> = Vec::new();
        let mut details = serde_json::Map::new();
        if limit_reached {
            notices.push(format!(
                "{limit} entries limit reached. Use limit={} for more",
                limit * 2
            ));
            details.insert("entryLimitReached".into(), json!(limit));
        }
        if truncation.truncated {
            notices.push(format!("{} limit reached", format_size(DEFAULT_MAX_BYTES)));
            details.insert("truncation".into(), json!(truncation));
        }
        if !notices.is_empty() {
            text.push_str(&format!("\n\n[{}]", notices.join(". ")));
        }
        let mut output = ToolOutput::text(text);
        if !details.is_empty() {
            output.details = Some(serde_json::Value::Object(details));
        }
        Ok(output)
    }
}
