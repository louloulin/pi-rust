//! A script's result as the model reads it: a "Script completed/failed" header with the wall time, the script's text
//! items (`==> text N/M <==` when there are several), its `console` lines in one `<console_output>` block, the returned
//! value, and on failure the error with the calls already made. Text past the token budget is cut to its start and end,
//! with the complete text in a temp file; images are saved to temp files too, with their path next to them, because a
//! script has no other way to hand their bytes on. Port of `codemode/output.ts`.
//!
//! Lengths and cuts count UTF-16 code units, as the JavaScript original does.

use std::collections::HashMap;
use std::sync::Arc;

use base64::engine::general_purpose::STANDARD_NO_PAD;
use base64::Engine;
use futures::future::BoxFuture;
use pi_codemode::{CodemodeError, CodemodeErrorKind, CodemodeOutputItem, CodemodeResult};
use serde_json::{json, Value};

/// Writes a file of the result under a fixed name; its path, or why it could not be written.
pub type OutputFile =
    Arc<dyn Fn(String, Vec<u8>) -> BoxFuture<'static, Result<String, String>> + Send + Sync>;

/// The tool's output limits, which the Harness enforces by cutting without a spill file: results stay inside them.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Most bytes.
    pub max_bytes: usize,
    /// Most lines.
    pub max_lines: usize,
}

/// Lines of the result besides the script's text: the header, markers, notes.
const LINE_MARGIN: usize = 100;

/// Default token budget for script output.
pub const DEFAULT_MAX_OUTPUT_TOKENS: u64 = 10_000;
/// Characters per token when estimating.
const CHARS_PER_TOKEN: usize = 4;

fn image_extension(mime_type: &str) -> &'static str {
    match mime_type {
        "image/png" => ".png",
        "image/jpeg" => ".jpg",
        "image/gif" => ".gif",
        "image/webp" => ".webp",
        _ => ".bin",
    }
}

/// UTF-16 length, as `String.prototype.length`.
fn js_len(text: &str) -> usize {
    text.encode_utf16().count()
}

/// `text.slice(0, count)`.
fn head_units(text: &str, count: usize) -> String {
    let units: Vec<u16> = text.encode_utf16().take(count).collect();
    String::from_utf16_lossy(&units)
}

/// `text.slice(-count)`.
fn tail_units(text: &str, count: usize) -> String {
    let units: Vec<u16> = text.encode_utf16().collect();
    let start = units.len().saturating_sub(count);
    String::from_utf16_lossy(&units[start..])
}

fn is_text(item: &Value) -> bool {
    item.get("type").and_then(Value::as_str) == Some("text")
}

fn is_image(item: &Value) -> bool {
    item.get("type").and_then(Value::as_str) == Some("image")
}

fn text_item(text: impl Into<String>) -> Value {
    json!({"type": "text", "text": text.into()})
}

fn text_of(item: &Value) -> &str {
    item.get("text").and_then(Value::as_str).unwrap_or("")
}

/// Like the script's `text()`: strings as is, other values as compact JSON.
fn value_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// Lay out the script's output so the model can tell items apart: with more than one text item, each starts with a
/// `==> text N/M <==` line; `console` lines follow all other output in one `<console_output>` block.
fn format_items(output: &[CodemodeOutputItem]) -> Vec<Value> {
    let total = output
        .iter()
        .filter(|item| matches!(item, CodemodeOutputItem::Text { console: false, .. }))
        .count();
    let mut items = Vec::new();
    let mut console_lines: Vec<&str> = Vec::new();
    let mut index = 0;
    for item in output {
        match item {
            CodemodeOutputItem::Image { data, mime_type } => {
                items.push(json!({"type": "image", "data": data, "mimeType": mime_type}));
            }
            CodemodeOutputItem::Text {
                text,
                console: true,
            } => console_lines.push(text),
            CodemodeOutputItem::Text {
                text,
                console: false,
            } => {
                index += 1;
                items.push(text_item(if total > 1 {
                    format!("==> text {index}/{total} <==\n{text}")
                } else {
                    text.clone()
                }));
            }
        }
    }
    if !console_lines.is_empty() {
        items.push(text_item(format!(
            "<console_output>\n{}\n</console_output>",
            console_lines.join("\n")
        )));
    }
    items
}

/// Join adjacent text items into one, each part starting on its own line. The separator check looks at the last
/// non-empty part, not the joined text.
fn join_adjacent_text(items: Vec<Value>) -> Vec<Value> {
    let mut joined = Vec::new();
    let mut parts: Vec<String> = Vec::new();
    let mut last_part = String::new();
    fn flush(joined: &mut Vec<Value>, parts: &mut Vec<String>, last_part: &mut String) {
        if !parts.is_empty() {
            joined.push(text_item(parts.concat()));
        }
        parts.clear();
        last_part.clear();
    }
    for item in items {
        if !is_text(&item) {
            flush(&mut joined, &mut parts, &mut last_part);
            joined.push(item);
            continue;
        }
        if !last_part.is_empty() && !last_part.ends_with('\n') {
            parts.push("\n".to_owned());
            last_part = "\n".to_owned();
        }
        let text = text_of(&item).to_owned();
        if !text.is_empty() {
            last_part = text.clone();
        }
        parts.push(text);
    }
    flush(&mut joined, &mut parts, &mut last_part);
    joined
}

/// Apply the token budget: when the combined text exceeds it, the text items become one item that keeps the start and
/// end of the text, and images follow it. The complete text is written to a temp file.
async fn truncate(
    items: Vec<Value>,
    max_tokens: u64,
    limits: Limits,
    write: &OutputFile,
) -> (Vec<Value>, Option<String>) {
    let texts: Vec<&str> = items
        .iter()
        .filter(|item| is_text(item))
        .map(text_of)
        .collect();
    let combined = texts.join("\n");
    // Within the limits too: a UTF-16 unit is at most 3 UTF-8 bytes, and the rest of the result is a few short lines.
    let token_budget = usize::try_from(max_tokens)
        .unwrap_or(usize::MAX)
        .saturating_mul(CHARS_PER_TOKEN);
    let budget = token_budget.min(limits.max_bytes / 4);
    let line_budget = limits.max_lines.saturating_sub(LINE_MARGIN) / 2;
    let lines = combined.split('\n').count();
    let combined_len = js_len(&combined);
    if texts.is_empty() || (combined_len <= budget && lines <= 2 * line_budget) {
        return (items, None);
    }
    let head_chars = budget / 2;
    let tail_chars = budget - head_chars;
    let head: String = head_units(&combined, head_chars)
        .split('\n')
        .take(line_budget)
        .collect::<Vec<_>>()
        .join("\n");
    let tail_text = tail_units(&combined, tail_chars);
    let tail = if tail_chars > 0 {
        let tail_lines: Vec<&str> = tail_text.split('\n').collect();
        tail_lines[tail_lines.len().saturating_sub(line_budget)..].join("\n")
    } else {
        String::new()
    };
    let removed = combined_len
        .saturating_sub(js_len(&head))
        .saturating_sub(js_len(&tail));
    let mut text = format!(
        "Warning: truncated output (original token count: {})\nTotal output lines: {lines}\n\n{head}…{} tokens truncated…{tail}",
        combined_len.div_ceil(CHARS_PER_TOKEN),
        removed.div_ceil(CHARS_PER_TOKEN)
    );
    let spilled = write("output.txt".to_owned(), combined.into_bytes()).await;
    match &spilled {
        Ok(path) => text.push_str(&format!(
            "\n\n[Full output: {path} (read with offset/limit)]"
        )),
        Err(error) => text.push_str(&format!("\n\n[Could not save the full output: {error}]")),
    }
    let mut result = vec![text_item(text)];
    result.extend(items.into_iter().filter(is_image));
    (result, spilled.ok())
}

/// Save each image to a file and put a text item with its path before it; an image shown twice is saved once.
async fn save_images(items: Vec<Value>, write: &OutputFile) -> Vec<Value> {
    let mut labels: HashMap<String, String> = HashMap::new();
    let mut result = Vec::new();
    for item in items {
        if !is_image(&item) {
            result.push(item);
            continue;
        }
        let data = item
            .get("data")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let label = match labels.get(&data) {
            Some(label) => label.clone(),
            None => {
                let index = labels.len() + 1;
                let mime_type = item.get("mimeType").and_then(Value::as_str).unwrap_or("");
                let cleaned: String = data
                    .chars()
                    .filter(|c| !c.is_whitespace() && *c != '=')
                    .collect();
                let label = match STANDARD_NO_PAD.decode(cleaned) {
                    Ok(bytes) => {
                        let kind = format!("{mime_type}, {} bytes", bytes.len());
                        // A failed write must not discard the result of a script whose calls already ran: it becomes
                        // part of the label.
                        match write(
                            format!("image-{index}{}", image_extension(mime_type)),
                            bytes,
                        )
                        .await
                        {
                            Ok(path) => format!("[Image saved to {path} ({kind})]"),
                            Err(error) => format!("[Image ({kind}) could not be saved: {error}]"),
                        }
                    }
                    Err(error) => format!("[Image ({mime_type}) could not be saved: {error}]"),
                };
                labels.insert(data, label.clone());
                label
            }
        };
        result.push(text_item(label));
        result.push(item);
    }
    result
}

fn format_error(error: &CodemodeError, calls: &[(String, String)]) -> String {
    let head = match error.kind {
        CodemodeErrorKind::Script => error.stack.clone().unwrap_or_else(|| {
            format!(
                "{}: {}",
                error.name.as_deref().unwrap_or("Error"),
                error.message
            )
        }),
        CodemodeErrorKind::Timeout => format!("Script timed out: {}", error.message),
        CodemodeErrorKind::Aborted => format!("Script aborted: {}", error.message),
        CodemodeErrorKind::Sandbox => format!("Script sandbox failed: {}", error.message),
    };
    let summary = if calls.is_empty() {
        "No tool calls were made.".to_owned()
    } else {
        let listed: Vec<String> = calls
            .iter()
            .map(|(name, status)| format!("{name} ({status})"))
            .collect();
        format!(
            "Tool calls made before the failure (they are not undone): {}",
            listed.join(", ")
        )
    };
    format!("{head}\n\n{summary}")
}

/// What [`format_result`] needs besides the result.
pub struct FormatOptions {
    /// Images `models.generateImages()` returned; when the script showed none, the result says so.
    pub generated_images: usize,
    /// Wall time of the script.
    pub wall_ms: u64,
    /// Token budget of the script's text.
    pub max_output_tokens: u64,
    /// The script's tool calls, as name and status.
    pub calls: Vec<(String, String)>,
    /// The tool's output limits.
    pub limits: Limits,
    /// Writes the result's files.
    pub write: OutputFile,
}

/// The tool result's content for a script's result, and the path of the complete text when it was cut.
pub async fn format_result(
    result: &CodemodeResult,
    options: &FormatOptions,
) -> (Vec<Value>, Option<String>) {
    let mut output = result.output.clone();
    if let Some(value) = result.value() {
        output.push(CodemodeOutputItem::Text {
            text: value_text(value),
            console: false,
        });
    }
    let mut items = format_items(&output);
    if let Err(error) = &result.outcome {
        items.push(text_item(format!(
            "Script error:\n{}",
            format_error(error, &options.calls)
        )));
    }
    let generated = options.generated_images;
    if generated > 0 && !items.iter().any(is_image) {
        items.push(text_item(format!(
            "Note: models.generateImages() returned {generated} image{} that the script did not show. Show each image block of result.output with image(block).",
            if generated == 1 { "" } else { "s" }
        )));
    }
    let (truncated, full_output_path) = truncate(
        join_adjacent_text(items),
        options.max_output_tokens,
        options.limits,
        &options.write,
    )
    .await;
    // After truncation, which joins the text items and moves images after them, so each path stays next to its image.
    let content = join_adjacent_text(save_images(truncated, &options.write).await);
    let header = format!(
        "{}\nWall time {:.1} seconds\nOutput:\n",
        if result.is_ok() {
            "Script completed"
        } else {
            "Script failed"
        },
        options.wall_ms as f64 / 1000.0
    );
    let mut all = vec![text_item(header)];
    all.extend(content);
    (all, full_output_path)
}
