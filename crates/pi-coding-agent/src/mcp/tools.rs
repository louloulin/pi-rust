//! MCP tools as [`AgentTool`]s: one adapter per server tool
//! (`mcp__<server>__<tool>`) and the three resource tools. Port of
//! `extensions/mcp/tools.ts` and `extensions/mcp/resources.ts`.
//!
//! Results become text and images for the model. Text over 20KB keeps its
//! start and end with the middle cut out, and the full text is saved to a
//! temp file the model can read. Binary resources other than images are
//! saved to temp files too.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use pi_protocol::Content;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

use super::config::Exposure;
use super::connection::McpServerConnection;
use super::protocol::{block_to_content, CallToolResult, McpError, McpTool};
use crate::tools::{AbortLike, AgentTool, ToolContext, ToolError, ToolOutput};

/// Provider tool names are limited to 64 characters of `[A-Za-z0-9_-]`.
const MAX_TOOL_NAME_LENGTH: usize = 64;
/// Model-facing text beyond this is cut in the middle.
pub const MCP_OUTPUT_MAX_BYTES: usize = 20 * 1024;

/// `list_mcp_resources`.
pub const LIST_MCP_RESOURCES_TOOL: &str = "list_mcp_resources";
/// `list_mcp_resource_templates`.
pub const LIST_MCP_RESOURCE_TEMPLATES_TOOL: &str = "list_mcp_resource_templates";
/// `read_mcp_resource`.
pub const READ_MCP_RESOURCE_TOOL: &str = "read_mcp_resource";

/// `mcp__<server>__<tool>`, sanitized to `[A-Za-z0-9_]` and shortened with a
/// hash suffix when too long or when `is_taken` reports a clash.
pub fn create_mcp_tool_name(server: &str, tool: &str, is_taken: impl Fn(&str) -> bool) -> String {
    let name: String = format!("mcp__{server}__{tool}")
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if name.len() <= MAX_TOOL_NAME_LENGTH && !is_taken(&name) {
        return name;
    }
    let digest = Sha256::digest(format!("{server}\0{tool}").as_bytes());
    let hash: String = digest.iter().take(4).map(|b| format!("{b:02x}")).collect();
    // A short name that only clashed keeps all of itself.
    let keep = (MAX_TOOL_NAME_LENGTH - hash.len() - 1).min(name.len());
    format!("{}_{hash}", &name[..keep])
}

/// Run `work` until it finishes or `abort` fires.
pub(crate) fn cancel_token_for(
    abort: &AbortLike,
) -> (CancellationToken, tokio::task::JoinHandle<()>) {
    let token = CancellationToken::new();
    let watcher_token = token.clone();
    let abort = abort.clone();
    let watcher = tokio::spawn(async move {
        loop {
            if abort.is_cancelled() {
                watcher_token.cancel();
                return;
            }
            if watcher_token.is_cancelled() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    });
    (token, watcher)
}

fn map_error(error: McpError) -> ToolError {
    match error {
        McpError::Aborted => ToolError::Aborted,
        other => ToolError::Execution(other.to_string()),
    }
}

fn text_of(content: &[Content]) -> String {
    content
        .iter()
        .filter_map(|block| match block {
            Content::Text(text) => Some(text.text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn save_temp(data: &[u8], extension: &str) -> Result<String, String> {
    let path = std::env::temp_dir().join(format!(
        "pi-mcp-{}{extension}",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::write(&path, data).map_err(|e| e.to_string())?;
    Ok(path.display().to_string())
}

/// Keep model-facing text within [`MCP_OUTPUT_MAX_BYTES`]; returns the
/// content and the path of the full output when it was cut.
pub fn limit_content(content: Vec<Content>) -> (Vec<Content>, Option<String>) {
    let combined = text_of(&content);
    if combined.len() <= MCP_OUTPUT_MAX_BYTES {
        return (content, None);
    }
    let half = MCP_OUTPUT_MAX_BYTES / 2;
    let mut head_end = half;
    while !combined.is_char_boundary(head_end) {
        head_end -= 1;
    }
    let mut tail_start = combined.len() - half;
    while !combined.is_char_boundary(tail_start) {
        tail_start += 1;
    }
    let removed = tail_start - head_end;
    let truncated = format!(
        "{}\n…{} tokens truncated…\n{}",
        &combined[..head_end],
        removed.div_ceil(4),
        &combined[tail_start..]
    );
    let (where_, path) = match save_temp(combined.as_bytes(), ".txt") {
        Ok(path) => (
            format!("[Full output: {path} (read it with offset/limit)]"),
            Some(path),
        ),
        Err(err) => (format!("[Could not save the full output: {err}]"), None),
    };
    let text = format!(
        "Warning: truncated output (original token count: {})\nTotal output lines: {}\n\n{truncated}\n\n{where_}",
        combined.len().div_ceil(4),
        combined.lines().count()
    );
    let mut out = vec![Content::text(text)];
    out.extend(
        content
            .into_iter()
            .filter(|b| matches!(b, Content::Image(_))),
    );
    (out, path)
}

fn is_text_mime(mime: Option<&str>) -> bool {
    let Some(mime) = mime else { return false };
    let kind = mime
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    kind.starts_with("text/")
        || kind == "application/json"
        || kind.ends_with("+json")
        || kind.ends_with("+xml")
}

fn extension_of(uri: &str) -> String {
    let path = url::Url::parse(uri)
        .map(|u| u.path().to_string())
        .unwrap_or_else(|_| uri.to_string());
    match path.rfind('.') {
        Some(index)
            if path.len() - index <= 9
                && path.len() - index > 1
                && path[index + 1..].chars().all(|c| c.is_ascii_alphanumeric()) =>
        {
            path[index..].to_string()
        }
        _ => ".bin".to_string(),
    }
}

/// Model content of one block of `server`'s result.
fn block_content(server: &str, block: &Value, readable_resources: bool) -> Content {
    let field = |v: &Value, key: &str| v.get(key).and_then(Value::as_str).map(str::to_string);
    match block.get("type").and_then(Value::as_str) {
        Some("resource_link") => {
            let mut details = Vec::new();
            if let Some(mime) = field(block, "mimeType") {
                details.push(mime);
            }
            if let Some(size) = block.get("size").and_then(Value::as_u64) {
                details.push(crate::tools::truncate::format_size(size as usize));
            }
            let read = if readable_resources {
                format!(". Read it with {READ_MCP_RESOURCE_TOOL} (server \"{server}\")")
            } else {
                String::new()
            };
            let description = field(block, "description")
                .map(|d| format!(": {d}"))
                .unwrap_or_default();
            let title = field(block, "title")
                .or_else(|| field(block, "name"))
                .unwrap_or_default();
            Content::text(format!(
                "[Resource {} \"{title}\"{}{description}{read}]",
                field(block, "uri").unwrap_or_default(),
                if details.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", details.join(", "))
                }
            ))
        }
        Some("resource") => {
            let resource = block.get("resource").cloned().unwrap_or(Value::Null);
            let mime = field(&resource, "mimeType");
            if let Some(blob) = field(&resource, "blob") {
                if !mime.as_deref().is_some_and(|m| m.starts_with("image/")) {
                    let uri = field(&resource, "uri").unwrap_or_default();
                    let data = STANDARD.decode(blob.as_bytes()).unwrap_or_default();
                    if is_text_mime(mime.as_deref()) {
                        return Content::text(String::from_utf8_lossy(&data).to_string());
                    }
                    let kind = format!(
                        "{}, {}",
                        mime.as_deref().unwrap_or("unknown type"),
                        crate::tools::truncate::format_size(data.len())
                    );
                    return match save_temp(&data, &extension_of(&uri)) {
                        Ok(path) => Content::text(format!(
                            "[Binary resource {uri} ({kind}) saved to {path}]"
                        )),
                        Err(err) => Content::text(format!(
                            "[Binary resource {uri} ({kind}) could not be saved: {err}]"
                        )),
                    };
                }
            }
            block_to_content(block)
        }
        _ => block_to_content(block),
    }
}

/// Convert a `tools/call` result for the model.
pub fn convert_result(
    server: &str,
    tool: &str,
    result: &CallToolResult,
    readable_resources: bool,
) -> Result<ToolOutput, ToolError> {
    let mut content: Vec<Content> = if result.content.is_empty() {
        super::protocol::to_llm_content(result)
    } else {
        result
            .content
            .iter()
            .map(|block| block_content(server, block, readable_resources))
            .collect()
    };
    if result.is_error && text_of(&content).is_empty() {
        content.push(Content::text(format!(
            "MCP tool {server}/{tool} returned an error"
        )));
    }
    let (content, full_output_path) = limit_content(content);
    let mut details = json!({ "server": server, "tool": tool });
    if let Some(path) = full_output_path {
        details["fullOutputPath"] = json!(path);
    }
    if let Some(structured) = &result.structured_content {
        details["structuredContent"] = structured.clone();
    }
    if result.is_error {
        return Err(ToolError::Failure {
            message: text_of(&content),
            details: Some(details),
        });
    }
    Ok(ToolOutput {
        content,
        details: Some(details),
    })
}

/// Tool input schemas must be objects with `properties`.
fn to_parameters(schema: &Value) -> Value {
    let mut schema = schema.clone();
    if let Value::Object(map) = &mut schema {
        map.entry("type").or_insert_with(|| json!("object"));
        map.entry("properties").or_insert_with(|| json!({}));
    }
    schema
}

/// One MCP server tool, as the model calls it.
pub struct McpToolAdapter {
    name: String,
    label: String,
    description: String,
    parameters: Value,
    /// Server name.
    pub server: String,
    /// Tool name on the server.
    pub tool: String,
    /// Configured exposure.
    pub exposure: Exposure,
    connection: Arc<McpServerConnection>,
    readable_resources: bool,
}

impl McpToolAdapter {
    /// Adapter for `tool` of `connection`, registered as `name`.
    pub fn new(
        name: String,
        tool: &McpTool,
        exposure: Exposure,
        connection: Arc<McpServerConnection>,
        readable_resources: bool,
    ) -> Self {
        let server = connection.name().to_string();
        let title = tool.title.clone().or_else(|| {
            tool.annotations
                .as_ref()
                .and_then(|a| a.get("title"))
                .and_then(Value::as_str)
                .map(str::to_string)
        });
        let description = tool
            .description
            .as_deref()
            .map(str::trim)
            .filter(|d| !d.is_empty())
            .map(str::to_string)
            .or(title)
            .unwrap_or_else(|| format!("MCP tool {} from server {server}", tool.name));
        Self {
            name,
            label: format!("{server}/{}", tool.name),
            description,
            parameters: to_parameters(&tool.input_schema),
            server,
            tool: tool.name.clone(),
            exposure,
            connection,
            readable_resources,
        }
    }
}

#[async_trait]
impl AgentTool for McpToolAdapter {
    fn name(&self) -> &str {
        &self.name
    }

    fn label(&self) -> &str {
        &self.label
    }

    fn description(&self) -> &str {
        &self.description
    }

    fn parameters(&self) -> Value {
        self.parameters.clone()
    }

    async fn execute(&self, args: Value, abort: AbortLike) -> Result<ToolOutput, ToolError> {
        let arguments = if args.is_null() { json!({}) } else { args };
        let (cancel, watcher) = cancel_token_for(&abort);
        let result = self
            .connection
            .call_tool(&self.tool, arguments, cancel.clone())
            .await;
        cancel.cancel();
        watcher.abort();
        let result = result.map_err(map_error)?;
        convert_result(&self.server, &self.tool, &result, self.readable_resources)
    }

    async fn execute_with_context(
        &self,
        args: Value,
        ctx: ToolContext,
    ) -> Result<ToolOutput, ToolError> {
        self.execute(args, ctx.abort).await
    }
}

// ---------------------------------------------------------------------------
// Resource tools
// ---------------------------------------------------------------------------

/// Which resource tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResourceToolKind {
    /// `list_mcp_resources`.
    List,
    /// `list_mcp_resource_templates`.
    ListTemplates,
    /// `read_mcp_resource`.
    Read,
}

impl ResourceToolKind {
    /// Every kind.
    pub const ALL: [ResourceToolKind; 3] = [Self::List, Self::ListTemplates, Self::Read];

    /// Tool name.
    pub fn name(self) -> &'static str {
        match self {
            Self::List => LIST_MCP_RESOURCES_TOOL,
            Self::ListTemplates => LIST_MCP_RESOURCE_TEMPLATES_TOOL,
            Self::Read => READ_MCP_RESOURCE_TOOL,
        }
    }
}

/// Servers the resource tools reach, at call time.
pub type ResourceServers = Arc<dyn Fn() -> Vec<Arc<McpServerConnection>> + Send + Sync>;

/// One of the resource tools.
pub struct ResourceTool {
    kind: ResourceToolKind,
    servers: ResourceServers,
}

impl ResourceTool {
    /// The tool of `kind` over `servers`.
    pub fn new(kind: ResourceToolKind, servers: ResourceServers) -> Self {
        Self { kind, servers }
    }

    fn find_server(&self, name: &str) -> Result<Arc<McpServerConnection>, ToolError> {
        let servers = (self.servers)();
        if let Some(server) = servers.iter().find(|s| s.name() == name) {
            return Ok(server.clone());
        }
        let available: Vec<&str> = servers.iter().map(|s| s.name()).collect();
        Err(ToolError::Execution(format!(
            "MCP server \"{name}\" has no resources{}",
            if available.is_empty() {
                String::new()
            } else {
                format!(". Servers with resources: {}", available.join(", "))
            }
        )))
    }

    async fn list(&self, args: &Value, cancel: &CancellationToken) -> Result<Value, ToolError> {
        let key = if self.kind == ResourceToolKind::List {
            "resources"
        } else {
            "resourceTemplates"
        };
        let server = string_arg(args, "server")?;
        let cursor = string_arg(args, "cursor")?;
        if let Some(server_name) = server {
            let server = self.find_server(&server_name)?;
            let (items, next) = if self.kind == ResourceToolKind::List {
                server.resources_page(cursor, cancel).await
            } else {
                server.resource_templates_page(cursor, cancel).await
            }
            .map_err(map_error)?;
            let mut out = json!({
                "server": server.name(),
                key: listed(server.name(), items),
            });
            if let Some(next) = next {
                out["nextCursor"] = json!(next);
            }
            return Ok(out);
        }
        if cursor.is_some() {
            return Err(ToolError::InvalidArguments(
                "cursor can only be used when a server is specified".to_string(),
            ));
        }
        let mut servers = (self.servers)();
        servers.sort_by(|a, b| a.name().cmp(b.name()));
        let kind = self.kind;
        let results = futures::future::join_all(servers.iter().map(|server| async move {
            if kind == ResourceToolKind::List {
                server.all_resources(cancel).await
            } else {
                server.all_resource_templates(cancel).await
            }
        }))
        .await;
        let mut items = Vec::new();
        let mut errors = Vec::new();
        for (server, result) in servers.iter().zip(results) {
            match result {
                Ok(found) => items.extend(listed(server.name(), found)),
                Err(err) => {
                    errors.push(json!({ "server": server.name(), "error": err.to_string() }))
                }
            }
        }
        let mut out = json!({ key: items });
        if !errors.is_empty() {
            out["errors"] = Value::Array(errors);
        }
        Ok(out)
    }

    async fn read(
        &self,
        args: &Value,
        cancel: &CancellationToken,
    ) -> Result<ToolOutput, ToolError> {
        let server = string_arg(args, "server")?
            .ok_or_else(|| ToolError::InvalidArguments("server must be provided".to_string()))?;
        let uri = string_arg(args, "uri")?
            .ok_or_else(|| ToolError::InvalidArguments("uri must be provided".to_string()))?;
        let server = self.find_server(&server)?;
        let contents = server
            .read_resource(&uri, cancel)
            .await
            .map_err(map_error)?;
        let mut content = Vec::new();
        for item in &contents {
            if contents.len() > 1 {
                content.push(Content::text(format!(
                    "{}:",
                    item.get("uri").and_then(Value::as_str).unwrap_or_default()
                )));
            }
            content.push(block_content(
                server.name(),
                &json!({ "type": "resource", "resource": item }),
                true,
            ));
        }
        if content.is_empty() {
            content.push(Content::text(format!("Resource {uri} is empty.")));
        }
        let (content, path) = limit_content(content);
        let mut details = json!({ "server": server.name(), "tool": READ_MCP_RESOURCE_TOOL });
        if let Some(path) = path {
            details["fullOutputPath"] = json!(path);
        }
        Ok(ToolOutput {
            content,
            details: Some(details),
        })
    }
}

fn string_arg(args: &Value, key: &str) -> Result<Option<String>, ToolError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok((!s.trim().is_empty()).then(|| s.trim().to_string())),
        Some(_) => Err(ToolError::InvalidArguments(format!(
            "{key} must be a string"
        ))),
    }
}

/// Listed items tagged with their server, without `_meta`, icons and MCP
/// App resources.
fn listed(server: &str, items: Vec<Value>) -> Vec<Value> {
    items
        .into_iter()
        .filter(|item| {
            let uri = item
                .get("uri")
                .or_else(|| item.get("uriTemplate"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            let mime = item
                .get("mimeType")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_ascii_lowercase();
            !uri.starts_with("ui://")
                && !mime.replace(' ', "").contains("profile=mcp-app")
                && !mime.replace(' ', "").contains("profile=\"mcp-app\"")
        })
        .map(|item| {
            let mut out = serde_json::Map::new();
            out.insert("server".to_string(), json!(server));
            if let Value::Object(map) = item {
                for (k, v) in map {
                    if k != "_meta" && k != "icons" {
                        out.insert(k, v);
                    }
                }
            }
            Value::Object(out)
        })
        .collect()
}

#[async_trait]
impl AgentTool for ResourceTool {
    fn name(&self) -> &str {
        self.kind.name()
    }

    fn label(&self) -> &str {
        self.kind.name()
    }

    fn description(&self) -> &str {
        match self.kind {
            ResourceToolKind::List => "Lists resources provided by MCP servers. Resources allow servers to share data that provides context to language models, such as files, database schemas, or application-specific information. Prefer resources over web search when possible.",
            ResourceToolKind::ListTemplates => "Lists resource templates provided by MCP servers. Parameterized resource templates allow servers to share data that takes parameters and provides context to language models, such as files, database schemas, or application-specific information. Prefer resource templates over web search when possible.",
            ResourceToolKind::Read => "Read a specific resource from an MCP server given the server name and resource URI.",
        }
    }

    fn parameters(&self) -> Value {
        match self.kind {
            ResourceToolKind::Read => json!({
                "type": "object",
                "properties": {
                    "server": { "type": "string", "description": "MCP server name exactly as configured. Must match the 'server' field returned by list_mcp_resources." },
                    "uri": { "type": "string", "description": "Resource URI to read. Must be one of the URIs returned by list_mcp_resources." },
                },
                "required": ["server", "uri"],
                "additionalProperties": false,
            }),
            _ => json!({
                "type": "object",
                "properties": {
                    "server": { "type": "string", "description": "MCP server name. Omit to list every server with resources." },
                    "cursor": { "type": "string", "description": "Opaque cursor from a previous call with the same server; omit for the first page." },
                },
                "additionalProperties": false,
            }),
        }
    }

    async fn execute(&self, args: Value, abort: AbortLike) -> Result<ToolOutput, ToolError> {
        let (cancel, watcher) = cancel_token_for(&abort);
        let result = match self.kind {
            ResourceToolKind::Read => self.read(&args, &cancel).await,
            _ => match self.list(&args, &cancel).await {
                Ok(payload) => {
                    let server = string_arg(&args, "server")
                        .ok()
                        .flatten()
                        .unwrap_or_default();
                    let (content, path) = limit_content(vec![Content::text(payload.to_string())]);
                    let mut details = json!({ "server": server, "tool": self.kind.name() });
                    if let Some(path) = path {
                        details["fullOutputPath"] = json!(path);
                    }
                    Ok(ToolOutput {
                        content,
                        details: Some(details),
                    })
                }
                Err(err) => Err(err),
            },
        };
        cancel.cancel();
        watcher.abort();
        result
    }

    async fn execute_with_context(
        &self,
        args: Value,
        ctx: ToolContext,
    ) -> Result<ToolOutput, ToolError> {
        self.execute(args, ctx.abort).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_names_are_sanitized_and_bounded() {
        assert_eq!(
            create_mcp_tool_name("my-server", "get.item", |_| false),
            "mcp__my_server__get_item"
        );
        let long = create_mcp_tool_name("server", &"x".repeat(80), |_| false);
        assert_eq!(long.len(), MAX_TOOL_NAME_LENGTH);
        let taken = create_mcp_tool_name("s", "t", |_| true);
        assert!(taken.starts_with("mcp__s__t_"));
    }

    #[test]
    fn long_text_is_cut_in_the_middle() {
        let text = "a".repeat(MCP_OUTPUT_MAX_BYTES * 2);
        let (content, path) = limit_content(vec![Content::text(text)]);
        assert!(text_of(&content).contains("truncated"));
        if let Some(path) = path {
            let _ = std::fs::remove_file(path);
        }
    }
}
