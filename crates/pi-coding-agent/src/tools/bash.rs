//! `BashTool` — run a shell command for the model, plus the user `!cmd` /
//! RPC `bash` executor.
//!
//! Port of `createShellToolDefinition` (`core/tools/bash.ts`) and
//! `executeBashWithOperations` (`core/bash-executor.ts`). Process handling
//! (shell resolution, environment, process groups, the merged output pipe)
//! lives in [`super::shell`]; this module owns the two result contracts:
//!
//! * **tool**: output goes through an [`OutputAccumulator`] (bounded memory,
//!   full output spilled to `$TMPDIR/pi-bash-<16 hex>.log` once it exceeds
//!   2000 lines / 50KB), the tail is returned with upstream's `[Showing …]`
//!   notice, `(no output)` stands in for an empty result, a non-zero exit is
//!   an error result that keeps `details`, and a timeout / abort keeps the
//!   partial output with `Command timed out after N seconds` /
//!   `Command aborted`. There is no default timeout.
//! * **user / RPC**: the same process handling, but output is stripped of
//!   ANSI escapes, binary garbage and `\r`, and the raw result is reported
//!   instead of an error.

#![cfg(not(target_arch = "wasm32"))]

use std::path::{Path, PathBuf};
use std::time::Duration;

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::json;

use super::output_accumulator::{
    OutputAccumulator, OutputAccumulatorOptions, SnapshotOptions, Utf8StreamDecoder,
};
use super::settings::ToolSettings;
use super::shell::{
    get_shell_config, run_shell, sanitize_binary_output, shell_env, SessionVariables, ShellConfig,
    ShellExit, ShellSpawn,
};
use super::truncate::{format_size, TruncatedBy, TruncationResult, DEFAULT_MAX_BYTES};
use super::{AbortLike, AgentTool, ToolContext, ToolError, ToolOutput};

/// `bash` tool — execute a shell command.
#[derive(Debug, Default)]
pub struct BashTool;

/// Largest timeout Node's `setTimeout` accepts, in milliseconds.
const MAX_TIMEOUT_MS: f64 = 2_147_483_647.0;

#[derive(Debug, Deserialize)]
struct ShellArgs {
    command: String,
    #[serde(default)]
    timeout: Option<f64>,
}

/// Upstream `resolveTimeoutMs`: no timeout unless one is given, and a given
/// one must be a positive, finite number of seconds within Node's range.
fn resolve_timeout(timeout: Option<f64>) -> Result<Option<Duration>, String> {
    let Some(timeout) = timeout else {
        return Ok(None);
    };
    if !timeout.is_finite() || timeout <= 0.0 {
        return Err("Invalid timeout: must be a finite number of seconds".to_string());
    }
    let timeout_ms = timeout * 1000.0;
    if timeout_ms > MAX_TIMEOUT_MS {
        return Err(format!(
            "Invalid timeout: maximum is {} seconds",
            format_js_number(MAX_TIMEOUT_MS / 1000.0)
        ));
    }
    Ok(Some(Duration::from_secs_f64(timeout)))
}

/// Render a number the way JavaScript's `String(n)` does for the values we
/// print (integers without a fraction, otherwise the shortest decimal).
fn format_js_number(value: f64) -> String {
    if value.fract() == 0.0 && value.abs() < 1e15 {
        format!("{}", value as i64)
    } else {
        format!("{value}")
    }
}

/// `${text}\n\n${status}`, or just the status when there is no text
/// (upstream `appendStatus`).
fn append_status(text: &str, status: &str) -> String {
    if text.is_empty() {
        status.to_string()
    } else {
        format!("{text}\n\n{status}")
    }
}

/// Everything that differs between the `bash` and `powershell` tools.
pub(super) struct ShellToolSpec {
    /// Name used in the missing-cwd error.
    pub shell_name: &'static str,
    /// Temp file prefix for the full output.
    pub temp_file_prefix: &'static str,
    /// Whether `shellCommandPrefix` applies (bash only upstream).
    pub uses_command_prefix: bool,
    /// Resolve the shell from settings.
    pub resolve_shell: fn(&ToolSettings) -> Result<ShellConfig, String>,
    /// Text prepended to every command (PowerShell's UTF-8 output setup).
    pub command_preamble: &'static str,
}

/// The `bash` tool's spec.
static BASH_SPEC: ShellToolSpec = ShellToolSpec {
    shell_name: "bash",
    temp_file_prefix: "pi-bash",
    uses_command_prefix: true,
    resolve_shell: resolve_bash_shell,
    command_preamble: "",
};

fn resolve_bash_shell(settings: &ToolSettings) -> Result<ShellConfig, String> {
    get_shell_config(settings.shell_path.as_deref())
}

/// The model-facing description shared by the shell tools.
pub(super) fn shell_tool_description(shell_name: &str) -> String {
    format!(
        "Execute a {shell_name} command in the current working directory. Returns stdout and stderr. \
         Output is truncated to last 2000 lines or 50KB (whichever is hit first). If truncated, full \
         output is saved to a temp file. Optionally provide a timeout in seconds."
    )
}

/// The JSON Schema shared by the shell tools.
pub(super) fn shell_tool_parameters() -> serde_json::Value {
    json!({
        "type": "object",
        "required": ["command"],
        "properties": {
            "command": {
                "type": "string",
                "description": "Shell command to execute"
            },
            "timeout": {
                "type": "number",
                "description": "Timeout in seconds (optional, no default timeout)"
            }
        }
    })
}

#[async_trait]
impl AgentTool for BashTool {
    fn name(&self) -> &str {
        "bash"
    }

    fn label(&self) -> &str {
        "bash"
    }

    fn description(&self) -> &str {
        static DESCRIPTION: std::sync::OnceLock<String> = std::sync::OnceLock::new();
        DESCRIPTION.get_or_init(|| shell_tool_description("bash"))
    }

    fn parameters(&self) -> serde_json::Value {
        shell_tool_parameters()
    }

    fn prompt_snippet(&self) -> Option<&str> {
        Some("Execute bash commands (ls, grep, find, etc.)")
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
        run_shell_tool(&BASH_SPEC, args, ctx).await
    }
}

/// Run one shell tool call (upstream `createShellToolDefinition.execute`).
pub(super) async fn run_shell_tool(
    spec: &'static ShellToolSpec,
    args: serde_json::Value,
    ctx: ToolContext,
) -> Result<ToolOutput, ToolError> {
    if ctx.abort.is_cancelled() {
        return Err(ToolError::Aborted);
    }
    let parsed: ShellArgs =
        serde_json::from_value(args).map_err(|e| ToolError::InvalidArguments(e.to_string()))?;
    let timeout = resolve_timeout(parsed.timeout).map_err(ToolError::Execution)?;

    let settings = ToolSettings::load(&ctx.cwd);
    let mut command = parsed.command;
    if spec.uses_command_prefix {
        if let Some(prefix) = &settings.shell_command_prefix {
            command = format!("{prefix}\n{command}");
        }
    }
    if !spec.command_preamble.is_empty() {
        command = format!("{}{command}", spec.command_preamble);
    }
    let shell = (spec.resolve_shell)(&settings).map_err(ToolError::Execution)?;
    let env = shell_env(SessionVariables::Session(ctx.session.as_ref()));
    let cwd = ctx.cwd.clone();
    let abort = ctx.abort.clone();

    let (mut output, result) = tokio::task::spawn_blocking(move || {
        let mut output = OutputAccumulator::new(OutputAccumulatorOptions {
            temp_file_prefix: spec.temp_file_prefix,
            ..OutputAccumulatorOptions::default()
        });
        let result = run_shell(
            ShellSpawn {
                config: &shell,
                command: &command,
                cwd: &cwd,
                env,
                shell_name: spec.shell_name,
            },
            &abort,
            timeout,
            &mut |chunk| output.append(chunk),
        );
        (output, result)
    })
    .await
    .map_err(|e| ToolError::Execution(format!("shell join error: {e}")))?;

    output.finish();
    let snapshot = output.snapshot(Some(SnapshotOptions {
        persist_if_truncated: true,
    }));
    let _ = output.close_temp_file();
    let last_line_bytes = output.get_last_line_bytes();
    let render = |empty_text: &str| {
        format_tool_output(
            &snapshot.content,
            &snapshot.truncation,
            snapshot.full_output_path.as_deref(),
            last_line_bytes,
            empty_text,
        )
    };

    match result.map_err(ToolError::Execution)? {
        ShellExit::Aborted => Err(ToolError::Failure {
            message: append_status(&render("").0, "Command aborted"),
            details: None,
        }),
        ShellExit::TimedOut => {
            let seconds = parsed.timeout.map(format_js_number).unwrap_or_default();
            Err(ToolError::Failure {
                message: append_status(
                    &render("").0,
                    &format!("Command timed out after {seconds} seconds"),
                ),
                details: None,
            })
        }
        ShellExit::Code(code) => {
            let (text, details) = render("(no output)");
            if code != 0 {
                return Err(ToolError::Failure {
                    message: append_status(&text, &format!("Command exited with code {code}")),
                    details,
                });
            }
            let mut out = ToolOutput::text(text);
            out.details = details;
            Ok(out)
        }
    }
}

/// Upstream `formatOutput`: the snapshot text (or `empty_text`) plus the
/// `[Showing …]` notice and `{ truncation, fullOutputPath }` details when
/// the output was truncated.
fn format_tool_output(
    content: &str,
    truncation: &TruncationResult,
    full_output_path: Option<&Path>,
    last_line_bytes: usize,
    empty_text: &str,
) -> (String, Option<serde_json::Value>) {
    let mut text = if content.is_empty() {
        empty_text.to_string()
    } else {
        content.to_string()
    };
    if !truncation.truncated {
        return (text, None);
    }
    let path = full_output_path
        .map(|path| path.display().to_string())
        .unwrap_or_else(|| "undefined".to_string());
    let start_line = (truncation.total_lines + 1).saturating_sub(truncation.output_lines);
    let end_line = truncation.total_lines;
    if truncation.last_line_partial {
        text.push_str(&format!(
            "\n\n[Showing last {} of line {} (line is {}). Full output: {}]",
            format_size(truncation.output_bytes),
            end_line,
            format_size(last_line_bytes),
            path
        ));
    } else if truncation.truncated_by == Some(TruncatedBy::Lines) {
        text.push_str(&format!(
            "\n\n[Showing lines {start_line}-{end_line} of {}. Full output: {path}]",
            truncation.total_lines
        ));
    } else {
        text.push_str(&format!(
            "\n\n[Showing lines {start_line}-{end_line} of {} ({} limit). Full output: {path}]",
            truncation.total_lines,
            format_size(DEFAULT_MAX_BYTES)
        ));
    }
    let mut details = json!({ "truncation": truncation });
    if let Some(full) = full_output_path {
        details["fullOutputPath"] = json!(full.display().to_string());
    }
    (text, Some(details))
}

/// One user / RPC `bash` run (upstream `BashResult`, `bash-executor.ts`).
#[derive(Debug, Clone)]
pub struct BashExecution {
    /// Sanitized combined output, tail-truncated when it exceeded the limit.
    pub output: String,
    /// Process exit code (`128 + n` for a signal), or `None` when the run
    /// was cancelled.
    pub exit_code: Option<i32>,
    /// True when the run was cancelled via the abort handle.
    pub cancelled: bool,
    /// True when `output` is truncated; the full text is then in
    /// `full_output_path`.
    pub truncated: bool,
    /// File holding the full sanitized output, when it was spilled.
    pub full_output_path: Option<PathBuf>,
    /// Truncation metadata, when `output` was truncated.
    pub truncation: Option<TruncationResult>,
}

/// Run a user `!cmd` / RPC `bash` command (upstream `AgentSession.executeBash`
/// + `executeBashWithOperations`): settings prefix and shell, the inherited
/// environment, no timeout, and output stripped of ANSI escapes, binary
/// garbage and `\r` before it is accumulated.
///
/// `cwd` defaults to the process working directory. `abort` is polled while
/// the child runs; an aborted run still returns the output so far.
pub async fn execute_bash_command(
    command: &str,
    cwd: Option<&str>,
    abort: AbortLike,
) -> Result<BashExecution, ToolError> {
    execute_bash_command_streaming(command, cwd, abort, None).await
}

/// Callback receiving each sanitized output chunk of a running bash command.
pub type BashChunkCallback = Box<dyn FnMut(&str) + Send>;

/// [`execute_bash_command`] that also hands every sanitized output chunk to
/// `on_chunk` as it is produced (upstream `onChunk`, the source of
/// `bash_execution_update`). The callback runs on the blocking thread that
/// reads the child's output.
pub async fn execute_bash_command_streaming(
    command: &str,
    cwd: Option<&str>,
    abort: AbortLike,
    mut on_chunk: Option<BashChunkCallback>,
) -> Result<BashExecution, ToolError> {
    let cwd = cwd
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    let settings = ToolSettings::load(&cwd);
    let command = match &settings.shell_command_prefix {
        Some(prefix) => format!("{prefix}\n{command}"),
        None => command.to_string(),
    };
    let shell = get_shell_config(settings.shell_path.as_deref()).map_err(ToolError::Execution)?;
    let env = shell_env(SessionVariables::Inherit);

    let abort_for_run = abort.clone();
    let (mut output, result) = tokio::task::spawn_blocking(move || {
        let mut output = OutputAccumulator::new(OutputAccumulatorOptions {
            temp_file_prefix: "pi-bash",
            ..OutputAccumulatorOptions::default()
        });
        let mut sanitizer = OutputSanitizer::default();
        let result = run_shell(
            ShellSpawn {
                config: &shell,
                command: &command,
                cwd: &cwd,
                env,
                shell_name: "bash",
            },
            &abort_for_run,
            None,
            &mut |chunk| {
                let text = sanitizer.push(chunk);
                if !text.is_empty() {
                    output.append(text.as_bytes());
                    if let Some(on_chunk) = on_chunk.as_mut() {
                        on_chunk(&text);
                    }
                }
            },
        );
        let rest = sanitizer.finish();
        if !rest.is_empty() {
            output.append(rest.as_bytes());
            if let Some(on_chunk) = on_chunk.as_mut() {
                on_chunk(&rest);
            }
        }
        (output, result)
    })
    .await
    .map_err(|e| ToolError::Execution(format!("shell join error: {e}")))?;

    let exit = result.map_err(ToolError::Execution)?;
    output.finish();
    let snapshot = output.snapshot(Some(SnapshotOptions {
        persist_if_truncated: true,
    }));
    let _ = output.close_temp_file();
    let cancelled = exit == ShellExit::Aborted || abort.is_cancelled();
    let truncated = snapshot.truncation.truncated;
    Ok(BashExecution {
        output: snapshot.content,
        exit_code: match exit {
            ShellExit::Code(code) if !cancelled => Some(code),
            _ => None,
        },
        cancelled,
        truncated,
        full_output_path: snapshot.full_output_path,
        truncation: truncated.then_some(snapshot.truncation),
    })
}

/// Streaming version of upstream's `sanitizeBinaryOutput(stripAnsi(text))
/// .replace(/\r/g, "")`: an escape sequence split across two chunks is held
/// back until it is complete, so it is stripped rather than leaking half of
/// it into the output.
#[derive(Debug, Default)]
struct OutputSanitizer {
    decoder: Utf8StreamDecoder,
    pending_ansi: String,
}

impl OutputSanitizer {
    fn push(&mut self, chunk: &[u8]) -> String {
        let mut text = std::mem::take(&mut self.pending_ansi);
        text.push_str(&self.decoder.decode(chunk));
        let split = incomplete_ansi_suffix_start(&text);
        self.pending_ansi = text.split_off(split);
        sanitize(&text)
    }

    fn finish(&mut self) -> String {
        let mut text = std::mem::take(&mut self.pending_ansi);
        text.push_str(&self.decoder.finish());
        sanitize(&text)
    }
}

fn sanitize(text: &str) -> String {
    sanitize_binary_output(&pi_tui::hyperlink::strip_ansi(text)).replace('\r', "")
}

/// Longest unfinished escape sequence held back between chunks (upstream
/// `MAX_PENDING_ANSI_LENGTH`).
const MAX_PENDING_ANSI_BYTES: usize = 256;

/// Where a trailing unfinished escape sequence starts (upstream
/// `splitIncompleteAnsiSuffix`), or `text.len()` when the text ends cleanly:
/// a lone ESC, a CSI without its final byte, or an OSC without BEL / ST.
fn incomplete_ansi_suffix_start(text: &str) -> usize {
    let window_start = text.len().saturating_sub(MAX_PENDING_ANSI_BYTES);
    let Some((index, _)) = text
        .char_indices()
        .rev()
        .take_while(|(index, _)| *index >= window_start)
        .find(|(_, c)| *c == '\u{1b}' || *c == '\u{9b}')
    else {
        return text.len();
    };
    let tail = &text[index..];
    let mut chars = tail.chars();
    let introducer = chars.next();
    let incomplete = match (introducer, chars.next()) {
        (Some('\u{9b}'), _) | (Some('\u{1b}'), Some('[')) => {
            let body = if introducer == Some('\u{9b}') {
                &tail['\u{9b}'.len_utf8()..]
            } else {
                &tail[2..]
            };
            !body.chars().any(|c| ('\u{40}'..='\u{7e}').contains(&c))
        }
        (Some('\u{1b}'), Some(']')) => !tail.contains(['\u{07}', '\u{9c}']),
        (Some('\u{1b}'), None) => true,
        _ => false,
    };
    if incomplete {
        index
    } else {
        text.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn abort_kills_a_running_command_and_keeps_partial_output() {
        let flag = Arc::new(AtomicBool::new(false));
        let abort = AbortLike::from_flag(flag.clone());
        let handle = tokio::spawn(async move {
            BashTool
                .execute(
                    serde_json::json!({"command": "echo started; sleep 30"}),
                    abort,
                )
                .await
        });

        tokio::time::sleep(Duration::from_millis(300)).await;
        flag.store(true, Ordering::SeqCst);

        let result = tokio::time::timeout(Duration::from_secs(5), handle)
            .await
            .expect("cancellation must not hang")
            .expect("task join");
        match result {
            Err(ToolError::Failure { message, .. }) => {
                assert!(message.ends_with("Command aborted"), "{message}");
            }
            other => panic!("expected an aborted failure, got {other:?}"),
        }
    }

    #[test]
    fn timeout_validation_matches_upstream() {
        assert_eq!(resolve_timeout(None), Ok(None));
        assert!(resolve_timeout(Some(0.0)).is_err());
        assert!(resolve_timeout(Some(f64::NAN)).is_err());
        assert_eq!(
            resolve_timeout(Some(3_000_000.0)).unwrap_err(),
            "Invalid timeout: maximum is 2147483.647 seconds"
        );
    }

    #[test]
    fn incomplete_escape_sequences_are_held_back() {
        assert_eq!(incomplete_ansi_suffix_start("abc\u{1b}[3"), 3);
        assert_eq!(incomplete_ansi_suffix_start("abc\u{1b}[31m"), 8);
        assert_eq!(incomplete_ansi_suffix_start("abc\u{1b}"), 3);
        assert_eq!(incomplete_ansi_suffix_start("plain"), 5);
    }

    #[test]
    fn sanitizer_strips_ansi_split_across_chunks() {
        let mut sanitizer = OutputSanitizer::default();
        let mut out = sanitizer.push(b"red \x1b[3");
        out.push_str(&sanitizer.push(b"1mtext\r\n"));
        out.push_str(&sanitizer.finish());
        assert_eq!(out, "red text\n");
    }
}
