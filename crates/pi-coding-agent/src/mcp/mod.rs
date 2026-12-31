//! Built-in MCP (Model Context Protocol) support. Port of the built-in
//! `mcp` extension (`extensions/mcp/*`) and the `@earendil-works/pi-mcp`
//! client it uses.
//!
//! Servers come from `<agent dir>/mcp.json` and, for trusted projects,
//! `<project>/.pi/mcp.json` ([`config`]). [`McpManager`] connects them in the
//! background when a session starts and exposes their tools as regular
//! [`AgentTool`](crate::tools::AgentTool)s named `mcp__<server>__<tool>`
//! through [`McpToolExecutor`], a layer over the session's tool executor.
//!
//! Exposure (per server, overridable per tool with `toolExposure`):
//!
//! * `direct` — declared to the model right away (the first prompt waits up
//!   to 10 s for these servers);
//! * `deferred` — declared once the [`tool_search`](crate::tool_search)
//!   tool loads them;
//! * `codemode` (the default) — callable from codemode scripts
//!   ([`crate::codemode_tool`]), which find them with `searchTools()`; the
//!   tools are neither declared nor listed in the codemode description. The
//!   codemode tool is activated for them unless `autoEnableCodemode` is
//!   false in `mcp.json`. `tool_search` can still load them;
//! * `hidden` — unreachable.
//!
//! Servers with resources are reached through `list_mcp_resources`,
//! `list_mcp_resource_templates` and `read_mcp_resource`.
//!
//! Every call runs through the agent loop, so tool hooks and the permission
//! gate apply to MCP tools like to built-in ones. Calls a codemode script
//! makes run through the same hooks and gate ([`crate::codemode_tool`]).

pub mod cli;
pub mod client;
pub mod command;
pub mod config;
pub mod connection;
pub mod oauth;
pub mod protocol;
pub mod tools;
pub mod transport;

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use async_trait::async_trait;
use pi_agent_core::tools::{ToolExecutor, ToolOrigin};
use pi_agent_core::AgentError;
use pi_extensions::RegisteredMcpServer;
use pi_protocol::{ToolCall, ToolDefinition, ToolExecutionMode, ToolResult};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::codemode_tool::{codemode_active, ReachableTools};
use crate::extensions::reach::{ExtensionReach, Reach};
use crate::tool_executor::BuiltinToolExecutor;
use crate::tool_search::{SearchCandidate, ToolSearchHost, ToolSearchTool, TOOL_SEARCH_TOOL_NAME};
use crate::tools::{DynAgentTool, ToolSelection};

use self::config::{mcp_namespace, Exposure, LoadedMcpConfig, McpServerEntry};
use self::connection::{McpServerConnection, ServerState};
use self::oauth::CredentialStore;
use self::tools::{create_mcp_tool_name, McpToolAdapter, ResourceTool, ResourceToolKind};

/// Resolves the current token of a pi provider (`auth.provider`).
pub type ProviderTokenFn =
    Arc<dyn Fn(String) -> Pin<Box<dyn Future<Output = Option<String>> + Send>> + Send + Sync>;

/// How long the first prompt waits for servers with `direct` tools.
pub const STARTUP_WAIT: Duration = Duration::from_secs(10);
/// How long `tool_search` and the resource tools wait for servers.
const SEARCH_WAIT: Duration = Duration::from_secs(30);

static DISABLED: AtomicBool = AtomicBool::new(false);
static CURRENT: parking_lot::RwLock<Option<Arc<McpManager>>> = parking_lot::const_rwlock(None);

/// Disable MCP for this process (`--no-mcp`): no servers connect and no MCP
/// tools are registered. Call before extensions load.
pub fn set_disabled(disabled: bool) {
    DISABLED.store(disabled, Ordering::SeqCst);
}

/// Whether MCP is off: [`set_disabled`], or `--no-mcp` on the command line
/// (read from the process arguments before a `--` terminator, so the flag
/// works even when the caller does not forward `Cli::no_mcp`).
pub fn is_disabled() -> bool {
    DISABLED.load(Ordering::SeqCst)
        || std::env::args()
            .skip(1)
            .take_while(|arg| arg != "--")
            .any(|arg| arg == "--no-mcp")
}

/// The manager of the running session, when MCP is active.
pub fn current() -> Option<Arc<McpManager>> {
    CURRENT.read().clone()
}

fn replace_current(manager: Option<Arc<McpManager>>, handle: &tokio::runtime::Handle) {
    let previous = std::mem::replace(&mut *CURRENT.write(), manager);
    if let Some(previous) = previous {
        handle.spawn(async move { previous.shutdown().await });
    }
}

/// Close every connection of the current manager (for a clean exit).
pub async fn shutdown_current() {
    let manager = CURRENT.write().take();
    if let Some(manager) = manager {
        manager.shutdown().await;
    }
}

/// Start MCP for a session and return its manager, or `None` when MCP is
/// disabled (`--no-mcp`, `--no-extensions`) or nothing would use it.
///
/// Connections run in the background on `runtime`; this waits up to
/// [`STARTUP_WAIT`] for servers whose tools are declared directly, so they
/// are in the first request.
pub fn start_for_session(
    runtime: &tokio::runtime::Runtime,
    cwd: &Path,
    project_trusted: bool,
    selection: &ToolSelection,
    extensions_disabled: bool,
    model_registry: Option<Arc<dyn pi_extensions::model_registry::ModelRegistryHost>>,
    extension_servers: &[RegisteredMcpServer],
) -> Option<Arc<McpManager>> {
    if extensions_disabled || is_disabled() {
        replace_current(None, runtime.handle());
        return None;
    }
    let provider_token: Option<ProviderTokenFn> = model_registry.map(|registry| {
        Arc::new(move |provider: String| {
            let registry = registry.clone();
            Box::pin(async move { registry.api_key_for_provider(&provider, None).await })
                as Pin<Box<dyn Future<Output = Option<String>> + Send>>
        }) as ProviderTokenFn
    });
    let agent_dir = crate::paths::agent_dir_or_default();
    let mut loaded = config::load_mcp_config(&agent_dir, cwd, project_trusted);
    // Servers extensions registered with `pi.registerMcpServer` while they
    // loaded (upstream: read on `session_start`). A name already defined in
    // `mcp.json` wins.
    for server in extension_servers {
        if loaded.servers.iter().any(|entry| entry.name == server.name) {
            continue;
        }
        match extension_entry(server) {
            Ok(entry) => loaded.servers.push(entry),
            Err(error) => loaded.errors.push(error),
        }
    }
    if loaded.servers.is_empty()
        && loaded.errors.is_empty()
        && !selection.allows_builtin(TOOL_SEARCH_TOOL_NAME)
    {
        replace_current(None, runtime.handle());
        return None;
    }
    for error in &loaded.errors {
        crate::startup_log::log_message(&format!("pi: mcp config: {error}"));
    }
    let manager = McpManager::new(
        cwd,
        &agent_dir,
        loaded,
        selection.clone(),
        provider_token,
        runtime.handle().clone(),
    );
    manager.start();
    if !runtime.block_on(manager.wait_for_direct(STARTUP_WAIT)) {
        crate::startup_log::log_message(
            "pi: MCP servers are still connecting; their tools become available once connected.",
        );
    }
    for line in manager.problems() {
        crate::startup_log::log_message(&format!("pi: mcp: {line}"));
    }
    replace_current(Some(manager.clone()), runtime.handle());
    Some(manager)
}

/// Layer MCP tools (and `tool_search`) over `inner`.
pub fn wrap_executor(
    inner: Arc<dyn ToolExecutor>,
    manager: Arc<McpManager>,
) -> Arc<dyn ToolExecutor> {
    Arc::new(McpToolExecutor { inner, manager })
}

/// Resolve a config value: `!command` runs the command and uses its
/// output; otherwise `${NAME}` / `$NAME` reference environment variables
/// (`$$` and `$!` escape). Port of `resolveConfigValueOrThrow`.
pub fn resolve_config_value(value: &str, context: &str) -> Result<String, String> {
    if let Some(command) = value.strip_prefix('!') {
        #[cfg(windows)]
        let output = std::process::Command::new("cmd")
            .args(["/C", command])
            .output();
        #[cfg(not(windows))]
        let output = std::process::Command::new("sh")
            .args(["-c", command])
            .output();
        let output = output.map_err(|e| format!("{context}: command failed: {e}"))?;
        let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if !output.status.success() || text.is_empty() {
            return Err(format!("{context}: command `{command}` produced no value"));
        }
        return Ok(text);
    }
    let mut out = String::new();
    let mut rest = value;
    while let Some(index) = rest.find('$') {
        out.push_str(&rest[..index]);
        let after = &rest[index + 1..];
        if let Some(stripped) = after.strip_prefix('$') {
            out.push('$');
            rest = stripped;
            continue;
        }
        if let Some(stripped) = after.strip_prefix('!') {
            out.push('!');
            rest = stripped;
            continue;
        }
        let valid = |name: &str| {
            name.chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
                && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        };
        let lookup = |name: &str| {
            std::env::var(name)
                .ok()
                .filter(|v| !v.is_empty())
                .ok_or_else(|| format!("{context}: environment variable {name} is not set"))
        };
        if let Some(braced) = after.strip_prefix('{') {
            match braced.find('}') {
                Some(end) if valid(&braced[..end]) => {
                    out.push_str(&lookup(&braced[..end])?);
                    rest = &braced[end + 1..];
                }
                Some(end) => {
                    out.push_str(&rest[index..index + 2 + end + 1]);
                    rest = &braced[end + 1..];
                }
                None => {
                    out.push('$');
                    rest = after;
                }
            }
            continue;
        }
        let len = after
            .char_indices()
            .take_while(|(i, c)| {
                if *i == 0 {
                    c.is_ascii_alphabetic() || *c == '_'
                } else {
                    c.is_ascii_alphanumeric() || *c == '_'
                }
            })
            .count();
        if len > 0 {
            out.push_str(&lookup(&after[..len])?);
            rest = &after[len..];
        } else {
            out.push('$');
            rest = after;
        }
    }
    out.push_str(rest);
    Ok(out)
}

/// A configured server.
#[derive(Clone)]
struct ServerSlot {
    entry: McpServerEntry,
    connection: Option<Arc<McpServerConnection>>,
    /// Flips to true once the latest connection attempt settled.
    ready: Option<watch::Receiver<bool>>,
    /// Result of the last `/mcp` action, shown by `/mcp`.
    message: Option<String>,
}

/// The MCP servers of one session.
pub struct McpManager {
    cwd: PathBuf,
    agent_dir: PathBuf,
    selection: ToolSelection,
    /// `autoEnableCodemode` of `mcp.json`.
    auto_enable_codemode: bool,
    credentials: CredentialStore,
    provider_token: Option<ProviderTokenFn>,
    servers: parking_lot::RwLock<Vec<ServerSlot>>,
    config_errors: Vec<String>,
    project_config: Option<PathBuf>,
    /// Tools `tool_search` loaded, in load order.
    loaded: parking_lot::Mutex<Vec<String>>,
    /// Tool name → `server\0tool`, so names stay unique and stable.
    tool_owners: parking_lot::Mutex<HashMap<String, String>>,
    servers_section: parking_lot::RwLock<Option<String>>,
    handle: tokio::runtime::Handle,
    weak: Weak<McpManager>,
    /// Extension tools with `codemode` / `deferred` exposure, which `tool_search` loads next to
    /// the MCP tools.
    extension_tools: parking_lot::RwLock<Option<Arc<ExtensionReach>>>,
}

impl std::fmt::Debug for McpManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpManager")
            .field(
                "servers",
                &self
                    .servers
                    .read()
                    .iter()
                    .map(|s| s.entry.name.clone())
                    .collect::<Vec<_>>(),
            )
            .finish_non_exhaustive()
    }
}

/// The manager entry for a server an extension registered.
fn extension_entry(server: &RegisteredMcpServer) -> Result<McpServerEntry, String> {
    let config = config::validate_server_config(&server.name, &server.config)
        .map_err(|error| format!("extension MCP server \"{}\": {error}", server.name))?;
    Ok(McpServerEntry {
        name: server.name.clone(),
        config,
        source: PathBuf::from(if server.extension_path.is_empty() {
            "<extension>"
        } else {
            server.extension_path.as_str()
        }),
        scope: config::Scope::Extension,
        override_path: None,
    })
}

/// Characters of a server description in the servers section.
const MAX_SERVER_DESCRIPTION_CHARS: usize = 250;
/// Characters of the whole section. Descriptions shrink to fit; when the server lines alone do not
/// fit, the last servers are left out and counted in a closing line.
const MAX_SERVERS_SECTION_CHARS: usize = 4096;

fn truncate_summary(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    if max <= 1 {
        return String::new();
    }
    let kept: String = text.chars().take(max - 1).collect();
    format!("{}…", kept.trim_end())
}

/// The `mcp_servers` section: every enabled server with codemode or deferred tools, with how its
/// tools are reached and a one-line summary. The model learns of the servers from it, since
/// neither codemode nor tool_search lists them.
fn render_servers_section(servers: &[McpServerEntry]) -> Option<String> {
    let mut listed: Vec<&McpServerEntry> = servers
        .iter()
        .filter(|entry| {
            entry.config.is_enabled()
                && entry
                    .config
                    .configured_exposures()
                    .iter()
                    .any(|e| e.is_searchable())
        })
        .collect();
    if listed.is_empty() {
        return None;
    }
    listed.sort_by(|a, b| a.name.cmp(&b.name));
    let reaches: Vec<&str> = listed
        .iter()
        .map(|entry| {
            if entry
                .config
                .configured_exposures()
                .contains(&Exposure::Codemode)
            {
                "codemode"
            } else {
                "tool_search"
            }
        })
        .collect();
    let mut intro = "MCP servers whose tools are not declared to you.".to_string();
    if reaches.contains(&"codemode") {
        intro.push_str(" Call the tools of `codemode` servers from codemode scripts.");
    }
    if reaches.contains(&"tool_search") {
        intro.push_str(" Load the tools of `tool_search` servers with `tool_search`.");
    }
    let heads: Vec<String> = listed
        .iter()
        .zip(&reaches)
        .map(|(entry, reach)| format!("- {} ({reach})", mcp_namespace(&entry.name)))
        .collect();
    let omitted = |count: usize| -> Option<String> {
        (count > 0).then(|| {
            format!(
                "- … {count} more server{}; find their tools with searchTools()",
                if count == 1 { "" } else { "s" }
            )
        })
    };
    // Characters of the intro, the first `kept` server lines without descriptions, and the
    // omission line.
    let size = |kept: usize| -> usize {
        let mut lines = vec![intro.clone()];
        lines.extend(heads[..kept].iter().cloned());
        lines.extend(omitted(listed.len() - kept));
        lines.join("\n").chars().count()
    };
    let mut kept = listed.len();
    while kept > 0 && size(kept) > MAX_SERVERS_SECTION_CHARS {
        kept -= 1;
    }
    // Each description also takes a ": " separator.
    let per_server = if kept == 0 {
        0
    } else {
        MAX_SERVER_DESCRIPTION_CHARS
            .min((MAX_SERVERS_SECTION_CHARS.saturating_sub(size(kept)) / kept).saturating_sub(2))
    };
    let mut lines = vec![intro.clone()];
    for (entry, head) in listed.iter().take(kept).zip(&heads) {
        let summary = if per_server > 0 {
            truncate_summary(
                entry
                    .config
                    .description
                    .as_deref()
                    .unwrap_or_default()
                    .trim()
                    .lines()
                    .next()
                    .unwrap_or_default()
                    .trim(),
                per_server,
            )
        } else {
            String::new()
        };
        lines.push(if summary.is_empty() {
            head.clone()
        } else {
            format!("{head}: {summary}")
        });
    }
    lines.extend(omitted(listed.len() - kept));
    Some(lines.join("\n"))
}

/// What `/mcp login` started.
pub enum LoginStart {
    /// Already signed in (or the refresh token sufficed).
    Done(String),
    /// The user has to approve in the browser.
    Pending {
        /// URL to open.
        url: String,
        /// Completes the sign-in and reconnects.
        finish: Pin<Box<dyn Future<Output = Result<String, String>> + Send>>,
    },
}

impl McpManager {
    /// A manager for the loaded config; nothing connects until [`Self::start`].
    pub fn new(
        cwd: &Path,
        agent_dir: &Path,
        loaded: LoadedMcpConfig,
        selection: ToolSelection,
        provider_token: Option<ProviderTokenFn>,
        handle: tokio::runtime::Handle,
    ) -> Arc<Self> {
        let servers_section = render_servers_section(&loaded.servers);
        Arc::new_cyclic(|weak| Self {
            cwd: cwd.to_path_buf(),
            agent_dir: agent_dir.to_path_buf(),
            selection,
            auto_enable_codemode: loaded.auto_enable_codemode.unwrap_or(true),
            credentials: CredentialStore::new(agent_dir),
            provider_token,
            servers: parking_lot::RwLock::new(
                loaded
                    .servers
                    .into_iter()
                    .map(|entry| ServerSlot {
                        entry,
                        connection: None,
                        ready: None,
                        message: None,
                    })
                    .collect(),
            ),
            config_errors: loaded.errors,
            project_config: loaded.project_config,
            loaded: parking_lot::Mutex::new(Vec::new()),
            tool_owners: parking_lot::Mutex::new(HashMap::new()),
            servers_section: parking_lot::RwLock::new(servers_section),
            handle,
            weak: weak.clone(),
            extension_tools: parking_lot::RwLock::new(None),
        })
    }

    /// Connect every enabled server in the background.
    pub fn start(&self) {
        let names: Vec<String> = self
            .servers
            .read()
            .iter()
            .filter(|s| s.entry.config.is_enabled())
            .map(|s| s.entry.name.clone())
            .collect();
        for name in names {
            self.start_connection(&name);
        }
    }

    fn start_connection(&self, name: &str) {
        let mut servers = self.servers.write();
        let Some(slot) = servers.iter_mut().find(|s| s.entry.name == name) else {
            return;
        };
        let connection = McpServerConnection::new(
            slot.entry.clone(),
            &self.cwd,
            &self.agent_dir,
            self.credentials.clone(),
            self.provider_token.clone(),
        );
        let (tx, rx) = watch::channel(false);
        slot.connection = Some(connection.clone());
        slot.ready = Some(rx);
        self.handle.spawn(async move {
            let _ = connection.get_client().await;
            let _ = tx.send(true);
        });
    }

    /// Wait for the given servers' connection attempts, at most `timeout`.
    /// Returns false on timeout.
    async fn wait_for(&self, names: &[String], timeout: Duration) -> bool {
        let waits: Vec<watch::Receiver<bool>> = self
            .servers
            .read()
            .iter()
            .filter(|s| names.contains(&s.entry.name) && s.entry.config.is_enabled())
            .filter_map(|s| s.ready.clone())
            .collect();
        let all = futures::future::join_all(waits.into_iter().map(|mut rx| async move {
            while !*rx.borrow() {
                if rx.changed().await.is_err() {
                    break;
                }
            }
        }));
        tokio::time::timeout(timeout, all).await.is_ok()
    }

    /// Wait for servers with `direct` tools. Returns false on timeout.
    pub async fn wait_for_direct(&self, timeout: Duration) -> bool {
        let names: Vec<String> = self
            .servers
            .read()
            .iter()
            .filter(|s| {
                s.entry
                    .config
                    .configured_exposures()
                    .contains(&Exposure::Direct)
            })
            .map(|s| s.entry.name.clone())
            .collect();
        if names.is_empty() {
            return true;
        }
        self.wait_for(&names, timeout).await
    }

    async fn wait_for_all(&self, timeout: Duration) {
        let names: Vec<String> = self
            .servers
            .read()
            .iter()
            .map(|s| s.entry.name.clone())
            .collect();
        let _ = self.wait_for(&names, timeout).await;
    }

    /// Config errors and servers that need attention.
    pub fn problems(&self) -> Vec<String> {
        let mut lines: Vec<String> = Vec::new();
        for slot in self.servers.read().iter() {
            let Some(connection) = &slot.connection else {
                continue;
            };
            let status = connection.status();
            match status.state {
                ServerState::NeedsAuth => lines.push(format!(
                    "{}: needs sign-in (run /mcp login {} or `pi mcp login {}`)",
                    slot.entry.name, slot.entry.name, slot.entry.name
                )),
                ServerState::Failed => lines.push(format!(
                    "{}: failed: {}",
                    slot.entry.name,
                    status
                        .error
                        .as_deref()
                        .unwrap_or("unknown error")
                        .lines()
                        .next()
                        .unwrap_or_default()
                )),
                _ => {}
            }
        }
        lines
    }

    fn assign_names(&self, server: &str, tools: &[protocol::McpTool]) -> Vec<String> {
        let mut owners = self.tool_owners.lock();
        let mut unique: Vec<&str> = Vec::new();
        for tool in tools {
            if !unique.contains(&tool.name.as_str()) {
                unique.push(&tool.name);
            }
        }
        let plain: Vec<String> = unique
            .iter()
            .map(|tool| create_mcp_tool_name(server, tool, |_| false))
            .collect();
        let mut current: HashSet<String> = HashSet::new();
        let mut names = Vec::with_capacity(tools.len());
        for tool in tools {
            let owner = format!("{server}\0{}", tool.name);
            let name = create_mcp_tool_name(server, &tool.name, |candidate| {
                owners.get(candidate).is_some_and(|o| *o != owner)
                    || current.contains(candidate)
                    || plain.iter().filter(|p| *p == candidate).count() > 1
            });
            owners.insert(name.clone(), owner);
            current.insert(name.clone());
            names.push(name);
        }
        names
    }

    /// Connected, enabled servers whose resources the resource tools reach.
    fn resource_servers(&self) -> Vec<Arc<McpServerConnection>> {
        self.servers
            .read()
            .iter()
            .filter(|s| {
                s.entry.config.is_enabled() && s.entry.config.exposure() != Exposure::Hidden
            })
            .filter_map(|s| s.connection.clone())
            .filter(|c| {
                let status = c.status();
                status.has_resources && status.state == ServerState::Connected
            })
            .collect()
    }

    /// Exposure of the resource tools: the widest of the servers they reach.
    fn resource_exposure(&self) -> Option<Exposure> {
        let names: HashSet<String> = self
            .resource_servers()
            .iter()
            .map(|c| c.name().to_string())
            .collect();
        let exposures: Vec<Exposure> = self
            .servers
            .read()
            .iter()
            .filter(|s| names.contains(&s.entry.name))
            .map(|s| s.entry.config.exposure())
            .collect();
        [Exposure::Direct, Exposure::Codemode, Exposure::Deferred]
            .into_iter()
            .find(|e| exposures.contains(e))
    }

    /// Every MCP tool with its exposure (hidden ones left out).
    fn all_tools(&self) -> Vec<(DynAgentTool, Exposure)> {
        let slots: Vec<ServerSlot> = self.servers.read().clone();
        let readable: HashSet<String> = self
            .resource_servers()
            .iter()
            .map(|c| c.name().to_string())
            .collect();
        let mut out: Vec<(DynAgentTool, Exposure)> = Vec::new();
        for slot in slots {
            if !slot.entry.config.is_enabled() {
                continue;
            }
            let Some(connection) = slot.connection.clone() else {
                continue;
            };
            let status = connection.status();
            if status.tools.is_empty() {
                continue;
            }
            let names = self.assign_names(&slot.entry.name, &status.tools);
            for (tool, name) in status.tools.iter().zip(names) {
                let exposure = slot.entry.config.tool_exposure(&tool.name);
                if exposure == Exposure::Hidden {
                    continue;
                }
                out.push((
                    Arc::new(McpToolAdapter::new(
                        name,
                        tool,
                        exposure,
                        connection.clone(),
                        readable.contains(&slot.entry.name),
                    )),
                    exposure,
                ));
            }
        }
        if let Some(exposure) = self.resource_exposure() {
            let weak = self.weak.clone();
            let servers: tools::ResourceServers = Arc::new(move || {
                weak.upgrade()
                    .map(|m| m.resource_servers())
                    .unwrap_or_default()
            });
            for kind in ResourceToolKind::ALL {
                out.push((Arc::new(ResourceTool::new(kind, servers.clone())), exposure));
            }
        }
        out
    }

    /// Whether `tool_search` is active: selected explicitly (`--tools`,
    /// `defaultTools`), or activated because a server has deferred tools.
    pub fn tool_search_active(&self) -> bool {
        if self.selection.allows_builtin(TOOL_SEARCH_TOOL_NAME) {
            return true;
        }
        let deferred = self.servers.read().iter().any(|s| {
            s.entry.config.is_enabled()
                && s.entry
                    .config
                    .configured_exposures()
                    .contains(&Exposure::Deferred)
        });
        deferred && self.selection.allows_extension(TOOL_SEARCH_TOOL_NAME)
    }

    /// Whether some enabled server has `codemode` tools, which only the
    /// codemode tool (or `tool_search`, when active) can reach.
    pub fn needs_codemode(&self) -> bool {
        self.servers.read().iter().any(|s| {
            s.entry.config.is_enabled()
                && s.entry
                    .config
                    .configured_exposures()
                    .contains(&Exposure::Codemode)
        })
    }

    /// `autoEnableCodemode` of `mcp.json` (default true).
    pub fn auto_enable_codemode(&self) -> bool {
        self.auto_enable_codemode
    }

    /// Whether the codemode tool is active for this session.
    pub fn codemode_active(&self) -> bool {
        codemode_active(
            &self.selection,
            self.needs_codemode(),
            self.auto_enable_codemode,
        )
    }

    /// The tools the model sees now, in order: direct and loaded MCP tools,
    /// then `tool_search`.
    pub fn active_tools(&self) -> Vec<DynAgentTool> {
        let loaded = self.loaded.lock().clone();
        let mut out: Vec<DynAgentTool> = self
            .all_tools()
            .into_iter()
            .filter(|(tool, exposure)| {
                let name = tool.name();
                self.selection.allows_extension(name)
                    && (*exposure == Exposure::Direct || loaded.iter().any(|l| l == name))
            })
            .map(|(tool, _)| tool)
            .collect();
        if self.tool_search_active() {
            if let Some(this) = self.weak.upgrade() {
                let section = self.servers_section.read().clone();
                out.push(Arc::new(ToolSearchTool::new(
                    this as Arc<dyn ToolSearchHost>,
                    section.as_deref(),
                )));
            }
        }
        out
    }

    /// `/mcp`: one line per server, then config errors.
    pub fn status_text(&self) -> String {
        let slots = self.servers.read().clone();
        if slots.is_empty() && self.config_errors.is_empty() {
            return format!(
                "No MCP servers configured. Add them to {} or .pi/mcp.json (or run `pi mcp add`).",
                config::global_config_path(&self.agent_dir).display()
            );
        }
        let mut lines = Vec::new();
        for slot in &slots {
            let name = &slot.entry.name;
            let exposure = slot.entry.config.exposure().as_str();
            let scope = if slot.entry.override_path.is_some() {
                "global, project override"
            } else {
                slot.entry.scope.as_str()
            };
            if !slot.entry.config.is_enabled() {
                lines.push(format!("{name}: disabled ({exposure}, {scope})"));
                continue;
            }
            let Some(connection) = &slot.connection else {
                lines.push(format!("{name}: starting ({exposure}, {scope})"));
                continue;
            };
            let status = connection.status();
            let state = match status.state {
                ServerState::NeedsAuth => format!("needs sign-in, run /mcp login {name}"),
                ServerState::Connected => {
                    let tools = status.tools.len();
                    format!(
                        "connected, {tools} tool{}{}",
                        if tools == 1 { "" } else { "s" },
                        if status.has_resources {
                            ", resources"
                        } else {
                            ""
                        }
                    )
                }
                ServerState::Disconnected => "disconnected, reconnects on next call".to_string(),
                other => other.as_str().to_string(),
            };
            let mut line = format!("{name}: {state} ({exposure}, {scope})");
            if status.state != ServerState::Connected {
                if let Some(error) = &status.error {
                    line.push_str(&format!("\n    {}", error.replace('\n', "\n    ")));
                }
            }
            if let Some(message) = &slot.message {
                line.push_str(&format!("\n    {message}"));
            }
            lines.push(line);
        }
        for error in &self.config_errors {
            lines.push(format!("config error: {error}"));
        }
        if self.needs_codemode() && !self.codemode_active() && !self.tool_search_active() {
            lines.push(format!(
                "note: tools with `codemode` exposure are only reachable from the codemode tool, which is not active{}; activate it with --tools +codemode.",
                if self.auto_enable_codemode {
                    ""
                } else {
                    " (autoEnableCodemode is false)"
                }
            ));
        }
        lines.join("\n")
    }

    /// `/mcp tools [server]`.
    pub fn tools_text(&self, server: Option<&str>) -> String {
        let loaded = self.loaded.lock().clone();
        let slots = self.servers.read().clone();
        let mut lines = Vec::new();
        for slot in slots
            .iter()
            .filter(|s| server.is_none_or(|name| s.entry.name == name))
        {
            let Some(connection) = &slot.connection else {
                lines.push(format!("{}: not connected", slot.entry.name));
                continue;
            };
            let status = connection.status();
            lines.push(format!(
                "{} ({} tools):",
                slot.entry.name,
                status.tools.len()
            ));
            let names = self.assign_names(&slot.entry.name, &status.tools);
            for (tool, name) in status.tools.iter().zip(names) {
                let exposure = slot.entry.config.tool_exposure(&tool.name);
                let state = match exposure {
                    Exposure::Direct => "direct",
                    Exposure::Hidden => "hidden",
                    _ if loaded.contains(&name) => "loaded",
                    Exposure::Codemode => "codemode",
                    _ => "deferred",
                };
                let description = tool
                    .description
                    .as_deref()
                    .unwrap_or_default()
                    .lines()
                    .next()
                    .unwrap_or_default();
                lines.push(format!("  {name} [{state}] {description}"));
            }
        }
        if lines.is_empty() {
            return match server {
                Some(name) => format!("No MCP server named \"{name}\"."),
                None => "No MCP servers configured.".to_string(),
            };
        }
        lines.join("\n")
    }

    /// Names of configured servers.
    pub fn server_names(&self) -> Vec<String> {
        self.servers
            .read()
            .iter()
            .map(|s| s.entry.name.clone())
            .collect()
    }

    /// Whether the server signs in with OAuth.
    pub fn uses_oauth(&self, name: &str) -> bool {
        self.servers
            .read()
            .iter()
            .any(|s| s.entry.name == name && s.entry.config.oauth_url().is_some())
    }

    fn slot(&self, name: &str) -> Option<ServerSlot> {
        self.servers
            .read()
            .iter()
            .find(|s| s.entry.name == name)
            .cloned()
    }

    fn set_message(&self, name: &str, message: Option<String>) {
        if let Some(slot) = self
            .servers
            .write()
            .iter_mut()
            .find(|s| s.entry.name == name)
        {
            slot.message = message;
        }
    }

    /// Reconnect a server.
    pub async fn reconnect(&self, name: &str) -> Result<String, String> {
        let slot = self
            .slot(name)
            .ok_or_else(|| format!("No MCP server named \"{name}\"."))?;
        let connection = slot
            .connection
            .ok_or_else(|| format!("MCP server \"{name}\" is disabled."))?;
        connection.reconnect().await?;
        Ok(format!(
            "Reconnected to MCP server \"{name}\" ({} tools).",
            connection.status().tools.len()
        ))
    }

    /// Start signing in to an OAuth server.
    pub async fn begin_login(&self, name: &str) -> Result<LoginStart, String> {
        let slot = self
            .slot(name)
            .ok_or_else(|| format!("No MCP server named \"{name}\"."))?;
        let connection = slot
            .connection
            .ok_or_else(|| format!("MCP server \"{name}\" is disabled."))?;
        let url = connection.oauth_url().ok_or_else(|| {
            format!("MCP server \"{name}\" does not use OAuth. Only HTTP servers without an Authorization header do.")
        })?;
        let settings = connection.oauth_settings()?;
        let challenge = connection.challenge.lock().clone();
        let store = self.credentials.for_server(name, &url);
        match oauth::begin_sign_in(&url, store, settings, challenge).await? {
            oauth::SignIn::Authorized => {
                connection.reconnect().await?;
                Ok(LoginStart::Done(format!(
                    "Signed in to MCP server \"{name}\" ({} tools).",
                    connection.status().tools.len()
                )))
            }
            oauth::SignIn::Pending(pending) => {
                let url = pending.authorization_url.clone();
                let weak = self.weak.clone();
                let name = name.to_string();
                let finish = Box::pin(async move {
                    let result = pending.finish(None, CancellationToken::new()).await;
                    let result = match result {
                        Ok(()) => {
                            *connection.challenge.lock() = None;
                            match connection.reconnect().await {
                                Ok(()) => Ok(format!(
                                    "Signed in to MCP server \"{name}\" ({} tools).",
                                    connection.status().tools.len()
                                )),
                                Err(err) => Err(format!("Signed in, but {err}")),
                            }
                        }
                        Err(err) => Err(format!("Sign-in failed: {err}")),
                    };
                    if let Some(manager) = weak.upgrade() {
                        manager.set_message(
                            &name,
                            Some(match &result {
                                Ok(m) | Err(m) => m.clone(),
                            }),
                        );
                    }
                    result
                });
                Ok(LoginStart::Pending { url, finish })
            }
        }
    }

    /// Delete a server's stored OAuth credentials and disconnect it.
    pub async fn logout(&self, name: &str) -> Result<String, String> {
        let slot = self
            .slot(name)
            .ok_or_else(|| format!("No MCP server named \"{name}\"."))?;
        let url = slot
            .entry
            .config
            .oauth_url()
            .ok_or_else(|| format!("MCP server \"{name}\" does not use OAuth."))?
            .to_string();
        let removed = self.credentials.remove(name, &url);
        if let Some(connection) = slot.connection {
            connection.sign_out().await;
        }
        Ok(if removed {
            format!("Signed out of MCP server \"{name}\".")
        } else {
            format!("No stored credentials for MCP server \"{name}\".")
        })
    }

    fn save_entry(
        &self,
        entry: &McpServerEntry,
        enabled: Option<bool>,
        exposure: Option<Exposure>,
    ) -> Result<(), String> {
        let path = entry.override_path.as_ref().unwrap_or(&entry.source);
        config::update_server_config(
            path,
            &entry.name,
            enabled,
            exposure,
            entry.override_path.is_some(),
        )
    }

    /// Enable or disable a server; saved to the file that defines it.
    pub async fn set_enabled(&self, name: &str, enabled: bool) -> Result<String, String> {
        let slot = self
            .slot(name)
            .ok_or_else(|| format!("No MCP server named \"{name}\"."))?;
        self.save_entry(&slot.entry, Some(enabled), None)?;
        let previous = {
            let mut servers = self.servers.write();
            let Some(slot) = servers.iter_mut().find(|s| s.entry.name == name) else {
                return Err(format!("No MCP server named \"{name}\"."));
            };
            slot.entry.config.enabled = Some(enabled);
            if enabled {
                None
            } else {
                slot.ready = None;
                slot.connection.take()
            }
        };
        if let Some(connection) = previous {
            connection.close().await;
        }
        if enabled {
            self.start_connection(name);
            self.wait_for(&[name.to_string()], SEARCH_WAIT).await;
            return Ok(format!("Enabled MCP server \"{name}\"."));
        }
        Ok(format!("Disabled MCP server \"{name}\"."))
    }

    /// Change a server's exposure; saved to the file that defines it.
    pub fn set_exposure(&self, name: &str, exposure: Exposure) -> Result<String, String> {
        let slot = self
            .slot(name)
            .ok_or_else(|| format!("No MCP server named \"{name}\"."))?;
        self.save_entry(&slot.entry, None, Some(exposure))?;
        if let Some(slot) = self
            .servers
            .write()
            .iter_mut()
            .find(|s| s.entry.name == name)
        {
            slot.entry.config.exposure = Some(exposure);
        }
        // Tools no longer deferred leave the loaded set.
        if exposure == Exposure::Direct || exposure == Exposure::Hidden {
            let prefix = format!("{}__", mcp_namespace(name));
            self.loaded.lock().retain(|tool| !tool.starts_with(&prefix));
        }
        Ok(format!(
            "MCP server \"{name}\" exposure set to {}.",
            exposure.as_str()
        ))
    }

    /// Reconcile the servers extensions registered (`pi.registerMcpServer` /
    /// `unregisterMcpServer`) with the running slots: unregistered ones are
    /// closed and removed, new or changed ones connect. A name defined in
    /// `mcp.json` is never replaced. Returns whether anything changed;
    /// problems are returned as text for the caller to report.
    pub fn apply_registered(&self, registered: &[RegisteredMcpServer]) -> (bool, Vec<String>) {
        let mut changed = false;
        let mut problems = Vec::new();
        let mut to_close: Vec<Arc<McpServerConnection>> = Vec::new();
        let mut to_start: Vec<String> = Vec::new();
        {
            let mut servers = self.servers.write();
            servers.retain(|slot| {
                let keep = slot.entry.scope != config::Scope::Extension
                    || registered.iter().any(|r| r.name == slot.entry.name);
                if !keep {
                    changed = true;
                    to_close.extend(slot.connection.clone());
                }
                keep
            });
            for server in registered {
                let entry = match extension_entry(server) {
                    Ok(entry) => entry,
                    Err(error) => {
                        problems.push(error);
                        continue;
                    }
                };
                match servers
                    .iter_mut()
                    .find(|slot| slot.entry.name == entry.name)
                {
                    Some(slot) if slot.entry.scope != config::Scope::Extension => {
                        problems.push(format!(
                            "extension MCP server \"{}\" ignored: already defined in mcp.json",
                            entry.name
                        ));
                    }
                    Some(slot) if slot.entry == entry => {}
                    Some(slot) => {
                        to_close.extend(slot.connection.take());
                        slot.ready = None;
                        slot.entry = entry.clone();
                        changed = true;
                        if entry.config.is_enabled() {
                            to_start.push(entry.name.clone());
                        }
                    }
                    None => {
                        changed = true;
                        let enabled = entry.config.is_enabled();
                        let name = entry.name.clone();
                        servers.push(ServerSlot {
                            entry,
                            connection: None,
                            ready: None,
                            message: None,
                        });
                        if enabled {
                            to_start.push(name);
                        }
                    }
                }
            }
            let entries: Vec<McpServerEntry> =
                servers.iter().map(|slot| slot.entry.clone()).collect();
            *self.servers_section.write() = render_servers_section(&entries);
        }
        for connection in to_close {
            self.handle.spawn(async move { connection.close().await });
        }
        for name in to_start {
            self.start_connection(&name);
        }
        (changed, problems)
    }

    /// Close every connection.
    pub async fn shutdown(&self) {
        let connections: Vec<Arc<McpServerConnection>> = self
            .servers
            .read()
            .iter()
            .filter_map(|s| s.connection.clone())
            .collect();
        futures::future::join_all(connections.iter().map(|c| c.close())).await;
    }

    /// The project `mcp.json` when the project is trusted.
    pub fn project_config(&self) -> Option<&Path> {
        self.project_config.as_deref()
    }
}

/// Script globals that list or look up tools, which the script may then call by any name.
const DISCOVERY_GLOBALS: [&str; 4] = [
    "searchTools",
    "describeNamespace",
    "describeTool",
    "ALL_TOOLS",
];

#[async_trait]
impl ReachableTools for McpManager {
    fn undeclared_tools(&self) -> Vec<DynAgentTool> {
        self.all_tools()
            .into_iter()
            .filter(|(tool, exposure)| {
                exposure.is_searchable() && self.selection.allows_extension(tool.name())
            })
            .map(|(tool, _)| tool)
            .collect()
    }

    fn servers_section(&self) -> Option<String> {
        self.servers_section.read().clone()
    }

    /// Upstream `reachesTools`: a script that uses a discovery global reaches every server, else
    /// the servers whose namespace one of its words contains (`tools.mcp__docs__search`).
    async fn wait_for_script(&self, code: &str) {
        let words: Vec<&str> = code
            .split(|c: char| !(c.is_alphanumeric() || c == '_'))
            .filter(|word| !word.is_empty())
            .collect();
        if words.iter().any(|word| DISCOVERY_GLOBALS.contains(word)) {
            self.wait_for_all(SEARCH_WAIT).await;
            return;
        }
        let words: Vec<String> = words.into_iter().map(str::to_string).collect();
        self.wait_for_words(words).await;
    }
}

impl McpManager {
    /// Make the extension tools with `codemode` / `deferred` exposure searchable and loadable
    /// with the MCP tools.
    pub fn bind_extension_tools(&self, reach: Arc<ExtensionReach>) {
        *self.extension_tools.write() = Some(reach);
    }

    /// Wait for the servers a call that declares `reachesTools` may reach, so their tools are
    /// registered before it runs.
    pub async fn wait_for_reach(&self, reach: &Reach) {
        match reach {
            Reach::All => self.wait_for_all(SEARCH_WAIT).await,
            Reach::Words(words) => self.wait_for_words(words.clone()).await,
        }
    }

    /// The servers whose namespace one of `words` contains.
    fn servers_named_by(&self, words: &[String]) -> Vec<String> {
        self.servers
            .read()
            .iter()
            .filter(|s| {
                let namespace = mcp_namespace(&s.entry.name);
                words.iter().any(|word| word.contains(&namespace))
            })
            .map(|s| s.entry.name.clone())
            .collect()
    }

    /// Wait for the servers whose namespace one of `words` contains.
    async fn wait_for_words(&self, words: Vec<String>) {
        let names = self.servers_named_by(&words);
        drop(words);
        if !names.is_empty() {
            self.wait_for(&names, SEARCH_WAIT).await;
        }
    }
}

#[async_trait]
impl ToolSearchHost for McpManager {
    async fn wait_ready(&self) {
        self.wait_for_all(SEARCH_WAIT).await;
    }

    fn candidates(&self) -> Vec<SearchCandidate> {
        let loaded = self.loaded.lock().clone();
        let slots = self.servers.read().clone();
        let namespaces: HashMap<String, String> = slots
            .iter()
            .map(|slot| {
                let mut text = vec![mcp_namespace(&slot.entry.name), slot.entry.name.clone()];
                if let Some(description) = &slot.entry.config.description {
                    text.push(description.clone());
                }
                if let Some(instructions) = slot
                    .connection
                    .as_ref()
                    .and_then(|c| c.status().instructions)
                {
                    text.push(instructions);
                }
                (mcp_namespace(&slot.entry.name), text.join(" "))
            })
            .collect();
        self.all_tools()
            .into_iter()
            .filter(|(tool, exposure)| {
                exposure.is_searchable()
                    && !loaded.iter().any(|l| l == tool.name())
                    && self.selection.allows_extension(tool.name())
            })
            .map(|(tool, _)| {
                let namespace = namespaces
                    .iter()
                    .find(|(ns, _)| tool.name().starts_with(&format!("{ns}__")))
                    .map(|(_, text)| text.clone());
                SearchCandidate {
                    name: tool.name().to_string(),
                    description: tool.description().to_string(),
                    parameters: tool.parameters(),
                    namespace,
                }
            })
            .chain(
                self.extension_tools
                    .read()
                    .iter()
                    .flat_map(|reach| reach.search_candidates()),
            )
            .collect()
    }

    fn load(&self, names: &[String]) {
        if let Some(reach) = self.extension_tools.read().as_ref() {
            reach.load(names);
        }
        let mut loaded = self.loaded.lock();
        for name in names {
            if !loaded.contains(name) {
                loaded.push(name.clone());
            }
        }
    }
}

/// [`ToolExecutor`] that adds the session's MCP tools (and `tool_search`)
/// to an inner executor. Names the inner executor owns win.
pub struct McpToolExecutor {
    inner: Arc<dyn ToolExecutor>,
    manager: Arc<McpManager>,
}

impl McpToolExecutor {
    /// The MCP manager.
    pub fn manager(&self) -> &Arc<McpManager> {
        &self.manager
    }

    /// A call of an extension tool that declares `reachesTools` waits for the servers it may
    /// reach first (upstream does this in the MCP extension's `tool_call` handler).
    async fn wait_for_reach(&self, call: &ToolCall) {
        let reach = self.manager.extension_tools.read().clone();
        if let Some(reach) = reach {
            if let Some(reach) = reach.reach_of(call).await {
                self.manager.wait_for_reach(&reach).await;
            }
        }
    }

    fn mcp_tool(&self, name: &str) -> Option<DynAgentTool> {
        if self.inner.origin_of(name).is_some() {
            return None;
        }
        self.manager
            .active_tools()
            .into_iter()
            .find(|tool| tool.name() == name)
    }
}

impl std::fmt::Debug for McpToolExecutor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpToolExecutor")
            .field("manager", &self.manager)
            .finish_non_exhaustive()
    }
}

#[async_trait]
impl ToolExecutor for McpToolExecutor {
    fn definitions(&self) -> Vec<ToolDefinition> {
        let mut definitions = self.inner.definitions();
        let taken: HashSet<String> = definitions.iter().map(|d| d.name.clone()).collect();
        definitions.extend(
            self.manager
                .active_tools()
                .into_iter()
                .filter(|tool| !taken.contains(tool.name()))
                .map(|tool| tool.definition()),
        );
        definitions
    }

    fn origin_of(&self, name: &str) -> Option<ToolOrigin> {
        self.inner
            .origin_of(name)
            .or_else(|| self.mcp_tool(name).map(|_| ToolOrigin::Extension))
    }

    fn execution_mode(&self, tool_name: &str) -> ToolExecutionMode {
        if self.inner.origin_of(tool_name).is_some() {
            return self.inner.execution_mode(tool_name);
        }
        if tool_name == TOOL_SEARCH_TOOL_NAME {
            return ToolExecutionMode::Sequential;
        }
        if self.mcp_tool(tool_name).is_some() {
            return ToolExecutionMode::Parallel;
        }
        self.inner.execution_mode(tool_name)
    }

    async fn prepare_arguments(&self, call: &ToolCall) -> Result<serde_json::Value, String> {
        if self.mcp_tool(&call.name).is_some() {
            return Ok(call.arguments.clone());
        }
        self.inner.prepare_arguments(call).await
    }

    fn validate_arguments(
        &self,
        definition: &ToolDefinition,
        arguments: &serde_json::Value,
    ) -> Result<(), String> {
        self.inner.validate_arguments(definition, arguments)
    }

    async fn execute(
        &self,
        call: &ToolCall,
        signal: CancellationToken,
    ) -> Result<ToolResult, AgentError> {
        match self.mcp_tool(&call.name) {
            Some(tool) => {
                BuiltinToolExecutor::new(vec![tool])
                    .execute(call, signal)
                    .await
            }
            None => {
                self.wait_for_reach(call).await;
                self.inner.execute(call, signal).await
            }
        }
    }

    async fn execute_with_outcome(
        &self,
        call: &ToolCall,
        signal: CancellationToken,
    ) -> Result<pi_agent_core::tools::ToolOutcome, AgentError> {
        match self.mcp_tool(&call.name) {
            Some(tool) => BuiltinToolExecutor::new(vec![tool])
                .execute(call, signal)
                .await
                .map(Into::into),
            None => {
                self.wait_for_reach(call).await;
                self.inner.execute_with_outcome(call, signal).await
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_env_templates() {
        std::env::set_var("PI_MCP_TEST_TOKEN", "abc");
        assert_eq!(
            resolve_config_value("Bearer ${PI_MCP_TEST_TOKEN}", "t").unwrap(),
            "Bearer abc"
        );
        assert_eq!(
            resolve_config_value("$PI_MCP_TEST_TOKEN-x", "t").unwrap(),
            "abc-x"
        );
        assert_eq!(resolve_config_value("a$$b$!c", "t").unwrap(), "a$b!c");
        assert!(resolve_config_value("${PI_MCP_TEST_MISSING_VAR}", "t").is_err());
    }

    fn entry(name: &str, config: serde_json::Value) -> McpServerEntry {
        McpServerEntry {
            name: name.to_string(),
            config: config::validate_server_config(name, &config).expect("valid"),
            source: PathBuf::from("mcp.json"),
            scope: config::Scope::Global,
            override_path: None,
        }
    }

    #[test]
    fn servers_section_names_how_each_server_is_reached() {
        let section = render_servers_section(&[
            entry(
                "docs",
                serde_json::json!({"command": "x", "description": "Docs search"}),
            ),
            entry(
                "web",
                serde_json::json!({"url": "https://e.example/mcp", "exposure": "deferred"}),
            ),
            entry(
                "fs",
                serde_json::json!({"command": "x", "exposure": "direct"}),
            ),
        ])
        .expect("section");
        assert!(
            section.contains("Call the tools of `codemode` servers from codemode scripts."),
            "{section}"
        );
        assert!(
            section.contains("Load the tools of `tool_search` servers with `tool_search`."),
            "{section}"
        );
        assert!(
            section.contains("- mcp__docs (codemode): Docs search"),
            "{section}"
        );
        assert!(section.contains("- mcp__web (tool_search)"), "{section}");
        assert!(!section.contains("mcp__fs"), "{section}");
    }

    #[test]
    fn auto_enable_codemode_is_read_from_the_config_and_the_project_wins() {
        let dir = tempfile::tempdir().expect("tempdir");
        let agent = dir.path().join("agent");
        let project = dir.path().join("project");
        std::fs::create_dir_all(&agent).unwrap();
        std::fs::create_dir_all(project.join(".pi")).unwrap();
        std::fs::write(
            config::global_config_path(&agent),
            r#"{"autoEnableCodemode": false}"#,
        )
        .unwrap();
        let loaded = config::load_mcp_config(&agent, &project, false);
        assert_eq!(loaded.auto_enable_codemode, Some(false));
        std::fs::write(
            config::project_config_path(&project),
            r#"{"autoEnableCodemode": true}"#,
        )
        .unwrap();
        let loaded = config::load_mcp_config(&agent, &project, true);
        assert_eq!(loaded.auto_enable_codemode, Some(true));
        std::fs::write(
            config::project_config_path(&project),
            r#"{"autoEnableCodemode": "yes"}"#,
        )
        .unwrap();
        let loaded = config::load_mcp_config(&agent, &project, true);
        assert!(loaded
            .errors
            .iter()
            .any(|e| e.contains("autoEnableCodemode must be a boolean")));
    }
}
