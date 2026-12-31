//! The MCP client: JSON-RPC request correlation, the `initialize`
//! handshake, and the typed requests pi uses. Port of
//! `packages/mcp/src/client.ts`.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};
use tokio::sync::{mpsc, oneshot, watch};
use tokio_util::sync::CancellationToken;

use super::protocol::{
    codes, parse_message, CallToolResult, Incoming, McpError, McpTool, LATEST_PROTOCOL_VERSION,
    SUPPORTED_PROTOCOL_VERSIONS,
};
use super::transport::{Transport, TransportEvent};

const MAX_LIST_PAGES: usize = 1_000;

/// A progress notification for a request.
#[derive(Debug, Clone)]
pub struct Progress {
    /// Progress so far.
    pub progress: f64,
    /// Total, when known.
    pub total: Option<f64>,
    /// Message, when sent.
    pub message: Option<String>,
}

/// Options of one request.
#[derive(Default, Clone)]
pub struct RequestOptions {
    /// Timeout; progress notifications reset it.
    pub timeout: Option<Duration>,
    /// Cancels the request (and notifies the server).
    pub cancel: Option<CancellationToken>,
    /// Receives progress notifications.
    pub progress: Option<mpsc::UnboundedSender<Progress>>,
}

struct Pending {
    tx: oneshot::Sender<Result<Value, McpError>>,
    progress: Option<mpsc::UnboundedSender<Progress>>,
    /// Progress notifications reset the timeout through this.
    touched: mpsc::UnboundedSender<()>,
}

/// Shared state between the client and its dispatcher task.
struct Shared {
    pending: parking_lot::Mutex<HashMap<u64, Pending>>,
    closed: AtomicBool,
    closed_tx: watch::Sender<bool>,
    notifications: mpsc::UnboundedSender<(String, Value)>,
    roots: Vec<Value>,
}

impl Shared {
    fn mark_closed(&self) {
        self.closed.store(true, Ordering::SeqCst);
        for (_, pending) in self.pending.lock().drain() {
            let _ = pending.tx.send(Err(McpError::Closed));
        }
        let _ = self.closed_tx.send(true);
    }
}

/// A connected MCP client.
pub struct McpClient {
    transport: Arc<dyn Transport>,
    shared: Arc<Shared>,
    next_id: AtomicU64,
    default_timeout: Duration,
    /// Server capabilities from `initialize`.
    pub capabilities: Value,
    /// Server instructions from `initialize`.
    pub instructions: Option<String>,
    /// Negotiated protocol version.
    pub protocol_version: String,
    /// Server name and version.
    pub server_info: Value,
}

fn id_key(id: &Value) -> Option<u64> {
    id.as_u64()
        .or_else(|| id.as_str().and_then(|s| s.parse().ok()))
}

impl McpClient {
    /// Run the dispatcher over `events`, send `initialize`, and return the
    /// connected client. `notifications` receives every server notification
    /// other than progress and cancellation.
    pub async fn connect(
        transport: Arc<dyn Transport>,
        mut events: mpsc::UnboundedReceiver<TransportEvent>,
        notifications: mpsc::UnboundedSender<(String, Value)>,
        roots: Vec<Value>,
        default_timeout: Duration,
    ) -> Result<Self, McpError> {
        let (closed_tx, _) = watch::channel(false);
        let shared = Arc::new(Shared {
            pending: parking_lot::Mutex::new(HashMap::new()),
            closed: AtomicBool::new(false),
            closed_tx,
            notifications,
            roots,
        });
        let dispatcher_shared = shared.clone();
        let dispatcher_transport = transport.clone();
        tokio::spawn(async move {
            while let Some(event) = events.recv().await {
                match event {
                    TransportEvent::Message(value) => {
                        handle_message(&dispatcher_shared, &dispatcher_transport, value)
                    }
                    TransportEvent::Error(message) => {
                        tracing::debug!(target: "pi_mcp", "transport error: {message}");
                    }
                    TransportEvent::Closed => break,
                }
            }
            dispatcher_shared.mark_closed();
        });

        let mut client = Self {
            transport: transport.clone(),
            shared,
            next_id: AtomicU64::new(1),
            default_timeout,
            capabilities: Value::Null,
            instructions: None,
            protocol_version: LATEST_PROTOCOL_VERSION.to_string(),
            server_info: Value::Null,
        };
        let mut capabilities = json!({});
        if !client.shared.roots.is_empty() {
            capabilities["roots"] = json!({});
        }
        let result = client
            .request_inner(
                "initialize",
                Some(json!({
                    "protocolVersion": LATEST_PROTOCOL_VERSION,
                    "capabilities": capabilities,
                    "clientInfo": { "name": "pi", "version": env!("CARGO_PKG_VERSION") },
                })),
                RequestOptions::default(),
                false,
            )
            .await;
        let result = match result {
            Ok(result) => result,
            Err(err) => {
                client.close().await;
                return Err(err);
            }
        };
        let invalid = || McpError::Rpc {
            code: codes::INVALID_REQUEST,
            message: "Invalid MCP initialize result".to_string(),
        };
        let version = result
            .get("protocolVersion")
            .and_then(Value::as_str)
            .ok_or_else(invalid);
        let version = match version {
            Ok(version) if result.get("capabilities").is_some_and(Value::is_object) => version,
            _ => {
                client.close().await;
                return Err(invalid());
            }
        };
        if !SUPPORTED_PROTOCOL_VERSIONS.contains(&version) {
            client.close().await;
            return Err(McpError::Other(format!(
                "MCP server selected unsupported protocol version {version}"
            )));
        }
        client.protocol_version = version.to_string();
        client.capabilities = result["capabilities"].clone();
        client.server_info = result.get("serverInfo").cloned().unwrap_or(Value::Null);
        client.instructions = result
            .get("instructions")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        transport.set_protocol_version(version);
        if let Err(err) = client.notify("notifications/initialized", None).await {
            client.close().await;
            return Err(err);
        }
        Ok(client)
    }

    /// Whether the connection is still open.
    pub fn is_connected(&self) -> bool {
        !self.shared.closed.load(Ordering::SeqCst)
    }

    /// Resolves once the connection closed.
    pub fn closed_watch(&self) -> watch::Receiver<bool> {
        self.shared.closed_tx.subscribe()
    }

    /// The transport (for stderr of stdio servers).
    pub fn transport(&self) -> &Arc<dyn Transport> {
        &self.transport
    }

    /// Send a notification.
    pub async fn notify(&self, method: &str, params: Option<Value>) -> Result<(), McpError> {
        let mut message = json!({ "jsonrpc": "2.0", "method": method });
        if let Some(params) = params {
            message["params"] = params;
        }
        self.transport.send(message).await
    }

    /// Send a request and wait for its result.
    pub async fn request(
        &self,
        method: &str,
        params: Option<Value>,
        options: RequestOptions,
    ) -> Result<Value, McpError> {
        self.request_inner(method, params, options, true).await
    }

    async fn request_inner(
        &self,
        method: &str,
        params: Option<Value>,
        options: RequestOptions,
        cancellable: bool,
    ) -> Result<Value, McpError> {
        if self.shared.closed.load(Ordering::SeqCst) {
            return Err(McpError::Closed);
        }
        if options.cancel.as_ref().is_some_and(|c| c.is_cancelled()) {
            return Err(McpError::Aborted);
        }
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let mut params = params;
        if options.progress.is_some() {
            let mut object = match params.take() {
                Some(Value::Object(object)) => object,
                _ => serde_json::Map::new(),
            };
            let mut meta = match object.remove("_meta") {
                Some(Value::Object(meta)) => meta,
                _ => serde_json::Map::new(),
            };
            meta.insert("progressToken".to_string(), json!(id));
            object.insert("_meta".to_string(), Value::Object(meta));
            params = Some(Value::Object(object));
        }
        let mut message = json!({ "jsonrpc": "2.0", "id": id, "method": method });
        if let Some(params) = params {
            message["params"] = params;
        }
        let (tx, mut rx) = oneshot::channel();
        let (touched_tx, mut touched_rx) = mpsc::unbounded_channel();
        self.shared.pending.lock().insert(
            id,
            Pending {
                tx,
                progress: options.progress.clone(),
                touched: touched_tx,
            },
        );
        // The send runs on its own task so the timeout and cancellation also
        // cover it (an HTTP POST may hold the whole call), and so it can be
        // aborted once the request settles.
        let transport = self.transport.clone();
        let shared = self.shared.clone();
        let send = tokio::spawn(async move {
            if let Err(err) = transport.send(message).await {
                if let Some(pending) = shared.pending.lock().remove(&id) {
                    let _ = pending.tx.send(Err(err));
                }
            }
        });
        let timeout = options.timeout.unwrap_or(self.default_timeout);
        let cancel = options.cancel.clone().unwrap_or_default();
        let mut deadline = tokio::time::Instant::now() + timeout;
        let outcome = loop {
            tokio::select! {
                result = &mut rx => {
                    break result.unwrap_or(Err(McpError::Closed));
                }
                Some(()) = touched_rx.recv() => {
                    deadline = tokio::time::Instant::now() + timeout;
                }
                _ = tokio::time::sleep_until(deadline) => {
                    break Err(McpError::Timeout(timeout.as_millis() as u64));
                }
                _ = cancel.cancelled() => {
                    break Err(McpError::Aborted);
                }
            }
        };
        let was_pending = self.shared.pending.lock().remove(&id).is_some();
        if outcome.is_err() && was_pending {
            send.abort();
            if cancellable && !self.shared.closed.load(Ordering::SeqCst) {
                let reason = match &outcome {
                    Err(McpError::Timeout(_)) => "Request timed out",
                    _ => "Aborted",
                };
                let transport = self.transport.clone();
                tokio::spawn(async move {
                    let _ = transport
                        .send(json!({
                            "jsonrpc": "2.0",
                            "method": "notifications/cancelled",
                            "params": { "requestId": id, "reason": reason },
                        }))
                        .await;
                });
            }
        }
        outcome
    }

    /// One page of a paginated list.
    async fn list_page(
        &self,
        method: &str,
        key: &str,
        cursor: Option<&str>,
        options: RequestOptions,
    ) -> Result<(Vec<Value>, Option<String>), McpError> {
        let params = cursor.map(|cursor| json!({ "cursor": cursor }));
        let value = self.request(method, params, options).await?;
        let invalid = || McpError::Rpc {
            code: codes::INVALID_REQUEST,
            message: format!("Invalid MCP {method} result"),
        };
        let items = value
            .get(key)
            .and_then(Value::as_array)
            .cloned()
            .ok_or_else(invalid)?;
        let next = match value.get("nextCursor") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) if s.is_empty() => None,
            Some(Value::String(s)) => Some(s.clone()),
            Some(_) => return Err(invalid()),
        };
        Ok((items, next))
    }

    /// Every item of a paginated list method.
    async fn list_all(
        &self,
        method: &str,
        key: &str,
        options: RequestOptions,
    ) -> Result<Vec<Value>, McpError> {
        let mut items = Vec::new();
        let mut cursors = HashSet::new();
        let mut cursor: Option<String> = None;
        for _ in 0..MAX_LIST_PAGES {
            let (page, next) = self
                .list_page(method, key, cursor.as_deref(), options.clone())
                .await?;
            items.extend(page);
            let Some(next) = next else {
                return Ok(items);
            };
            if !cursors.insert(next.clone()) {
                return Err(McpError::Other(format!(
                    "MCP {method} returned duplicate cursor: {next}"
                )));
            }
            cursor = Some(next);
        }
        Err(McpError::Other(format!(
            "MCP {method} exceeded {MAX_LIST_PAGES} pages"
        )))
    }

    /// Every tool the server offers.
    pub async fn list_tools(&self) -> Result<Vec<McpTool>, McpError> {
        let items = self
            .list_all("tools/list", "tools", RequestOptions::default())
            .await?;
        items
            .into_iter()
            .map(|item| {
                serde_json::from_value::<McpTool>(item)
                    .ok()
                    .filter(|tool| tool.input_schema.is_object())
                    .ok_or_else(|| McpError::Rpc {
                        code: codes::INVALID_REQUEST,
                        message: "Invalid entry in MCP tools/list result".to_string(),
                    })
            })
            .collect()
    }

    /// Call a tool.
    pub async fn call_tool(
        &self,
        name: &str,
        arguments: Value,
        options: RequestOptions,
    ) -> Result<CallToolResult, McpError> {
        let value = self
            .request(
                "tools/call",
                Some(json!({ "name": name, "arguments": arguments })),
                options,
            )
            .await?;
        CallToolResult::from_value(value)
    }

    /// One page of resources (`name` defaults to the URI).
    pub async fn list_resources_page(
        &self,
        cursor: Option<&str>,
        options: RequestOptions,
    ) -> Result<(Vec<Value>, Option<String>), McpError> {
        let (items, next) = self
            .list_page("resources/list", "resources", cursor, options)
            .await?;
        Ok((normalize_items(items, "uri")?, next))
    }

    /// Every resource.
    pub async fn list_resources(&self, options: RequestOptions) -> Result<Vec<Value>, McpError> {
        normalize_items(
            self.list_all("resources/list", "resources", options)
                .await?,
            "uri",
        )
    }

    /// One page of resource templates; servers without the method have none.
    pub async fn list_resource_templates_page(
        &self,
        cursor: Option<&str>,
        options: RequestOptions,
    ) -> Result<(Vec<Value>, Option<String>), McpError> {
        match self
            .list_page(
                "resources/templates/list",
                "resourceTemplates",
                cursor,
                options,
            )
            .await
        {
            Ok((items, next)) => Ok((normalize_items(items, "uriTemplate")?, next)),
            Err(McpError::Rpc { code, .. }) if code == codes::METHOD_NOT_FOUND => {
                Ok((Vec::new(), None))
            }
            Err(err) => Err(err),
        }
    }

    /// Every resource template; servers without the method have none.
    pub async fn list_resource_templates(
        &self,
        options: RequestOptions,
    ) -> Result<Vec<Value>, McpError> {
        match self
            .list_all("resources/templates/list", "resourceTemplates", options)
            .await
        {
            Ok(items) => normalize_items(items, "uriTemplate"),
            Err(McpError::Rpc { code, .. }) if code == codes::METHOD_NOT_FOUND => Ok(Vec::new()),
            Err(err) => Err(err),
        }
    }

    /// Read a resource; returns its `contents`.
    pub async fn read_resource(
        &self,
        uri: &str,
        options: RequestOptions,
    ) -> Result<Vec<Value>, McpError> {
        let value = self
            .request("resources/read", Some(json!({ "uri": uri })), options)
            .await?;
        let invalid = || McpError::Rpc {
            code: codes::INVALID_REQUEST,
            message: "Invalid MCP resources/read result".to_string(),
        };
        let contents = value
            .get("contents")
            .and_then(Value::as_array)
            .cloned()
            .ok_or_else(invalid)?;
        for item in &contents {
            let ok = item.get("uri").is_some_and(Value::is_string)
                && (item.get("text").is_some_and(Value::is_string)
                    || item.get("blob").is_some_and(Value::is_string));
            if !ok {
                return Err(invalid());
            }
        }
        Ok(contents)
    }

    /// Close the connection; pending requests fail.
    pub async fn close(&self) {
        self.shared.mark_closed();
        self.transport.close().await;
    }
}

/// Check list entries and default a missing `name` to `fallback_key`.
fn normalize_items(items: Vec<Value>, key: &str) -> Result<Vec<Value>, McpError> {
    items
        .into_iter()
        .map(|mut item| {
            let id = item.get(key).and_then(Value::as_str).map(str::to_string);
            let Some(id) = id else {
                return Err(McpError::Rpc {
                    code: codes::INVALID_REQUEST,
                    message: "Invalid MCP resource entry".to_string(),
                });
            };
            if !item.get("name").is_some_and(Value::is_string) {
                item["name"] = Value::String(id);
            }
            Ok(item)
        })
        .collect()
}

fn handle_message(shared: &Arc<Shared>, transport: &Arc<dyn Transport>, value: Value) {
    let message = match parse_message(value) {
        Ok(message) => message,
        Err(err) => {
            tracing::debug!(target: "pi_mcp", "{err}");
            return;
        }
    };
    match message {
        Incoming::Response { id, result } => {
            let pending = id_key(&id).and_then(|key| shared.pending.lock().remove(&key));
            if let Some(pending) = pending {
                let _ = pending.tx.send(result);
            }
        }
        Incoming::Request { id, method, .. } => {
            let response = match method.as_str() {
                "ping" => json!({ "jsonrpc": "2.0", "id": id, "result": {} }),
                "roots/list" if !shared.roots.is_empty() => {
                    json!({ "jsonrpc": "2.0", "id": id, "result": { "roots": shared.roots } })
                }
                _ => json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": {
                        "code": codes::METHOD_NOT_FOUND,
                        "message": format!("Method not found: {method}"),
                    },
                }),
            };
            let transport = transport.clone();
            tokio::spawn(async move {
                let _ = transport.send(response).await;
            });
        }
        Incoming::Notification { method, params } => {
            if method == "notifications/progress" {
                let token = params.get("progressToken").and_then(id_key);
                let progress = params.get("progress").and_then(Value::as_f64);
                if let (Some(token), Some(progress)) = (token, progress) {
                    let pending = shared.pending.lock();
                    if let Some(entry) = pending.get(&token) {
                        let _ = entry.touched.send(());
                        if let Some(sender) = &entry.progress {
                            let _ = sender.send(Progress {
                                progress,
                                total: params.get("total").and_then(Value::as_f64),
                                message: params
                                    .get("message")
                                    .and_then(Value::as_str)
                                    .map(str::to_string),
                            });
                        }
                    }
                }
                return;
            }
            if method == "notifications/cancelled" {
                return;
            }
            let _ = shared.notifications.send((method, params));
        }
    }
}
