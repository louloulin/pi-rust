//! `FindTool` — search for files by glob pattern.
//!
//! Port of `createFindTool` (`core/tools/find.ts`), which runs
//! `fd --glob --color=never --hidden [--no-require-git] --max-results N`.
//! The walk is the same `ignore`-crate walk `fd` performs (see
//! [`super::walk`]); matching follows `fd --glob`:
//!
//! * a pattern without `/` matches the entry's **basename** at any depth;
//! * a pattern with `/` matches the absolute path (`--full-path`), so a
//!   relative pattern such as `src/**/*.spec.ts` gets a leading `**/`;
//! * `*` never crosses `/`, and matching is case-insensitive unless the
//!   pattern contains an uppercase letter (fd's smart case).
//!
//! Files **and** directories are returned (directories with a trailing
//! `/`), relative to the search directory with POSIX separators. The walk
//! stops at `limit` (default 1000) results; reaching it adds upstream's
//! `N results limit reached. Use limit=2N for more, or refine pattern`
//! notice. `path` may be absolute or contain `..`.

#![cfg(not(target_arch = "wasm32"))]

use std::path::{Path, PathBuf};

use async_trait::async_trait;
use globset::{GlobBuilder, GlobMatcher};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::path_utils::{posix_relative, resolve_to_cwd};
use super::truncate::{format_size, truncate_head, TruncationOptions, DEFAULT_MAX_BYTES};
use super::walk::{is_inside_git_repo, walk, WalkOptions};
use super::{AbortLike, AgentTool, ToolContext, ToolError, ToolOutput};

/// `find` tool — search for files by glob pattern.
#[derive(Debug, Default)]
pub struct FindTool;

/// Optional entry-type filter. Not part of upstream's schema (which returns
/// files and directories alike) but still honoured when a caller sends
/// `type`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum FindType {
    /// Only regular files.
    File,
    /// Only directories.
    Directory,
    /// Either (the default).
    #[default]
    Any,
}

const DEFAULT_LIMIT: usize = 1000;

#[derive(Debug, Deserialize)]
struct FindArgs {
    pattern: String,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    limit: Option<f64>,
    #[serde(default)]
    r#type: Option<FindType>,
}

#[async_trait]
impl AgentTool for FindTool {
    fn name(&self) -> &str {
        "find"
    }

    fn label(&self) -> &str {
        "find"
    }

    fn description(&self) -> &str {
        "Search for files by glob pattern. Returns matching file paths relative to the search \
         directory. Respects .gitignore. Output is truncated to 1000 results or 50KB (whichever \
         is hit first)."
    }

    fn parameters(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "required": ["pattern"],
            "properties": {
                "pattern": {
                    "type": "string",
                    "description": "Glob pattern to match files, e.g. '*.ts', '**/*.json', or 'src/**/*.spec.ts'"
                },
                "path": {
                    "type": "string",
                    "description": "Directory to search in (default: current directory)"
                },
                "limit": {
                    "type": "number",
                    "description": "Maximum number of results (default: 1000)"
                }
            }
        })
    }

    fn prompt_snippet(&self) -> Option<&str> {
        Some("Find files by glob pattern (respects .gitignore)")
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
        let parsed: FindArgs =
            serde_json::from_value(args).map_err(|e| ToolError::InvalidArguments(e.to_string()))?;
        let search_path = resolve_to_cwd(
            parsed
                .path
                .as_deref()
                .filter(|p| !p.is_empty())
                .unwrap_or("."),
            &ctx.cwd,
        );
        if !search_path.exists() {
            return Err(ToolError::Execution(format!(
                "Path not found: {}",
                search_path.display()
            )));
        }
        let limit = parsed
            .limit
            .filter(|limit| limit.is_finite())
            .map(|limit| limit.max(1.0) as usize)
            .unwrap_or(DEFAULT_LIMIT);
        let matcher = FindMatcher::compile(&parsed.pattern)?;
        let kind = parsed.r#type.unwrap_or_default();
        let abort = ctx.abort.clone();

        let results = tokio::task::spawn_blocking(move || {
            collect_matches(&search_path, &matcher, kind, limit, &abort)
        })
        .await
        .map_err(|e| ToolError::Execution(format!("find join error: {e}")))??;

        if results.is_empty() {
            return Ok(ToolOutput::text("No files found matching pattern"));
        }

        let limit_reached = results.len() >= limit;
        let raw = results.join("\n");
        let truncation = truncate_head(&raw, TruncationOptions::bytes_only(DEFAULT_MAX_BYTES));
        let mut text = truncation.content.clone();
        let mut notices: Vec<String> = Vec::new();
        let mut details = serde_json::Map::new();
        if limit_reached {
            notices.push(format!(
                "{limit} results limit reached. Use limit={} for more, or refine pattern",
                limit * 2
            ));
            details.insert("resultLimitReached".into(), json!(limit));
        }
        if truncation.truncated {
            notices.push(format!("{} limit reached", format_size(DEFAULT_MAX_BYTES)));
            details.insert("truncation".into(), json!(truncation));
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

/// Walk `root` and return up to `limit` matching entries.
fn collect_matches(
    root: &Path,
    matcher: &FindMatcher,
    kind: FindType,
    limit: usize,
    abort: &AbortLike,
) -> Result<Vec<String>, ToolError> {
    let walker = walk(
        root,
        WalkOptions {
            no_require_git: !is_inside_git_repo(root),
            custom_ignore_filename: ".fdignore",
            overrides: None,
        },
    );
    let mut results = Vec::new();
    for entry in walker {
        if abort.is_cancelled() {
            return Err(ToolError::Aborted);
        }
        let Ok(entry) = entry else {
            continue;
        };
        if entry.depth() == 0 {
            continue;
        }
        let is_dir = entry.file_type().is_some_and(|ft| ft.is_dir());
        match kind {
            FindType::File if is_dir => continue,
            FindType::Directory if !is_dir => continue,
            _ => {}
        }
        if !matcher.is_match(entry.path()) {
            continue;
        }
        let Some(mut rel) = posix_relative(root, entry.path()) else {
            continue;
        };
        if is_dir {
            rel.push('/');
        }
        results.push(rel);
        if results.len() >= limit {
            break;
        }
    }
    Ok(results)
}

/// `fd --glob` matching: basename for slash-free patterns, the absolute
/// path (`--full-path`) otherwise.
struct FindMatcher {
    glob: GlobMatcher,
    full_path: bool,
}

impl FindMatcher {
    fn compile(pattern: &str) -> Result<Self, ToolError> {
        let full_path = pattern.contains('/');
        let effective = if full_path
            && !pattern.starts_with('/')
            && !pattern.starts_with("**/")
            && pattern != "**"
        {
            format!("**/{pattern}")
        } else {
            pattern.to_string()
        };
        let smart_case_insensitive = !pattern.chars().any(char::is_uppercase);
        let glob = GlobBuilder::new(&effective)
            .literal_separator(true)
            .case_insensitive(smart_case_insensitive)
            .build()
            .map_err(|e| ToolError::InvalidArgument(format!("invalid glob '{pattern}': {e}")))?
            .compile_matcher();
        Ok(Self { glob, full_path })
    }

    fn is_match(&self, path: &Path) -> bool {
        if self.full_path {
            self.glob.is_match(posix_path(path))
        } else {
            path.file_name()
                .is_some_and(|name| self.glob.is_match(Path::new(name)))
        }
    }
}

/// The path with `/` separators, which is what the glob is written in.
fn posix_path(path: &Path) -> PathBuf {
    if cfg!(windows) {
        PathBuf::from(path.to_string_lossy().replace('\\', "/"))
    } else {
        path.to_path_buf()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slash_free_patterns_match_basenames_at_any_depth() {
        let m = FindMatcher::compile("*.rs").unwrap();
        assert!(m.is_match(Path::new("/w/src/deep/lib.rs")));
        assert!(!m.is_match(Path::new("/w/src/lib.rsx")));
    }

    #[test]
    fn path_patterns_get_a_leading_globstar() {
        let m = FindMatcher::compile("src/**/*.spec.ts").unwrap();
        assert!(m.is_match(Path::new("/w/src/a/b.spec.ts")));
        assert!(m.is_match(Path::new("/w/src/b.spec.ts")));
        assert!(!m.is_match(Path::new("/w/lib/b.spec.ts")));
    }

    #[test]
    fn smart_case() {
        assert!(FindMatcher::compile("readme*")
            .unwrap()
            .is_match(Path::new("/w/README.md")));
        assert!(!FindMatcher::compile("README.MD")
            .unwrap()
            .is_match(Path::new("/w/README.md")));
    }
}
