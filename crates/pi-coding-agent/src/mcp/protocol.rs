//! MCP wire types: JSON-RPC 2.0 framing, errors, and the slice of the MCP
//! schema the client reads (port of `packages/mcp/src/protocol/*`).

use pi_protocol::{Content, ImageContent};
use serde::Deserialize;
use serde_json::{json, Value};

/// Protocol version the client asks for.
pub const LATEST_PROTOCOL_VERSION: &str = "2025-11-25";

/// Versions the client accepts from a server.
pub const SUPPORTED_PROTOCOL_VERSIONS: [&str; 4] = [
    LATEST_PROTOCOL_VERSION,
    "2025-06-18",
    "2025-03-26",
    "2024-11-05",
];

/// JSON-RPC error codes.
pub mod codes {
    /// Invalid request.
    pub const INVALID_REQUEST: i64 = -32600;
    /// Method not found.
    pub const METHOD_NOT_FOUND: i64 = -32601;
    /// Internal error.
    pub const INTERNAL_ERROR: i64 = -32603;
}

/// Errors of the MCP client and its transports.
#[derive(Debug, Clone, thiserror::Error)]
pub enum McpError {
    /// A JSON-RPC error response.
    #[error("{message}")]
    Rpc {
        /// JSON-RPC error code.
        code: i64,
        /// Error message.
        message: String,
    },
    /// The connection closed.
    #[error("MCP connection closed")]
    Closed,
    /// No response within the timeout.
    #[error("MCP request timed out after {0}ms")]
    Timeout(u64),
    /// The caller cancelled the request.
    #[error("MCP request aborted")]
    Aborted,
    /// HTTP 401 from a streamable HTTP server.
    #[error("MCP server requires authentication")]
    AuthRequired {
        /// The `WWW-Authenticate` header.
        www_authenticate: Option<String>,
    },
    /// HTTP 404 for a session the server no longer knows.
    #[error("MCP session expired")]
    SessionExpired,
    /// Any other unsuccessful HTTP status.
    #[error("{message}")]
    Http {
        /// HTTP status.
        status: u16,
        /// Description including a body excerpt.
        message: String,
    },
    /// Network failure (connection refused, reset, DNS).
    #[error("{0}")]
    Network(String),
    /// The OAuth credentials cannot be refreshed; the user has to sign in.
    #[error("MCP server requires sign-in")]
    SignInRequired,
    /// Anything else (spawn failure, invalid message, …).
    #[error("{0}")]
    Other(String),
}

impl McpError {
    /// Network failures and overloaded or restarting servers.
    pub fn is_transient(&self) -> bool {
        match self {
            McpError::Http { status, .. } => {
                *status == 408 || *status == 429 || (*status >= 500 && *status != 501)
            }
            McpError::Network(_) => true,
            _ => false,
        }
    }
}

/// A message received from a server, classified.
#[derive(Debug, Clone)]
pub enum Incoming {
    /// A response to one of our requests.
    Response {
        /// Request id.
        id: Value,
        /// `result` or the error.
        result: Result<Value, McpError>,
    },
    /// A request from the server.
    Request {
        /// Request id.
        id: Value,
        /// Method.
        method: String,
        /// Params.
        params: Value,
    },
    /// A notification from the server.
    Notification {
        /// Method.
        method: String,
        /// Params.
        params: Value,
    },
}

fn is_id(value: &Value) -> bool {
    value.is_string() || value.as_f64().is_some_and(f64::is_finite)
}

/// Classify a JSON-RPC message (upstream `parseJsonRpcMessage`).
pub fn parse_message(value: Value) -> Result<Incoming, McpError> {
    let invalid = || McpError::Rpc {
        code: codes::INVALID_REQUEST,
        message: "Invalid JSON-RPC message".to_string(),
    };
    let Value::Object(map) = value else {
        return Err(invalid());
    };
    if map.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Err(invalid());
    }
    let method = map
        .get("method")
        .and_then(Value::as_str)
        .map(str::to_string);
    let params = map.get("params").cloned().unwrap_or(Value::Null);
    match (map.get("id"), method) {
        (Some(id), Some(method)) if is_id(id) => Ok(Incoming::Request {
            id: id.clone(),
            method,
            params,
        }),
        (None, Some(method)) => Ok(Incoming::Notification { method, params }),
        (Some(id), None) if is_id(id) => {
            if let Some(result) = map.get("result") {
                if map.contains_key("error") {
                    return Err(invalid());
                }
                return Ok(Incoming::Response {
                    id: id.clone(),
                    result: Ok(result.clone()),
                });
            }
            let error = map
                .get("error")
                .and_then(Value::as_object)
                .ok_or_else(invalid)?;
            let code = error
                .get("code")
                .and_then(Value::as_i64)
                .ok_or_else(invalid)?;
            let message = error
                .get("message")
                .and_then(Value::as_str)
                .ok_or_else(invalid)?
                .to_string();
            Ok(Incoming::Response {
                id: id.clone(),
                result: Err(McpError::Rpc { code, message }),
            })
        }
        _ => Err(invalid()),
    }
}

/// A tool a server offers (`tools/list`).
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpTool {
    /// Tool name as the server knows it.
    pub name: String,
    /// Display title.
    #[serde(default)]
    pub title: Option<String>,
    /// Description.
    #[serde(default)]
    pub description: Option<String>,
    /// JSON Schema of the arguments.
    pub input_schema: Value,
    /// Output schema, when declared.
    #[serde(default)]
    pub output_schema: Option<Value>,
    /// Annotations (`title`, `readOnlyHint`, …).
    #[serde(default)]
    pub annotations: Option<Value>,
}

/// Result of `tools/call`.
#[derive(Debug, Clone, Default)]
pub struct CallToolResult {
    /// Content blocks as sent by the server.
    pub content: Vec<Value>,
    /// `structuredContent`, any JSON value.
    pub structured_content: Option<Value>,
    /// `isError`.
    pub is_error: bool,
}

impl CallToolResult {
    /// Validate a `tools/call` result. A missing `content` is empty.
    pub fn from_value(value: Value) -> Result<Self, McpError> {
        let invalid = || McpError::Rpc {
            code: codes::INVALID_REQUEST,
            message: "Invalid MCP tools/call result".to_string(),
        };
        let Value::Object(map) = value else {
            return Err(invalid());
        };
        let content = match map.get("content") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(items)) => items.clone(),
            Some(_) => return Err(invalid()),
        };
        Ok(Self {
            content,
            structured_content: map.get("structuredContent").cloned(),
            is_error: map.get("isError").and_then(Value::as_bool).unwrap_or(false),
        })
    }

    /// The result without `_meta`, as scripts would see it.
    pub fn to_json(&self) -> Value {
        let mut out = json!({ "content": self.content });
        if let Some(structured) = &self.structured_content {
            out["structuredContent"] = structured.clone();
        }
        if self.is_error {
            out["isError"] = Value::Bool(true);
        }
        out
    }
}

/// Convert one content block into model content (upstream `toLlmContent`):
/// text and images pass through, embedded text resources become text,
/// embedded image resources become images, the rest a short placeholder.
pub fn block_to_content(block: &Value) -> Content {
    let text = |key: &str| block.get(key).and_then(Value::as_str).unwrap_or_default();
    match block
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default()
    {
        "text" => Content::text(text("text")),
        "image" => Content::Image(ImageContent {
            mime_type: text("mimeType").to_string(),
            data: text("data").to_string(),
        }),
        "audio" => Content::text(format!("[audio {} omitted]", text("mimeType"))),
        "resource_link" => Content::text(format!("{}: {}", text("name"), text("uri"))),
        "resource" => {
            let resource = block.get("resource").cloned().unwrap_or(Value::Null);
            let field = |key: &str| resource.get(key).and_then(Value::as_str);
            if let Some(text) = field("text") {
                return Content::text(text);
            }
            let mime = field("mimeType");
            if let (Some(mime), Some(blob)) = (mime, field("blob")) {
                if mime.starts_with("image/") {
                    return Content::Image(ImageContent {
                        mime_type: mime.to_string(),
                        data: blob.to_string(),
                    });
                }
            }
            Content::text(format!(
                "[binary resource {} ({}) omitted]",
                field("uri").unwrap_or_default(),
                mime.unwrap_or("unknown type")
            ))
        }
        other => Content::text(format!("[unsupported MCP content {other}]")),
    }
}

/// Model content of a tool result. Without content blocks, a
/// `structuredContent` becomes its JSON.
pub fn to_llm_content(result: &CallToolResult) -> Vec<Content> {
    let mut content: Vec<Content> = result.content.iter().map(block_to_content).collect();
    if content.is_empty() {
        if let Some(structured) = &result.structured_content {
            content.push(Content::text(
                serde_json::to_string_pretty(structured).unwrap_or_default(),
            ));
        }
    }
    content
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_messages() {
        assert!(matches!(
            parse_message(json!({"jsonrpc":"2.0","id":1,"result":{}})),
            Ok(Incoming::Response { .. })
        ));
        assert!(matches!(
            parse_message(json!({"jsonrpc":"2.0","id":"a","method":"ping"})),
            Ok(Incoming::Request { .. })
        ));
        assert!(matches!(
            parse_message(json!({"jsonrpc":"2.0","method":"notifications/x"})),
            Ok(Incoming::Notification { .. })
        ));
        assert!(parse_message(json!({"id":1})).is_err());
    }

    #[test]
    fn structured_content_fallback() {
        let result = CallToolResult::from_value(json!({"structuredContent": {"a": 1}})).unwrap();
        let content = to_llm_content(&result);
        assert_eq!(content.len(), 1);
    }
}
