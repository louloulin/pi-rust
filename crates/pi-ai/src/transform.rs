//! Port of upstream `transformMessages` (`packages/ai/src/api/transform-messages.ts`).
//!
//! Every adapter runs the conversation through [`transform_messages`] before
//! converting it to its wire format:
//!
//! 1. **Images** — for a model without image input, user images and tool
//!    result images become a text placeholder.
//! 2. **Thinking** — thinking blocks from another model are dropped
//!    (signatures and encrypted reasoning only validate for the model that
//!    produced them); for the same model, signed / redacted blocks are kept
//!    and unsigned empty ones dropped.
//! 3. **Tool-call ids** — calls from another model are passed through the
//!    adapter's id normalizer, and the matching tool results follow.
//! 4. **Orphans** — a tool call with no result before the next assistant or
//!    user turn (or the end) gets a synthetic `"No result provided"` error
//!    result, so the provider sees a well-formed tool loop.
//!
//! Rust-specific differences:
//!
//! * "Same model" compares [`Message::model`] with the target model id; the
//!   Rust message carries no provider / api, so a same-id model behind a
//!   different provider counts as the same model. A message with no model
//!   recorded counts as a different model (its thinking is dropped, its ids
//!   normalized), which is always safe.
//! * Upstream also drops `error` / `aborted` assistant turns here. The Rust
//!   message carries no stop reason; the agent loop keeps errored turns out
//!   of the context instead (`pi-agent-core` `agent_loop.rs`).
//! * A tool call whose id already appeared earlier in the transcript is
//!   dropped. Session replay rebuilds each call both inside its assistant
//!   message and as a standalone entry; without the dedupe the provider
//!   would see the call twice.

use std::collections::{HashMap, HashSet};

use pi_protocol::{Content, Message, Model, Role, TextContent, ToolResult};

use crate::model_meta::ModelMeta;

/// Placeholder for a user image sent to a text-only model.
pub const NON_VISION_USER_IMAGE_PLACEHOLDER: &str =
    "(image omitted: model does not support images)";
/// Placeholder for a tool-result image sent to a text-only model.
pub const NON_VISION_TOOL_IMAGE_PLACEHOLDER: &str =
    "(tool image omitted: model does not support images)";
/// Text of a synthetic result for an unanswered tool call.
pub const NO_RESULT_PROVIDED: &str = "No result provided";

/// Tool-call id normalizer: `(id, source message) -> normalized id`.
pub type NormalizeToolCallId<'a> = &'a dyn Fn(&str, &Message) -> String;

/// True when `message` was produced by `model` (see the module docs).
pub fn is_same_model(message: &Message, model: &Model) -> bool {
    message.model.as_deref() == Some(model.id.as_str())
}

/// Upstream `transformMessages`.
pub fn transform_messages(
    messages: &[Message],
    model: &Model,
    meta: &ModelMeta,
    normalize_tool_call_id: Option<NormalizeToolCallId<'_>>,
) -> Vec<Message> {
    let supports_images = meta.supports_images();
    let mut id_map: HashMap<String, String> = HashMap::new();
    let mut seen_calls: HashSet<String> = HashSet::new();

    // First pass: images, thinking, tool-call ids.
    let mut transformed: Vec<Message> = Vec::with_capacity(messages.len());
    for message in messages {
        match message.role {
            Role::System => transformed.push(message.clone()),
            Role::User => {
                if supports_images {
                    transformed.push(message.clone());
                } else {
                    let mut message = message.clone();
                    message.content =
                        replace_images(&message.content, NON_VISION_USER_IMAGE_PLACEHOLDER);
                    transformed.push(message);
                }
            }
            Role::Tool => {
                let mut message = message.clone();
                for block in &mut message.content {
                    if let Content::ToolResult(result) = block {
                        if let Some(mapped) = id_map.get(&result.tool_call_id) {
                            result.tool_call_id = mapped.clone();
                        }
                        if !supports_images {
                            downgrade_tool_result_images(result);
                        }
                    }
                }
                transformed.push(message);
            }
            Role::Assistant => {
                let same = is_same_model(message, model);
                let mut content = Vec::with_capacity(message.content.len());
                for block in &message.content {
                    match block {
                        Content::Thinking(thinking) => {
                            if !same {
                                continue;
                            }
                            let signed = thinking
                                .signature
                                .as_deref()
                                .is_some_and(|signature| !signature.is_empty());
                            if thinking.redacted || signed {
                                content.push(block.clone());
                            } else if !thinking.thinking.trim().is_empty() {
                                content.push(block.clone());
                            }
                        }
                        Content::ToolCall(call) => {
                            if !seen_calls.insert(call.id.clone()) {
                                continue;
                            }
                            let mut call = call.clone();
                            if !same {
                                if let Some(normalize) = normalize_tool_call_id {
                                    let normalized = normalize(&call.id, message);
                                    if normalized != call.id {
                                        id_map.insert(call.id.clone(), normalized.clone());
                                        call.id = normalized;
                                    }
                                }
                            }
                            content.push(Content::ToolCall(call));
                        }
                        other => content.push(other.clone()),
                    }
                }
                if content.is_empty() && !message.content.is_empty() {
                    // Everything was a duplicate or foreign thinking.
                    continue;
                }
                transformed.push(Message {
                    role: Role::Assistant,
                    content,
                    model: message.model.clone(),
                });
            }
        }
    }

    // Second pass: synthetic results for orphaned tool calls.
    let mut result: Vec<Message> = Vec::with_capacity(transformed.len());
    let mut pending: Vec<String> = Vec::new();
    let mut answered: HashSet<String> = HashSet::new();
    let mut held_system: Vec<Message> = Vec::new();
    let close_pending = |result: &mut Vec<Message>,
                         pending: &mut Vec<String>,
                         answered: &mut HashSet<String>,
                         held_system: &mut Vec<Message>| {
        for id in pending.drain(..) {
            if !answered.contains(&id) {
                result.push(synthetic_tool_result(&id));
            }
        }
        answered.clear();
        result.append(held_system);
    };

    for message in transformed {
        match message.role {
            Role::Assistant => {
                close_pending(&mut result, &mut pending, &mut answered, &mut held_system);
                let calls: Vec<String> = message
                    .content
                    .iter()
                    .filter_map(|block| match block {
                        Content::ToolCall(call) => Some(call.id.clone()),
                        _ => None,
                    })
                    .collect();
                if !calls.is_empty() {
                    pending = calls;
                    answered.clear();
                }
                result.push(message);
            }
            Role::Tool => {
                for block in &message.content {
                    if let Content::ToolResult(tool_result) = block {
                        answered.insert(tool_result.tool_call_id.clone());
                    }
                }
                result.push(message);
            }
            Role::System => {
                if pending.is_empty() {
                    result.push(message);
                } else {
                    held_system.push(message);
                }
            }
            Role::User => {
                close_pending(&mut result, &mut pending, &mut answered, &mut held_system);
                result.push(message);
            }
        }
    }
    close_pending(&mut result, &mut pending, &mut answered, &mut held_system);
    result
}

/// A `"No result provided"` error result for `tool_call_id`.
fn synthetic_tool_result(tool_call_id: &str) -> Message {
    Message {
        role: Role::Tool,
        content: vec![Content::ToolResult(ToolResult {
            tool_call_id: tool_call_id.to_string(),
            content: Box::new(Content::text(NO_RESULT_PROVIDED)),
            is_error: true,
            ..ToolResult::default()
        })],
        model: None,
    }
}

/// Upstream `replaceImagesWithPlaceholder`: each run of images becomes one
/// placeholder text block.
fn replace_images(content: &[Content], placeholder: &str) -> Vec<Content> {
    let mut out = Vec::with_capacity(content.len());
    let mut previous_was_placeholder = false;
    for block in content {
        if matches!(block, Content::Image(_)) {
            if !previous_was_placeholder {
                out.push(Content::text(placeholder));
            }
            previous_was_placeholder = true;
            continue;
        }
        previous_was_placeholder =
            matches!(block, Content::Text(TextContent { text }) if text == placeholder);
        out.push(block.clone());
    }
    out
}

/// Replace a tool result's images with the non-vision placeholder.
fn downgrade_tool_result_images(result: &mut ToolResult) {
    let had_extra = !result.images.is_empty();
    result.images.clear();
    if matches!(*result.content, Content::Image(_)) {
        let text = result
            .details
            .as_ref()
            .and_then(|details| details.get("image_text"))
            .and_then(|value| value.as_str())
            .map(|text| format!("{text}\n{NON_VISION_TOOL_IMAGE_PLACEHOLDER}"))
            .unwrap_or_else(|| NON_VISION_TOOL_IMAGE_PLACEHOLDER.to_string());
        result.content = Box::new(Content::text(text));
    } else if had_extra {
        if let Content::Text(text) = result.content.as_mut() {
            text.text.push('\n');
            text.text.push_str(NON_VISION_TOOL_IMAGE_PLACEHOLDER);
        }
    }
}

/// Anthropic / Bedrock / Google tool-id rule: `[A-Za-z0-9_-]`, at most 64
/// characters (upstream `normalizeToolCallId` in those modules).
pub fn sanitize_tool_call_id(id: &str) -> String {
    id.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .take(64)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use pi_protocol::{Api, ProviderId, ThinkingContent, ToolCall};

    fn model() -> Model {
        Model {
            provider: ProviderId::new("anthropic"),
            id: "claude".into(),
            api: Api::AnthropicMessages,
            label: None,
            context_window: 0,
            max_output_tokens: 0,
        }
    }

    fn assistant(model: Option<&str>, content: Vec<Content>) -> Message {
        Message {
            role: Role::Assistant,
            content,
            model: model.map(str::to_string),
        }
    }

    fn call(id: &str) -> Content {
        Content::ToolCall(ToolCall {
            id: id.into(),
            name: "bash".into(),
            arguments: serde_json::json!({}),
        })
    }

    #[test]
    fn orphaned_calls_get_a_synthetic_result_before_the_next_user_turn() {
        let messages = vec![
            assistant(Some("claude"), vec![call("a")]),
            Message {
                role: Role::User,
                content: vec![Content::text("next")],
                model: None,
            },
        ];
        let out = transform_messages(&messages, &model(), &ModelMeta::default(), None);
        assert_eq!(out.len(), 3);
        assert_eq!(out[1].role, Role::Tool);
    }

    #[test]
    fn foreign_thinking_is_dropped_and_ids_normalized() {
        let thinking = Content::Thinking(ThinkingContent {
            thinking: "hmm".into(),
            signature: Some("sig".into()),
            redacted: false,
        });
        let messages = vec![assistant(Some("gpt"), vec![thinking, call("a|b")])];
        let normalize = |id: &str, _: &Message| sanitize_tool_call_id(id);
        let out = transform_messages(&messages, &model(), &ModelMeta::default(), Some(&normalize));
        assert!(matches!(&out[0].content[0], Content::ToolCall(c) if c.id == "a_b"));
        // The synthetic result follows the normalized id.
        assert!(matches!(&out[1].content[0], Content::ToolResult(r) if r.tool_call_id == "a_b"));
    }
}
