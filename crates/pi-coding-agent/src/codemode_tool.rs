//! The built-in `codemode` tool: the model writes JavaScript that calls other tools.
//!
//! This module is the only place `pi-coding-agent` touches the `pi-codemode` crate. It ports
//! `packages/coding-agent/src/extensions/codemode/{tool,execute}.ts` over the sandbox of
//! `pi-codemode`, behind two small seams: a provider of the callable tools and a
//! [`NestedToolExecutor`] that runs one nested call. Nothing else in the agent needs to know the
//! sandbox exists.
//!
//! Scripts use `tools`, `ALL_TOOLS`, `text()`, `image()`, `exit()`, `store()`/`load()`,
//! `console.*`, and `return <value>`, and may start with a `// @options:` line. Results start with
//! a "Script completed" or "Script failed" header; a script that fails returns an error result
//! that keeps its partial output, followed by "Script error:" and the error.
//!
//! Nested results are handed to the script as the tool's text content (one string); a failed
//! nested call rejects with an `Error` carrying the tool's error text. Only the script's output
//! reaches the model; nested results do not.
//!
//! Deviations from upstream are listed in `docs/CODEMODE_PORT.md`: no `models.*` namespace, no
//! `outputSchema` / `structuredContent`, no `describeNamespace`, `store()` lives in memory per tool
//! instance instead of in session entries, and nested calls go through the
//! [`NestedToolExecutor`]. In the CLI that is [`CodemodeHost`], which runs each call through the
//! agent's tool pipeline (argument validation, the permission gate, `tool_call` / `tool_result`
//! hooks, abort) and [`CodemodeToolExecutor`] registers the tool as upstream's extension does.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use pi_agent_core::tools::{ToolExecutor, ToolOrigin, ToolOutcome};
use pi_agent_core::{AfterToolCall, AgentError, BeforeToolCall};
use pi_codemode::{
    parse_codemode_source, render_tool_sample, to_codemode_identifier, AbortSignal, CodemodeError,
    CodemodeErrorKind, CodemodeOutputItem, CodemodeResult, CodemodeSandbox, CodemodeTool,
    ExecuteOptions, HostOptions, SandboxOptions, ToolDeclaration, CODEMODE_SOURCE_GRAMMAR,
};
use pi_protocol::{
    Content, ImageContent, TextContent, ToolCall, ToolDefinition, ToolExecutionMode, ToolResult,
};
use serde_json::{json, Map, Value};
use tokio_util::sync::CancellationToken;

use crate::nested_tool_calls::{NestedEventSink, NestedToolCallRunner};
use crate::tool_executor::{BuiltinToolExecutor, SessionEnvironmentSlot};
use crate::tool_search::{bm25_rank, search_document, SearchCandidate, DEFAULT_TOOL_SEARCH_LIMIT};
use crate::tools::truncate::format_size;
use crate::tools::{
    AbortLike, AgentTool, DynAgentTool, SessionEnvironment, ToolContext, ToolError, ToolOutput,
    ToolSelection,
};

/// The tool's name.
pub const CODEMODE_TOOL_NAME: &str = "codemode";

/// Default token budget for script output.
pub const DEFAULT_MAX_OUTPUT_TOKENS: u64 = 10_000;
/// Default for [`CodemodeToolOptions::inline_budget`], in estimated tokens (the
/// `codemode.inlineBudget` setting).
pub const DEFAULT_CODEMODE_INLINE_BUDGET: usize = 3000;
/// Heap limit for the QuickJS VM. A runaway script must not take the session down; overruns throw
/// `InternalError: out of memory` inside the script.
pub const CODEMODE_MEMORY_LIMIT_BYTES: usize = 256 * 1024 * 1024;
/// VM threads that may run or still be exiting at once, shared across calls and sessions. Allows
/// one replacement while a cancelled VM is still exiting.
pub const MAX_CONCURRENT_CODEMODE_WORKERS: usize = 2;

const CHARS_PER_TOKEN: usize = 4;
const ARGS_PREVIEW_CHARS: usize = 200;
const ERROR_PREVIEW_CHARS: usize = 500;
/// How often the script's abort handle is polled for cancellation.
const ABORT_POLL: Duration = Duration::from_millis(25);

static ACTIVE_WORKERS: AtomicUsize = AtomicUsize::new(0);

tokio::task_local! {
    /// Id of the model-issued `codemode` call being executed, so nested calls get ids
    /// `<id>/<n>` and report it as their parent.
    static CALLER_ID: String;
}

/// System prompt contribution of the tool.
pub const CODEMODE_PROMPT_SNIPPET: &str = "Run JavaScript that calls other tools";
/// Guidelines for the system prompt.
pub const CODEMODE_PROMPT_GUIDELINES: [&str; 1] = [
    "Use codemode to batch independent tool calls (Promise.allSettled), chain them, or filter large output, instead of many separate calls.",
];

const DESCRIPTION_INTRO: &str = "Run JavaScript that calls other tools. The input is raw JavaScript (not JSON, no code fence), run as an async function body in a QuickJS sandbox: top-level `await` and `return` work. No Node, file system, network, or timers.\n- `await tools.<name>({ ...args })` resolves to a string and rejects with an Error on failure. Calls still running when the script ends are cancelled.\n- Optional first line: `// @options: {\"max_output_tokens\": 10000, \"timeout_ms\": 60000}`";

const DESCRIPTION_GLOBALS: &str = "Globals:\n- `text(value)`, `image(dataUrlOrImageBlock)`, `console.log(...)`, and top-level `return` add output; `exit()` ends the script. With several text items, each starts with a `==> text N/M <==` line, and `console` lines follow the other output in one `<console_output>` block. `image()` also saves the image to a temp file and the result names its path.\n- `store(key, value)` and `load(key)` keep JSON values across codemode calls.\n- `ALL_TOOLS`, `await searchTools(query, { limit? })`, `await describeTool(name)`: find unlisted tools, such as MCP tools.";

/// Grammar for providers with grammar-constrained tool input (the raw script, no JSON escaping).
pub const CODEMODE_INPUT_GRAMMAR: &str = CODEMODE_SOURCE_GRAMMAR;

/// Runs one nested call. The default runs the tool directly; the host plugs in its tool
/// pipeline (validation, hooks, permission checks) so nested calls behave exactly like direct
/// ones ([`CodemodeHost`]).
#[async_trait]
pub trait NestedToolExecutor: Send + Sync {
    /// Run `tool` with `args` in `context`, on behalf of the model-issued call `caller_id`.
    async fn execute(
        &self,
        caller_id: &str,
        tool: &DynAgentTool,
        args: Value,
        context: ToolContext,
    ) -> Result<ToolOutput, ToolError>;
}

/// Calls the tool's `execute_with_context` directly.
#[derive(Debug, Default, Clone, Copy)]
pub struct DirectExecutor;

#[async_trait]
impl NestedToolExecutor for DirectExecutor {
    async fn execute(
        &self,
        _caller_id: &str,
        tool: &DynAgentTool,
        args: Value,
        context: ToolContext,
    ) -> Result<ToolOutput, ToolError> {
        tool.execute_with_context(args, context).await
    }
}

/// Tools a script may call: every given tool except the codemode tool itself.
pub fn callable_tools(tools: &[DynAgentTool]) -> Vec<DynAgentTool> {
    tools
        .iter()
        .filter(|tool| tool.name() != CODEMODE_TOOL_NAME)
        .cloned()
        .collect()
}

/// What a script sees of a tool: its description followed by its prompt guidelines, which the
/// system prompt only has for declared tools. Tools resolve to their text output.
pub fn to_codemode_declaration(tool: &dyn AgentTool, guidelines: &[String]) -> ToolDeclaration {
    let bullets: Vec<String> = guidelines
        .iter()
        .filter(|g| !g.trim().is_empty())
        .map(|g| format!("- {}", g.trim()))
        .collect();
    let description = tool.description();
    ToolDeclaration {
        name: tool.name().to_string(),
        description: Some(if bullets.is_empty() {
            description.to_string()
        } else {
            format!("{}\n\n{}", description.trim(), bullets.join("\n"))
        }),
        input_schema: Some(tool.parameters()),
        output_schema: Some(json!({"type": "string"})),
    }
}

/// Options of the codemode tool.
#[derive(Clone)]
pub struct CodemodeToolOptions {
    /// Token budget (characters / 4) for tool declarations in the description. `None` lists every
    /// tool that is not deferred.
    pub inline_budget: Option<usize>,
    /// Tools that are callable but never listed with their declaration (`deferred` exposure).
    pub deferred: HashSet<String>,
    /// Prompt guidelines by tool name, listed after the tool's description.
    pub guidelines: HashMap<String, Vec<String>>,
    /// Token budget for script output when the script has no `max_output_tokens` option.
    pub default_max_output_tokens: u64,
    /// Heap limit of the VM.
    pub memory_limit_bytes: usize,
    /// VM threads that may run or still be exiting at once, counted across calls and sessions.
    pub max_concurrent_workers: usize,
    /// Runs nested calls.
    pub executor: Arc<dyn NestedToolExecutor>,
}

impl Default for CodemodeToolOptions {
    fn default() -> Self {
        Self {
            inline_budget: Some(DEFAULT_CODEMODE_INLINE_BUDGET),
            deferred: HashSet::new(),
            guidelines: HashMap::new(),
            default_max_output_tokens: DEFAULT_MAX_OUTPUT_TOKENS,
            memory_limit_bytes: CODEMODE_MEMORY_LIMIT_BYTES,
            max_concurrent_workers: MAX_CONCURRENT_CODEMODE_WORKERS,
            executor: Arc::new(DirectExecutor),
        }
    }
}

/// `### \`id\` (\`raw name\`)` followed by the tool's description and declaration.
fn render_tool_section(declaration: &ToolDeclaration) -> String {
    let id = to_codemode_identifier(&declaration.name);
    let heading = if id == declaration.name {
        format!("### `{id}`")
    } else {
        format!("### `{id}` (`{}`)", declaration.name)
    };
    format!(
        "{heading}\n{}",
        render_tool_sample(declaration, None).trim()
    )
}

/// Pick the tool sections that fit the budget: the cheapest first, until the next one does not
/// fit (upstream's catalog without namespaces).
fn select_catalog(costs: &[(usize, usize)], budget: Option<usize>) -> HashSet<usize> {
    let Some(mut remaining) = budget else {
        return costs.iter().map(|(index, _)| *index).collect();
    };
    let mut sorted = costs.to_vec();
    sorted.sort_by_key(|(_, cost)| *cost);
    let mut shown = HashSet::new();
    for (index, cost) in sorted {
        if cost > remaining {
            break;
        }
        remaining -= cost;
        shown.insert(index);
    }
    shown
}

/// Model-facing description: the helper list, guidance for finding tools that are not listed, and
/// one section per listed tool. Deferred tools are never listed and do not affect the description,
/// so it stays the same while tools are registered late. Tool sections are limited to the inline
/// budget.
pub fn create_codemode_description(
    tools: &[DynAgentTool],
    options: &CodemodeToolOptions,
) -> String {
    let declarations: Vec<ToolDeclaration> = callable_tools(tools)
        .iter()
        .filter(|tool| !options.deferred.contains(tool.name()))
        .map(|tool| {
            let guidelines = options
                .guidelines
                .get(tool.name())
                .cloned()
                .unwrap_or_default();
            to_codemode_declaration(tool.as_ref(), &guidelines)
        })
        .collect();
    let mut sections = vec![
        DESCRIPTION_INTRO.to_string(),
        DESCRIPTION_GLOBALS.to_string(),
    ];
    if declarations.is_empty() {
        return sections.join("\n\n");
    }
    let rendered: Vec<String> = declarations.iter().map(render_tool_section).collect();
    let costs: Vec<(usize, usize)> = rendered
        .iter()
        .enumerate()
        .map(|(index, section)| (index, section.chars().count().div_ceil(CHARS_PER_TOKEN)))
        .collect();
    let shown = select_catalog(&costs, options.inline_budget);
    let mut listing = vec!["Nested tools:".to_string()];
    listing.extend(
        rendered
            .into_iter()
            .enumerate()
            .filter(|(index, _)| shown.contains(index))
            .map(|(_, section)| section),
    );
    sections.push(listing.join("\n\n"));
    sections.join("\n\n")
}

fn truncate_text(text: &str, max_chars: usize) -> String {
    if text.chars().count() > max_chars {
        let kept: String = text.chars().take(max_chars.saturating_sub(3)).collect();
        format!("{kept}...")
    } else {
        text.to_string()
    }
}

fn text_of(output: &ToolOutput) -> String {
    output
        .content
        .iter()
        .filter_map(|block| match block {
            Content::Text(text) => Some(text.text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// A nested call of the script, for the tool's details.
#[derive(Debug, Clone)]
struct NestedCall {
    name: String,
    args: String,
    status: &'static str,
    duration_ms: Option<f64>,
    error: Option<String>,
}

impl NestedCall {
    fn to_json(&self) -> Value {
        let mut call = json!({"name": self.name, "args": self.args, "status": self.status});
        if let Some(duration) = self.duration_ms {
            call["durationMs"] = json!(duration);
        }
        if let Some(error) = &self.error {
            call["error"] = json!(error);
        }
        call
    }
}

/// A block of the result's content before it becomes `Content`.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Block {
    Text(String),
    Image { data: String, mime_type: String },
}

/// Like the script's `text()`: strings as is, other values as compact JSON.
fn value_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// Lay out the script's output so the model can tell items apart: with more than one text item
/// (`text()` or the returned value), each starts with a `==> text N/M <==` line. `console.*`
/// lines follow all other output in one `<console_output>` block.
fn format_output(output: &[CodemodeOutputItem]) -> Vec<Block> {
    let total = output
        .iter()
        .filter(|item| matches!(item, CodemodeOutputItem::Text { console: false, .. }))
        .count();
    let mut blocks = Vec::new();
    let mut console_lines: Vec<&str> = Vec::new();
    let mut index = 0;
    for item in output {
        match item {
            CodemodeOutputItem::Image { data, mime_type } => blocks.push(Block::Image {
                data: data.clone(),
                mime_type: mime_type.clone(),
            }),
            CodemodeOutputItem::Text {
                text,
                console: true,
            } => console_lines.push(text),
            CodemodeOutputItem::Text { text, .. } => {
                index += 1;
                blocks.push(Block::Text(if total > 1 {
                    format!("==> text {index}/{total} <==\n{text}")
                } else {
                    text.clone()
                }));
            }
        }
    }
    if !console_lines.is_empty() {
        blocks.push(Block::Text(format!(
            "<console_output>\n{}\n</console_output>",
            console_lines.join("\n")
        )));
    }
    blocks
}

/// Join adjacent text blocks into one, each part starting on its own line.
fn join_adjacent_text(blocks: Vec<Block>) -> Vec<Block> {
    let mut joined = Vec::new();
    let mut parts = String::new();
    let mut has_parts = false;
    let mut last_part_ends_with_newline = true;
    let mut last_part_empty = true;
    let flush = |parts: &mut String, has_parts: &mut bool, joined: &mut Vec<Block>| {
        if *has_parts {
            joined.push(Block::Text(std::mem::take(parts)));
        }
        *has_parts = false;
    };
    for block in blocks {
        match block {
            Block::Text(text) => {
                if has_parts && !last_part_empty && !last_part_ends_with_newline {
                    parts.push('\n');
                    last_part_ends_with_newline = true;
                    last_part_empty = false;
                }
                has_parts = true;
                if !text.is_empty() {
                    last_part_ends_with_newline = text.ends_with('\n');
                    last_part_empty = false;
                }
                parts.push_str(&text);
            }
            image => {
                flush(&mut parts, &mut has_parts, &mut joined);
                last_part_ends_with_newline = true;
                last_part_empty = true;
                joined.push(image);
            }
        }
    }
    flush(&mut parts, &mut has_parts, &mut joined);
    joined
}

fn temp_path(extension: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!("pi-codemode-{}{extension}", uuid::Uuid::new_v4()))
}

/// Apply the token budget: when the combined text exceeds it, the text blocks become one block
/// that keeps the start and end of the text, and images follow it. The full text is written to a
/// temp file.
fn truncate_output(blocks: Vec<Block>, max_tokens: u64) -> (Vec<Block>, Option<String>) {
    let texts: Vec<&str> = blocks
        .iter()
        .filter_map(|b| match b {
            Block::Text(t) => Some(t.as_str()),
            _ => None,
        })
        .collect();
    let combined = texts.join("\n");
    let budget = (max_tokens as usize).saturating_mul(CHARS_PER_TOKEN);
    let chars: Vec<char> = combined.chars().collect();
    if texts.is_empty() || chars.len() <= budget {
        return (blocks, None);
    }
    let head_chars = budget / 2;
    let tail_chars = budget - head_chars;
    let removed = chars.len() - head_chars - tail_chars;
    let head: String = chars[..head_chars].iter().collect();
    let tail: String = chars[chars.len() - tail_chars..].iter().collect();
    let mut text = format!(
        "Warning: truncated output (original token count: {})\nTotal output lines: {}\n\n{head}…{} tokens truncated…{tail}",
        chars.len().div_ceil(CHARS_PER_TOKEN),
        combined.split('\n').count(),
        removed.div_ceil(CHARS_PER_TOKEN),
    );
    let path = temp_path(".txt");
    let spilled = match std::fs::write(&path, &combined) {
        Ok(()) => Some(path.to_string_lossy().into_owned()),
        Err(error) => {
            text.push_str(&format!("\n\n[Could not save the full output: {error}]"));
            None
        }
    };
    if let Some(path) = &spilled {
        text.push_str(&format!(
            "\n\n[Full output: {path} (read with offset/limit)]"
        ));
    }
    let mut out = vec![Block::Text(text)];
    out.extend(
        blocks
            .into_iter()
            .filter(|b| matches!(b, Block::Image { .. })),
    );
    (out, spilled)
}

/// File extensions of the image types `image()` accepts.
fn image_extension(mime_type: &str) -> Option<&'static str> {
    match mime_type {
        "image/png" => Some(".png"),
        "image/jpeg" => Some(".jpg"),
        "image/gif" => Some(".gif"),
        "image/webp" => Some(".webp"),
        _ => None,
    }
}

/// Save each image to a temp file and put a text block with its path before it. The model sees
/// the image but has no other way to reach its bytes. Images shown more than once are saved once.
fn save_images(blocks: Vec<Block>) -> Vec<Block> {
    let mut labels: HashMap<String, String> = HashMap::new();
    let mut out = Vec::new();
    for block in blocks {
        let Block::Image { data, mime_type } = &block else {
            out.push(block);
            continue;
        };
        let label = labels
            .entry(data.clone())
            .or_insert_with(|| {
                let bytes = STANDARD.decode(data).unwrap_or_default();
                let kind = format!("{mime_type}, {}", format_size(bytes.len()));
                let Some(extension) = image_extension(mime_type) else {
                    return format!(
                        "[Image ({kind}) could not be saved: no file extension for {mime_type}]"
                    );
                };
                // A failed write must not discard the result of a script whose tool calls already
                // ran, so it becomes part of the label.
                let path = temp_path(extension);
                match std::fs::write(&path, &bytes) {
                    Ok(()) => format!("[Image saved to {} ({kind})]", path.display()),
                    Err(error) => format!("[Image ({kind}) could not be saved: {error}]"),
                }
            })
            .clone();
        out.push(Block::Text(label));
        out.push(block);
    }
    out
}

fn format_call_summary(calls: &[NestedCall]) -> String {
    if calls.is_empty() {
        return "No tool calls were made.".to_string();
    }
    let list: Vec<String> = calls
        .iter()
        .map(|call| format!("{} ({})", call.name, call.status))
        .collect();
    format!(
        "Tool calls made before the failure (they are not undone): {}",
        list.join(", ")
    )
}

fn format_error(error: &CodemodeError, calls: &[NestedCall]) -> String {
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
    format!("{head}\n\n{}", format_call_summary(calls))
}

fn blocks_to_content(blocks: Vec<Block>) -> Vec<Content> {
    blocks
        .into_iter()
        .map(|block| match block {
            Block::Text(text) => Content::Text(TextContent { text }),
            Block::Image { data, mime_type } => Content::Image(ImageContent { mime_type, data }),
        })
        .collect()
}

/// Reserves a VM thread slot, shared across calls and sessions.
fn acquire_worker(max: usize) -> Result<Box<dyn FnOnce() + Send>, String> {
    let taken = ACTIVE_WORKERS.fetch_add(1, Ordering::SeqCst);
    if taken >= max {
        ACTIVE_WORKERS.fetch_sub(1, Ordering::SeqCst);
        return Err(format!(
            "Codemode worker limit reached ({max} workers are still running or shutting down). Retry after they exit."
        ));
    }
    Ok(Box::new(|| {
        ACTIVE_WORKERS.fetch_sub(1, Ordering::SeqCst);
    }))
}

/// Provides the tools a script may call at execution time.
pub type ToolsProvider = Arc<dyn Fn() -> Vec<DynAgentTool> + Send + Sync>;

/// The `codemode` tool.
pub struct CodemodeAgentTool {
    provider: ToolsProvider,
    options: CodemodeToolOptions,
    description: String,
    /// `store()` values, kept across calls of this tool instance.
    store: Mutex<Map<String, Value>>,
}

impl CodemodeAgentTool {
    /// The tool over a fixed list of tools. The description lists them.
    pub fn new(tools: Vec<DynAgentTool>, options: CodemodeToolOptions) -> Self {
        Self::with_provider(Arc::new(move || tools.clone()), options)
    }

    /// The tool over tools resolved at every call, so scripts can call whatever the agent loop
    /// provides at execution time. The description lists the tools present now; rebuild the tool
    /// to refresh it.
    pub fn with_provider(provider: ToolsProvider, options: CodemodeToolOptions) -> Self {
        let description = create_codemode_description(&provider(), &options);
        Self {
            provider,
            options,
            description,
            store: Mutex::new(Map::new()),
        }
    }

    fn sandbox_tools(
        &self,
        callable: &[DynAgentTool],
        context: &ToolContext,
        calls: &Arc<Mutex<Vec<NestedCall>>>,
        caller_id: &str,
    ) -> Vec<CodemodeTool> {
        callable
            .iter()
            .map(|tool| {
                let declaration = to_codemode_declaration(
                    tool.as_ref(),
                    self.options
                        .guidelines
                        .get(tool.name())
                        .map_or(&[][..], Vec::as_slice),
                );
                let sample = render_tool_sample(&declaration, None);
                let (tool, executor, calls, context, caller_id) = (
                    tool.clone(),
                    self.options.executor.clone(),
                    calls.clone(),
                    context.clone(),
                    caller_id.to_string(),
                );
                let name = tool.name().to_string();
                CodemodeTool::new(name.clone(), move |args, call| {
                    let (tool, executor, calls, context, name, caller_id) = (
                        tool.clone(),
                        executor.clone(),
                        calls.clone(),
                        context.clone(),
                        name.clone(),
                        caller_id.clone(),
                    );
                    async move {
                        let args = args.unwrap_or(Value::Null);
                        let index = {
                            let mut calls = calls.lock().unwrap_or_else(|e| e.into_inner());
                            calls.push(NestedCall {
                                name: name.clone(),
                                args: truncate_text(&args.to_string(), ARGS_PREVIEW_CHARS),
                                status: "running",
                                duration_ms: None,
                                error: None,
                            });
                            calls.len() - 1
                        };
                        let started = Instant::now();
                        let nested = ToolContext {
                            cwd: context.cwd.clone(),
                            abort: AbortLike::from_token(call.signal.clone()),
                            session: context.session.clone(),
                        };
                        let outcome = executor.execute(&caller_id, &tool, args, nested).await;
                        let mut calls = calls.lock().unwrap_or_else(|e| e.into_inner());
                        let record = &mut calls[index];
                        record.duration_ms = Some(started.elapsed().as_secs_f64() * 1000.0);
                        match outcome {
                            Ok(output) => {
                                record.status = "ok";
                                Ok(Some(Value::String(text_of(&output))))
                            }
                            Err(error) => {
                                let text = error.to_string();
                                record.status = if call.signal.is_cancelled() {
                                    "cancelled"
                                } else {
                                    "error"
                                };
                                record.error = Some(truncate_text(
                                    if text.is_empty() { &name } else { &text },
                                    ERROR_PREVIEW_CHARS,
                                ));
                                Err(if text.is_empty() {
                                    format!("Tool \"{name}\" failed")
                                } else {
                                    text
                                })
                            }
                        }
                    }
                })
                .with_description(sample)
                .with_input_schema(tool_input_schema(&declaration))
                .with_output_schema(json!({"type": "string"}))
            })
            .collect()
    }

    /// `searchTools()` and `describeTool()`: ranked search and lookup over the script's nested
    /// tools.
    fn discovery_globals(callable: &[DynAgentTool]) -> Vec<CodemodeTool> {
        let samples: Arc<HashMap<String, String>> = Arc::new(
            callable
                .iter()
                .map(|tool| {
                    (
                        tool.name().to_string(),
                        render_tool_sample(&to_codemode_declaration(tool.as_ref(), &[]), None),
                    )
                })
                .collect(),
        );
        let candidates: Arc<Vec<SearchCandidate>> = Arc::new(
            callable
                .iter()
                .map(|tool| SearchCandidate {
                    name: tool.name().to_string(),
                    description: tool.description().to_string(),
                    parameters: tool.parameters(),
                    namespace: None,
                })
                .collect(),
        );
        let entry = {
            let samples = samples.clone();
            move |name: &str| {
                json!({
                    "name": to_codemode_identifier(name),
                    "description": samples.get(name).cloned().unwrap_or_default(),
                })
            }
        };
        let search = {
            let candidates = candidates.clone();
            let entry = entry.clone();
            CodemodeTool::sync("searchTools", move |args| {
                let args = args.unwrap_or(Value::Null);
                let Some(query) = args.get(0).and_then(Value::as_str) else {
                    return Err("searchTools() expects a query string".to_string());
                };
                let limit = match args.get(1).and_then(|o| o.get("limit")) {
                    None | Some(Value::Null) => DEFAULT_TOOL_SEARCH_LIMIT,
                    Some(limit) => limit
                        .as_f64()
                        .filter(|l| l.fract() == 0.0 && *l > 0.0)
                        .map(|l| l as usize)
                        .ok_or_else(|| {
                            "searchTools() limit must be a positive integer".to_string()
                        })?,
                };
                let documents: Vec<String> = candidates.iter().map(search_document).collect();
                let ranked = bm25_rank(query, &documents, limit);
                Ok(Some(Value::Array(
                    ranked
                        .iter()
                        .map(|(index, _)| entry(&candidates[*index].name))
                        .collect(),
                )))
            })
            .with_spread(true)
        };
        let describe = {
            let candidates = candidates.clone();
            CodemodeTool::sync("describeTool", move |args| {
                let args = args.unwrap_or(Value::Null);
                let Some(name) = args.get(0).and_then(Value::as_str) else {
                    return Err("describeTool() expects a tool name".to_string());
                };
                Ok(candidates
                    .iter()
                    .find(|c| c.name == name || to_codemode_identifier(&c.name) == name)
                    .and_then(|c| samples.get(&c.name))
                    .map(|sample| Value::String(sample.clone())))
            })
            .with_spread(true)
        };
        vec![search, describe]
    }

    async fn run(&self, args: Value, context: ToolContext) -> Result<ToolOutput, ToolError> {
        let started = Instant::now();
        let code = args
            .get("code")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::InvalidArguments("code must be a string".to_string()))?;
        let parsed = parse_codemode_source(code)
            .map_err(|error| ToolError::InvalidArguments(error.message))?;
        let callable = callable_tools(&(self.provider)());
        let calls: Arc<Mutex<Vec<NestedCall>>> = Arc::default();
        let caller_id = CALLER_ID
            .try_with(Clone::clone)
            .unwrap_or_else(|_| CODEMODE_TOOL_NAME.to_string());

        let sandbox = CodemodeSandbox::host(
            SandboxOptions {
                tools: self.sandbox_tools(&callable, &context, &calls, &caller_id),
                globals: Self::discovery_globals(&callable),
                timeout: parsed.options.timeout_ms.map(Duration::from_millis),
                memory_limit_bytes: Some(self.options.memory_limit_bytes),
            },
            HostOptions {
                acquire_worker: Some({
                    let max = self.options.max_concurrent_workers;
                    Arc::new(move || acquire_worker(max))
                }),
                on_worker_started: None,
            },
        )
        .map_err(|error| ToolError::Execution(error.to_string()))?;

        // The abort handle of the agent loop is polled; the sandbox takes an abortable signal.
        let signal = AbortSignal::new();
        let watcher = {
            let (signal, abort) = (signal.clone(), context.abort.clone());
            tokio::spawn(async move {
                while !abort.is_cancelled() {
                    tokio::time::sleep(ABORT_POLL).await;
                }
                signal.abort();
            })
        };
        let store = self.store.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let executed = sandbox
            .execute(
                &parsed.code,
                ExecuteOptions {
                    signal: Some(signal),
                    store,
                    ..ExecuteOptions::default()
                },
            )
            .await;
        watcher.abort();
        sandbox.close().await;
        let result = executed.map_err(|error| ToolError::Execution(error.to_string()))?;

        // Calls still marked running were cut off by the script ending, a timeout, or an abort.
        let nested: Vec<NestedCall> = {
            let mut calls = calls.lock().unwrap_or_else(|e| e.into_inner());
            for call in calls.iter_mut() {
                if call.status == "running" {
                    call.status = "cancelled";
                }
            }
            calls.clone()
        };
        self.finish(result, nested, parsed.options.max_output_tokens, started)
    }

    fn finish(
        &self,
        result: CodemodeResult,
        nested: Vec<NestedCall>,
        max_output_tokens: Option<u64>,
        started: Instant,
    ) -> Result<ToolOutput, ToolError> {
        let mut script_output = result.output.clone();
        match &result.outcome {
            Ok(completed) => {
                let mut store = self.store.lock().unwrap_or_else(|e| e.into_inner());
                for key in &completed.store_writes.delete {
                    store.remove(key);
                }
                for (key, value) in &completed.store_writes.set {
                    store.insert(key.clone(), value.clone());
                }
                // pi extension: a returned value is appended like text().
                if let Some(value) = &completed.value {
                    script_output.push(CodemodeOutputItem::Text {
                        text: value_text(value),
                        console: false,
                    });
                }
            }
            Err(_) => {}
        }
        let mut blocks = format_output(&script_output);
        if let Err(error) = &result.outcome {
            blocks.push(Block::Text(format!(
                "Script error:\n{}",
                format_error(error, &nested)
            )));
        }
        let (truncated, full_output_path) = truncate_output(
            join_adjacent_text(blocks),
            max_output_tokens.unwrap_or(self.options.default_max_output_tokens),
        );
        // After truncation, which joins the text blocks and moves images after them, so each path
        // stays next to its image and is never cut.
        let output = join_adjacent_text(save_images(truncated));
        let header = format!(
            "{}\nWall time {:.1} seconds\nOutput:\n",
            if result.is_ok() {
                "Script completed"
            } else {
                "Script failed"
            },
            started.elapsed().as_secs_f64()
        );
        let mut details =
            json!({"calls": nested.iter().map(NestedCall::to_json).collect::<Vec<_>>()});
        if let Some(path) = full_output_path {
            details["fullOutputPath"] = json!(path);
        }
        let mut content = vec![Content::Text(TextContent { text: header })];
        content.extend(blocks_to_content(output));
        if result.is_ok() {
            Ok(ToolOutput {
                content,
                details: Some(details),
            })
        } else {
            // Failures are error results: images of a failed script are dropped with the text
            // blocks joined into the message.
            let message = content
                .iter()
                .filter_map(|block| match block {
                    Content::Text(text) => Some(text.text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("");
            Err(ToolError::Failure {
                message,
                details: Some(details),
            })
        }
    }
}

/// The parameter schema of a nested tool as the script's declaration sees it.
fn tool_input_schema(declaration: &ToolDeclaration) -> Value {
    declaration
        .input_schema
        .clone()
        .unwrap_or(Value::Bool(true))
}

#[async_trait]
impl AgentTool for CodemodeAgentTool {
    fn name(&self) -> &str {
        CODEMODE_TOOL_NAME
    }

    fn label(&self) -> &str {
        CODEMODE_TOOL_NAME
    }

    fn description(&self) -> &str {
        &self.description
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {"code": {"type": "string", "description": "Raw JavaScript source."}},
            "required": ["code"],
        })
    }

    fn prompt_snippet(&self) -> Option<&str> {
        Some(CODEMODE_PROMPT_SNIPPET)
    }

    fn prompt_guidelines(&self) -> &[&str] {
        &CODEMODE_PROMPT_GUIDELINES
    }

    async fn execute(&self, args: Value, abort: AbortLike) -> Result<ToolOutput, ToolError> {
        self.run(args, ToolContext::from_process(abort)).await
    }

    async fn execute_with_context(
        &self,
        args: Value,
        context: ToolContext,
    ) -> Result<ToolOutput, ToolError> {
        self.run(args, context).await
    }
}

// ---------------------------------------------------------------------------
// Registration: the tool as a layer over the session's tool executor
// ---------------------------------------------------------------------------

/// How the codemode tool presents tools that are both declared and callable from scripts (the
/// `codemode.mode` setting).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CodemodeMode {
    /// Declared tools stay declared and say how scripts call them; the codemode description lists
    /// only tools that are not declared.
    #[default]
    On,
    /// The codemode description lists every callable tool, and requests leave out the
    /// declarations of tools that are only declared (scripts reach them through codemode).
    Only,
}

/// The `codemode.*` settings.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CodemodeConfig {
    /// `codemode.mode`.
    pub mode: CodemodeMode,
    /// `codemode.inlineBudget`; `None` is the default budget.
    pub inline_budget: Option<usize>,
}

impl CodemodeConfig {
    /// Read the settings for `cwd` (the project file only counts for a trusted project).
    pub fn load(cwd: &std::path::Path) -> Self {
        let settings = crate::config::load_settings(&crate::config::ConfigSources::discover(cwd));
        Self {
            mode: if settings.codemode_only() {
                CodemodeMode::Only
            } else {
                CodemodeMode::On
            },
            inline_budget: settings.codemode_inline_budget(),
        }
    }
}

/// Tools scripts can call without them being declared to the model (the `codemode` and `deferred`
/// exposures of MCP servers), and what the host needs to know about the servers behind them.
#[async_trait]
pub trait ReachableTools: Send + Sync {
    /// Every callable tool that is not declared (loaded `deferred` tools are declared and not
    /// listed here). Resolved at every call: servers connect in the background.
    fn undeclared_tools(&self) -> Vec<DynAgentTool>;

    /// The `mcp_servers` section: the servers whose tools are not declared and how to reach them.
    fn servers_section(&self) -> Option<String>;

    /// Wait for the servers the script's source can reach (upstream `reachesTools`), so scripts
    /// that run right after startup find their tools.
    async fn wait_for_script(&self, code: &str);

    /// Run the undeclared tool `call.name` when this source runs its tools itself (extension
    /// tools run in their extension host). `None` when the source does not own the tool: the
    /// host then runs the [`DynAgentTool`] this source listed.
    async fn execute_undeclared(
        &self,
        _call: &ToolCall,
        _signal: CancellationToken,
    ) -> Option<Result<ToolOutcome, AgentError>> {
        None
    }
}

/// Several sources of undeclared tools behind one [`ReachableTools`] (MCP servers, extension
/// tools). A name found in more than one source belongs to the first.
pub struct CombinedReach {
    sources: Vec<Arc<dyn ReachableTools>>,
}

impl CombinedReach {
    /// The sources, in precedence order.
    pub fn new(sources: Vec<Arc<dyn ReachableTools>>) -> Self {
        Self { sources }
    }
}

#[async_trait]
impl ReachableTools for CombinedReach {
    fn undeclared_tools(&self) -> Vec<DynAgentTool> {
        let mut seen = HashSet::new();
        self.sources
            .iter()
            .flat_map(|source| source.undeclared_tools())
            .filter(|tool| seen.insert(tool.name().to_string()))
            .collect()
    }

    fn servers_section(&self) -> Option<String> {
        self.sources
            .iter()
            .find_map(|source| source.servers_section())
    }

    async fn wait_for_script(&self, code: &str) {
        for source in &self.sources {
            source.wait_for_script(code).await;
        }
    }

    async fn execute_undeclared(
        &self,
        call: &ToolCall,
        signal: CancellationToken,
    ) -> Option<Result<ToolOutcome, AgentError>> {
        for source in &self.sources {
            if let Some(outcome) = source.execute_undeclared(call, signal.clone()).await {
                return Some(outcome);
            }
        }
        None
    }
}

/// `tool_call` / `tool_result` hooks nested calls run through, in order. The first `before` hook
/// is the permission gate.
#[derive(Clone, Default)]
pub struct NestedHooks {
    /// `before_tool_call` hooks.
    pub before: Vec<Arc<dyn BeforeToolCall>>,
    /// `after_tool_call` hooks.
    pub after: Vec<Arc<dyn AfterToolCall>>,
}

static PERMISSION_GATE: parking_lot::RwLock<Option<Arc<dyn BeforeToolCall>>> =
    parking_lot::const_rwlock(None);

/// Set the permission gate nested calls ask. The CLI sets the gate of the running mode before the
/// extensions load, so a nested call is approved (or refused) like a direct one. Without one, a
/// default gate applies, which refuses calls that need approval when nothing can ask.
pub fn set_permission_gate(gate: Arc<dyn BeforeToolCall>) {
    *PERMISSION_GATE.write() = Some(gate);
}

/// The gate [`set_permission_gate`] installed, or the default gate.
pub fn permission_gate() -> Arc<dyn BeforeToolCall> {
    PERMISSION_GATE
        .read()
        .clone()
        .unwrap_or_else(|| crate::tool_permission::PermissionGate::default().into_arc())
}

/// What a script sees of a tool the host knows only by its definition. It is never run: nested
/// calls go through [`CodemodeHost`].
struct DefinitionTool {
    definition: ToolDefinition,
}

#[async_trait]
impl AgentTool for DefinitionTool {
    fn name(&self) -> &str {
        &self.definition.name
    }

    fn label(&self) -> &str {
        &self.definition.label
    }

    fn description(&self) -> &str {
        &self.definition.description
    }

    fn parameters(&self) -> Value {
        self.definition.parameters.clone()
    }

    async fn execute(&self, _args: Value, _abort: AbortLike) -> Result<ToolOutput, ToolError> {
        Err(ToolError::Execution(format!(
            "tool \"{}\" runs through the codemode host",
            self.definition.name
        )))
    }
}

pub(crate) fn definition_tools(definitions: Vec<ToolDefinition>) -> Vec<DynAgentTool> {
    definitions
        .into_iter()
        .map(|definition| Arc::new(DefinitionTool { definition }) as DynAgentTool)
        .collect()
}

fn error_result(call: &ToolCall, message: impl Into<String>) -> ToolResult {
    ToolResult {
        tool_call_id: call.id.clone(),
        content: Box::new(Content::text(message)),
        is_error: true,
        details: None,
        added_tool_names: None,
        images: Vec::new(),
    }
}

/// Tools that are declared to the model and never callable from scripts (upstream
/// `exposure: "model-only"`): scripts must not start scripts or load tools.
fn is_model_only(name: &str) -> bool {
    name == CODEMODE_TOOL_NAME || name == crate::tool_search::TOOL_SEARCH_TOOL_NAME
}

/// Where a nested call runs.
enum Route {
    /// The session's executor: the tool is declared.
    Declared,
    /// A callable tool the executor does not declare.
    Undeclared(DynAgentTool),
}

/// Runs the nested calls of codemode scripts through the agent's tool pipeline, as the agent loop
/// runs a model-issued call: the tool must exist, arguments are prepared and validated, the
/// permission gate and `tool_call` hooks may block or patch the call, the call stops when the
/// script's call is aborted, and `tool_result` hooks may rewrite the result. Every call is
/// recorded by the [`NestedToolCallRunner`].
pub struct CodemodeHost {
    inner: Arc<dyn ToolExecutor>,
    reachable: Option<Arc<dyn ReachableTools>>,
    hooks: NestedHooks,
    runner: NestedToolCallRunner,
}

impl CodemodeHost {
    /// A host over the session's executor. `events` receives the `tool_execution_*` events of
    /// nested calls.
    pub fn new(
        inner: Arc<dyn ToolExecutor>,
        reachable: Option<Arc<dyn ReachableTools>>,
        hooks: NestedHooks,
        events: Option<NestedEventSink>,
    ) -> Self {
        Self {
            inner,
            reachable,
            hooks,
            runner: events.map_or_else(
                NestedToolCallRunner::default,
                NestedToolCallRunner::with_sink,
            ),
        }
    }

    fn undeclared(&self) -> Vec<DynAgentTool> {
        self.reachable
            .as_ref()
            .map(|reachable| reachable.undeclared_tools())
            .unwrap_or_default()
    }

    /// Declared tools scripts may call: all but the model-only ones.
    fn declared_definitions(&self) -> Vec<ToolDefinition> {
        self.inner
            .definitions()
            .into_iter()
            .filter(|definition| !is_model_only(&definition.name))
            .collect()
    }

    /// Every tool a script may call: the declared ones, then the undeclared ones.
    pub fn callable_tools(&self) -> Vec<DynAgentTool> {
        let mut definitions = self.declared_definitions();
        let declared: HashSet<String> = definitions.iter().map(|d| d.name.clone()).collect();
        definitions.extend(
            self.undeclared()
                .into_iter()
                .filter(|tool| !declared.contains(tool.name()) && !is_model_only(tool.name()))
                .map(|tool| tool.definition()),
        );
        definition_tools(definitions)
    }

    /// Run `name` by name for `ctx.executeTool()` of an extension tool: the same pipeline and
    /// bookkeeping as a codemode call (numbered `<caller_id>/<n>`, recorded, validated, gated,
    /// hooked), answered as the [`ToolResult`] itself. Tool failures are `is_error` results.
    pub async fn execute_by_name(
        &self,
        caller_id: &str,
        name: &str,
        args: Value,
        abort: AbortLike,
        cwd: PathBuf,
        session: Option<SessionEnvironment>,
    ) -> ToolResult {
        let exclusive = self.execution_mode(name) == ToolExecutionMode::Sequential;
        self.runner
            .execute(caller_id, name, args, exclusive, |call| {
                self.run_nested(call, abort, cwd, session)
            })
            .await
    }

    fn execution_mode(&self, name: &str) -> ToolExecutionMode {
        if self.inner.definitions().iter().any(|d| d.name == name) {
            self.inner.execution_mode(name)
        } else {
            ToolExecutionMode::Parallel
        }
    }

    async fn run_nested(
        &self,
        call: ToolCall,
        abort: AbortLike,
        cwd: PathBuf,
        session: Option<SessionEnvironment>,
    ) -> ToolResult {
        if abort.is_cancelled() {
            return error_result(&call, "Operation aborted");
        }
        let (signal, watcher) = crate::mcp::tools::cancel_token_for(&abort);
        let result = self.run_pipeline(&call, &signal, cwd, session).await;
        signal.cancel();
        watcher.abort();
        result
    }

    async fn run_pipeline(
        &self,
        call: &ToolCall,
        signal: &CancellationToken,
        cwd: PathBuf,
        session: Option<SessionEnvironment>,
    ) -> ToolResult {
        let aborted = || error_result(call, "Operation aborted");
        if is_model_only(&call.name) {
            return error_result(call, format!("Tool {} not found", call.name));
        }
        let declared = self
            .inner
            .definitions()
            .into_iter()
            .find(|definition| definition.name == call.name);
        let (definition, route) = match declared {
            Some(definition) => (definition, Route::Declared),
            None => match self
                .undeclared()
                .into_iter()
                .find(|tool| tool.name() == call.name)
            {
                Some(tool) => (tool.definition(), Route::Undeclared(tool)),
                None => return error_result(call, format!("Tool {} not found", call.name)),
            },
        };
        let arguments = match &route {
            Route::Declared => match self.inner.prepare_arguments(call).await {
                Ok(arguments) => arguments,
                Err(message) => return error_result(call, message),
            },
            Route::Undeclared(_) => call.arguments.clone(),
        };
        if let Err(message) = self.inner.validate_arguments(&definition, &arguments) {
            return error_result(call, message);
        }
        let mut prepared = ToolCall {
            arguments,
            ..call.clone()
        };
        for hook in &self.hooks.before {
            let decision = match hook.try_before_tool_call(&prepared).await {
                Ok(decision) => decision,
                Err(message) => return error_result(call, message),
            };
            // The hook may have waited for a long time (a permission prompt); an abort that
            // landed meanwhile wins over its decision.
            if signal.is_cancelled() {
                return aborted();
            }
            if decision.block {
                return error_result(
                    call,
                    decision
                        .reason
                        .filter(|reason| !reason.is_empty())
                        .unwrap_or_else(|| "Tool execution was blocked".to_string()),
                );
            }
            if let Some(input) = decision.input {
                prepared.arguments = input;
            }
        }
        if signal.is_cancelled() {
            return aborted();
        }
        let executed = match route {
            Route::Declared => {
                self.inner
                    .execute_with_outcome(&prepared, signal.clone())
                    .await
            }
            Route::Undeclared(tool) => {
                let owned = match &self.reachable {
                    Some(reachable) => {
                        reachable
                            .execute_undeclared(&prepared, signal.clone())
                            .await
                    }
                    None => None,
                };
                match owned {
                    Some(outcome) => outcome,
                    None => {
                        BuiltinToolExecutor::new(vec![tool])
                            .with_cwd(cwd)
                            .with_session_slot(Arc::new(parking_lot::RwLock::new(session)))
                            .execute_with_outcome(&prepared, signal.clone())
                            .await
                    }
                }
            }
        };
        let mut outcome = match executed {
            Ok(outcome) => outcome,
            Err(error) => ToolOutcome::from(error_result(&prepared, error.to_string())),
        };
        for hook in &self.hooks.after {
            if let Err(message) = hook
                .try_after_tool_call(&prepared, &mut outcome.result, &mut outcome.terminate)
                .await
            {
                outcome = ToolOutcome::from(error_result(&prepared, message));
            }
        }
        outcome.result
    }
}

#[async_trait]
impl NestedToolExecutor for CodemodeHost {
    async fn execute(
        &self,
        caller_id: &str,
        tool: &DynAgentTool,
        args: Value,
        context: ToolContext,
    ) -> Result<ToolOutput, ToolError> {
        let name = tool.name().to_string();
        let exclusive = self.execution_mode(&name) == ToolExecutionMode::Sequential;
        let abort = context.abort.clone();
        let result = self
            .runner
            .execute(caller_id, &name, args, exclusive, |call| {
                self.run_nested(call, context.abort, context.cwd, context.session)
            })
            .await;
        if result.is_error {
            let text = crate::nested_tool_calls::result_text(&result);
            return Err(if abort.is_cancelled() {
                ToolError::Aborted
            } else {
                ToolError::Execution(text)
            });
        }
        let mut content = vec![*result.content];
        content.extend(result.images.into_iter().map(Content::Image));
        Ok(ToolOutput {
            content,
            details: result.details,
        })
    }
}

/// Appends `nestedCalls` to a result's details.
fn attach_nested_calls(result: &mut ToolResult, record: Value) {
    match &mut result.details {
        Some(Value::Object(details)) => {
            details.insert("nestedCalls".to_string(), record);
        }
        details => *details = Some(json!({"nestedCalls": record})),
    }
}

/// Whether the codemode tool is active: named by `--tools` or `defaultTools`, or activated because
/// MCP servers have `codemode` tools (unless `autoEnableCodemode` is false or `--tools` /
/// `--exclude-tools` keep it out).
pub fn codemode_active(
    selection: &ToolSelection,
    needs_codemode: bool,
    auto_enable_codemode: bool,
) -> bool {
    selection.allows_builtin(CODEMODE_TOOL_NAME)
        || (needs_codemode
            && auto_enable_codemode
            && selection.allows_extension(CODEMODE_TOOL_NAME))
}

/// Everything [`wrap_executor`] needs.
pub struct CodemodeSetup {
    /// The session's executor (built-ins, extensions, MCP).
    pub inner: Arc<dyn ToolExecutor>,
    /// Tools behind MCP `codemode` / `deferred` exposure.
    pub reachable: Option<Arc<dyn ReachableTools>>,
    /// Hooks nested calls run through.
    pub hooks: NestedHooks,
    /// Receives `tool_execution_*` events of nested calls.
    pub events: Option<NestedEventSink>,
    /// `codemode.*` settings.
    pub config: CodemodeConfig,
    /// Session cwd the tool's calls run in.
    pub cwd: PathBuf,
    /// Session metadata slot of the tool's calls.
    pub session: SessionEnvironmentSlot,
    /// VM threads that may run at once; `None` is [`MAX_CONCURRENT_CODEMODE_WORKERS`].
    pub max_concurrent_workers: Option<usize>,
}

/// Layer the codemode tool over `setup.inner`. Call only for an active tool
/// ([`codemode_active`]).
pub fn wrap_executor(setup: CodemodeSetup) -> Arc<dyn ToolExecutor> {
    let host = Arc::new(CodemodeHost::new(
        setup.inner.clone(),
        setup.reachable.clone(),
        setup.hooks,
        setup.events,
    ));
    let options = CodemodeToolOptions {
        inline_budget: Some(
            setup
                .config
                .inline_budget
                .unwrap_or(DEFAULT_CODEMODE_INLINE_BUDGET),
        ),
        executor: host.clone(),
        max_concurrent_workers: setup
            .max_concurrent_workers
            .unwrap_or(MAX_CONCURRENT_CODEMODE_WORKERS),
        ..CodemodeToolOptions::default()
    };
    let provider: ToolsProvider = {
        let host = host.clone();
        Arc::new(move || host.callable_tools())
    };
    let tool = CodemodeExtension::new(options.clone()).create_tool(provider);
    Arc::new(CodemodeToolExecutor {
        inner: setup.inner,
        host,
        tool,
        options,
        config: setup.config,
        cwd: setup.cwd,
        session: setup.session,
    })
}

/// [`ToolExecutor`] that adds the `codemode` tool to an inner executor and shapes the other
/// declarations by `codemode.mode`.
pub struct CodemodeToolExecutor {
    inner: Arc<dyn ToolExecutor>,
    host: Arc<CodemodeHost>,
    tool: DynAgentTool,
    options: CodemodeToolOptions,
    config: CodemodeConfig,
    cwd: PathBuf,
    session: SessionEnvironmentSlot,
}

impl std::fmt::Debug for CodemodeToolExecutor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CodemodeToolExecutor")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

/// How a declared tool tells the model scripts can call it.
fn describe_script_call(definition: &ToolDefinition) -> String {
    format!(
        "{}\n\nCodemode: `tools.{}(args)` resolves to a string.",
        definition.description.trim(),
        to_codemode_identifier(&definition.name)
    )
}

impl CodemodeToolExecutor {
    /// The `codemode` tool's definition: the description lists the tools the mode lists, plus the
    /// servers section.
    fn codemode_definition(&self, declared: &[ToolDefinition]) -> ToolDefinition {
        let undeclared: Vec<DynAgentTool> = self
            .host
            .undeclared()
            .into_iter()
            .filter(|tool| !declared.iter().any(|d| d.name == tool.name()))
            .collect();
        let mut options = self.options.clone();
        options.deferred = undeclared
            .iter()
            .map(|tool| tool.name().to_string())
            .collect();
        let mut listed = match self.config.mode {
            CodemodeMode::On => Vec::new(),
            CodemodeMode::Only => definition_tools(declared.to_vec()),
        };
        listed.extend(undeclared);
        let mut description = create_codemode_description(&listed, &options);
        if let Some(section) = self
            .host
            .reachable
            .as_ref()
            .and_then(|r| r.servers_section())
        {
            description.push_str("\n\n");
            description.push_str(&section);
        }
        let mut definition = self.tool.definition();
        definition.description = description;
        definition
    }

    async fn run_codemode(
        &self,
        call: &ToolCall,
        signal: CancellationToken,
    ) -> Result<ToolOutcome, AgentError> {
        if let (Some(reachable), Some(code)) = (
            &self.host.reachable,
            call.arguments.get("code").and_then(Value::as_str),
        ) {
            reachable.wait_for_script(code).await;
        }
        let executor = BuiltinToolExecutor::new(vec![self.tool.clone()])
            .with_cwd(self.cwd.clone())
            .with_session_slot(self.session.clone());
        let outcome = CALLER_ID
            .scope(call.id.clone(), executor.execute_with_outcome(call, signal))
            .await;
        let record = self.host.runner.take_record(&call.id);
        let mut outcome = outcome?;
        if let Some(record) = record {
            attach_nested_calls(&mut outcome.result, record);
        }
        Ok(outcome)
    }
}

#[async_trait]
impl ToolExecutor for CodemodeToolExecutor {
    fn definitions(&self) -> Vec<ToolDefinition> {
        let mut definitions = self.inner.definitions();
        let declared = self.host.declared_definitions();
        let codemode = self.codemode_definition(&declared);
        match self.config.mode {
            CodemodeMode::On => {
                for definition in definitions.iter_mut().filter(|d| !is_model_only(&d.name)) {
                    definition.description = describe_script_call(definition);
                }
            }
            CodemodeMode::Only => definitions.retain(|d| is_model_only(&d.name)),
        }
        definitions.push(codemode);
        definitions
    }

    fn origin_of(&self, name: &str) -> Option<ToolOrigin> {
        if name == CODEMODE_TOOL_NAME {
            return Some(ToolOrigin::Extension);
        }
        self.inner.origin_of(name)
    }

    fn execution_mode(&self, tool_name: &str) -> ToolExecutionMode {
        if tool_name == CODEMODE_TOOL_NAME {
            return ToolExecutionMode::Parallel;
        }
        self.inner.execution_mode(tool_name)
    }

    async fn prepare_arguments(&self, call: &ToolCall) -> Result<Value, String> {
        if call.name == CODEMODE_TOOL_NAME {
            return Ok(call.arguments.clone());
        }
        self.inner.prepare_arguments(call).await
    }

    fn validate_arguments(
        &self,
        definition: &ToolDefinition,
        arguments: &Value,
    ) -> Result<(), String> {
        self.inner.validate_arguments(definition, arguments)
    }

    async fn execute(
        &self,
        call: &ToolCall,
        signal: CancellationToken,
    ) -> Result<ToolResult, AgentError> {
        self.execute_with_outcome(call, signal)
            .await
            .map(|outcome| outcome.result)
    }

    async fn execute_with_outcome(
        &self,
        call: &ToolCall,
        signal: CancellationToken,
    ) -> Result<ToolOutcome, AgentError> {
        if call.name == CODEMODE_TOOL_NAME {
            return self.run_codemode(call, signal).await;
        }
        self.inner.execute_with_outcome(call, signal).await
    }
}

/// The codemode extension: the tool, registered inactive like upstream (`defaultActive: false`).
/// Activate it with `--tools`, the `defaultTools` setting, or when MCP tools are only reachable
/// from scripts (exposure `codemode`).
pub struct CodemodeExtension {
    options: CodemodeToolOptions,
}

impl CodemodeExtension {
    /// The extension with `options`.
    pub fn new(options: CodemodeToolOptions) -> Self {
        Self { options }
    }

    /// Whether the tool is active unless something activates it.
    pub const DEFAULT_ACTIVE: bool = false;

    /// The tool, resolving callable tools through `provider` at every call.
    pub fn create_tool(&self, provider: ToolsProvider) -> DynAgentTool {
        Arc::new(CodemodeAgentTool::with_provider(
            provider,
            self.options.clone(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::ToolOutput;

    struct Upper;

    #[async_trait]
    impl AgentTool for Upper {
        fn name(&self) -> &str {
            "upper-case"
        }
        fn label(&self) -> &str {
            "upper"
        }
        fn description(&self) -> &str {
            "Upper-cases text."
        }
        fn parameters(&self) -> Value {
            json!({"type": "object", "properties": {"text": {"type": "string"}}, "required": ["text"]})
        }
        async fn execute(&self, args: Value, _abort: AbortLike) -> Result<ToolOutput, ToolError> {
            match args.get("text").and_then(Value::as_str) {
                Some(text) => Ok(ToolOutput::text(text.to_uppercase())),
                None => Err(ToolError::InvalidArguments("text must be a string".into())),
            }
        }
    }

    fn tool(mut options: CodemodeToolOptions) -> CodemodeAgentTool {
        // The tests run in parallel and share the process-wide worker count.
        options.max_concurrent_workers = 64;
        CodemodeAgentTool::new(vec![Arc::new(Upper) as DynAgentTool], options)
    }

    fn text(output: &ToolOutput) -> String {
        text_of(output)
    }

    #[test]
    fn description_lists_callable_tools_and_skips_deferred_ones() {
        let tools: Vec<DynAgentTool> = vec![Arc::new(Upper)];
        let description = create_codemode_description(&tools, &CodemodeToolOptions::default());
        assert!(
            description.contains("### `upper_case` (`upper-case`)"),
            "{description}"
        );
        assert!(description.contains("upper_case(args: { text: string; }): Promise<string>;"));
        let mut options = CodemodeToolOptions::default();
        options.deferred.insert("upper-case".into());
        let description = create_codemode_description(&tools, &options);
        assert!(!description.contains("Nested tools:"));
        let mut options = CodemodeToolOptions::default();
        options.inline_budget = Some(1);
        assert!(!create_codemode_description(&tools, &options).contains("upper_case"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn runs_a_script_that_calls_a_nested_tool() {
        let codemode = tool(CodemodeToolOptions::default());
        let output = codemode
            .execute(
                json!({"code": "const r = await tools.upper_case({ text: 'hi' });\ntext(r);\nconsole.log('done');\nreturn { n: 1 };"}),
                AbortLike::none(),
            )
            .await
            .expect("script completes");
        let body = text(&output);
        assert!(body.starts_with("Script completed\nWall time "), "{body}");
        assert!(body.contains("==> text 1/2 <==\nHI"), "{body}");
        assert!(body.contains("==> text 2/2 <==\n{\"n\":1}"), "{body}");
        assert!(
            body.contains("<console_output>\ndone\n</console_output>"),
            "{body}"
        );
        let calls = &output.details.as_ref().unwrap()["calls"];
        assert_eq!(calls[0]["name"], "upper-case");
        assert_eq!(calls[0]["status"], "ok");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn nested_failures_reject_and_script_failures_keep_partial_output() {
        let codemode = tool(CodemodeToolOptions::default());
        let output = codemode
            .execute(
                json!({"code": "try { await tools.upper_case({}); } catch (e) { text(e.message); }\ntext('partial');\nthrow new Error('boom');"}),
                AbortLike::none(),
            )
            .await;
        let Err(ToolError::Failure { message, details }) = output else {
            panic!("expected a failure result");
        };
        assert!(message.starts_with("Script failed\n"), "{message}");
        assert!(
            message.contains("invalid arguments: text must be a string"),
            "{message}"
        );
        assert!(message.contains("partial"), "{message}");
        assert!(message.contains("Script error:\nError: boom"), "{message}");
        assert!(message.contains("upper-case (error)"), "{message}");
        assert_eq!(details.unwrap()["calls"][0]["status"], "error");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn options_line_sets_the_deadline_and_the_output_budget() {
        let codemode = tool(CodemodeToolOptions::default());
        let timed_out = codemode
            .execute(
                json!({"code": "// @options: {\"timeout_ms\": 200}\nwhile (true) {}"}),
                AbortLike::none(),
            )
            .await;
        let Err(ToolError::Failure { message, .. }) = timed_out else {
            panic!("expected a timeout");
        };
        assert!(
            message.contains("Script timed out: Execution timed out after 200 ms"),
            "{message}"
        );

        let truncated = codemode
            .execute(
                json!({"code": "// @options: {\"max_output_tokens\": 10}\ntext('x'.repeat(1000))"}),
                AbortLike::none(),
            )
            .await
            .unwrap();
        let body = text(&truncated);
        assert!(body.contains("Warning: truncated output"), "{body}");
        let path = truncated.details.as_ref().unwrap()["fullOutputPath"]
            .as_str()
            .unwrap()
            .to_string();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "x".repeat(1000));
        std::fs::remove_file(path).unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn store_values_persist_across_calls_and_discovery_globals_work() {
        let codemode = tool(CodemodeToolOptions::default());
        codemode
            .execute(json!({"code": "store('n', 41)"}), AbortLike::none())
            .await
            .unwrap();
        let output = codemode
            .execute(
                json!({"code": "const found = await searchTools('upper case text');\nreturn [load('n') + 1, found.map((t) => t.name), (await describeTool('upper-case')).includes('upper_case')]"}),
                AbortLike::none(),
            )
            .await
            .unwrap();
        assert!(
            text(&output).contains("[42,[\"upper_case\"],true]"),
            "{}",
            text(&output)
        );
    }

    #[tokio::test]
    async fn rejects_invalid_input() {
        let codemode = tool(CodemodeToolOptions::default());
        for args in [
            json!({}),
            json!({"code": "  "}),
            json!({"code": "text(1)\n// @options: {}"}),
        ] {
            let error = codemode.execute(args, AbortLike::none()).await.unwrap_err();
            assert!(matches!(error, ToolError::InvalidArguments(_)), "{error:?}");
        }
    }

    #[test]
    fn output_layout_matches_upstream() {
        let blocks = format_output(&[
            CodemodeOutputItem::Text {
                text: "a".into(),
                console: false,
            },
            CodemodeOutputItem::Text {
                text: "log".into(),
                console: true,
            },
            CodemodeOutputItem::Text {
                text: "b".into(),
                console: false,
            },
        ]);
        let joined = join_adjacent_text(blocks);
        assert_eq!(
            joined,
            vec![Block::Text(
                "==> text 1/2 <==\na\n==> text 2/2 <==\nb\n<console_output>\nlog\n</console_output>".into()
            )]
        );
    }

    // --- registration: host, pipeline, layer ---

    use crate::tool_executor::BuiltinToolExecutor;
    use pi_agent_core::BeforeToolCallDecision;

    /// A tool that is callable from scripts without being declared (MCP `codemode` exposure).
    struct Secret;

    #[async_trait]
    impl AgentTool for Secret {
        fn name(&self) -> &str {
            "mcp__docs__secret"
        }
        fn label(&self) -> &str {
            "secret"
        }
        fn description(&self) -> &str {
            "Returns a secret."
        }
        fn parameters(&self) -> Value {
            json!({"type": "object", "properties": {}})
        }
        async fn execute(&self, _args: Value, _abort: AbortLike) -> Result<ToolOutput, ToolError> {
            Ok(ToolOutput::text("s3cret"))
        }
    }

    struct Reachable;

    #[async_trait]
    impl ReachableTools for Reachable {
        fn undeclared_tools(&self) -> Vec<DynAgentTool> {
            vec![Arc::new(Secret)]
        }
        fn servers_section(&self) -> Option<String> {
            Some("MCP servers whose tools are not declared to you.".to_string())
        }
        async fn wait_for_script(&self, _code: &str) {}
    }

    /// Blocks `upper-case` calls whose text is `no`, like a permission gate.
    struct Blocker;

    #[async_trait]
    impl BeforeToolCall for Blocker {
        async fn before_tool_call(&self, call: &ToolCall) -> BeforeToolCallDecision {
            if call.arguments.get("text").and_then(Value::as_str) == Some("no") {
                BeforeToolCallDecision::block("not approved")
            } else {
                BeforeToolCallDecision::allow()
            }
        }
    }

    fn layered(
        mode: CodemodeMode,
        reachable: Option<Arc<dyn ReachableTools>>,
        hooks: NestedHooks,
    ) -> Arc<dyn ToolExecutor> {
        wrap_executor(CodemodeSetup {
            inner: Arc::new(BuiltinToolExecutor::new(vec![
                Arc::new(Upper) as DynAgentTool
            ])),
            reachable,
            hooks,
            events: None,
            config: CodemodeConfig {
                mode,
                inline_budget: None,
            },
            cwd: std::env::temp_dir(),
            session: SessionEnvironmentSlot::default(),
            max_concurrent_workers: Some(64),
        })
    }

    fn codemode_call(id: &str, code: &str) -> ToolCall {
        ToolCall {
            id: id.to_string(),
            name: CODEMODE_TOOL_NAME.to_string(),
            arguments: json!({ "code": code }),
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn nested_calls_run_through_hooks_and_are_recorded_under_the_caller() {
        let executor = layered(
            CodemodeMode::On,
            None,
            NestedHooks {
                before: vec![Arc::new(Blocker)],
                after: Vec::new(),
            },
        );
        let call = codemode_call(
            "call-1",
            "try { await tools.upper_case({ text: 'no' }); } catch (e) { text('blocked: ' + e.message); }\ntext(await tools.upper_case({ text: 'ok' }));",
        );
        let outcome = executor
            .execute_with_outcome(&call, CancellationToken::new())
            .await
            .expect("executed");
        assert!(!outcome.result.is_error, "{:?}", outcome.result);
        let body = crate::nested_tool_calls::result_text(&outcome.result);
        assert!(body.contains("blocked: not approved"), "{body}");
        assert!(body.contains("OK"), "{body}");
        let record = &outcome.result.details.as_ref().unwrap()["nestedCalls"];
        assert_eq!(record["calls"][0]["id"], "call-1/1");
        assert_eq!(record["calls"][0]["status"], "error");
        assert_eq!(record["calls"][0]["error"], "not approved");
        assert_eq!(record["calls"][1]["id"], "call-1/2");
        assert_eq!(record["calls"][1]["status"], "ok");
        assert_eq!(record["complete"], true);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn undeclared_tools_are_callable_but_not_declared() {
        let executor = layered(
            CodemodeMode::On,
            Some(Arc::new(Reachable)),
            NestedHooks::default(),
        );
        let definitions = executor.definitions();
        assert!(definitions.iter().all(|d| d.name != "mcp__docs__secret"));
        let codemode = definitions
            .iter()
            .find(|d| d.name == CODEMODE_TOOL_NAME)
            .unwrap();
        assert!(
            !codemode.description.contains("mcp__docs__secret"),
            "{}",
            codemode.description
        );
        assert!(codemode
            .description
            .contains("MCP servers whose tools are not declared"));
        let call = codemode_call("c", "return await tools.mcp__docs__secret({});");
        let outcome = executor
            .execute_with_outcome(&call, CancellationToken::new())
            .await
            .unwrap();
        let body = crate::nested_tool_calls::result_text(&outcome.result);
        assert!(body.contains("s3cret"), "{body}");
        // Scripts find undeclared tools with searchTools().
        let call = codemode_call(
            "c2",
            "return (await searchTools('secret')).map((t) => t.name);",
        );
        let outcome = executor
            .execute_with_outcome(&call, CancellationToken::new())
            .await
            .unwrap();
        let body = crate::nested_tool_calls::result_text(&outcome.result);
        assert!(body.contains("mcp__docs__secret"), "{body}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn mode_shapes_the_declarations() {
        let on = layered(CodemodeMode::On, None, NestedHooks::default()).definitions();
        let upper = on
            .iter()
            .find(|d| d.name == "upper-case")
            .expect("still declared");
        assert!(
            upper
                .description
                .contains("Codemode: `tools.upper_case(args)`"),
            "{}",
            upper.description
        );
        let codemode = on.iter().find(|d| d.name == CODEMODE_TOOL_NAME).unwrap();
        assert!(!codemode.description.contains("Nested tools:"));

        let only = layered(CodemodeMode::Only, None, NestedHooks::default()).definitions();
        assert!(only.iter().all(|d| d.name != "upper-case"));
        let codemode = only.iter().find(|d| d.name == CODEMODE_TOOL_NAME).unwrap();
        assert!(
            codemode
                .description
                .contains("### `upper_case` (`upper-case`)"),
            "{}",
            codemode.description
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn aborted_calls_do_not_run_and_scripts_cannot_start_scripts() {
        let host = CodemodeHost::new(
            Arc::new(BuiltinToolExecutor::new(vec![
                Arc::new(Upper) as DynAgentTool
            ])),
            None,
            NestedHooks::default(),
            None,
        );
        let tool: DynAgentTool = Arc::new(Upper);
        let context = ToolContext::new(std::env::temp_dir(), AbortLike::cancelled());
        let error = host
            .execute("c", &tool, json!({"text": "x"}), context)
            .await
            .unwrap_err();
        assert!(matches!(error, ToolError::Aborted), "{error:?}");

        let executor = layered(CodemodeMode::On, None, NestedHooks::default());
        let call = codemode_call("c", "text(Object.keys(tools).join(','));");
        let outcome = executor
            .execute_with_outcome(&call, CancellationToken::new())
            .await
            .unwrap();
        let body = crate::nested_tool_calls::result_text(&outcome.result);
        assert!(
            body.contains("upper_case") && !body.contains("codemode"),
            "{body}"
        );
    }

    #[test]
    fn activation_follows_selection_and_mcp_needs() {
        let default = ToolSelection::default();
        assert!(!codemode_active(&default, false, true));
        assert!(codemode_active(&default, true, true));
        assert!(!codemode_active(&default, true, false));
        let named = ToolSelection::from_lists(Some("+codemode"), None, false, false);
        assert!(codemode_active(&named, false, true));
        let excluded = ToolSelection::from_lists(None, Some("codemode"), false, false);
        assert!(!codemode_active(&excluded, true, true));
    }
}
