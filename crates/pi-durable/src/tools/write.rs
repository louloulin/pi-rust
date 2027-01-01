//! The `write` tool. Port of `tools/write.ts`.

use pi_chord::context::Context;
use serde_json::{json, Map, Value};

use super::env::{require_env, throw};
use super::file_mutation_queue::with_file_mutation_queue;
use super::path_utils::resolve_tool_path;
use super::ToolHost;
use crate::env::FileContent;
use crate::error::{Error, Result};
use crate::harness::{ToolExecutionResult, ToolRegistration};

pub(crate) fn aborted(context: &Context) -> bool {
    context
        .abort_signal()
        .is_some_and(|signal| signal.is_aborted())
}

/// Writes a file, creating it and its parent directories, or replacing it.
pub fn create_write_tool() -> ToolRegistration {
    let parameters = json!({
        "type": "object",
        "properties": {
            "path": {"type": "string", "description": "Path to the file to write (relative or absolute)"},
            "content": {"type": "string", "description": "Content to write to the file"}
        },
        "required": ["path", "content"]
    });
    ToolRegistration::new(
        "write",
        "Write content to a file. Creates the file if it doesn't exist, overwrites if it does. Automatically creates parent directories.",
        parameters,
        |args: Map<String, Value>, api, context| async move {
            let text = |key: &str| {
                args.get(key).and_then(Value::as_str).map(str::to_owned).ok_or_else(|| Error::msg(format!("write: {key} must be a string")))
            };
            write(&api, &text("path")?, &text("content")?, &context).await
        },
    )
}

/// Runs `write` against `host`.
pub async fn write(
    host: &dyn ToolHost,
    path: &str,
    content: &str,
    context: &Context,
) -> Result<ToolExecutionResult> {
    let env = require_env(host)?;
    let absolute_path = resolve_tool_path(env.as_ref(), path, context).await?;
    with_file_mutation_queue(
        env.as_ref(),
        &absolute_path,
        || async {
            if aborted(context) {
                return Err(Error::msg("Operation aborted"));
            }
            env.write_file(
                &absolute_path,
                FileContent::Text(content.to_owned()),
                context,
            )
            .await
            .map_err(throw)?;
            if aborted(context) {
                return Err(Error::msg("Operation aborted"));
            }
            Ok(ToolExecutionResult::text(format!(
                "Successfully wrote to {path}"
            )))
        },
        context,
    )
    .await
}
