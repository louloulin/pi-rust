//! Shared truncation utilities for tool outputs. Port of `src/truncate.ts`.
//!
//! Truncation is based on two independent limits, whichever is hit first wins: a line limit (default
//! 2000) and a byte limit (default 50 KiB). It never returns partial lines. Tool output streams are
//! bounded by the output buffer instead (a harness-layer concern).

/// Default line limit.
pub const DEFAULT_MAX_LINES: usize = 2000;
/// Default byte limit (50 KiB).
pub const DEFAULT_MAX_BYTES: usize = 50 * 1024;

/// Which limit truncation hit.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TruncatedBy {
    /// The line limit.
    Lines,
    /// The byte limit.
    Bytes,
}

/// Outcome of a truncation.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct TruncationResult {
    /// The truncated content.
    pub content: String,
    /// Whether truncation occurred.
    pub truncated: bool,
    /// Which limit was hit, or `None` if not truncated.
    pub truncated_by: Option<TruncatedBy>,
    /// Total number of lines in the original content.
    pub total_lines: usize,
    /// Total number of bytes in the original content.
    pub total_bytes: usize,
    /// Number of complete lines in the truncated output.
    pub output_lines: usize,
    /// Number of bytes in the truncated output.
    pub output_bytes: usize,
    /// Whether the last line was partially truncated (tail truncation only).
    pub last_line_partial: bool,
    /// Whether the first line exceeded the byte limit (head truncation).
    pub first_line_exceeds_limit: bool,
    /// The max lines limit that was applied.
    pub max_lines: usize,
    /// The max bytes limit that was applied.
    pub max_bytes: usize,
}

/// Optional limits; `None` selects the default.
#[derive(Clone, Copy, Default, Debug)]
pub struct TruncationOptions {
    /// Maximum number of lines (default 2000).
    pub max_lines: Option<usize>,
    /// Maximum number of bytes (default 50 KiB).
    pub max_bytes: Option<usize>,
}

/// Line and byte totals of a text known by a prefix.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct TextTotals {
    /// Lines, counted like [`truncate_head`] (ignoring a trailing newline).
    pub lines: usize,
    /// UTF-8 bytes.
    pub bytes: usize,
}

/// UTF-8 byte length of a string (`utf8ByteLength`).
pub fn utf8_byte_length(text: &str) -> usize {
    text.len()
}

fn split_lines_for_counting(content: &str) -> Vec<&str> {
    if content.is_empty() {
        return Vec::new();
    }
    let mut lines: Vec<&str> = content.split('\n').collect();
    if content.ends_with('\n') {
        lines.pop();
    }
    lines
}

/// Format bytes as a human-readable size (`formatSize`). Rounds the way `Number.prototype.toFixed(1)`
/// does, ties away from zero, which `format!("{:.1}")` does not.
pub fn format_size(bytes: usize) -> String {
    fn to_fixed_1(value: f64) -> String {
        let scaled = (value * 10.0).round() as u64;
        format!("{}.{}", scaled / 10, scaled % 10)
    }
    if bytes < 1024 {
        format!("{bytes}B")
    } else if bytes < 1024 * 1024 {
        format!("{}KB", to_fixed_1(bytes as f64 / 1024.0))
    } else {
        format!("{}MB", to_fixed_1(bytes as f64 / (1024.0 * 1024.0)))
    }
}

/// Truncate content from the head (keep first N lines/bytes). Suitable for file reads.
///
/// Never returns partial lines. If the first line exceeds the byte limit, returns empty content with
/// `first_line_exceeds_limit` set.
pub fn truncate_head(content: &str, options: TruncationOptions) -> TruncationResult {
    truncate_head_of(
        content,
        TextTotals {
            lines: split_lines_for_counting(content).len(),
            bytes: utf8_byte_length(content),
        },
        options,
    )
}

/// `truncate_head` of a text known by a prefix and its totals. The prefix must be the whole text, or
/// longer than `max_bytes + 1` UTF-8 bytes, or hold at least `max_lines` newlines; then the result
/// equals `truncate_head` of the whole text.
pub fn truncate_head_of(
    prefix: &str,
    totals: TextTotals,
    options: TruncationOptions,
) -> TruncationResult {
    let max_lines = options.max_lines.unwrap_or(DEFAULT_MAX_LINES);
    let max_bytes = options.max_bytes.unwrap_or(DEFAULT_MAX_BYTES);

    let total_bytes = totals.bytes;
    let lines = split_lines_for_counting(prefix);
    let total_lines = totals.lines;

    if total_lines <= max_lines && total_bytes <= max_bytes {
        return TruncationResult {
            content: prefix.to_owned(),
            truncated: false,
            truncated_by: None,
            total_lines,
            total_bytes,
            output_lines: total_lines,
            output_bytes: total_bytes,
            last_line_partial: false,
            first_line_exceeds_limit: false,
            max_lines,
            max_bytes,
        };
    }

    // The first line alone exceeds the byte limit.
    let first_line_bytes = lines.first().map_or(0, |line| utf8_byte_length(line));
    if first_line_bytes > max_bytes {
        return TruncationResult {
            content: String::new(),
            truncated: true,
            truncated_by: Some(TruncatedBy::Bytes),
            total_lines,
            total_bytes,
            output_lines: 0,
            output_bytes: 0,
            last_line_partial: false,
            first_line_exceeds_limit: true,
            max_lines,
            max_bytes,
        };
    }

    // Collect complete lines that fit.
    let mut output: Vec<&str> = Vec::new();
    let mut output_bytes_count = 0usize;
    let mut truncated_by = TruncatedBy::Lines;
    for (index, line) in lines.iter().enumerate() {
        if index >= max_lines {
            break;
        }
        let line_bytes = utf8_byte_length(line) + usize::from(index > 0); // +1 for newline
        if output_bytes_count + line_bytes > max_bytes {
            truncated_by = TruncatedBy::Bytes;
            break;
        }
        output.push(line);
        output_bytes_count += line_bytes;
    }

    // Without a byte break, only omitted lines prove the line limit was reached; otherwise a trailing
    // newline exceeded bytes.
    if truncated_by != TruncatedBy::Bytes {
        truncated_by = if output.len() < total_lines {
            TruncatedBy::Lines
        } else {
            TruncatedBy::Bytes
        };
    }

    let output_content = output.join("\n");
    let final_output_bytes = utf8_byte_length(&output_content);
    TruncationResult {
        content: output_content,
        truncated: true,
        truncated_by: Some(truncated_by),
        total_lines,
        total_bytes,
        output_lines: output.len(),
        output_bytes: final_output_bytes,
        last_line_partial: false,
        first_line_exceeds_limit: false,
        max_lines,
        max_bytes,
    }
}
