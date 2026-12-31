//! MCP server configuration: `<agent dir>/mcp.json` and, for trusted
//! projects, `<project>/.pi/mcp.json`. Port of
//! `extensions/mcp/config.ts` and the validation half of
//! `core/mcp-servers.ts`.
//!
//! Both files use the `mcpServers` shape shared by other MCP clients.
//! Project entries replace global entries of the same name; a project entry
//! without `command` / `url` / `type` only overrides `enabled`, `exposure`
//! and `toolExposure` of the global server.

use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use crate::paths::CONFIG_DIR_NAME;

/// How a server's tools reach the model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Exposure {
    /// Callable from codemode scripts, neither declared to the model nor
    /// listed in the codemode description. Like [`Exposure::Deferred`]
    /// tools, `tool_search` can still load them; the difference is which
    /// tool is activated to reach them (codemode).
    Codemode,
    /// Declared to the model once `tool_search` loads them.
    Deferred,
    /// Declared to the model right away.
    Direct,
    /// Registered but unreachable.
    Hidden,
}

impl Exposure {
    /// Parse a config value (`codemode-deferred` is an alias of `codemode`).
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "codemode" | "codemode-deferred" => Some(Self::Codemode),
            "deferred" => Some(Self::Deferred),
            "direct" => Some(Self::Direct),
            "hidden" => Some(Self::Hidden),
            _ => None,
        }
    }

    /// Config spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Codemode => "codemode",
            Self::Deferred => "deferred",
            Self::Direct => "direct",
            Self::Hidden => "hidden",
        }
    }

    /// Whether `tool_search` loads tools of this exposure.
    pub fn is_searchable(self) -> bool {
        matches!(self, Self::Codemode | Self::Deferred)
    }
}

const EXPOSURES: &str = "\"codemode\", \"deferred\", \"direct\", \"hidden\"";
const LOOPBACK_HOSTS: [&str; 3] = ["localhost", "127.0.0.1", "[::1]"];

/// OAuth client settings for servers without dynamic client registration.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct OAuthConfig {
    /// Pre-registered client id.
    pub client_id: Option<String>,
    /// Client secret (may reference `${VAR}` or `!cmd`).
    pub client_secret: Option<String>,
    /// Fixed loopback callback port.
    pub callback_port: Option<u16>,
    /// Registered loopback redirect URI.
    pub callback_url: Option<String>,
    /// Scopes to request.
    pub scope: Option<String>,
    /// `client_name` for dynamic registration.
    pub client_name: Option<String>,
    /// `dcr` (default) or `cimd`.
    pub client_registration_cimd: bool,
    /// Authorization server metadata URL overriding discovery.
    pub auth_server_metadata_url: Option<String>,
}

/// How to reach the server.
#[derive(Debug, Clone, PartialEq)]
pub enum ServerTransport {
    /// A child process speaking JSON-RPC on stdio.
    Stdio {
        /// Executable.
        command: String,
        /// Arguments.
        args: Vec<String>,
        /// Environment (values may reference `${VAR}` / `!cmd`).
        env: Vec<(String, String)>,
        /// Working directory, relative to the session cwd.
        cwd: Option<String>,
    },
    /// A streamable HTTP endpoint.
    Http {
        /// Endpoint URL.
        url: String,
        /// Headers (values may reference `${VAR}` / `!cmd`).
        headers: Vec<(String, String)>,
        /// OAuth client settings.
        oauth: Option<OAuthConfig>,
        /// Send the token of this pi provider instead of OAuth.
        auth_provider: Option<String>,
    },
}

/// One validated server entry.
#[derive(Debug, Clone, PartialEq)]
pub struct McpServerConfig {
    /// Default exposure (`codemode` when unset).
    pub exposure: Option<Exposure>,
    /// What the server offers, in a sentence.
    pub description: Option<String>,
    /// Per-tool exposure overrides, in file order.
    pub tool_exposure: Vec<(String, Exposure)>,
    /// `false` keeps the entry without connecting.
    pub enabled: Option<bool>,
    /// Per-request timeout in seconds.
    pub timeout: Option<f64>,
    /// Transport.
    pub transport: ServerTransport,
}

impl McpServerConfig {
    /// Whether the server connects.
    pub fn is_enabled(&self) -> bool {
        self.enabled != Some(false)
    }

    /// The server's exposure.
    pub fn exposure(&self) -> Exposure {
        self.exposure.unwrap_or(Exposure::Codemode)
    }

    /// Exposure of one tool: its `toolExposure` entry (exact name first, then
    /// the first matching pattern), else the server's.
    pub fn tool_exposure(&self, tool: &str) -> Exposure {
        if let Some((_, exposure)) = self.tool_exposure.iter().find(|(name, _)| name == tool) {
            return *exposure;
        }
        self.tool_exposure
            .iter()
            .find(|(pattern, _)| {
                pattern.contains('*')
                    && crate::tools::selection::matches_tool_name(&[pattern.clone()], tool)
            })
            .map(|(_, exposure)| *exposure)
            .unwrap_or_else(|| self.exposure())
    }

    /// Exposures the server's tools can have, known before it connects.
    pub fn configured_exposures(&self) -> Vec<Exposure> {
        let mut out = vec![self.exposure()];
        out.extend(self.tool_exposure.iter().map(|(_, e)| *e));
        out
    }

    /// Request timeout.
    pub fn timeout(&self) -> std::time::Duration {
        std::time::Duration::from_secs_f64(self.timeout.unwrap_or(60.0))
    }

    /// The server URL when the server authenticates with OAuth: HTTP servers
    /// without an `Authorization` header and without `auth.provider`.
    pub fn oauth_url(&self) -> Option<&str> {
        match &self.transport {
            ServerTransport::Http {
                url,
                headers,
                auth_provider: None,
                ..
            } if !headers
                .iter()
                .any(|(name, _)| name.eq_ignore_ascii_case("authorization")) =>
            {
                Some(url)
            }
            _ => None,
        }
    }

    /// `command args…` or the URL, for listings.
    pub fn describe_transport(&self) -> String {
        match &self.transport {
            ServerTransport::Stdio { command, args, .. } => std::iter::once(command.as_str())
                .chain(args.iter().map(String::as_str))
                .collect::<Vec<_>>()
                .join(" "),
            ServerTransport::Http { url, .. } => url.clone(),
        }
    }
}

/// Where an entry came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// `<agent dir>/mcp.json`.
    Global,
    /// `<project>/.pi/mcp.json`.
    Project,
    /// Registered by an extension with `pi.registerMcpServer`.
    Extension,
}

impl Scope {
    /// Display name.
    pub fn as_str(self) -> &'static str {
        match self {
            Scope::Global => "global",
            Scope::Project => "project",
            Scope::Extension => "extension",
        }
    }
}

/// A configured server.
#[derive(Debug, Clone, PartialEq)]
pub struct McpServerEntry {
    /// Server name.
    pub name: String,
    /// Validated config.
    pub config: McpServerConfig,
    /// File that defined the entry.
    pub source: PathBuf,
    /// Global or project.
    pub scope: Scope,
    /// Project file that overrides `enabled` / `exposure` / `toolExposure`.
    pub override_path: Option<PathBuf>,
}

/// Result of [`load_mcp_config`].
#[derive(Debug, Clone, Default)]
pub struct LoadedMcpConfig {
    /// Servers in file order (disabled ones included).
    pub servers: Vec<McpServerEntry>,
    /// Top-level `autoEnableCodemode`: activate the codemode tool when
    /// `codemode` servers connect (default true). A project value overrides
    /// the global one.
    pub auto_enable_codemode: Option<bool>,
    /// Problems found while reading.
    pub errors: Vec<String>,
    /// The project file, when the project is trusted.
    pub project_config: Option<PathBuf>,
}

/// `mcp__<server>` with `-` replaced by `_`.
pub fn mcp_namespace(server: &str) -> String {
    format!("mcp__{}", server.replace('-', "_"))
}

fn valid_server_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn string_pairs(value: &Value) -> Option<Vec<(String, String)>> {
    value
        .as_object()?
        .iter()
        .map(|(k, v)| v.as_str().map(|v| (k.clone(), v.to_string())))
        .collect()
}

fn is_loopback_redirect(value: &str) -> bool {
    let Ok(url) = url::Url::parse(value) else {
        return false;
    };
    let host = url.host_str().unwrap_or_default();
    url.scheme() == "http"
        && (LOOPBACK_HOSTS.contains(&host) || host == "::1")
        && url.query().is_none()
        && url.fragment().is_none()
}

fn validate_oauth(value: &Value) -> Result<OAuthConfig, String> {
    let Some(map) = value.as_object() else {
        return Err("oauth must be an object".to_string());
    };
    let string = |key: &str| -> Result<Option<String>, String> {
        match map.get(key) {
            None => Ok(None),
            Some(Value::String(s)) => Ok(Some(s.clone())),
            Some(_) => Err(format!("oauth.{key} must be a string")),
        }
    };
    let mut config = OAuthConfig {
        client_id: string("clientId")?,
        client_secret: string("clientSecret")?,
        scope: string("scope")?,
        ..OAuthConfig::default()
    };
    if let Some(port) = map.get("callbackPort") {
        let port = port
            .as_u64()
            .filter(|p| (1..=65535).contains(p))
            .ok_or("oauth.callbackPort must be a port number")?;
        config.callback_port = Some(port as u16);
    }
    if let Some(url) = map.get("callbackUrl") {
        let url = url
            .as_str()
            .filter(|u| is_loopback_redirect(u))
            .ok_or("oauth.callbackUrl must be an http URI on localhost, 127.0.0.1, or [::1] without query or fragment")?;
        let parsed_port = url::Url::parse(url).ok().and_then(|u| u.port());
        if let (Some(a), Some(b)) = (parsed_port, config.callback_port) {
            if a != b {
                return Err(
                    "oauth.callbackUrl and oauth.callbackPort name different ports".to_string(),
                );
            }
        }
        config.callback_url = Some(url.to_string());
    }
    if let Some(name) = map.get("clientName") {
        let name = name
            .as_str()
            .filter(|n| !n.trim().is_empty())
            .ok_or("oauth.clientName must be a non-empty string")?;
        config.client_name = Some(name.to_string());
    }
    match map.get("clientRegistration") {
        None => {}
        Some(Value::String(s)) if s == "dcr" => {}
        Some(Value::String(s)) if s == "cimd" => {
            if config.client_id.is_some() || config.client_name.is_some() {
                return Err("oauth.clientRegistration \"cimd\" cannot be combined with oauth.clientId or oauth.clientName".to_string());
            }
            if let Some(callback) = config
                .callback_url
                .as_deref()
                .and_then(|u| url::Url::parse(u).ok())
            {
                if callback.host_str() == Some("[::1]") || callback.path() != "/callback" {
                    return Err("oauth.clientRegistration \"cimd\" requires oauth.callbackUrl on localhost or 127.0.0.1 with path /callback".to_string());
                }
            }
            config.client_registration_cimd = true;
        }
        Some(_) => return Err("oauth.clientRegistration must be \"dcr\" or \"cimd\"".to_string()),
    }
    if let Some(metadata) = map.get("authServerMetadataUrl") {
        let ok = metadata
            .as_str()
            .and_then(|s| url::Url::parse(s).ok())
            .filter(|u| {
                u.scheme() == "https"
                    || (u.scheme() == "http"
                        && LOOPBACK_HOSTS.contains(&u.host_str().unwrap_or_default()))
            });
        let Some(url) = ok else {
            return Err("oauth.authServerMetadataUrl must be an https URL, or http on localhost, 127.0.0.1, or [::1]".to_string());
        };
        config.auth_server_metadata_url = Some(url.to_string());
    }
    Ok(config)
}

/// Validate one entry of the `mcpServers` shape (upstream
/// `validateMcpServerConfig`).
pub fn validate_server_config(name: &str, raw: &Value) -> Result<McpServerConfig, String> {
    if !valid_server_name(name) {
        return Err(format!(
            "invalid server name \"{name}\" (use letters, digits, \"_\" and \"-\")"
        ));
    }
    let Some(map) = raw.as_object() else {
        return Err(format!("server \"{name}\" must be an object"));
    };
    let exposure =
        match map.get("exposure") {
            None => None,
            Some(value) => Some(value.as_str().and_then(Exposure::parse).ok_or_else(|| {
                format!("server \"{name}\": exposure must be one of {EXPOSURES}")
            })?),
        };
    let mut tool_exposure = Vec::new();
    if let Some(value) = map.get("toolExposure") {
        let Some(entries) = value.as_object() else {
            return Err(format!(
                "server \"{name}\": toolExposure must map tool names to exposures"
            ));
        };
        for (tool, value) in entries {
            let exposure = value.as_str().and_then(Exposure::parse).ok_or_else(|| {
                format!("server \"{name}\": toolExposure \"{tool}\" must be one of {EXPOSURES}")
            })?;
            tool_exposure.push((tool.clone(), exposure));
        }
    }
    let enabled = match map.get("enabled") {
        None => None,
        Some(Value::Bool(b)) => Some(*b),
        Some(_) => return Err(format!("server \"{name}\": enabled must be a boolean")),
    };
    let description = match map.get("description") {
        None => None,
        Some(Value::String(s)) => Some(s.clone()),
        Some(_) => return Err(format!("server \"{name}\": description must be a string")),
    };
    let timeout = match map.get("timeout") {
        None => None,
        Some(value) => Some(value.as_f64().filter(|t| *t > 0.0).ok_or_else(|| {
            format!("server \"{name}\": timeout must be a positive number of seconds")
        })?),
    };
    let kind = map.get("type").and_then(Value::as_str);
    if kind == Some("sse") {
        return Err(format!(
            "server \"{name}\": legacy SSE transport is not supported; use the streamable HTTP URL"
        ));
    }
    let base = |transport| McpServerConfig {
        exposure,
        description: description.clone(),
        tool_exposure: tool_exposure.clone(),
        enabled,
        timeout,
        transport,
    };
    if let Some(url) = map.get("url").and_then(Value::as_str) {
        if matches!(kind, None | Some("http") | Some("streamable-http")) {
            let parsed = url::Url::parse(url)
                .ok()
                .filter(|u| u.scheme() == "http" || u.scheme() == "https")
                .ok_or_else(|| format!("server \"{name}\": url must be an http or https URL"))?;
            let headers = match map.get("headers") {
                None => Vec::new(),
                Some(value) => string_pairs(value).ok_or_else(|| {
                    format!("server \"{name}\": headers must map names to strings")
                })?,
            };
            let oauth = match map.get("oauth") {
                None => None,
                Some(value) => {
                    Some(validate_oauth(value).map_err(|e| format!("server \"{name}\": {e}"))?)
                }
            };
            let auth_provider = match map.get("auth") {
                None => None,
                Some(auth) => {
                    let provider = auth
                        .get("provider")
                        .and_then(Value::as_str)
                        .filter(|p| !p.is_empty())
                        .ok_or_else(|| {
                            format!("server \"{name}\": auth.provider must be a provider name")
                        })?;
                    let host = parsed.host_str().unwrap_or_default();
                    if parsed.scheme() != "https" && !LOOPBACK_HOSTS.contains(&host) {
                        return Err(format!("server \"{name}\": auth requires an https URL, or http on localhost, 127.0.0.1, or [::1]"));
                    }
                    Some(provider.to_string())
                }
            };
            return Ok(base(ServerTransport::Http {
                url: url.to_string(),
                headers,
                oauth,
                auth_provider,
            }));
        }
    }
    if let Some(command) = map.get("command").and_then(Value::as_str) {
        if matches!(kind, None | Some("stdio")) {
            let args = match map.get("args") {
                None => Vec::new(),
                Some(Value::Array(items)) => items
                    .iter()
                    .map(|a| a.as_str().map(str::to_string))
                    .collect::<Option<Vec<_>>>()
                    .ok_or_else(|| {
                        format!("server \"{name}\": args must be an array of strings")
                    })?,
                Some(_) => {
                    return Err(format!(
                        "server \"{name}\": args must be an array of strings"
                    ))
                }
            };
            let env = match map.get("env") {
                None => Vec::new(),
                Some(value) => string_pairs(value)
                    .ok_or_else(|| format!("server \"{name}\": env must map names to strings"))?,
            };
            let cwd = match map.get("cwd") {
                None => None,
                Some(Value::String(s)) => Some(s.clone()),
                Some(_) => return Err(format!("server \"{name}\": cwd must be a string")),
            };
            return Ok(base(ServerTransport::Stdio {
                command: command.to_string(),
                args,
                env,
                cwd,
            }));
        }
    }
    Err(format!(
        "server \"{name}\" needs either \"command\" (stdio) or \"url\" (streamable HTTP)"
    ))
}

const OVERRIDE_KEYS: [&str; 3] = ["enabled", "exposure", "toolExposure"];

fn is_override(value: &Map<String, Value>) -> bool {
    !value.contains_key("command") && !value.contains_key("url") && !value.contains_key("type")
}

fn read_config_file(
    path: &Path,
    scope: Scope,
    servers: &mut Vec<(McpServerEntry, Map<String, Value>)>,
    errors: &mut Vec<String>,
    auto_enable_codemode: &mut Option<bool>,
) {
    let Ok(text) = std::fs::read_to_string(path) else {
        return;
    };
    let display = path.display();
    let parsed: Value = match serde_json::from_str(&text) {
        Ok(value) => value,
        Err(err) => {
            errors.push(format!("{display}: {err}"));
            return;
        }
    };
    let entries = match parsed.get("mcpServers") {
        None => Map::new(),
        Some(Value::Object(map)) if parsed.is_object() => map.clone(),
        _ => {
            errors.push(format!(
                "{display}: expected an object with an \"mcpServers\" object"
            ));
            return;
        }
    };
    if !parsed.is_object() {
        errors.push(format!(
            "{display}: expected an object with an \"mcpServers\" object"
        ));
        return;
    }
    match parsed.get("autoEnableCodemode") {
        None => {}
        Some(Value::Bool(enabled)) => *auto_enable_codemode = Some(*enabled),
        Some(_) => errors.push(format!("{display}: autoEnableCodemode must be a boolean")),
    }
    for (name, value) in entries {
        if scope == Scope::Project {
            if let Some(object) = value.as_object().filter(|o| is_override(o)) {
                let base = servers.iter().position(|(entry, _)| entry.name == name);
                let extra: Vec<&String> = object
                    .keys()
                    .filter(|k| !OVERRIDE_KEYS.contains(&k.as_str()))
                    .collect();
                match base {
                    None => errors.push(format!("{display}: server \"{name}\" needs \"command\" or \"url\", or a global server to override")),
                    Some(_) if !extra.is_empty() => errors.push(format!(
                        "{display}: server \"{name}\": an override can only set {}",
                        OVERRIDE_KEYS.join(", ")
                    )),
                    Some(index) => {
                        let mut merged = servers[index].1.clone();
                        for (k, v) in object {
                            merged.insert(k.clone(), v.clone());
                        }
                        match validate_server_config(&name, &Value::Object(merged.clone())) {
                            Ok(config) => {
                                let entry = &mut servers[index];
                                entry.0.config = config;
                                entry.0.override_path = Some(path.to_path_buf());
                                entry.1 = merged;
                            }
                            Err(err) => errors.push(format!("{display}: {err}")),
                        }
                    }
                }
                continue;
            }
        }
        let config = match validate_server_config(&name, &value) {
            Ok(config) => config,
            Err(err) => {
                errors.push(format!("{display}: {err}"));
                continue;
            }
        };
        let namespace = mcp_namespace(&name);
        if let Some((clash, _)) = servers
            .iter()
            .find(|(entry, _)| entry.name != name && mcp_namespace(&entry.name) == namespace)
        {
            errors.push(format!(
                "{display}: server \"{name}\" conflicts with \"{}\"",
                clash.name
            ));
            continue;
        }
        if scope == Scope::Project {
            if let ServerTransport::Http {
                auth_provider: Some(_),
                ..
            } = &config.transport
            {
                errors.push(format!(
                    "{display}: server \"{name}\": auth is only allowed in the global mcp.json"
                ));
                continue;
            }
        }
        let entry = McpServerEntry {
            name: name.clone(),
            config,
            source: path.to_path_buf(),
            scope,
            override_path: None,
        };
        let raw = value.as_object().cloned().unwrap_or_default();
        match servers.iter().position(|(e, _)| e.name == name) {
            Some(index) => servers[index] = (entry, raw),
            None => servers.push((entry, raw)),
        }
    }
}

/// The global config file.
pub fn global_config_path(agent_dir: &Path) -> PathBuf {
    agent_dir.join("mcp.json")
}

/// The project config file.
pub fn project_config_path(cwd: &Path) -> PathBuf {
    cwd.join(CONFIG_DIR_NAME).join("mcp.json")
}

/// Load global and (when trusted) project configuration.
pub fn load_mcp_config(agent_dir: &Path, cwd: &Path, project_trusted: bool) -> LoadedMcpConfig {
    let mut servers = Vec::new();
    let mut errors = Vec::new();
    let mut auto_enable_codemode = None;
    read_config_file(
        &global_config_path(agent_dir),
        Scope::Global,
        &mut servers,
        &mut errors,
        &mut auto_enable_codemode,
    );
    let project_config = project_trusted.then(|| project_config_path(cwd));
    if let Some(path) = &project_config {
        read_config_file(
            path,
            Scope::Project,
            &mut servers,
            &mut errors,
            &mut auto_enable_codemode,
        );
    }
    LoadedMcpConfig {
        servers: servers.into_iter().map(|(entry, _)| entry).collect(),
        auto_enable_codemode,
        errors,
        project_config,
    }
}

/// Read an `mcp.json` (empty when missing), let `edit` change its
/// `mcpServers`, and write it back when `edit` returns true.
fn edit_mcp_servers(
    path: &Path,
    edit: impl FnOnce(&mut Map<String, Value>) -> Result<bool, String>,
) -> Result<(), String> {
    let text = std::fs::read_to_string(path).ok();
    let mut parsed: Value = match &text {
        Some(text) if !text.trim().is_empty() => {
            serde_json::from_str(text).map_err(|e| format!("{}: {e}", path.display()))?
        }
        _ => Value::Object(Map::new()),
    };
    let bad_shape = || {
        format!(
            "{}: expected an object with an \"mcpServers\" object",
            path.display()
        )
    };
    let Some(root) = parsed.as_object_mut() else {
        return Err(bad_shape());
    };
    let mut servers = match root.remove("mcpServers") {
        None => Map::new(),
        Some(Value::Object(map)) => map,
        Some(_) => return Err(bad_shape()),
    };
    let changed = edit(&mut servers)?;
    if !changed {
        return Ok(());
    }
    root.insert("mcpServers".to_string(), Value::Object(servers));
    let indent = text
        .as_deref()
        .and_then(|text| {
            text.lines().find_map(|line| {
                let trimmed = line.trim_start_matches([' ', '\t']);
                (trimmed.len() < line.len() && !trimmed.is_empty())
                    .then(|| line[..line.len() - trimmed.len()].to_string())
            })
        })
        .unwrap_or_else(|| "  ".to_string());
    let mut out = Vec::new();
    let formatter = serde_json::ser::PrettyFormatter::with_indent(indent.as_bytes());
    let mut serializer = serde_json::Serializer::with_formatter(&mut out, formatter);
    serde::Serialize::serialize(&parsed, &mut serializer).map_err(|e| e.to_string())?;
    out.push(b'\n');
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    std::fs::write(path, out).map_err(|e| e.to_string())
}

/// Add or replace a server; returns whether an entry was replaced.
pub fn add_server_config(path: &Path, name: &str, config: Value) -> Result<bool, String> {
    let mut replaced = false;
    edit_mcp_servers(path, |servers| {
        replaced = servers.insert(name.to_string(), config).is_some();
        Ok(true)
    })?;
    Ok(replaced)
}

/// Remove a server; returns false when the file does not define it.
pub fn remove_server_config(path: &Path, name: &str) -> Result<bool, String> {
    if !path.exists() {
        return Ok(false);
    }
    let mut removed = false;
    edit_mcp_servers(path, |servers| {
        removed = servers.remove(name).is_some();
        Ok(removed)
    })?;
    Ok(removed)
}

/// Change `enabled` / `exposure` of a server in the file that defines or
/// overrides it. With `as_override`, a missing entry is added as an
/// override. Default values remove the key unless the entry is an override.
pub fn update_server_config(
    path: &Path,
    name: &str,
    enabled: Option<bool>,
    exposure: Option<Exposure>,
    as_override: bool,
) -> Result<(), String> {
    edit_mcp_servers(path, |servers| {
        if !servers.contains_key(name) && as_override {
            servers.insert(name.to_string(), Value::Object(Map::new()));
        }
        let Some(Value::Object(server)) = servers.get_mut(name) else {
            return Err(format!(
                "{} does not define MCP server \"{name}\"",
                path.display()
            ));
        };
        let keep_defaults = is_override(server);
        if let Some(enabled) = enabled {
            if enabled && !keep_defaults {
                server.remove("enabled");
            } else {
                server.insert("enabled".to_string(), Value::Bool(enabled));
            }
        }
        if let Some(exposure) = exposure {
            if exposure == Exposure::Codemode && !keep_defaults {
                server.remove("exposure");
            } else {
                server.insert(
                    "exposure".to_string(),
                    Value::String(exposure.as_str().to_string()),
                );
            }
        }
        Ok(true)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn validates_stdio_and_http() {
        let stdio =
            validate_server_config("fs", &json!({"command": "npx", "args": ["-y"]})).unwrap();
        assert!(matches!(stdio.transport, ServerTransport::Stdio { .. }));
        let http = validate_server_config("docs", &json!({"url": "https://x.dev/mcp"})).unwrap();
        assert_eq!(http.oauth_url(), Some("https://x.dev/mcp"));
        assert!(validate_server_config("bad name", &json!({})).is_err());
        assert!(validate_server_config("x", &json!({"type": "sse", "url": "https://a"})).is_err());
    }

    #[test]
    fn tool_exposure_prefers_exact_names() {
        let config = validate_server_config(
            "s",
            &json!({"command": "x", "exposure": "hidden", "toolExposure": {"get_*": "direct", "get_one": "deferred"}}),
        )
        .unwrap();
        assert_eq!(config.tool_exposure("get_one"), Exposure::Deferred);
        assert_eq!(config.tool_exposure("get_two"), Exposure::Direct);
        assert_eq!(config.tool_exposure("other"), Exposure::Hidden);
    }
}
