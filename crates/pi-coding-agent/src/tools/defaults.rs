//! The registered built-in tool set.
//!
//! [`all_builtin_tools`] is every built-in tool this build can run, in the
//! order the model sees them (upstream `createAllToolDefinitions`). Which of
//! them are *active* for a run is decided separately by
//! [`ToolSelection`](super::ToolSelection): upstream activates only
//! `read`, `bash`, `edit`, `write` by default (`DEFAULT_TOOL_NAMES`) and
//! keeps `grep` / `find` / `ls` registered but inactive unless `--tools` or
//! the `defaultTools` setting turns them on.

#![cfg(not(target_arch = "wasm32"))]

use std::sync::Arc;

use super::{BashTool, DynAgentTool, EditTool, FindTool, GrepTool, LsTool, ReadTool, WriteTool};

/// Every built-in tool, in registration order.
///
/// `powershell` is only registered on Windows, where upstream can run it.
pub fn all_builtin_tools() -> Vec<DynAgentTool> {
    #[allow(unused_mut)]
    let mut tools: Vec<DynAgentTool> = vec![
        Arc::new(ReadTool) as DynAgentTool,
        Arc::new(WriteTool),
        Arc::new(EditTool),
        Arc::new(BashTool),
        Arc::new(FindTool),
        Arc::new(GrepTool),
        Arc::new(LsTool),
    ];
    #[cfg(windows)]
    tools.push(Arc::new(super::PowerShellTool));
    tools
}

/// The registered built-in bundle a host filters with
/// [`ToolSelection::select_builtin`](super::ToolSelection::select_builtin).
///
/// Same list as [`all_builtin_tools`]; the name is kept because it is the
/// entry point the host wiring calls.
pub fn default_tool_bundle() -> Vec<DynAgentTool> {
    all_builtin_tools()
}
