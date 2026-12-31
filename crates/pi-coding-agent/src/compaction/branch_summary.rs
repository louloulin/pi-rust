//! Branch summarization for `/tree` navigation — upstream
//! `core/compaction/branch-summarization.ts`.
//!
//! When the user navigates away from a branch, the entries between the old
//! leaf and the common ancestor with the target are summarized, and the
//! summary is stored as a `branch_summary` entry at the navigation target so
//! the context of the abandoned exploration is not lost.
//!
//! Collection (walking the session tree) lives in
//! `commands::tree::collect_branch_summary_entries`; this module turns the
//! collected [`SessionEntry`] rows into messages, applies the token budget,
//! calls the model and builds the entry.

use pi_agent_core::RetryPolicy;
use pi_ai::SharedStreamFn;
use pi_protocol::{Content, Message, Model, Role, SessionEntry, Usage};
use serde_json::{json, Value};

use super::{
    complete_summarization, content_text, estimate_tokens, format_file_operations,
    serialize_conversation, summary_message, CompactionError, FileOperations,
};

/// Extension name (and kind) a `branch_summary` entry travels under. The
/// `pi-session` writer maps it to upstream's `type: "branch_summary"` row.
pub const BRANCH_SUMMARY_ENTRY: &str = "branch_summary";

/// Upstream `BRANCH_SUMMARY_PREFIX` (`messages.ts`).
pub const BRANCH_SUMMARY_PREFIX: &str =
    "The following is a summary of a branch that this conversation came back from:\n\n<summary>\n";

/// Upstream `BRANCH_SUMMARY_SUFFIX` (`messages.ts`).
pub const BRANCH_SUMMARY_SUFFIX: &str = "</summary>";

/// Default `branchSummary.reserveTokens`.
pub const DEFAULT_BRANCH_SUMMARY_RESERVE_TOKENS: u32 = 16_384;

const BRANCH_SUMMARY_PREAMBLE: &str =
    "The user explored a different conversation branch before returning here.\nSummary of that exploration:\n\n";

const BRANCH_SUMMARY_PROMPT: &str =
    "Create a structured summary of this conversation branch for context when returning later.

Use this EXACT format:

## Goal
[What was the user trying to accomplish in this branch?]

## Constraints & Preferences
- [Any constraints, preferences, or requirements mentioned]
- [Or \"(none)\" if none were mentioned]

## Progress
### Done
- [x] [Completed tasks/changes]

### In Progress
- [ ] [Work that was started but not finished]

### Blocked
- [Issues preventing progress, if any]

## Key Decisions
- **[Decision]**: [Brief rationale]

## Next Steps
1. [What should happen next to continue this work]

Keep each section concise. Preserve exact file paths, function names, and error messages.";

/// Messages selected for summarization plus the file operations found in
/// the whole branch (upstream `BranchPreparation`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct BranchPreparation {
    /// Messages to summarize, oldest first.
    pub messages: Vec<Message>,
    /// File operations from tool calls and nested branch summaries.
    pub file_ops: FileOperations,
    /// Estimated tokens of `messages`.
    pub total_tokens: u32,
}

/// Options for [`generate_branch_summary`] (upstream
/// `GenerateBranchSummaryOptions`, minus auth and the abort signal, which
/// the shared stream function owns).
#[derive(Debug, Clone, Default)]
pub struct BranchSummaryOptions {
    /// Extra focus for the summary, or the whole prompt with
    /// `replace_instructions`.
    pub custom_instructions: Option<String>,
    /// Use `custom_instructions` instead of the default prompt.
    pub replace_instructions: bool,
    /// `branchSummary.reserveTokens`: subtracted from the context window to
    /// get the history budget.
    pub reserve_tokens: u32,
    /// `settings.retry`, shared with compaction.
    pub retry: Option<RetryPolicy>,
}

/// A generated branch summary (upstream `BranchSummaryResult`).
#[derive(Debug, Clone, PartialEq)]
pub struct BranchSummary {
    /// The stored summary text: preamble, model output, file lists.
    pub summary: String,
    /// Usage of the summarization call; `None` when nothing was sent.
    pub usage: Option<Usage>,
    /// Files only read on the branch.
    pub read_files: Vec<String>,
    /// Files modified on the branch.
    pub modified_files: Vec<String>,
}

impl BranchSummary {
    /// The `branch_summary` session entry for this summary. `from_id` is
    /// the leaf the user navigated away from (`"root"` when there was none).
    pub fn to_entry(&self, from_id: &str) -> SessionEntry {
        branch_summary_entry(
            from_id,
            &self.summary,
            Some(json!({
                "readFiles": self.read_files,
                "modifiedFiles": self.modified_files,
            })),
            self.usage.as_ref(),
            false,
        )
    }
}

/// Build a `branch_summary` entry with upstream's field names
/// (`BranchSummaryEntry`: `fromId`, `summary`, `details`, `usage`,
/// `fromHook`).
pub fn branch_summary_entry(
    from_id: &str,
    summary: &str,
    details: Option<Value>,
    usage: Option<&Usage>,
    from_hook: bool,
) -> SessionEntry {
    let mut payload = json!({
        "fromId": from_id,
        "summary": summary,
        "fromHook": from_hook,
    });
    if let Some(details) = details {
        payload["details"] = details;
    }
    if let Some(usage) = usage.and_then(|usage| serde_json::to_value(usage).ok()) {
        payload["usage"] = usage;
    }
    SessionEntry::Extension {
        extension: BRANCH_SUMMARY_ENTRY.to_string(),
        kind: BRANCH_SUMMARY_ENTRY.to_string(),
        payload,
    }
}

/// The summary text of a stored `branch_summary` entry, if `entry` is one.
pub fn entry_summary(entry: &SessionEntry) -> Option<&str> {
    match entry {
        SessionEntry::Extension {
            extension, payload, ..
        } if extension == BRANCH_SUMMARY_ENTRY => payload.get("summary").and_then(Value::as_str),
        _ => None,
    }
}

/// The provider message for a branch summary — upstream `convertToLlm`'s
/// `branchSummary` arm.
pub fn branch_summary_message(summary: &str) -> Message {
    Message {
        role: Role::User,
        content: vec![Content::text(format!(
            "{BRANCH_SUMMARY_PREFIX}{summary}{BRANCH_SUMMARY_SUFFIX}"
        ))],
        model: None,
    }
}

/// The context message a stored entry contributes to a branch summary
/// (upstream `getMessageFromEntry`). Tool results are skipped: their context
/// is in the assistant's tool call.
fn message_from_entry(entry: &SessionEntry) -> Option<Message> {
    match entry {
        SessionEntry::UserMessage(message) => Some(message.clone()),
        SessionEntry::AssistantMessage(message) => Some(Message {
            role: Role::Assistant,
            content: message.content.clone(),
            model: None,
        }),
        SessionEntry::ToolCall(call) => Some(Message {
            role: Role::Assistant,
            content: vec![Content::ToolCall(call.clone())],
            model: None,
        }),
        SessionEntry::Compaction { summary, .. } => Some(summary_message(summary)),
        SessionEntry::Extension {
            extension, payload, ..
        } => match extension.as_str() {
            BRANCH_SUMMARY_ENTRY => payload
                .get("summary")
                .and_then(Value::as_str)
                .map(branch_summary_message),
            "custom_message" => {
                let text = match payload.get("content") {
                    Some(Value::String(text)) => text.clone(),
                    Some(Value::Array(blocks)) => blocks
                        .iter()
                        .filter_map(|block| block.get("text").and_then(Value::as_str))
                        .collect::<Vec<_>>()
                        .join("\n"),
                    _ => return None,
                };
                Some(Message {
                    role: Role::User,
                    content: vec![Content::text(text)],
                    model: None,
                })
            }
            _ => None,
        },
        SessionEntry::ToolResult(_) | SessionEntry::Header { .. } => None,
    }
}

fn is_summary_entry(entry: &SessionEntry) -> bool {
    matches!(entry, SessionEntry::Compaction { .. }) || entry_summary(entry).is_some()
}

/// Upstream `prepareBranchEntries`: walk newest to oldest, keeping messages
/// until `token_budget` (0 = unlimited) is spent. File operations are taken
/// from every entry, including pi-generated nested branch summaries.
pub fn prepare_branch_entries(entries: &[SessionEntry], token_budget: u32) -> BranchPreparation {
    let mut file_ops = FileOperations::default();
    for entry in entries {
        let SessionEntry::Extension {
            extension, payload, ..
        } = entry
        else {
            continue;
        };
        if extension != BRANCH_SUMMARY_ENTRY
            || payload.get("fromHook").and_then(Value::as_bool) == Some(true)
        {
            continue;
        }
        let Some(details) = payload.get("details") else {
            continue;
        };
        let files = |key: &str| -> Vec<String> {
            details
                .get(key)
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default()
        };
        for path in files("readFiles") {
            file_ops.record_tool_call("read", &json!({ "path": path }));
        }
        for path in files("modifiedFiles") {
            file_ops.record_tool_call("edit", &json!({ "path": path }));
        }
    }

    let mut messages: Vec<Message> = Vec::new();
    let mut total_tokens: u32 = 0;
    for entry in entries.iter().rev() {
        let Some(message) = message_from_entry(entry) else {
            continue;
        };
        file_ops.record_message(&message);
        let tokens = estimate_tokens(&message);
        if token_budget > 0 && total_tokens.saturating_add(tokens) > token_budget {
            // A summary is important context: fit it if there is still room.
            if is_summary_entry(entry) && (total_tokens as f64) < f64::from(token_budget) * 0.9 {
                messages.insert(0, message);
                total_tokens = total_tokens.saturating_add(tokens);
            }
            break;
        }
        messages.insert(0, message);
        total_tokens = total_tokens.saturating_add(tokens);
    }
    BranchPreparation {
        messages,
        file_ops,
        total_tokens,
    }
}

/// Upstream `generateBranchSummary`: summarize the abandoned `entries`
/// (chronological order) with `model`.
pub async fn generate_branch_summary(
    entries: &[SessionEntry],
    model: &Model,
    stream_fn: &SharedStreamFn,
    options: &BranchSummaryOptions,
) -> Result<BranchSummary, CompactionError> {
    let context_window = if model.context_window > 0 {
        model.context_window
    } else {
        128_000
    };
    let token_budget = context_window.saturating_sub(options.reserve_tokens);
    let preparation = prepare_branch_entries(entries, token_budget);
    if preparation.messages.is_empty() {
        return Ok(BranchSummary {
            summary: "No content to summarize".to_string(),
            usage: None,
            read_files: Vec::new(),
            modified_files: Vec::new(),
        });
    }

    let conversation = serialize_conversation(&preparation.messages);
    let instructions = match options.custom_instructions.as_deref() {
        Some(custom) if options.replace_instructions => custom.to_string(),
        Some(custom) => format!("{BRANCH_SUMMARY_PROMPT}\n\nAdditional focus: {custom}"),
        None => BRANCH_SUMMARY_PROMPT.to_string(),
    };
    let prompt = format!("<conversation>\n{conversation}\n</conversation>\n\n{instructions}");
    let max_tokens = if model.max_output_tokens > 0 {
        model.max_output_tokens.min(4096)
    } else {
        4096
    };
    let (text, usage) =
        complete_summarization(model, stream_fn, &prompt, max_tokens, options.retry).await?;

    let (read_files, modified_files) = preparation.file_ops.compute_file_lists();
    let summary = format!(
        "{BRANCH_SUMMARY_PREAMBLE}{text}{}",
        format_file_operations(&read_files, &modified_files)
    );
    Ok(BranchSummary {
        summary,
        usage: Some(usage),
        read_files,
        modified_files,
    })
}

/// Join the text of a message for display (used by tests and callers that
/// render the summary).
pub fn message_text(message: &Message) -> String {
    content_text(&message.content)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user(text: &str) -> SessionEntry {
        SessionEntry::UserMessage(Message {
            role: Role::User,
            content: vec![Content::text(text)],
            model: None,
        })
    }

    #[test]
    fn entry_round_trips_the_summary_and_file_details() {
        let entry = branch_summary_entry(
            "e5",
            "did things",
            Some(json!({"readFiles": ["a.rs"], "modifiedFiles": ["b.rs"]})),
            None,
            false,
        );
        assert_eq!(entry_summary(&entry), Some("did things"));
        let prepared = prepare_branch_entries(&[entry, user("hi")], 0);
        assert_eq!(prepared.messages.len(), 2);
        let (read, modified) = prepared.file_ops.compute_file_lists();
        assert_eq!(read, vec!["a.rs".to_string()]);
        assert_eq!(modified, vec!["b.rs".to_string()]);
        assert!(message_text(&prepared.messages[0]).starts_with(BRANCH_SUMMARY_PREFIX));
    }

    #[test]
    fn the_budget_keeps_the_newest_messages() {
        let long = "x".repeat(400);
        let entries = vec![user(&long), user(&long), user("tail")];
        let prepared = prepare_branch_entries(&entries, 120);
        assert_eq!(prepared.messages.len(), 2);
        assert_eq!(message_text(prepared.messages.last().unwrap()), "tail");
    }
}
