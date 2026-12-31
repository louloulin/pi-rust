//! Exact-text edit matching and diff generation. Port of `tools/edit-diff.ts`, derived from the coding agent's
//! `edit_diff.rs` (durable keeps its own copy, as the TS package does).
//!
//! Offsets are byte offsets into the corresponding string; every index comes from `find` and slicing, so this is
//! equivalent to the UTF-16 indices of the TypeScript original. `generate_unified_patch` emits the header of jsdiff's
//! `createTwoFilesPatch` with `FILE_HEADERS_ONLY` (`---`, `+++`, hunks; no `Index:` line or underline).

use serde::{Deserialize, Serialize};
use unicode_normalization::UnicodeNormalization;

use super::text_diff::{diff_lines, DiffKind};

/// One targeted replacement (upstream `Edit`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Edit {
    /// Exact text to match against the original file.
    #[serde(rename = "oldText", alias = "old_text")]
    pub old_text: String,
    /// Replacement text.
    #[serde(rename = "newText", alias = "new_text")]
    pub new_text: String,
}

/// Result of applying a set of edits to LF-normalized content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppliedEditsResult {
    /// The content the edits were matched against (the normalized input).
    pub base_content: String,
    /// The content after applying every replacement.
    pub new_content: String,
}

/// A display diff plus the first changed line in the new file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffResult {
    /// The rendered, line-numbered diff body.
    pub diff: String,
    /// 1-based line number of the first change in the new file, if any.
    pub first_changed_line: Option<usize>,
}

/// How flexible the match was.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FuzzyMatchResult {
    /// Whether a match was found at all.
    pub found: bool,
    /// Byte offset of the match in [`Self::content_for_replacement`].
    pub index: usize,
    /// Byte length of the matched text.
    pub match_length: usize,
    /// `true` when the match came from the fuzzy pass.
    pub used_fuzzy_match: bool,
    /// The content replacement offsets refer to.
    pub content_for_replacement: String,
}

/// Matched edit with resolved offsets (upstream `MatchedEdit`).
#[derive(Debug, Clone, PartialEq, Eq)]
struct MatchedEdit {
    edit_index: usize,
    match_index: usize,
    match_length: usize,
    new_text: String,
}

/// Replacement payload shaped for the low-level helpers.
#[derive(Debug, Clone, Copy)]
struct TextReplacement<'a> {
    match_index: usize,
    match_length: usize,
    new_text: &'a str,
}

#[derive(Debug, Clone, Copy)]
struct LineSpan {
    start: usize,
    end: usize,
}

/// Detect the dominant line ending (`\r\n` when the first one precedes the
/// first bare `\n`, otherwise `\n`).
pub fn detect_line_ending(content: &str) -> &'static str {
    let crlf = content.find("\r\n");
    let lf = content.find('\n');
    match (lf, crlf) {
        (None, _) => "\n",
        (Some(_), None) => "\n",
        (Some(lf), Some(crlf)) => {
            if crlf < lf {
                "\r\n"
            } else {
                "\n"
            }
        }
    }
}

/// Normalize CRLF / CR line endings to LF.
pub fn normalize_to_lf(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// Restore a previously detected line ending.
pub fn restore_line_endings(text: &str, ending: &str) -> String {
    if ending == "\r\n" {
        text.replace('\n', "\r\n")
    } else {
        text.to_string()
    }
}

/// Normalize text for fuzzy matching.
///
/// Applies NFKC, strips trailing whitespace per line, then folds smart
/// quotes, Unicode dashes and special Unicode spaces to their ASCII
/// equivalents. The transformation is idempotent.
pub fn normalize_for_fuzzy_match(text: &str) -> String {
    let nfkc: String = text.nfkc().collect();
    let trimmed = nfkc
        .split('\n')
        .map(|line| line.trim_end())
        .collect::<Vec<_>>()
        .join("\n");
    trimmed
        .chars()
        .map(|ch| match ch {
            '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}' => '\'',
            '\u{201C}' | '\u{201D}' | '\u{201E}' | '\u{201F}' => '"',
            '\u{2010}' | '\u{2011}' | '\u{2012}' | '\u{2013}' | '\u{2014}' | '\u{2015}'
            | '\u{2212}' => '-',
            '\u{00A0}' | '\u{2002}'..='\u{200A}' | '\u{202F}' | '\u{205F}' | '\u{3000}' => ' ',
            other => other,
        })
        .collect()
}

/// Split content into segments that keep their `\n` terminator.
fn split_lines_with_endings(content: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    for (idx, byte) in content.bytes().enumerate() {
        if byte == b'\n' {
            out.push(&content[start..=idx]);
            start = idx + 1;
        }
    }
    if start < content.len() {
        out.push(&content[start..]);
    }
    out
}

/// Byte spans of every line in `content`.
fn get_line_spans(content: &str) -> Vec<LineSpan> {
    let mut offset = 0;
    split_lines_with_endings(content)
        .into_iter()
        .map(|line| {
            let span = LineSpan {
                start: offset,
                end: offset + line.len(),
            };
            offset = span.end;
            span
        })
        .collect()
}

/// Which line range a replacement touches.
fn replacement_line_range(
    lines: &[LineSpan],
    replacement: &TextReplacement<'_>,
) -> Result<(usize, usize), String> {
    let replacement_start = replacement.match_index;
    let replacement_end = replacement.match_index + replacement.match_length;

    let start_line = lines
        .iter()
        .position(|line| replacement_start >= line.start && replacement_start < line.end)
        .ok_or_else(|| "Replacement range is outside the base content.".to_string())?;

    let mut end_line = start_line;
    while end_line < lines.len() && lines[end_line].end < replacement_end {
        end_line += 1;
    }
    if end_line >= lines.len() {
        return Err("Replacement range is outside the base content.".to_string());
    }

    Ok((start_line, end_line + 1))
}

/// Apply replacements to `content`, walking them in reverse so earlier
/// offsets stay valid.
fn apply_replacements(
    content: &str,
    replacements: &[TextReplacement<'_>],
    offset: usize,
) -> String {
    let mut result = content.to_string();
    for replacement in replacements.iter().rev() {
        let start = replacement.match_index - offset;
        let end = start + replacement.match_length;
        result.replace_range(start..end, replacement.new_text);
    }
    result
}

/// Apply replacements matched against `base_content` to `original_content`,
/// preserving untouched lines from the original.
///
/// See the module docs: this is what keeps CRLF / trailing-whitespace bytes
/// intact on lines the fuzzy pass never touched.
pub fn apply_replacements_preserving_unchanged_lines(
    original_content: &str,
    base_content: &str,
    replacements: &[EditMatch],
) -> Result<String, String> {
    let original_lines = split_lines_with_endings(original_content);
    let base_lines = get_line_spans(base_content);
    if original_lines.len() != base_lines.len() {
        return Err(
            "Cannot preserve unchanged lines because the base content has a different line count."
                .to_string(),
        );
    }

    let mut sorted: Vec<&EditMatch> = replacements.iter().collect();
    sorted.sort_by_key(|r| r.match_index);

    // `(start_line, end_line, replacements)` for each disjoint touched region.
    let mut groups: Vec<(usize, usize, Vec<EditMatch>)> = Vec::new();
    for replacement in sorted {
        let (start_line, end_line) = replacement_line_range(
            &base_lines,
            &TextReplacement {
                match_index: replacement.match_index,
                match_length: replacement.match_length,
                new_text: &replacement.new_text,
            },
        )?;
        if let Some(last) = groups.last_mut() {
            if start_line < last.1 {
                last.1 = last.1.max(end_line);
                last.2.push(replacement.clone());
                continue;
            }
        }
        groups.push((start_line, end_line, vec![replacement.clone()]));
    }

    let mut original_line_index = 0;
    let mut result = String::new();
    for (start_line, end_line, group_replacements) in groups {
        for line in &original_lines[original_line_index..start_line] {
            result.push_str(line);
        }

        let group_start_offset = base_lines[start_line].start;
        let group_end_offset = base_lines[end_line - 1].end;
        let slice = &base_content[group_start_offset..group_end_offset];
        let applied: Vec<TextReplacement<'_>> = group_replacements
            .iter()
            .map(|replacement| TextReplacement {
                match_index: replacement.match_index,
                match_length: replacement.match_length,
                new_text: &replacement.new_text,
            })
            .collect();
        result.push_str(&apply_replacements(slice, &applied, group_start_offset));
        original_line_index = end_line;
    }
    for line in &original_lines[original_line_index..] {
        result.push_str(line);
    }

    Ok(result)
}

/// A matched replacement with owned text (public form of the internal
/// `MatchedEdit`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditMatch {
    /// Byte offset of the match in the replacement base content.
    pub match_index: usize,
    /// Byte length of the matched text.
    pub match_length: usize,
    /// Replacement text.
    pub new_text: String,
}

/// Find `old_text` in `content`, exact match first then fuzzy.
pub fn fuzzy_find_text(content: &str, old_text: &str) -> FuzzyMatchResult {
    if let Some(index) = content.find(old_text) {
        return FuzzyMatchResult {
            found: true,
            index,
            match_length: old_text.len(),
            used_fuzzy_match: false,
            content_for_replacement: content.to_string(),
        };
    }

    let fuzzy_content = normalize_for_fuzzy_match(content);
    let fuzzy_old_text = normalize_for_fuzzy_match(old_text);
    match fuzzy_content.find(&fuzzy_old_text) {
        Some(index) => FuzzyMatchResult {
            found: true,
            index,
            match_length: fuzzy_old_text.len(),
            used_fuzzy_match: true,
            content_for_replacement: fuzzy_content,
        },
        None => FuzzyMatchResult {
            found: false,
            index: 0,
            match_length: 0,
            used_fuzzy_match: false,
            content_for_replacement: content.to_string(),
        },
    }
}

/// Count non-overlapping occurrences in fuzzy-normalized space.
fn count_occurrences(content: &str, old_text: &str) -> usize {
    let fuzzy_content = normalize_for_fuzzy_match(content);
    let fuzzy_old_text = normalize_for_fuzzy_match(old_text);
    if fuzzy_old_text.is_empty() {
        return 0;
    }
    fuzzy_content.matches(&fuzzy_old_text).count()
}

fn not_found_error(path: &str, edit_index: usize, total_edits: usize) -> String {
    if total_edits == 1 {
        format!(
            "Could not find the exact text in {path}. The old text must match exactly including all whitespace and newlines."
        )
    } else {
        format!(
            "Could not find edits[{edit_index}] in {path}. The oldText must match exactly including all whitespace and newlines."
        )
    }
}

fn duplicate_error(
    path: &str,
    edit_index: usize,
    total_edits: usize,
    occurrences: usize,
) -> String {
    if total_edits == 1 {
        format!(
            "Found {occurrences} occurrences of the text in {path}. The text must be unique. Please provide more context to make it unique."
        )
    } else {
        format!(
            "Found {occurrences} occurrences of edits[{edit_index}] in {path}. Each oldText must be unique. Please provide more context to make it unique."
        )
    }
}

fn empty_old_text_error(path: &str, edit_index: usize, total_edits: usize) -> String {
    if total_edits == 1 {
        format!("oldText must not be empty in {path}.")
    } else {
        format!("edits[{edit_index}].oldText must not be empty in {path}.")
    }
}

fn no_change_error(path: &str, total_edits: usize) -> String {
    if total_edits == 1 {
        format!(
            "No changes made to {path}. The replacement produced identical content. This might indicate an issue with special characters or the text not existing as expected."
        )
    } else {
        format!("No changes made to {path}. The replacements produced identical content.")
    }
}

/// Apply one or more edits to LF-normalized content.
///
/// Every edit is matched against the same original content; replacements are
/// applied in reverse offset order so earlier offsets remain valid.
pub fn apply_edits_to_normalized_content(
    normalized_content: &str,
    edits: &[Edit],
    path: &str,
) -> Result<AppliedEditsResult, String> {
    let normalized_edits: Vec<Edit> = edits
        .iter()
        .map(|edit| Edit {
            old_text: normalize_to_lf(&edit.old_text),
            new_text: normalize_to_lf(&edit.new_text),
        })
        .collect();

    for (i, edit) in normalized_edits.iter().enumerate() {
        if edit.old_text.is_empty() {
            return Err(empty_old_text_error(path, i, normalized_edits.len()));
        }
    }

    let initial_matches: Vec<FuzzyMatchResult> = normalized_edits
        .iter()
        .map(|edit| fuzzy_find_text(normalized_content, &edit.old_text))
        .collect();
    let used_fuzzy_match = initial_matches.iter().any(|m| m.used_fuzzy_match);
    let replacement_base_content = if used_fuzzy_match {
        normalize_for_fuzzy_match(normalized_content)
    } else {
        normalized_content.to_string()
    };

    let mut matched_edits: Vec<MatchedEdit> = Vec::new();
    for (i, edit) in normalized_edits.iter().enumerate() {
        let match_result = fuzzy_find_text(&replacement_base_content, &edit.old_text);
        if !match_result.found {
            return Err(not_found_error(path, i, normalized_edits.len()));
        }

        let occurrences = count_occurrences(&replacement_base_content, &edit.old_text);
        if occurrences > 1 {
            return Err(duplicate_error(
                path,
                i,
                normalized_edits.len(),
                occurrences,
            ));
        }

        matched_edits.push(MatchedEdit {
            edit_index: i,
            match_index: match_result.index,
            match_length: match_result.match_length,
            new_text: edit.new_text.clone(),
        });
    }

    matched_edits.sort_by_key(|m| m.match_index);
    for window in matched_edits.windows(2) {
        let previous = &window[0];
        let current = &window[1];
        if previous.match_index + previous.match_length > current.match_index {
            return Err(format!(
                "edits[{}] and edits[{}] overlap in {path}. Merge them into one edit or target disjoint regions.",
                previous.edit_index, current.edit_index
            ));
        }
    }

    let base_content = normalized_content.to_string();
    let new_content = if used_fuzzy_match {
        let owned: Vec<EditMatch> = matched_edits
            .iter()
            .map(|m| EditMatch {
                match_index: m.match_index,
                match_length: m.match_length,
                new_text: m.new_text.clone(),
            })
            .collect();
        apply_replacements_preserving_unchanged_lines(
            normalized_content,
            &replacement_base_content,
            &owned,
        )?
    } else {
        let replacements: Vec<TextReplacement<'_>> = matched_edits
            .iter()
            .map(|m| TextReplacement {
                match_index: m.match_index,
                match_length: m.match_length,
                new_text: &m.new_text,
            })
            .collect();
        apply_replacements(&replacement_base_content, &replacements, 0)
    };

    if base_content == new_content {
        return Err(no_change_error(path, normalized_edits.len()));
    }

    Ok(AppliedEditsResult {
        base_content,
        new_content,
    })
}

fn pad_start(value: usize, width: usize) -> String {
    format!("{value:>width$}")
}

/// A run of `width` spaces, used for the collapsed-context `...` line.
fn spaces(width: usize) -> String {
    " ".repeat(width)
}

/// Generate a display-oriented diff with line numbers and collapsed context.
///
/// Returns the diff body and the 1-based line number of the first change in
/// the new file.
pub fn generate_diff_string(
    old_content: &str,
    new_content: &str,
    context_lines: usize,
) -> DiffResult {
    let parts = diff_lines(old_content, new_content);
    let mut output: Vec<String> = Vec::new();

    let old_line_count = old_content.split('\n').count();
    let new_line_count = new_content.split('\n').count();
    let line_num_width = old_line_count.max(new_line_count).to_string().len();

    let mut old_line_num = 1usize;
    let mut new_line_num = 1usize;
    let mut last_was_change = false;
    let mut first_changed_line: Option<usize> = None;

    for (i, part) in parts.iter().enumerate() {
        let mut raw: Vec<&str> = part.value.split('\n').collect();
        if raw.last() == Some(&"") {
            raw.pop();
        }

        if part.kind == DiffKind::Added || part.kind == DiffKind::Removed {
            if first_changed_line.is_none() {
                first_changed_line = Some(new_line_num);
            }

            for line in &raw {
                if part.kind == DiffKind::Added {
                    output.push(format!(
                        "+{} {}",
                        pad_start(new_line_num, line_num_width),
                        line
                    ));
                    new_line_num += 1;
                } else {
                    output.push(format!(
                        "-{} {}",
                        pad_start(old_line_num, line_num_width),
                        line
                    ));
                    old_line_num += 1;
                }
            }
            last_was_change = true;
        } else {
            let next_part_is_change = parts
                .get(i + 1)
                .is_some_and(|p| p.kind == DiffKind::Added || p.kind == DiffKind::Removed);
            let has_leading_change = last_was_change;
            let has_trailing_change = next_part_is_change;

            let push_old = |out: &mut Vec<String>, line: &str, old: &mut usize, new: &mut usize| {
                out.push(format!(" {} {}", pad_start(*old, line_num_width), line));
                *old += 1;
                *new += 1;
            };

            if has_leading_change && has_trailing_change {
                if raw.len() <= context_lines * 2 {
                    for line in &raw {
                        push_old(&mut output, line, &mut old_line_num, &mut new_line_num);
                    }
                } else {
                    let leading = &raw[..context_lines];
                    let trailing = &raw[raw.len() - context_lines..];
                    let skipped = raw.len() - leading.len() - trailing.len();

                    for line in leading {
                        push_old(&mut output, line, &mut old_line_num, &mut new_line_num);
                    }
                    output.push(format!(" {} ...", spaces(line_num_width)));
                    old_line_num += skipped;
                    new_line_num += skipped;
                    for line in trailing {
                        push_old(&mut output, line, &mut old_line_num, &mut new_line_num);
                    }
                }
            } else if has_leading_change {
                let shown = raw.len().min(context_lines);
                for line in &raw[..shown] {
                    push_old(&mut output, line, &mut old_line_num, &mut new_line_num);
                }
                let skipped = raw.len() - shown;
                if skipped > 0 {
                    output.push(format!(" {} ...", spaces(line_num_width)));
                    old_line_num += skipped;
                    new_line_num += skipped;
                }
            } else if has_trailing_change {
                let skipped = raw.len().saturating_sub(context_lines);
                if skipped > 0 {
                    output.push(format!(" {} ...", spaces(line_num_width)));
                    old_line_num += skipped;
                    new_line_num += skipped;
                }
                for line in &raw[skipped..] {
                    push_old(&mut output, line, &mut old_line_num, &mut new_line_num);
                }
            } else {
                old_line_num += raw.len();
                new_line_num += raw.len();
            }

            last_was_change = false;
        }
    }

    DiffResult {
        diff: output.join("\n"),
        first_changed_line,
    }
}

/// One flattened diff line used to build a unified patch.
struct PatchLine {
    kind: DiffKind,
    text: String,
    has_newline: bool,
}

/// Generate a standard unified patch (`--- ` / `+++ ` / `@@` hunks).
///
/// The file headers only, as `createTwoFilesPatch` with `FILE_HEADERS_ONLY`. The hunk body and
/// `\ No newline at end of file` markers follow the standard format.
pub fn generate_unified_patch(
    path: &str,
    old_content: &str,
    new_content: &str,
    context_lines: usize,
) -> String {
    let parts = diff_lines(old_content, new_content);
    let mut lines: Vec<PatchLine> = Vec::new();
    for part in &parts {
        for segment in split_lines_with_endings(&part.value) {
            let (text, has_newline) = match segment.strip_suffix('\n') {
                Some(text) => (text, true),
                None => (segment, false),
            };
            lines.push(PatchLine {
                kind: part.kind,
                text: text.to_string(),
                has_newline,
            });
        }
    }

    let changed: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(_, line)| line.kind != DiffKind::Equal)
        .map(|(i, _)| i)
        .collect();

    let mut hunks: Vec<(usize, usize)> = Vec::new();
    for &index in &changed {
        let lo = index.saturating_sub(context_lines);
        let hi = (index + context_lines).min(lines.len() - 1);
        match hunks.last_mut() {
            Some(last) if lo <= last.1 => last.1 = last.1.max(hi),
            _ => hunks.push((lo, hi)),
        }
    }

    let mut out = String::new();
    out.push_str(&format!("--- {path}\n"));
    out.push_str(&format!("+++ {path}\n"));

    for (lo, hi) in hunks {
        let old_start = 1 + lines[..lo]
            .iter()
            .filter(|l| l.kind != DiffKind::Added)
            .count();
        let new_start = 1 + lines[..lo]
            .iter()
            .filter(|l| l.kind != DiffKind::Removed)
            .count();
        let old_count = lines[lo..=hi]
            .iter()
            .filter(|l| l.kind != DiffKind::Added)
            .count();
        let new_count = lines[lo..=hi]
            .iter()
            .filter(|l| l.kind != DiffKind::Removed)
            .count();
        let old_start = if old_count == 0 {
            old_start - 1
        } else {
            old_start
        };
        let new_start = if new_count == 0 {
            new_start - 1
        } else {
            new_start
        };

        let old_range = if old_count == 1 {
            format!("-{old_start}")
        } else {
            format!("-{old_start},{old_count}")
        };
        let new_range = if new_count == 1 {
            format!("+{new_start}")
        } else {
            format!("+{new_start},{new_count}")
        };
        out.push_str(&format!("@@ {old_range} {new_range} @@\n"));

        for line in &lines[lo..=hi] {
            let prefix = match line.kind {
                DiffKind::Equal => ' ',
                DiffKind::Removed => '-',
                DiffKind::Added => '+',
            };
            out.push(prefix);
            out.push_str(&line.text);
            out.push('\n');
            if !line.has_newline {
                out.push_str("\\ No newline at end of file\n");
            }
        }
    }

    out
}

/// Split a leading BOM off `content`, returning `(bom, text)`.
pub fn split_bom(content: &str) -> (&str, &str) {
    match content.strip_prefix('\u{feff}') {
        Some(rest) => ("\u{feff}", rest),
        None => ("", content),
    }
}
