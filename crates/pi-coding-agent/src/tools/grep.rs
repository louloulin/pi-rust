//! `GrepTool` — search file contents for a pattern.
//!
//! Port of `createGrepTool` (`core/tools/grep.ts`), which runs
//! `rg --json --line-number --color=never --hidden [--ignore-case]
//! [--fixed-strings] [--glob G] -- pattern path`. The walk is the same
//! `ignore`-crate walk `rg` performs (see [`super::walk`]), `glob` is applied
//! as an rg override rooted at the search path, and the pattern is compiled
//! with the `regex` crate rg uses.
//!
//! Output matches upstream: `path:line: text` for a match and, with
//! `context`, `path-line- text` for the surrounding lines of each match
//! (blocks are not merged). Paths are relative to the search directory, or
//! the basename when a single file is searched. Every printed line is cut to
//! 500 characters. The search stops once `limit` (default 100) matches were
//! found. Files with a NUL byte in their first 8 KiB are skipped as binary.

#![cfg(not(target_arch = "wasm32"))]

use std::path::{Path, PathBuf};

use async_trait::async_trait;
use ignore::overrides::OverrideBuilder;
use regex::{Regex, RegexBuilder};
use serde::Deserialize;
use serde_json::json;

use super::path_utils::{posix_relative, resolve_to_cwd};
use super::truncate::{
    format_size, truncate_head, truncate_line, TruncationOptions, DEFAULT_MAX_BYTES,
    GREP_MAX_LINE_LENGTH,
};
use super::walk::{walk, WalkOptions};
use super::{AbortLike, AgentTool, ToolContext, ToolError, ToolOutput};

/// `grep` tool — regex or literal search over files.
#[derive(Debug, Default)]
pub struct GrepTool;

/// Bytes sniffed for a NUL to classify a file as binary.
const BINARY_SNIFF_BYTES: usize = 8 * 1024;

const DEFAULT_LIMIT: usize = 100;

#[derive(Debug, Deserialize)]
struct GrepArgs {
    pattern: String,
    #[serde(default)]
    path: Option<String>,
    /// Upstream `glob`; `include` is the name earlier Rust builds used.
    #[serde(default, alias = "include")]
    glob: Option<String>,
    /// Upstream `ignoreCase`; `ignore_case` is the earlier Rust spelling.
    #[serde(default, rename = "ignoreCase", alias = "ignore_case")]
    ignore_case: Option<bool>,
    #[serde(default)]
    literal: Option<bool>,
    #[serde(default)]
    context: Option<f64>,
    #[serde(default)]
    limit: Option<f64>,
}

#[async_trait]
impl AgentTool for GrepTool {
    fn name(&self) -> &str {
        "grep"
    }

    fn label(&self) -> &str {
        "grep"
    }

    fn description(&self) -> &str {
        "Search file contents for a pattern. Returns matching lines with file paths and line \
         numbers. Respects .gitignore. Output is truncated to 100 matches or 50KB (whichever is \
         hit first). Long lines are truncated to 500 chars."
    }

    fn parameters(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "required": ["pattern"],
            "properties": {
                "pattern": {
                    "type": "string",
                    "description": "Search pattern (regex or literal string)"
                },
                "path": {
                    "type": "string",
                    "description": "Directory or file to search (default: current directory)"
                },
                "glob": {
                    "type": "string",
                    "description": "Filter files by glob pattern, e.g. '*.ts' or '**/*.spec.ts'"
                },
                "ignoreCase": {
                    "type": "boolean",
                    "description": "Case-insensitive search (default: false)"
                },
                "literal": {
                    "type": "boolean",
                    "description": "Treat pattern as literal string instead of regex (default: false)"
                },
                "context": {
                    "type": "number",
                    "description": "Number of lines to show before and after each match (default: 0)"
                },
                "limit": {
                    "type": "number",
                    "description": "Maximum number of matches to return (default: 100)"
                }
            }
        })
    }

    fn prompt_snippet(&self) -> Option<&str> {
        Some("Search file contents for patterns (respects .gitignore)")
    }

    async fn execute(
        &self,
        args: serde_json::Value,
        abort: AbortLike,
    ) -> Result<ToolOutput, ToolError> {
        self.execute_with_context(args, ToolContext::from_process(abort))
            .await
    }

    async fn execute_with_context(
        &self,
        args: serde_json::Value,
        ctx: ToolContext,
    ) -> Result<ToolOutput, ToolError> {
        if ctx.abort.is_cancelled() {
            return Err(ToolError::Aborted);
        }
        let parsed: GrepArgs =
            serde_json::from_value(args).map_err(|e| ToolError::InvalidArguments(e.to_string()))?;
        let search_path = resolve_to_cwd(
            parsed
                .path
                .as_deref()
                .filter(|p| !p.is_empty())
                .unwrap_or("."),
            &ctx.cwd,
        );
        let is_directory = match std::fs::metadata(&search_path) {
            Ok(metadata) => metadata.is_dir(),
            Err(_) => {
                return Err(ToolError::Execution(format!(
                    "Path not found: {}",
                    search_path.display()
                )))
            }
        };

        let source = if parsed.literal.unwrap_or(false) {
            regex::escape(&parsed.pattern)
        } else {
            parsed.pattern.clone()
        };
        let regex = RegexBuilder::new(&source)
            .case_insensitive(parsed.ignore_case.unwrap_or(false))
            .build()
            .map_err(|e| ToolError::InvalidArgument(e.to_string()))?;
        let context = parsed
            .context
            .filter(|c| c.is_finite() && *c > 0.0)
            .map(|c| c as usize)
            .unwrap_or(0);
        let limit = parsed
            .limit
            .filter(|l| l.is_finite())
            .map(|l| l.max(1.0) as usize)
            .unwrap_or(DEFAULT_LIMIT);
        let glob = parsed.glob.filter(|g| !g.is_empty());
        let abort = ctx.abort.clone();

        let search = Search {
            root: search_path,
            is_directory,
            regex,
            glob,
            context,
            limit,
        };
        let outcome = tokio::task::spawn_blocking(move || search.run(&abort))
            .await
            .map_err(|e| ToolError::Execution(format!("grep join error: {e}")))??;

        if outcome.match_count == 0 {
            return Ok(ToolOutput::text("No matches found"));
        }

        let raw = outcome.lines.join("\n");
        let truncation = truncate_head(&raw, TruncationOptions::bytes_only(DEFAULT_MAX_BYTES));
        let mut text = truncation.content.clone();
        let mut notices: Vec<String> = Vec::new();
        let mut details = serde_json::Map::new();
        if outcome.limit_reached {
            notices.push(format!(
                "{limit} matches limit reached. Use limit={} for more, or refine pattern",
                limit * 2
            ));
            details.insert("matchLimitReached".into(), json!(limit));
        }
        if truncation.truncated {
            notices.push(format!("{} limit reached", format_size(DEFAULT_MAX_BYTES)));
            details.insert("truncation".into(), json!(truncation));
        }
        if outcome.lines_truncated {
            notices.push(format!(
                "Some lines truncated to {GREP_MAX_LINE_LENGTH} chars. Use read tool to see full lines"
            ));
            details.insert("linesTruncated".into(), json!(true));
        }
        if !notices.is_empty() {
            text.push_str(&format!("\n\n[{}]", notices.join(". ")));
        }
        let mut output = ToolOutput::text(text);
        if !details.is_empty() {
            output.details = Some(serde_json::Value::Object(details));
        }
        Ok(output)
    }
}

/// One grep run, executed on a blocking thread.
struct Search {
    root: PathBuf,
    is_directory: bool,
    regex: Regex,
    glob: Option<String>,
    context: usize,
    limit: usize,
}

struct SearchOutcome {
    lines: Vec<String>,
    match_count: usize,
    limit_reached: bool,
    lines_truncated: bool,
}

impl Search {
    fn run(self, abort: &AbortLike) -> Result<SearchOutcome, ToolError> {
        let overrides = match &self.glob {
            Some(glob) => {
                let mut builder = OverrideBuilder::new(&self.root);
                builder
                    .add(glob)
                    .map_err(|e| ToolError::InvalidArgument(e.to_string()))?;
                Some(
                    builder
                        .build()
                        .map_err(|e| ToolError::InvalidArgument(e.to_string()))?,
                )
            }
            None => None,
        };
        let walker = walk(
            &self.root,
            WalkOptions {
                no_require_git: false,
                custom_ignore_filename: ".rgignore",
                overrides,
            },
        );

        let mut outcome = SearchOutcome {
            lines: Vec::new(),
            match_count: 0,
            limit_reached: false,
            lines_truncated: false,
        };
        'files: for entry in walker {
            if abort.is_cancelled() {
                return Err(ToolError::Aborted);
            }
            let Ok(entry) = entry else {
                continue;
            };
            if !entry.file_type().is_some_and(|ft| ft.is_file()) {
                continue;
            }
            let Ok(bytes) = std::fs::read(entry.path()) else {
                continue;
            };
            if bytes[..bytes.len().min(BINARY_SNIFF_BYTES)].contains(&0) {
                continue;
            }
            let content = String::from_utf8_lossy(&bytes);
            let display = self.format_path(entry.path());
            // Upstream re-reads the file for context and splits it on any
            // line ending, independently of rg's `\n`-based line numbers.
            let mut context_lines: Option<Vec<&str>> = None;
            // rg's lines are `\n`-terminated; a final `\n` does not start
            // another (empty) line, and an empty file has none.
            let mut pieces: Vec<&str> = content.split('\n').collect();
            if content.is_empty() || content.ends_with('\n') {
                pieces.pop();
            }

            for (index, raw_line) in pieces.into_iter().enumerate() {
                if index % 4096 == 0 && abort.is_cancelled() {
                    return Err(ToolError::Aborted);
                }
                if !self.regex.is_match(raw_line) {
                    continue;
                }
                let line_number = index + 1;
                outcome.match_count += 1;
                if self.context == 0 {
                    let sanitized = raw_line.replace('\r', "");
                    let (text, cut) = truncate_line(&sanitized, GREP_MAX_LINE_LENGTH);
                    outcome.lines_truncated |= cut;
                    outcome
                        .lines
                        .push(format!("{display}:{line_number}: {text}"));
                } else {
                    let lines =
                        context_lines.get_or_insert_with(|| split_any_line_ending(&content));
                    self.push_block(&mut outcome, &display, lines, line_number);
                }
                if outcome.match_count >= self.limit {
                    outcome.limit_reached = true;
                    break 'files;
                }
            }
        }
        Ok(outcome)
    }

    /// Upstream `formatBlock`: the match line plus `context` lines on each
    /// side, read from the file's own line split.
    fn push_block(
        &self,
        outcome: &mut SearchOutcome,
        display: &str,
        lines: &[&str],
        line_number: usize,
    ) {
        if lines.is_empty() {
            outcome
                .lines
                .push(format!("{display}:{line_number}: (unable to read file)"));
            return;
        }
        let start = line_number.saturating_sub(self.context).max(1);
        let end = (line_number + self.context).min(lines.len());
        for current in start..=end {
            let text = lines
                .get(current - 1)
                .copied()
                .unwrap_or("")
                .replace('\r', "");
            let (text, cut) = truncate_line(&text, GREP_MAX_LINE_LENGTH);
            outcome.lines_truncated |= cut;
            if current == line_number {
                outcome.lines.push(format!("{display}:{current}: {text}"));
            } else {
                outcome.lines.push(format!("{display}-{current}- {text}"));
            }
        }
    }

    /// Relative to the search directory, or the basename for a single file
    /// (upstream `formatPath`).
    fn format_path(&self, path: &Path) -> String {
        if self.is_directory {
            if let Some(rel) = posix_relative(&self.root, path).filter(|rel| !rel.is_empty()) {
                return rel;
            }
        }
        path.file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
    }
}

/// `content.replace(/\r\n/g, "\n").replace(/\r/g, "\n").split("\n")`.
fn split_any_line_ending(content: &str) -> Vec<&str> {
    let mut lines = Vec::new();
    let mut start = 0;
    let bytes = content.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\n' => {
                lines.push(&content[start..i]);
                start = i + 1;
            }
            b'\r' => {
                lines.push(&content[start..i]);
                if bytes.get(i + 1) == Some(&b'\n') {
                    i += 1;
                }
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    lines.push(&content[start..]);
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_endings_split_like_upstream() {
        assert_eq!(
            split_any_line_ending("a\r\nb\rc\nd"),
            vec!["a", "b", "c", "d"]
        );
        assert_eq!(split_any_line_ending("a\n"), vec!["a", ""]);
    }
}
