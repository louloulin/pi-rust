//! Helpers over pi-ai messages kept as raw JSON (the TypeScript `Message` shape: `role` is `user`, `assistant`,
//! `toolResult` or `system`). Ports of the `@earendil-works/pi-ai` transcript, estimate and retry utilities the
//! harness uses.
//!
//! Section maps keep insertion order: `serde_json` is built with `preserve_order` and the planner uses
//! [`Sections`], so prompt sections stay in registration order like the TypeScript `Map`.

use indexmap::IndexMap;

use serde_json::{json, Map, Value};

use crate::types::JsonObject;

/// `message.role`, or `""`.
pub fn role(message: &Value) -> &str {
    message.get("role").and_then(Value::as_str).unwrap_or("")
}

/// `message.timestamp` as an integer (0 when absent).
pub fn timestamp(message: &Value) -> i64 {
    message
        .get("timestamp")
        .and_then(Value::as_i64)
        .unwrap_or(0)
}

/// An assistant message's `stopReason`.
pub fn stop_reason(message: &Value) -> &str {
    message
        .get("stopReason")
        .and_then(Value::as_str)
        .unwrap_or("")
}

/// Content blocks of an assistant or tool result message (empty for string content).
pub fn content_blocks(message: &Value) -> &[Value] {
    message
        .get("content")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

/// The tool calls of an assistant message, in order.
pub fn tool_calls(message: &Value) -> Vec<Value> {
    content_blocks(message)
        .iter()
        .filter(|block| block.get("type").and_then(Value::as_str) == Some("toolCall"))
        .cloned()
        .collect()
}

/// `call.id`.
pub fn call_id(call: &Value) -> &str {
    call.get("id").and_then(Value::as_str).unwrap_or("")
}

/// `call.name`.
pub fn call_name(call: &Value) -> &str {
    call.get("name").and_then(Value::as_str).unwrap_or("")
}

/// Text of a content value: a string as itself, otherwise the text blocks joined with newlines.
pub fn content_text(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|block| {
                (block.get("type").and_then(Value::as_str) == Some("text"))
                    .then(|| block.get("text").and_then(Value::as_str))
            })
            .flatten()
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// Prompt sections by key in registration order.
pub type Sections = IndexMap<String, String>;

/// Sections in effect after replaying system messages in order: set in place, `null` deletes, re-adding appends.
pub fn replay_sections(messages: &[Value]) -> Sections {
    let mut shown = Sections::new();
    for message in messages {
        if role(message) != "system" {
            continue;
        }
        let Some(sections) = message.get("sections").and_then(Value::as_object) else {
            continue;
        };
        for (key, value) in sections {
            match value {
                Value::Null => {
                    shown.shift_remove(key);
                }
                Value::String(text) => {
                    shown.insert(key.clone(), text.clone());
                }
                _ => {}
            }
        }
    }
    shown
}

/// The tools available after applying every transcript delta in order (`getCurrentTools`).
pub fn get_current_tools(messages: &[Value]) -> Vec<Value> {
    let mut tools: Vec<Value> = Vec::new();
    for message in messages {
        if role(message) != "system" {
            continue;
        }
        for removed in message
            .get("toolsRemoved")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let name = removed.get("name").and_then(Value::as_str);
            tools.retain(|tool| tool.get("name").and_then(Value::as_str) != name);
        }
        for added in message
            .get("toolsAdded")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let name = added.get("name").and_then(Value::as_str);
            match tools
                .iter()
                .position(|tool| tool.get("name").and_then(Value::as_str) == name)
            {
                Some(index) => tools[index] = added.clone(),
                None => tools.push(added.clone()),
            }
        }
    }
    tools
}

/// Strip executable fields from a tool before comparison or persistence (`toToolDeclaration`).
pub fn to_tool_declaration(tool: &Value) -> Value {
    let mut declaration = Map::new();
    declaration.insert(
        "name".into(),
        tool.get("name").cloned().unwrap_or(Value::Null),
    );
    declaration.insert(
        "description".into(),
        tool.get("description").cloned().unwrap_or(Value::Null),
    );
    declaration.insert(
        "parameters".into(),
        tool.get("parameters").cloned().unwrap_or(Value::Null),
    );
    if let Some(constrained) = tool.get("constrainedSampling") {
        declaration.insert("constrainedSampling".into(), constrained.clone());
    }
    Value::Object(declaration)
}

/// Whether two tools declare the same interface to the model.
pub fn declarations_equal(left: &Value, right: &Value) -> bool {
    to_tool_declaration(left) == to_tool_declaration(right)
}

const CHARS_PER_TOKEN: f64 = 3.5;
const ESTIMATED_IMAGE_CHARS: usize = 4800;

fn text_tokens(text: &str) -> u64 {
    (text.chars().count() as f64 / CHARS_PER_TOKEN).ceil() as u64
}

fn content_chars(content: &Value) -> usize {
    match content {
        Value::String(text) => text.chars().count(),
        Value::Array(blocks) => blocks
            .iter()
            .map(|block| match block.get("type").and_then(Value::as_str) {
                Some("text") => block
                    .get("text")
                    .and_then(Value::as_str)
                    .map_or(0, |text| text.chars().count()),
                _ => ESTIMATED_IMAGE_CHARS,
            })
            .sum(),
        _ => 0,
    }
}

/// `estimateMessageTokens`: characters over 3.5, rounded up.
pub fn estimate_message_tokens(message: &Value) -> u64 {
    match role(message) {
        "system" => {
            let mut tokens = text_tokens(&system_message_text(message));
            for key in ["toolsAdded", "toolsRemoved"] {
                if let Some(tools) = message.get(key).and_then(Value::as_array) {
                    if !tools.is_empty() {
                        tokens += text_tokens(&Value::Array(tools.clone()).to_string());
                    }
                }
            }
            tokens
        }
        "user" | "toolResult" => ((message.get("content").map_or(0, content_chars)) as f64
            / CHARS_PER_TOKEN)
            .ceil() as u64,
        _ => {
            let mut chars = 0usize;
            for block in content_blocks(message) {
                match block.get("type").and_then(Value::as_str) {
                    Some("text") => {
                        chars += block
                            .get("text")
                            .and_then(Value::as_str)
                            .map_or(0, |t| t.chars().count())
                    }
                    Some("thinking") => {
                        chars += block
                            .get("thinking")
                            .and_then(Value::as_str)
                            .map_or(0, |t| t.chars().count())
                    }
                    _ => {
                        chars += block
                            .get("name")
                            .and_then(Value::as_str)
                            .map_or(0, |t| t.chars().count())
                            + block
                                .get("arguments")
                                .map_or(0, |args| args.to_string().chars().count())
                    }
                }
            }
            (chars as f64 / CHARS_PER_TOKEN).ceil() as u64
        }
    }
}

/// The text of a system message: its content, then each section.
pub fn system_message_text(message: &Value) -> String {
    let mut parts: Vec<String> = Vec::new();
    let content = content_text(message.get("content").unwrap_or(&Value::Null));
    if !content.is_empty() {
        parts.push(content);
    }
    if let Some(sections) = message.get("sections").and_then(Value::as_object) {
        for value in sections.values() {
            if let Some(text) = value.as_str() {
                parts.push(text.to_owned());
            }
        }
    }
    parts.join("\n\n")
}

/// `calculateContextTokens`: the provider's total, else the sum of the counters.
pub fn calculate_context_tokens(usage: &Value) -> u64 {
    let count = |key: &str| usage.get(key).and_then(Value::as_u64).unwrap_or(0);
    let total = count("totalTokens");
    if total > 0 {
        total
    } else {
        count("input") + count("output") + count("cacheRead") + count("cacheWrite")
    }
}

/// A zero usage in the pi-ai shape.
pub fn zero_usage() -> Value {
    json!({
        "input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 0,
        "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0}
    })
}

/// Add every counter of `usage` into `total`; optional counters are added once either side reports them.
pub fn add_usage(total: &mut JsonObject, usage: &Value) {
    fn add_number(target: &mut JsonObject, key: &str, value: &Value, always: bool) {
        let Some(delta) = value.get(key).and_then(Value::as_f64) else {
            if always && !target.contains_key(key) {
                target.insert(key.to_owned(), json!(0));
            }
            return;
        };
        let current = target.get(key).and_then(Value::as_f64).unwrap_or(0.0);
        target.insert(key.to_owned(), number(current + delta));
    }
    for key in ["input", "output", "cacheRead", "cacheWrite", "totalTokens"] {
        add_number(total, key, usage, true);
    }
    for key in ["cacheWrite1h", "reasoning"] {
        add_number(total, key, usage, false);
    }
    let mut cost = total
        .get("cost")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    if let Some(next) = usage.get("cost") {
        for key in ["input", "output", "cacheRead", "cacheWrite", "total"] {
            add_number(&mut cost, key, next, true);
        }
    }
    total.insert("cost".to_owned(), Value::Object(cost));
}

/// A JSON number that is an integer when it has no fractional part.
pub fn number(value: f64) -> Value {
    if value.fract() == 0.0 && value.abs() < 9.0e15 {
        json!(value as i64)
    } else {
        json!(value)
    }
}

/// Whether an assistant message failed with a context overflow (`isContextOverflow`, error text case).
pub fn is_context_overflow(message: &Value) -> bool {
    stop_reason(message) == "error"
        && message
            .get("errorMessage")
            .and_then(Value::as_str)
            .is_some_and(pi_ai::is_context_overflow_error_text)
}

/// Whether a failed assistant message looks like a transient provider error (`isRetryableAssistantError`).
pub fn is_retryable_assistant_error(message: &Value) -> bool {
    if stop_reason(message) != "error" {
        return false;
    }
    match message.get("errorMessage").and_then(Value::as_str) {
        Some(text) if !text.is_empty() => pi_agent_core::is_retryable_error_message(text),
        _ => false,
    }
}

/// `retryDelayMs`: `baseDelayMs * 2^(attempt-1)`, capped by `maxAgentDelayMs` (default 60 s).
pub fn retry_delay_ms(base_delay_ms: u64, max_agent_delay_ms: Option<u64>, attempt: u32) -> u64 {
    let shift = attempt.saturating_sub(1).min(63);
    let delay = u128::from(base_delay_ms).saturating_mul(1u128 << shift);
    u64::try_from(delay)
        .unwrap_or(u64::MAX)
        .min(max_agent_delay_ms.unwrap_or(60_000))
}

/// A fresh time-ordered unique identifier in UUID text form.
pub fn uuid() -> String {
    use std::hash::{BuildHasher, Hasher};
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as u64);
    let random = |salt: u64| {
        let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
        hasher.write_u64(salt);
        hasher.finish()
    };
    let (a, b) = (random(1), random(2));
    format!(
        "{:08x}-{:04x}-7{:03x}-{:04x}-{:012x}",
        (millis >> 16) as u32,
        (millis & 0xffff) as u16,
        (a & 0xfff) as u16,
        0x8000 | ((a >> 12) & 0x3fff) as u16,
        b & 0xffff_ffff_ffff
    )
}
