//! The `edit` tool: exact text replacement. Port of `tools/edit.ts`.

use std::sync::Arc;

use pi_chord::context::Context;
use serde_json::{json, Map, Value};

use super::edit_diff::{
    apply_edits_to_normalized_content, detect_line_ending, generate_diff_string,
    generate_unified_patch, normalize_to_lf, restore_line_endings, split_bom, Edit,
};
use super::env::require_env;
use super::file_mutation_queue::with_file_mutation_queue;
use super::path_utils::resolve_tool_path;
use super::write::aborted;
use super::ToolHost;
use crate::env::{FileContent, FileError, FileKind};
use crate::error::{Error, Result};
use crate::harness::{ToolExecutionResult, ToolRegistration};

/// What `edit` reports for UIs: the display diff, the unified patch, and the first changed line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditToolDetails {
    /// Line-numbered display diff.
    pub diff: String,
    /// Unified patch.
    pub patch: String,
    /// First changed line of the new file.
    pub first_changed_line: Option<usize>,
}

fn is_single_edit_input(value: &Value) -> bool {
    value.as_object().is_some_and(|edit| {
        edit.get("oldText").is_some_and(Value::is_string)
            && edit.get("newText").is_some_and(Value::is_string)
    })
}

/// Repair shapes models commonly send: `edits` as a JSON string or as a single edit object, and a top-level
/// `oldText`/`newText` pair. Works on a copy; the call's arguments stay unchanged.
pub fn prepare_edit_arguments(input: &Value) -> std::result::Result<Value, String> {
    let Some(object) = input.as_object() else {
        return Ok(input.clone());
    };
    let mut args = object.clone();
    match args.get("edits") {
        Some(Value::String(text)) => {
            if let Ok(parsed) = serde_json::from_str::<Value>(text) {
                if parsed.is_array() {
                    args.insert("edits".into(), parsed);
                } else if is_single_edit_input(&parsed) {
                    args.insert("edits".into(), Value::Array(vec![parsed]));
                }
            }
        }
        Some(single) if is_single_edit_input(single) => {
            let single = single.clone();
            args.insert("edits".into(), Value::Array(vec![single]));
        }
        _ => {}
    }
    let (Some(Value::String(old_text)), Some(Value::String(new_text))) =
        (args.get("oldText"), args.get("newText"))
    else {
        return Ok(Value::Object(args));
    };
    let pair = json!({"oldText": old_text, "newText": new_text});
    let mut edits = match args.get("edits") {
        Some(Value::Array(edits)) => edits.clone(),
        _ => Vec::new(),
    };
    edits.push(pair);
    args.remove("oldText");
    args.remove("newText");
    args.insert("edits".into(), Value::Array(edits));
    Ok(Value::Object(args))
}

fn parse_edits(args: &Map<String, Value>) -> Result<(String, Vec<Edit>)> {
    let path = args
        .get("path")
        .and_then(Value::as_str)
        .ok_or_else(|| Error::msg("edit: path must be a string"))?;
    let invalid =
        || Error::msg("Edit tool input is invalid. edits must contain at least one replacement.");
    let list = args
        .get("edits")
        .and_then(Value::as_array)
        .filter(|edits| !edits.is_empty())
        .ok_or_else(invalid)?;
    let mut edits = Vec::with_capacity(list.len());
    for edit in list {
        let text = |key: &str| edit.get(key).and_then(Value::as_str).map(str::to_owned);
        edits.push(Edit {
            old_text: text("oldText").ok_or_else(invalid)?,
            new_text: text("newText").ok_or_else(invalid)?,
        });
    }
    Ok((path.to_owned(), edits))
}

fn edit_access_error(path: &str, error: &FileError) -> Error {
    Error::msg(format!(
        "Could not edit file: {path}. Error code: {}.",
        error.code.as_str()
    ))
}

/// Edits a single file by exact text replacement.
pub fn create_edit_tool() -> ToolRegistration {
    let replace_edit = json!({
        "type": "object",
        "properties": {
            "oldText": {"type": "string", "description": "Exact text for one targeted replacement. It must be unique in the original file and must not overlap with any other edits[].oldText in the same call."},
            "newText": {"type": "string", "description": "Replacement text for this targeted edit."}
        },
        "required": ["oldText", "newText"]
    });
    let parameters = json!({
        "type": "object",
        "properties": {
            "path": {"type": "string", "description": "Path to the file to edit (relative or absolute)"},
            "edits": {
                "type": "array",
                "items": replace_edit,
                "description": "One or more targeted replacements. Each edit is matched against the original file, not incrementally. Do not include overlapping or nested edits. If two changes touch the same block or nearby lines, merge them into one edit instead."
            }
        },
        "required": ["path", "edits"]
    });
    let mut tool = ToolRegistration::new(
        "edit",
        "Edit a single file using exact text replacement. Every edits[].oldText must match a unique, non-overlapping region of the original file. If two changes affect the same block or nearby lines, merge them into one edit instead of emitting overlapping edits. Do not include large unchanged regions just to connect distant changes.",
        parameters,
        |args, api, context| async move {
            let (path, edits) = parse_edits(&args)?;
            edit(&api, &path, &edits, &context).await
        },
    );
    tool.prepare_arguments = Some(Arc::new(prepare_edit_arguments));
    tool
}

/// Runs `edit` against `host`.
pub async fn edit(
    host: &dyn ToolHost,
    path: &str,
    edits: &[Edit],
    context: &Context,
) -> Result<ToolExecutionResult> {
    if edits.is_empty() {
        return Err(Error::msg(
            "Edit tool input is invalid. edits must contain at least one replacement.",
        ));
    }
    let env = require_env(host)?;
    let absolute_path = resolve_tool_path(env.as_ref(), path, context).await?;
    with_file_mutation_queue(
        env.as_ref(),
        &absolute_path,
        || async {
            if aborted(context) {
                return Err(Error::msg("Operation aborted"));
            }
            let info = env.file_info(&absolute_path, context).await.map_err(|error| edit_access_error(path, &error))?;
            if info.kind != FileKind::File && info.kind != FileKind::Symlink {
                return Err(Error::msg(format!("Could not edit file: {path}. Path is not a file.")));
            }
            let raw = env.read_text_file(&absolute_path, context).await.map_err(|error| edit_access_error(path, &error))?;
            if aborted(context) {
                return Err(Error::msg("Operation aborted"));
            }
            let (bom, content) = split_bom(&raw);
            let original_ending = detect_line_ending(content);
            let normalized = normalize_to_lf(content);
            let applied = apply_edits_to_normalized_content(&normalized, edits, path).map_err(Error::msg)?;
            if aborted(context) {
                return Err(Error::msg("Operation aborted"));
            }
            let final_content = format!("{bom}{}", restore_line_endings(&applied.new_content, original_ending));
            env.write_file(&absolute_path, FileContent::Text(final_content), context)
                .await
                .map_err(|error| edit_access_error(path, &error))?;
            if aborted(context) {
                return Err(Error::msg("Operation aborted"));
            }
            let diff = generate_diff_string(&applied.base_content, &applied.new_content, 4);
            let mut details = json!({
                "diff": diff.diff,
                "patch": generate_unified_patch(path, &applied.base_content, &applied.new_content, 4),
            });
            if let Some(line) = diff.first_changed_line {
                details["firstChangedLine"] = json!(line);
            }
            Ok(ToolExecutionResult {
                details: Some(details),
                ..ToolExecutionResult::text(format!("Successfully replaced {} block(s) in {path}.", edits.len()))
            })
        },
        context,
    )
    .await
}

impl EditToolDetails {
    /// Reads the details a result carries.
    pub fn from_value(value: &Value) -> Option<Self> {
        Some(EditToolDetails {
            diff: value.get("diff")?.as_str()?.to_owned(),
            patch: value.get("patch")?.as_str()?.to_owned(),
            first_changed_line: value
                .get("firstChangedLine")
                .and_then(Value::as_u64)
                .map(|line| line as usize),
        })
    }
}
