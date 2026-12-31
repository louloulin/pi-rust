//! Port of `test/tools-read-differential.test.ts`: `read` against the tool before bounded reads, kept as the
//! reference. The reference decodes the whole file, splits it into lines and truncates the selection; the tool must
//! give the same result while reading only a bounded part of the file.

mod tools_support;

use pi_chord::runtime::output::character_end;
use pi_durable::env::{FileContent, FileSystem};
use pi_durable::harness::{ToolDiagnostic, ToolExecutionResult};
use pi_durable::tools::image::detect_supported_image_mime_type;
use pi_durable::tools::read::read;
use pi_durable::tools::{ReadToolInput, ReadToolOptions};
use pi_durable::truncate::{
    format_size, truncate_head, TruncatedBy, TruncationOptions, DEFAULT_MAX_BYTES,
};
use serde_json::{json, Value};
use tools_support::*;

/// `String(value)` for the numbers of these tests.
fn js(value: f64) -> String {
    if value.is_nan() {
        "NaN".into()
    } else if value == 0.0 {
        "0".into()
    } else {
        value.to_string()
    }
}

fn slice_index(value: f64) -> f64 {
    if value.is_nan() {
        0.0
    } else {
        value.trunc()
    }
}

/// `Array.prototype.slice(start, end)` of a list of `len` items, as the range it selects.
fn slice_range(len: usize, start: f64, end: Option<f64>) -> (usize, usize) {
    let len_f = len as f64;
    let resolve = |value: f64| {
        let value = slice_index(value);
        if value < 0.0 {
            (len_f + value).max(0.0)
        } else {
            value.min(len_f)
        }
    };
    let from = resolve(start);
    let to = end.map_or(len_f, resolve);
    (from as usize, (to.max(from)) as usize)
}

fn truncation_json(truncation: &pi_durable::truncate::TruncationResult) -> Value {
    json!({
        "truncated": truncation.truncated,
        "truncatedBy": truncation.truncated_by.map(|by| if by == TruncatedBy::Lines { "lines" } else { "bytes" }),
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

fn reference_read(
    bytes: &[u8],
    path: &str,
    offset: Option<f64>,
    limit: Option<f64>,
) -> Result<ToolExecutionResult, String> {
    if let Some(mime_type) = detect_supported_image_mime_type(bytes) {
        use base64::Engine;
        return Ok(ToolExecutionResult {
            output: Some(vec![
                json!({"type": "image", "data": base64::engine::general_purpose::STANDARD.encode(bytes), "mimeType": mime_type}),
            ]),
            diagnostics: Some(vec![ToolDiagnostic {
                severity: "info".into(),
                message: format!("Read image file [{mime_type}]."),
                code: Some("image".into()),
            }]),
            ..Default::default()
        });
    }
    // `new TextDecoder().decode(bytes)`: UTF-8 with a leading mark dropped.
    let text = encoding_rs::UTF_8.decode(bytes).0.into_owned();
    let all_lines: Vec<&str> = text.split('\n').collect();
    let total = all_lines.len();
    let start_line = match offset {
        Some(offset) if offset != 0.0 && !offset.is_nan() => (offset - 1.0).max(0.0),
        _ => 0.0,
    };
    let start_display = start_line + 1.0;
    if start_line >= total as f64 {
        return Err(format!(
            "Offset {} is beyond end of file ({total} lines total)",
            offset.map_or("undefined".to_owned(), js)
        ));
    }
    let (selected, user_limited) = match limit {
        Some(limit) => {
            let end_line = if (start_line + limit).is_nan() {
                f64::NAN
            } else {
                (start_line + limit).min(total as f64)
            };
            let (from, to) = slice_range(total, start_line, Some(end_line));
            (all_lines[from..to].join("\n"), Some(end_line - start_line))
        }
        None => {
            let (from, to) = slice_range(total, start_line, None);
            (all_lines[from..to].join("\n"), None)
        }
    };
    let truncation = truncate_head(&selected, TruncationOptions::default());
    let mut diagnostics: Vec<ToolDiagnostic> = Vec::new();
    let mut output_text = truncation.content.clone();
    let mut details: Option<Value> = None;
    if truncation.first_line_exceeds_limit {
        let line: &str = if start_line == start_line.trunc() {
            all_lines[start_line as usize]
        } else {
            ""
        };
        let line_bytes = line.as_bytes();
        let end = character_end(line_bytes, DEFAULT_MAX_BYTES);
        output_text =
            String::from_utf8_lossy(&line_bytes[..end.min(line_bytes.len())]).into_owned();
        diagnostics.push(ToolDiagnostic {
            severity: "warn".into(),
            code: Some("truncated".into()),
            message: format!(
                "Line {} is {}, exceeds the {} limit; showing its first {}. Use bash: sed -n '{}p' {path} | tail -c +{}",
                js(start_display),
                format_size(line_bytes.len()),
                format_size(DEFAULT_MAX_BYTES),
                format_size(end),
                js(start_display),
                end + 1
            ),
        });
        let mut truncated = truncation_json(&truncation);
        truncated["outputBytes"] = json!(end);
        truncated["outputLines"] = json!(1);
        details = Some(json!({"truncation": truncated}));
    } else if truncation.truncated {
        let end_display = start_display + truncation.output_lines as f64 - 1.0;
        let limit_text = if truncation.truncated_by == Some(TruncatedBy::Lines) {
            String::new()
        } else {
            format!(" ({} limit)", format_size(DEFAULT_MAX_BYTES))
        };
        diagnostics.push(ToolDiagnostic {
            severity: "info".into(),
            code: Some("truncated".into()),
            message: format!(
                "Showing lines {}-{} of {total}{limit_text}. Use offset={} to continue.",
                js(start_display),
                js(end_display),
                js(end_display + 1.0)
            ),
        });
        details = Some(json!({"truncation": truncation_json(&truncation)}));
    } else if let Some(limited) = user_limited.filter(|limited| start_line + limited < total as f64)
    {
        let remaining = total as f64 - (start_line + limited);
        diagnostics.push(ToolDiagnostic {
            severity: "info".into(),
            code: None,
            message: format!(
                "{} more lines in file. Use offset={} to continue.",
                js(remaining),
                js(start_line + limited + 1.0)
            ),
        });
    }
    Ok(ToolExecutionResult {
        output: Some(if output_text.is_empty() {
            vec![]
        } else {
            vec![json!({"type": "text", "text": output_text})]
        }),
        details,
        diagnostics: Some(diagnostics),
        ..Default::default()
    })
}

fn random(seed: u32) -> impl FnMut() -> f64 {
    let mut state = seed;
    move || {
        state = state.wrapping_add(0x6d2b79f5);
        let mut t = state;
        t = (t ^ (t >> 15)).wrapping_mul(t | 1);
        t ^= t.wrapping_add((t ^ (t >> 7)).wrapping_mul(t | 61));
        f64::from(t ^ (t >> 14)) / 4294967296.0
    }
}

const PIECES: [&[u8]; 11] = [
    &[0x0a],
    &[0x0a],
    &[0x61],
    &[0x62, 0x63, 0x64, 0x65],
    &[0xef, 0xbb, 0xbf],
    &[0xc3, 0xa9],
    &[0xe2, 0x82, 0xac],
    &[0xf0, 0x9f, 0x98, 0x80],
    &[0xe2, 0x82],
    &[0xff],
    &[0x0d, 0x0a],
];

/// Mostly small files, some over the line limit, some over the byte limit, some with one huge line.
fn random_file(next: &mut impl FnMut() -> f64) -> Vec<u8> {
    let kind = next();
    if kind < 0.1 {
        let mut bytes = vec![0xef, 0xbb, 0xbf];
        bytes.extend("x\n".repeat(2100).bytes());
        return bytes;
    }
    if kind < 0.2 {
        let mut line = vec![0x61u8; DEFAULT_MAX_BYTES + 200 + (next() * 400.0) as usize];
        line[DEFAULT_MAX_BYTES - 1 + (next() * 3.0) as usize] = 0xc3;
        line.extend([0x0a, 0x62]);
        return line;
    }
    if kind < 0.3 {
        return format!("{}\n", "0123456789".repeat(30))
            .repeat(200)
            .into_bytes();
    }
    let mut bytes = Vec::new();
    let pieces = (next() * 80.0) as usize;
    for _ in 0..pieces {
        bytes.extend(PIECES[(next() * PIECES.len() as f64) as usize]);
    }
    bytes
}

const OFFSETS: [Option<f64>; 12] = [
    None,
    Some(0.0),
    Some(1.0),
    Some(2.0),
    Some(3.0),
    Some(2.5),
    Some(-4.0),
    Some(50.0),
    Some(2001.0),
    Some(3000.0),
    Some(1e20),
    Some(f64::NAN),
];
const LIMITS: [Option<f64>; 12] = [
    None,
    Some(0.0),
    Some(1.0),
    Some(2.0),
    Some(-3.0),
    Some(-1e20),
    Some(1.5),
    Some(7.0),
    Some(2000.0),
    Some(2500.0),
    Some(1e20),
    Some(f64::NAN),
];

// "returns exactly what reading the whole file returned"
#[tokio::test]
async fn returns_exactly_what_reading_the_whole_file_returned() {
    let (_dir, root) = temp_dir();
    let host = FakeHost::of(local(&root));
    for seed in 1..=400u32 {
        let mut next = random(seed);
        let file = random_file(&mut next);
        std::fs::write(format!("{root}/f.txt"), &file).unwrap();
        for _ in 0..4 {
            let offset = OFFSETS[(next() * OFFSETS.len() as f64) as usize];
            let limit = LIMITS[(next() * LIMITS.len() as f64) as usize];
            let input = ReadToolInput {
                path: "f.txt".into(),
                offset,
                limit,
            };
            let actual = read(&host, &input, &ReadToolOptions::default(), ctx())
                .await
                .map_err(|error| error.to_string());
            let expected = reference_read(&file, "f.txt", offset, limit);
            assert_eq!(
                actual, expected,
                "seed {seed} offset {offset:?} limit {limit:?}"
            );
        }
    }
}

// "detects animated PNGs whose acTL chunk lies far beyond the header"
#[tokio::test]
async fn detects_animated_pngs_whose_actl_chunk_lies_far_beyond_the_header() {
    let (_dir, root) = temp_dir();
    let chunk = |kind: &str, length: u32| -> Vec<u8> {
        let mut bytes = length.to_be_bytes().to_vec();
        bytes.extend(kind.bytes());
        bytes.extend(vec![0u8; length as usize + 4]);
        bytes
    };
    let mut png = vec![0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];
    for part in [
        chunk("IHDR", 13),
        chunk("iCCP", 200_000),
        chunk("acTL", 8),
        chunk("IDAT", 10),
    ] {
        png.extend(part);
    }
    let env = local(&root);
    env.write_file("a.png", FileContent::Bytes(png.clone()), ctx())
        .await
        .unwrap();
    let host = FakeHost::of(env);
    let input = ReadToolInput {
        path: "a.png".into(),
        offset: None,
        limit: None,
    };
    let actual = read(&host, &input, &ReadToolOptions::default(), ctx())
        .await
        .map_err(|error| error.to_string());
    assert_eq!(actual, reference_read(&png, "a.png", None, None));
    // An animated PNG is not an image block: it reads as text.
    assert!(actual
        .unwrap()
        .output
        .iter()
        .flatten()
        .all(|block| block["type"] == "text"));
}
