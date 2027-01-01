//! The `read` tool: text files and images. Port of `tools/read.ts`.

use std::sync::Arc;

use pi_chord::context::Context;
use pi_chord::runtime::output::character_end;
use serde_json::{json, Map, Value};

use super::env::{require_env, throw};
use super::image::{detect_supported_image_mime_type_of, image_dimensions};
use super::image_processor::{
    base64_length, is_inline_image_type, to_base64, ImageLimits, ImageProcessor,
    DEFAULT_IMAGE_LIMITS,
};
use super::path_utils::resolve_read_tool_path;
use super::{js_number, js_slice_index, ImageModel, ToolHost};
use crate::env::{range_decoder, starts_with_bom, BinaryReader, FileInfo, LineScan};
use crate::error::{Error, Result};
use crate::harness::{ToolDiagnostic, ToolExecutionResult, ToolRegistration};
use crate::truncate::{
    format_size, truncate_head_of, TextTotals, TruncatedBy, TruncationOptions, TruncationResult,
    DEFAULT_MAX_BYTES, DEFAULT_MAX_LINES,
};

const READ_CHUNK: usize = 64 * 1024;

/// The arguments of `read`. `offset` and `limit` are JS numbers, so they may be fractional, negative or huge.
#[derive(Clone, Debug, PartialEq)]
pub struct ReadToolInput {
    /// Path to the file to read (relative or absolute).
    pub path: String,
    /// Line number to start reading from (1-indexed).
    pub offset: Option<f64>,
    /// Maximum number of lines to read.
    pub limit: Option<f64>,
}

/// Options of `read`.
#[derive(Clone, Default)]
pub struct ReadToolOptions {
    /// Resizes and converts images; without one, images within `DEFAULT_IMAGE_LIMITS.max_bytes` pass through as they
    /// are.
    pub images: Option<Arc<dyn ImageProcessor>>,
}

/// The decoded start of bytes `[start, end)` of the file, decoded as part of the whole file: all of it, or enough for
/// `truncate_head_of` (more than `DEFAULT_MAX_BYTES + 1` bytes, or `DEFAULT_MAX_LINES` newlines).
async fn read_head(
    reader: &dyn BinaryReader,
    start: u64,
    end: u64,
    skip_bom: bool,
    context: &Context,
) -> Result<String> {
    let mut decoder = range_decoder();
    let mut text = String::new();
    let mut newlines = 0usize;
    let mut position = if skip_bom && start == 0 { 3 } else { start };
    while position < end {
        let length = READ_CHUNK.min((end - position) as usize);
        let bytes = reader
            .read(position, length, context)
            .await
            .map_err(throw)?;
        if bytes.is_empty() {
            break;
        }
        position += bytes.len() as u64;
        let decoded = decoder.decode(&bytes, false);
        newlines += decoded.bytes().filter(|byte| *byte == b'\n').count();
        text.push_str(&decoded);
        if newlines >= DEFAULT_MAX_LINES || text.len() > DEFAULT_MAX_BYTES + 1 {
            return Ok(text);
        }
    }
    text.push_str(&decoder.decode(&[], true));
    Ok(text)
}

fn description(options: &ReadToolOptions) -> String {
    let formats = if options.images.is_none() {
        "jpg, png, gif, webp"
    } else {
        "jpg, png, gif, webp, bmp"
    };
    format!(
        "Read the contents of a file. Supports text files and images ({formats}). Images are sent as attachments. For text files, output is truncated to {DEFAULT_MAX_LINES} lines or {}KB (whichever is hit first). Use offset/limit for large files. When you need the full file, continue with offset until complete.",
        DEFAULT_MAX_BYTES / 1024
    )
}

fn parameters() -> Value {
    json!({
        "type": "object",
        "properties": {
            "path": {"type": "string", "description": "Path to the file to read (relative or absolute)"},
            "offset": {"type": "number", "description": "Line number to start reading from (1-indexed)"},
            "limit": {"type": "number", "description": "Maximum number of lines to read"}
        },
        "required": ["path"]
    })
}

fn parse_input(args: &Map<String, Value>) -> Result<ReadToolInput> {
    let path = args
        .get("path")
        .and_then(Value::as_str)
        .ok_or_else(|| Error::msg("read: path must be a string"))?;
    Ok(ReadToolInput {
        path: path.to_owned(),
        offset: args.get("offset").and_then(Value::as_f64),
        limit: args.get("limit").and_then(Value::as_f64),
    })
}

/// Reads text files and images. Remarks about truncation, continuation, and image processing are diagnostics; the
/// content is only file text, or one image, which programs get as its image block.
pub fn create_read_tool(options: ReadToolOptions) -> ToolRegistration {
    let description = description(&options);
    ToolRegistration::new(
        "read",
        description,
        parameters(),
        move |args, api, context| {
            let options = options.clone();
            async move { read(&api, &parse_input(&args)?, &options, &context).await }
        },
    )
}

/// Runs `read` against `host`.
pub async fn read(
    host: &dyn ToolHost,
    input: &ReadToolInput,
    options: &ReadToolOptions,
    context: &Context,
) -> Result<ToolExecutionResult> {
    let env = require_env(host)?;
    let absolute_path = resolve_read_tool_path(env.as_ref(), &input.path, context).await?;
    let reader = env
        .open_binary_reader(&absolute_path, false, context)
        .await
        .map_err(throw)?;
    let result = read_opened(host, reader.as_ref(), input, options, context).await;
    reader.close(context).await;
    result
}

async fn read_opened(
    host: &dyn ToolHost,
    reader: &dyn BinaryReader,
    input: &ReadToolInput,
    options: &ReadToolOptions,
    context: &Context,
) -> Result<ToolExecutionResult> {
    // A concurrent writer can change the file between the scan and the reads. Appending (a growing log) leaves the
    // scanned text as it was; an image must be whole. Otherwise the file is read again once.
    let mut attempt = 0;
    loop {
        let before = reader.info(context).await.map_err(throw)?;
        let mime_type = detect_supported_image_mime_type_of(reader, before.size, context).await?;
        let result = match mime_type {
            None => read_text(reader, &input.path, input.offset, input.limit, context).await?,
            Some(mime_type) => {
                let model = host.image_model(context).await?;
                read_image(
                    reader,
                    &before,
                    &input.path,
                    mime_type,
                    options.images.as_deref(),
                    &model,
                    context,
                )
                .await?
            }
        };
        let after = reader.info(context).await.map_err(throw)?;
        let unchanged = after.size == before.size && after.mtime_ms == before.mtime_ms;
        if unchanged || (mime_type.is_none() && after.size > before.size) {
            return Ok(result);
        }
        if attempt == 1 {
            return Err(Error::msg(format!(
                "{} changed while it was read",
                input.path
            )));
        }
        attempt += 1;
    }
}

fn image_error(message: String) -> ToolExecutionResult {
    ToolExecutionResult {
        output: Some(Vec::new()),
        is_error: Some(true),
        diagnostics: Some(vec![ToolDiagnostic::error("unsupported_image", message)]),
        ..Default::default()
    }
}

/// One image block, prepared by `processor` or, without one, as it is when its format is inline and it fits the
/// limits (its size is checked before reading it, its dimensions from its header); otherwise an error result saying
/// why. What happened to the image is an `info` diagnostic, so programs get the bare image block. A model without
/// image input sees a placeholder instead; a diagnostic says so.
async fn read_image(
    reader: &dyn BinaryReader,
    info: &FileInfo,
    path: &str,
    mime_type: &str,
    processor: Option<&dyn ImageProcessor>,
    model: &ImageModel,
    context: &Context,
) -> Result<ToolExecutionResult> {
    let limits = model.limits;
    let (data, image_mime_type);
    let mut notes: Vec<String> = Vec::new();
    if let Some(processor) = processor {
        let bytes = reader
            .read(0, info.size as usize, context)
            .await
            .map_err(throw)?;
        let Some(prepared) = processor.prepare(bytes, mime_type, limits).await else {
            return Ok(image_error(format!(
                "{path} is an image ({mime_type}) that cannot be prepared for the model"
            )));
        };
        if let Some(from) = &prepared.converted_from {
            notes.push(format!("Converted from {from} to {}.", prepared.mime_type));
        }
        if let Some(resized) = prepared.resized {
            let (from, to) = (resized.from, resized.to);
            let scale = format!("{:.2}", f64::from(from.width) / f64::from(to.width));
            notes.push(format!(
                "Resized from {}x{} to {}x{}. Multiply coordinates by {scale} to map them to the original.",
                from.width, from.height, to.width, to.height
            ));
        }
        data = prepared.data;
        image_mime_type = prepared.mime_type;
    } else {
        if !is_inline_image_type(mime_type) {
            return Ok(image_error(format!(
                "{path} is an image ({mime_type}) that needs converting, and no image processor is configured"
            )));
        }
        let unshrinkable = "and no image processor is configured to shrink it";
        if base64_length(info.size as usize) > limits.max_bytes {
            return Ok(image_error(format!(
                "{path} is an image ({mime_type}) of {}, too large to send, {unshrinkable}",
                format_size(info.size as usize)
            )));
        }
        let bytes = reader
            .read(0, info.size as usize, context)
            .await
            .map_err(throw)?;
        let Some((width, height)) = image_dimensions(&bytes, mime_type) else {
            return Ok(image_error(format!(
                "{path} is an image ({mime_type}) whose size cannot be read"
            )));
        };
        if width > limits.max_width || height > limits.max_height {
            return Ok(image_error(format!(
                "{path} is an image ({mime_type}) of {width}x{height}, larger than {}x{}, {unshrinkable}",
                limits.max_width, limits.max_height
            )));
        }
        data = to_base64(&bytes);
        image_mime_type = mime_type.to_owned();
    }
    if !model.vision {
        notes.push(
            "The current model does not support images; it sees a placeholder instead.".to_owned(),
        );
    }
    let mut message = vec![format!("Read image file [{image_mime_type}].")];
    message.extend(notes);
    Ok(ToolExecutionResult {
        output: Some(vec![
            json!({"type": "image", "data": data, "mimeType": image_mime_type}),
        ]),
        diagnostics: Some(vec![ToolDiagnostic {
            severity: "info".into(),
            message: message.join(" "),
            code: Some("image".into()),
        }]),
        ..Default::default()
    })
}

impl ImageModel {
    /// A model that takes images within `DEFAULT_IMAGE_LIMITS`, as a conversation without a resolvable model counts.
    pub fn default_vision() -> Self {
        ImageModel {
            vision: true,
            limits: DEFAULT_IMAGE_LIMITS,
        }
    }

    /// `DEFAULT_IMAGE_LIMITS` overridden by a model's `inputLimits.images.resize`.
    pub fn with_resize(
        vision: bool,
        max_width: Option<u32>,
        max_height: Option<u32>,
        max_bytes: Option<usize>,
    ) -> Self {
        ImageModel {
            vision,
            limits: ImageLimits {
                max_width: max_width.unwrap_or(DEFAULT_IMAGE_LIMITS.max_width),
                max_height: max_height.unwrap_or(DEFAULT_IMAGE_LIMITS.max_height),
                max_bytes: max_bytes.unwrap_or(DEFAULT_IMAGE_LIMITS.max_bytes),
            },
        }
    }
}

fn truncation_details(truncation: &TruncationResult) -> Value {
    json!({
        "truncated": truncation.truncated,
        "truncatedBy": truncation.truncated_by.map(|by| match by {
            TruncatedBy::Lines => "lines",
            TruncatedBy::Bytes => "bytes",
        }),
        "totalLines": truncation.total_lines,
        "totalBytes": truncation.total_bytes,
        "outputLines": truncation.output_lines,
        "outputBytes": truncation.output_bytes,
        "lastLinePartial": truncation.last_line_partial,
        "firstLineExceedsLimit": truncation.first_line_exceeds_limit,
        "maxLines": truncation.max_lines,
        "maxBytes": truncation.max_bytes,
    })
}

fn is_safe_integer(value: f64) -> bool {
    value.is_finite() && value == value.trunc() && value.abs() <= 9_007_199_254_740_991.0
}

/// `Math.min`, where a NaN argument gives NaN.
fn js_min(left: f64, right: f64) -> f64 {
    if left.is_nan() || right.is_nan() {
        f64::NAN
    } else {
        left.min(right)
    }
}

/// The read result for the opened file. It equals decoding the whole file as UTF-8, splitting it on `\n`, and bounding
/// the selected lines with `truncate_head`, while reading only one scan's worth of the file plus the head.
async fn read_text(
    reader: &dyn BinaryReader,
    path: &str,
    offset: Option<f64>,
    limit: Option<f64>,
    context: &Context,
) -> Result<ToolExecutionResult> {
    // `offset ? ... : 0`: undefined, 0 and NaN are all start of file.
    let start_line = match offset {
        Some(offset) if offset != 0.0 && !offset.is_nan() => (offset - 1.0).max(0.0),
        _ => 0.0,
    };
    let start_line_display = start_line + 1.0;
    // Lines are selected like `allLines.slice(startLine, endLine)`, which truncates fractional indices.
    let slice_start = js_slice_index(start_line);
    // One pass finds the line count and the selection; a selection past the last line ends with it, as `slice` does,
    // and an empty one (a zero or negative limit) is scanned as one line and then ignored. A start beyond any file is
    // scanned from 0 only to count lines; the offset check below then fails as before.
    let scan_start = if is_safe_integer(slice_start) {
        slice_start
    } else {
        0.0
    };
    let requested_end =
        limit.map(|limit| (scan_start + 1.0).max(js_slice_index(start_line + limit)));
    let scan_end = requested_end.filter(|end| is_safe_integer(*end));
    let scan_of = |end_line: Option<f64>| async move {
        reader
            .scan_lines(scan_start as u64, end_line.map(|end| end as u64), context)
            .await
            .map_err(throw)
    };
    let mut scan: LineScan = scan_of(scan_end).await?;
    let total_file_lines = scan.newlines + 1;
    if start_line >= total_file_lines as f64 {
        return Err(Error::msg(format!(
            "Offset {} is beyond end of file ({total_file_lines} lines total)",
            offset.map_or_else(|| "undefined".to_owned(), js_number)
        )));
    }

    let total = total_file_lines as f64;
    let mut user_limited_lines: Option<f64> = None;
    let mut selected_line_count = total - slice_start;
    if let Some(limit) = limit {
        let end_line = js_min(start_line + limit, total);
        user_limited_lines = Some(end_line - start_line);
        // `slice` counts a negative end from the end of the lines, which only the line count tells; scan again for it.
        let relative_end = js_slice_index(end_line);
        let slice_end = if relative_end < 0.0 {
            (total + relative_end).max(0.0)
        } else {
            relative_end
        };
        selected_line_count = (slice_end - slice_start).max(0.0);
        if selected_line_count > 0.0 && relative_end < 0.0 {
            scan = scan_of(Some(slice_end)).await?;
        }
    }
    let empty = selected_line_count == 0.0;
    let selected_line_count = selected_line_count as u64;
    // Counted like `truncate_head`: a trailing newline adds no line, and empty text has none.
    let ends_with_newline =
        !empty && scan.last_line_start == scan.end && scan.last_line_start > scan.start;
    let totals = TextTotals {
        lines: if empty || scan.selected_bytes == 0 {
            0
        } else {
            (selected_line_count - u64::from(ends_with_newline)) as usize
        },
        bytes: if empty {
            0
        } else {
            scan.selected_bytes as usize
        },
    };
    let first_bytes = reader.read(0, 3, context).await.map_err(throw)?;
    let head = if empty {
        String::new()
    } else {
        read_head(
            reader,
            scan.start,
            scan.end,
            starts_with_bom(&first_bytes),
            context,
        )
        .await?
    };

    let truncation = truncate_head_of(&head, totals, TruncationOptions::default());
    let mut diagnostics: Vec<ToolDiagnostic> = Vec::new();
    let mut output_text = truncation.content.clone();
    let mut details: Option<Value> = None;
    if truncation.first_line_exceeds_limit {
        // Show the start of the line, cut at the byte limit on a character boundary. Like `allLines[startLine]`, a
        // fractional start line names no line.
        let integral = start_line == start_line.trunc();
        let line_bytes: &[u8] = if integral {
            head.split('\n').next().unwrap_or("").as_bytes()
        } else {
            b""
        };
        let line_size = if integral {
            scan.first_line_bytes as usize
        } else {
            0
        };
        let end = character_end(line_bytes, DEFAULT_MAX_BYTES);
        output_text =
            String::from_utf8_lossy(&line_bytes[..end.min(line_bytes.len())]).into_owned();
        diagnostics.push(ToolDiagnostic {
            severity: "warn".into(),
            code: Some("truncated".into()),
            message: format!(
                "Line {} is {}, exceeds the {} limit; showing its first {}. Use bash: sed -n '{}p' {path} | tail -c +{}",
                js_number(start_line_display),
                format_size(line_size),
                format_size(DEFAULT_MAX_BYTES),
                format_size(end),
                js_number(start_line_display),
                end + 1
            ),
        });
        let mut truncated = truncation_details(&truncation);
        truncated["outputBytes"] = json!(end);
        truncated["outputLines"] = json!(1);
        details = Some(json!({ "truncation": truncated }));
    } else if truncation.truncated {
        let end_line_display = start_line_display + truncation.output_lines as f64 - 1.0;
        let next_offset = end_line_display + 1.0;
        let limit_text = if truncation.truncated_by == Some(TruncatedBy::Lines) {
            String::new()
        } else {
            format!(" ({} limit)", format_size(DEFAULT_MAX_BYTES))
        };
        diagnostics.push(ToolDiagnostic {
            severity: "info".into(),
            code: Some("truncated".into()),
            message: format!(
                "Showing lines {}-{} of {total_file_lines}{limit_text}. Use offset={} to continue.",
                js_number(start_line_display),
                js_number(end_line_display),
                js_number(next_offset)
            ),
        });
        details = Some(json!({ "truncation": truncation_details(&truncation) }));
    } else if let Some(limited) = user_limited_lines.filter(|limited| start_line + limited < total)
    {
        let remaining = total - (start_line + limited);
        let next_offset = start_line + limited + 1.0;
        diagnostics.push(ToolDiagnostic {
            severity: "info".into(),
            code: None,
            message: format!(
                "{} more lines in file. Use offset={} to continue.",
                js_number(remaining),
                js_number(next_offset)
            ),
        });
    }

    Ok(ToolExecutionResult {
        output: Some(if output_text.is_empty() {
            Vec::new()
        } else {
            vec![json!({"type": "text", "text": output_text})]
        }),
        details,
        diagnostics: Some(diagnostics),
        ..Default::default()
    })
}
