//! The `bash` and `powershell` tools. Port of `tools/bash.ts`.

use std::collections::HashMap;
use std::sync::Arc;

use futures::future::BoxFuture;
use parking_lot::Mutex;
use pi_chord::context::{AbortError, Context};
use serde_json::{json, Map, Value};

use super::env::require_env;
use super::{js_number, ToolHost};
use crate::env::{
    ExecutionError, ExecutionErrorCode, OutputCallback, ShellCommand, ShellExecOptions,
    ShellExecResult, ShellOutputInfo, ShellOutputSkip, ShellOutputWindow, ShellSpillOptions,
};
use crate::error::{Error, Result};
use crate::harness::output::{OutputSkip, Retain};
use crate::harness::{ToolDiagnostic, ToolExecutionResult, ToolOutputLimits, ToolRegistration};
use crate::truncate::{DEFAULT_MAX_BYTES, DEFAULT_MAX_LINES};

const MAX_TIMEOUT_SECONDS: f64 = 2_147_483_647.0 / 1000.0;

/// What a program that calls `bash` or `powershell` receives.
#[derive(Clone, Debug, PartialEq)]
pub struct ShellStructuredOutput {
    /// Combined stdout and stderr: the retained tail, as the model sees it.
    pub output: String,
    /// Whether earlier output was dropped.
    pub truncated: bool,
    /// File with the complete output, when it was spilled.
    pub full_output_path: Option<String>,
    /// The exit code.
    pub exit_code: i32,
}

impl ShellStructuredOutput {
    fn to_value(&self) -> Value {
        let mut value =
            json!({"output": self.output, "truncated": self.truncated, "exitCode": self.exit_code});
        if let Some(path) = &self.full_output_path {
            value["fullOutputPath"] = json!(path);
        }
        value
    }
}

/// A command about to run, which `prepare` may change: the script, its working directory and environment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BashExecution {
    /// The script, with its prefix.
    pub command: String,
    /// Working directory.
    pub cwd: String,
    /// Explicit environment variables.
    pub env: HashMap<String, String>,
    /// Whether the command inherits the environment's own variables.
    pub inherit_env: bool,
}

/// Changes a command before it runs.
pub type BashPrepare = Arc<
    dyn for<'a> Fn(
            &'a mut BashExecution,
            &'a dyn ToolHost,
            &'a Context,
        ) -> BoxFuture<'a, Result<()>>
        + Send
        + Sync,
>;

/// Options of `bash`.
#[derive(Clone, Default)]
pub struct BashToolOptions {
    /// Lines run before each command.
    pub command_prefix: Option<String>,
    /// Changes each command before it runs.
    pub prepare: Option<BashPrepare>,
}

/// Options of `powershell`.
#[derive(Clone, Default)]
pub struct PowerShellToolOptions {
    /// Lines run before each command.
    pub command_prefix: Option<String>,
    /// Changes each command before it runs.
    pub prepare: Option<BashPrepare>,
    /// PowerShell programs to try in order; default `pwsh`, then `powershell`. A program that cannot start is skipped.
    pub programs: Option<Vec<String>>,
}

fn validate_timeout(timeout: Option<f64>) -> Result<()> {
    let Some(timeout) = timeout else {
        return Ok(());
    };
    if !timeout.is_finite() || timeout <= 0.0 {
        return Err(Error::msg(
            "Invalid timeout: must be a finite number of seconds",
        ));
    }
    if timeout > MAX_TIMEOUT_SECONDS {
        return Err(Error::msg(format!(
            "Invalid timeout: maximum is {} seconds",
            js_number(MAX_TIMEOUT_SECONDS)
        )));
    }
    Ok(())
}

/// The execution of one call: the command with its prefix, in the environment's working directory, then `prepare`.
async fn prepare_execution(
    command: &str,
    command_prefix: Option<&str>,
    prepare: Option<&BashPrepare>,
    host: &dyn ToolHost,
    context: &Context,
) -> Result<BashExecution> {
    let mut execution = BashExecution {
        command: match command_prefix {
            Some(prefix) if !prefix.is_empty() => format!("{prefix}\n{command}"),
            _ => command.to_owned(),
        },
        cwd: crate::env::FileSystem::cwd(require_env(host)?.as_ref()),
        env: HashMap::new(),
        inherit_env: true,
    };
    if let Some(prepare) = prepare {
        prepare(&mut execution, host, context).await?;
    }
    Ok(execution)
}

fn skip_of(skipped: &ShellOutputSkip) -> OutputSkip {
    OutputSkip {
        bytes: skipped.bytes as usize,
        newlines: skipped.newlines as usize,
        ends_with_newline: skipped.ends_with_newline,
    }
}

/// Run each command form in turn until one starts, streaming output to the host within the retained window, and turn
/// the result into the tool's result: a spill diagnostic, an error result for a nonzero exit, and an error for a
/// failure such as a timeout. The structured output repeats the retained output with the exit code.
async fn run_command(
    commands: &[ShellCommand],
    execution: &BashExecution,
    timeout: Option<f64>,
    host: &dyn ToolHost,
    context: &Context,
) -> Result<ToolExecutionResult> {
    let env = require_env(host)?;
    let sink = host.output_sink();
    // A callback cannot fail the command; the first failure to deliver output is raised once the command ends.
    let delivery: Arc<Mutex<Option<Error>>> = Arc::new(Mutex::new(None));
    let on_output: OutputCallback = {
        let delivery = delivery.clone();
        Arc::new(
            move |text: &str, _context: &Context, info: &ShellOutputInfo| {
                if let Err(error) = sink(text, info.skipped.as_ref().map(skip_of)) {
                    delivery.lock().get_or_insert(error);
                }
            },
        )
    };
    let window = host.output_window().map(|window| ShellOutputWindow {
        max_bytes: window.max_bytes as u64,
        max_lines: window.max_lines as u64,
        min_interval_ms: window.min_interval_ms,
        bytes_per_second: window.bytes_per_second as f64,
    });
    let mut result: Option<std::result::Result<ShellExecResult, ExecutionError>> = None;
    for command in commands {
        let options = ShellExecOptions {
            cwd: Some(execution.cwd.clone()),
            env: execution.env.clone(),
            inherit_env: Some(execution.inherit_env),
            timeout_ms: timeout.map(|seconds| ((seconds * 1000.0).round() as u64).max(1)),
            on_output: Some(on_output.clone()),
            spill: Some(ShellSpillOptions {
                after_bytes: DEFAULT_MAX_BYTES as u64,
                after_lines: DEFAULT_MAX_LINES as u64,
            }),
            // An environment may then omit output outside the retained tail and report the omission.
            window,
        };
        let executed = crate::env::Shell::exec(env.as_ref(), command, &options, context).await;
        // A program that could not start produced no output; the next form may.
        let started =
            !matches!(&executed, Err(error) if error.code == ExecutionErrorCode::SpawnError);
        result = Some(executed);
        if started {
            break;
        }
    }
    let Some(result) = result else {
        return Err(Error::msg("No command to run"));
    };
    if let Some(error) = delivery.lock().take() {
        return Err(error);
    }
    let spill_path = match &result {
        Ok(done) => done.spill_path.clone(),
        Err(error) => error.spill_path.clone(),
    };
    if let Some(path) = &spill_path {
        host.diagnostic(ToolDiagnostic {
            severity: "info".into(),
            code: Some("full_output".into()),
            message: format!("Full output: {path}"),
        })?;
    }
    let done = match result {
        Ok(done) => done,
        Err(error) => {
            let reason = context.abort_signal().and_then(|signal| signal.reason());
            return Err(match (error.code, timeout) {
                (ExecutionErrorCode::Aborted, _) if reason.is_some() => {
                    Error::Aborted(AbortError::new(reason.unwrap()))
                }
                (ExecutionErrorCode::Timeout, Some(timeout)) => Error::msg(format!(
                    "Command timed out after {} seconds",
                    js_number(timeout)
                )),
                (ExecutionErrorCode::Aborted, _) => Error::msg("Command aborted"),
                _ => Error::msg(error.message),
            });
        }
    };
    let (output, truncated) = host.retained_output()?;
    let structured = ShellStructuredOutput {
        output,
        truncated,
        full_output_path: spill_path,
        exit_code: done.exit_code,
    };
    let structured_output = Some(structured.to_value());
    if done.exit_code == 0 {
        return Ok(ToolExecutionResult {
            structured_output,
            ..Default::default()
        });
    }
    Ok(ToolExecutionResult {
        structured_output,
        is_error: Some(true),
        diagnostics: Some(vec![ToolDiagnostic {
            severity: "error".into(),
            code: Some("exit_code".into()),
            message: format!("Command exited with code {}", done.exit_code),
        }]),
        ..Default::default()
    })
}

fn shell_parameters(what: &str) -> Value {
    json!({
        "type": "object",
        "properties": {
            "command": {"type": "string", "description": format!("{what} command to execute")},
            "timeout": {"type": "number", "description": "Timeout in seconds (optional, no default timeout)"}
        },
        "required": ["command"]
    })
}

fn shell_structured_output_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "output": {"type": "string", "description": "Combined stdout and stderr: the retained tail, as the model sees it"},
            "truncated": {"type": "boolean", "description": "Whether earlier output was dropped"},
            "fullOutputPath": {"type": "string", "description": "File with the complete output, when it was spilled"},
            "exitCode": {"type": "number"}
        },
        "required": ["output", "truncated", "exitCode"]
    })
}

fn parse_shell_args(args: &Map<String, Value>, tool: &str) -> Result<(String, Option<f64>)> {
    let command = args
        .get("command")
        .and_then(Value::as_str)
        .ok_or_else(|| Error::msg(format!("{tool}: command must be a string")))?;
    Ok((
        command.to_owned(),
        args.get("timeout").and_then(Value::as_f64),
    ))
}

fn shell_description(shell: &str) -> String {
    format!(
        "Execute a {shell} command in the current working directory. Returns combined stdout and stderr. Output is truncated to last {DEFAULT_MAX_LINES} lines or {}KB (whichever is hit first). If truncated, full output is saved to a temp file. Optionally provide a timeout in seconds.",
        DEFAULT_MAX_BYTES / 1024
    )
}

fn tail_tool(
    name: &str,
    shell: &str,
    what: &str,
    execute: crate::harness::types::ToolExecuteFn,
) -> ToolRegistration {
    ToolRegistration {
        name: name.into(),
        description: shell_description(shell),
        parameters: shell_parameters(what),
        replay: None,
        execution_mode: None,
        prepare_arguments: None,
        structured_output_schema: Some(shell_structured_output_schema()),
        callers: None,
        deferred: false,
        output_limits: Some(ToolOutputLimits {
            retain: Some(Retain::Tail),
            ..Default::default()
        }),
        execute,
    }
}

/// Runs a command through the environment's shell. Its output streams to the call's output, where the Harness keeps
/// the tail within the default limits; the result content is that retained output. The retained window goes to the
/// environment, which may omit output outside it and report how much it omitted, so dropped counts stay exact. Output
/// beyond the limits is spilled to a file whose path is reported as a diagnostic. A nonzero exit is an error result
/// with the exit code; a timeout fails, which makes an error result that still carries the output and diagnostics.
pub fn create_bash_tool(options: BashToolOptions) -> ToolRegistration {
    let options = Arc::new(options);
    tail_tool(
        "bash",
        "bash",
        "Bash",
        Arc::new(move |args, api, context| {
            let options = options.clone();
            Box::pin(async move {
                let (command, timeout) = parse_shell_args(&args, "bash")?;
                bash(&api, &command, timeout, &options, &context).await
            })
        }),
    )
}

/// Runs `bash` against `host`.
pub async fn bash(
    host: &dyn ToolHost,
    command: &str,
    timeout: Option<f64>,
    options: &BashToolOptions,
    context: &Context,
) -> Result<ToolExecutionResult> {
    validate_timeout(timeout)?;
    let execution = prepare_execution(
        command,
        options.command_prefix.as_deref(),
        options.prepare.as_ref(),
        host,
        context,
    )
    .await?;
    run_command(
        &[ShellCommand::Line(execution.command.clone())],
        &execution,
        timeout,
        host,
        context,
    )
    .await
}

/// Output in UTF-8 whatever the console's code page, as the coding agent's `powershell` tool does.
const UTF8_OUTPUT: &str = "try { [Console]::OutputEncoding=[System.Text.Encoding]::UTF8 } catch {}";
const POWERSHELL_ARGS: [&str; 5] = [
    "-NoProfile",
    "-NonInteractive",
    "-ExecutionPolicy",
    "Bypass",
    "-Command",
];

/// Runs a PowerShell command, like `bash` but through PowerShell instead of the environment's shell: `pwsh`
/// (PowerShell 7), else Windows PowerShell, started directly with the command as an argument, so no other shell parses
/// it.
pub fn create_powershell_tool(options: PowerShellToolOptions) -> ToolRegistration {
    let options = Arc::new(options);
    tail_tool(
        "powershell",
        "PowerShell",
        "PowerShell",
        Arc::new(move |args, api, context| {
            let options = options.clone();
            Box::pin(async move {
                let (command, timeout) = parse_shell_args(&args, "powershell")?;
                powershell(&api, &command, timeout, &options, &context).await
            })
        }),
    )
}

/// Runs `powershell` against `host`.
pub async fn powershell(
    host: &dyn ToolHost,
    command: &str,
    timeout: Option<f64>,
    options: &PowerShellToolOptions,
    context: &Context,
) -> Result<ToolExecutionResult> {
    validate_timeout(timeout)?;
    let execution = prepare_execution(
        command,
        options.command_prefix.as_deref(),
        options.prepare.as_ref(),
        host,
        context,
    )
    .await?;
    let script = format!("{UTF8_OUTPUT}\n{}", execution.command);
    let programs = options
        .programs
        .clone()
        .unwrap_or_else(|| vec!["pwsh".to_owned(), "powershell".to_owned()]);
    let commands: Vec<ShellCommand> = programs
        .into_iter()
        .map(|program| {
            let mut argv = vec![program];
            argv.extend(POWERSHELL_ARGS.iter().map(|arg| (*arg).to_owned()));
            argv.push(script.clone());
            ShellCommand::Argv(argv)
        })
        .collect();
    run_command(&commands, &execution, timeout, host, context).await
}
