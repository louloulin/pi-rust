//! The `/mcp` slash command (text form of upstream's `/mcp` manager):
//!
//! ```text
//! /mcp                          status of every server
//! /mcp tools [server]           tools and whether they are direct / deferred / loaded
//! /mcp reconnect <server>
//! /mcp login <server>           OAuth sign-in in the browser (completes in the background)
//! /mcp logout <server>
//! /mcp enable|disable <server>  saved to the mcp.json that defines it
//! /mcp exposure <server> <direct|deferred|codemode|hidden>
//! ```

use super::config::Exposure;
use super::{current, LoginStart, McpManager};

/// Usage line.
pub const MCP_USAGE: &str = "Usage: /mcp, /mcp tools [server], /mcp reconnect [server], /mcp login [server], /mcp logout [server], /mcp enable|disable <server>, /mcp exposure <server> <direct|deferred|codemode|hidden>";

/// Subcommands, for completion.
pub const MCP_SUBCOMMANDS: [&str; 7] = [
    "tools",
    "reconnect",
    "login",
    "logout",
    "enable",
    "disable",
    "exposure",
];

fn pick(
    manager: &McpManager,
    name: Option<&str>,
    eligible: impl Fn(&str) -> bool,
) -> Result<String, String> {
    if let Some(name) = name {
        return Ok(name.to_string());
    }
    let candidates: Vec<String> = manager
        .server_names()
        .into_iter()
        .filter(|n| eligible(n))
        .collect();
    match candidates.as_slice() {
        [only] => Ok(only.clone()),
        [] => Err("No matching MCP server.".to_string()),
        many => Err(format!("Name a server: {}", many.join(", "))),
    }
}

/// Run `/mcp <args>` and return the text to show.
///
/// A login prints the authorization URL, opens the browser, and finishes on
/// a background task; `/mcp` shows the outcome afterwards.
pub async fn run(args: &str) -> String {
    let parts: Vec<&str> = args.split_whitespace().collect();
    let Some(manager) = current() else {
        return if super::is_disabled() {
            "MCP is disabled (--no-mcp).".to_string()
        } else {
            let agent_dir = crate::paths::agent_dir_or_default();
            format!(
                "No MCP servers configured. Add them to {} or .pi/mcp.json (or run `pi mcp add`).",
                super::config::global_config_path(&agent_dir).display()
            )
        };
    };
    let (action, rest) = match parts.split_first() {
        None => return manager.status_text(),
        Some((action, rest)) => (*action, rest),
    };
    let name = rest.first().copied();
    let result = match action {
        "status" | "list" => Ok(manager.status_text()),
        "tools" => Ok(manager.tools_text(name)),
        "reconnect" => match pick(&manager, name, |_| true) {
            Ok(name) => manager.reconnect(&name).await,
            Err(err) => Err(err),
        },
        "login" => match pick(&manager, name, |n| manager.uses_oauth(n)) {
            Ok(name) => match manager.begin_login(&name).await {
                Ok(LoginStart::Done(message)) => Ok(message),
                Ok(LoginStart::Pending { url, finish }) => {
                    super::oauth::open_browser(&url);
                    tokio::spawn(finish);
                    Ok(format!(
                            "Sign in to MCP server \"{name}\" in your browser:\n{url}\nRun /mcp to check the result."
                        ))
                }
                Err(err) => Err(err),
            },
            Err(err) => Err(err),
        },
        "logout" => match pick(&manager, name, |_| true) {
            Ok(name) => manager.logout(&name).await,
            Err(err) => Err(err),
        },
        "enable" | "disable" => match name {
            Some(name) => manager.set_enabled(name, action == "enable").await,
            None => Err(MCP_USAGE.to_string()),
        },
        "exposure" => match (name, rest.get(1).and_then(|e| Exposure::parse(e))) {
            (Some(name), Some(exposure)) => manager.set_exposure(name, exposure),
            _ => Err(MCP_USAGE.to_string()),
        },
        _ => Err(MCP_USAGE.to_string()),
    };
    match result {
        Ok(text) | Err(text) => text,
    }
}
