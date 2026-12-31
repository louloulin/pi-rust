//! `PowerShellTool` — Windows-only shell tool (upstream
//! `core/tools/powershell.ts`).
//!
//! Same contract as `bash` (see [`super::bash`]), but run through
//! `pwsh.exe` / `powershell.exe` with UTF-8 console output forced first, a
//! `pi-powershell` temp file prefix, and no `shellCommandPrefix`.

#![cfg(windows)]

use async_trait::async_trait;

use super::bash::{run_shell_tool, shell_tool_description, shell_tool_parameters, ShellToolSpec};
use super::settings::ToolSettings;
use super::shell::{get_powershell_config, ShellConfig};
use super::{AbortLike, AgentTool, ToolContext, ToolError, ToolOutput};

/// `powershell` tool — execute a PowerShell command.
#[derive(Debug, Default)]
pub struct PowerShellTool;

fn resolve_powershell(_settings: &ToolSettings) -> Result<ShellConfig, String> {
    get_powershell_config()
}

static POWERSHELL_SPEC: ShellToolSpec = ShellToolSpec {
    shell_name: "PowerShell",
    temp_file_prefix: "pi-powershell",
    uses_command_prefix: false,
    resolve_shell: resolve_powershell,
    command_preamble: "try { [Console]::OutputEncoding=[System.Text.Encoding]::UTF8 } catch {}\n",
};

#[async_trait]
impl AgentTool for PowerShellTool {
    fn name(&self) -> &str {
        "powershell"
    }

    fn label(&self) -> &str {
        "powershell"
    }

    fn description(&self) -> &str {
        static DESCRIPTION: std::sync::OnceLock<String> = std::sync::OnceLock::new();
        DESCRIPTION.get_or_init(|| shell_tool_description("PowerShell"))
    }

    fn parameters(&self) -> serde_json::Value {
        shell_tool_parameters()
    }

    fn prompt_snippet(&self) -> Option<&str> {
        Some("Execute PowerShell commands")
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
        run_shell_tool(&POWERSHELL_SPEC, args, ctx).await
    }
}
