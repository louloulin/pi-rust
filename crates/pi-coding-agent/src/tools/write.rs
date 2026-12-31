//! `WriteTool` — create or overwrite a file.
//!
//! Mirrors `createWriteTool` from
//! `packages/coding-agent/src/core/tools/write.ts`. Parent directories are
//! created on demand so the model does not have to mkdir + write as two
//! separate calls.

#![cfg(not(target_arch = "wasm32"))]

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::json;

use super::file_mutation_queue::with_file_mutation_queue;
use super::fs_errors::node_fs_message;
use super::path_utils::resolve_to_cwd;
use super::{AbortLike, AgentTool, ToolContext, ToolError, ToolOutput};

/// `write` tool — create or overwrite a file.
#[derive(Debug, Default)]
pub struct WriteTool;

#[derive(Debug, Deserialize)]
struct WriteArgs {
    path: String,
    content: String,
}

#[async_trait]
impl AgentTool for WriteTool {
    fn name(&self) -> &str {
        "write"
    }

    fn label(&self) -> &str {
        "write"
    }

    fn description(&self) -> &str {
        "Write content to a file. Creates the file if it doesn't exist, overwrites if it does. \
         Automatically creates parent directories."
    }

    fn parameters(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["path", "content"],
            "properties": {
                "path": {
                    "type": "string",
                    "description": "Path to the file to write (relative or absolute)"
                },
                "content": {
                    "type": "string",
                    "description": "Content to write to the file"
                }
            }
        })
    }

    fn prompt_snippet(&self) -> Option<&str> {
        Some("Create or overwrite files")
    }

    fn prompt_guidelines(&self) -> &[&str] {
        &["Use write only for new files or complete rewrites."]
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

        let parsed: WriteArgs =
            serde_json::from_value(args).map_err(|e| ToolError::InvalidArguments(e.to_string()))?;
        let absolute = resolve_to_cwd(&parsed.path, &ctx.cwd);
        let key = absolute.to_string_lossy().into_owned();

        // Hold the per-path mutation lock while we touch the file so a
        // parallel `edit` on the same path cannot read it between our write
        // and our follow-up operations (upstream `withFileMutationQueue`).
        // Aborts are only observed between filesystem operations, so the
        // lock is never released while a write is still in flight.
        with_file_mutation_queue(&key, async {
            if let Some(parent) = absolute.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| ToolError::Execution(node_fs_message(&e, "mkdir", parent)))?;
            }
            if ctx.abort.is_cancelled() {
                return Err(ToolError::Aborted);
            }
            std::fs::write(&absolute, &parsed.content)
                .map_err(|e| ToolError::Execution(node_fs_message(&e, "open", &absolute)))?;
            if ctx.abort.is_cancelled() {
                return Err(ToolError::Aborted);
            }
            Ok(ToolOutput::text(format!(
                "Successfully wrote to {}",
                parsed.path
            )))
        })
        .await
    }
}
