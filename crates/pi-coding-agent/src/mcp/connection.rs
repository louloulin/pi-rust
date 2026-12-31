//! One configured server: lazy connect, reconnect after a drop, OAuth
//! hand-off. Port of `McpServerConnection` in `extensions/mcp/runtime.ts`.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};
use std::time::Duration;

use serde_json::{json, Value};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::client::{McpClient, RequestOptions};
use super::config::{McpServerEntry, ServerTransport};
use super::oauth::{
    CredentialStore, OAuthAuthProvider, OAuthChallenge, OAuthSettings, ProviderTokenAuth,
};
use super::protocol::{CallToolResult, McpError, McpTool};
use super::transport::{
    AuthProvider, HttpOptions, HttpTransport, StdioOptions, StdioTransport, Transport,
};
use super::ProviderTokenFn;

/// Delays between connection attempts to an HTTP server after a transient
/// failure.
const CONNECT_RETRY_DELAYS: [Duration; 2] =
    [Duration::from_millis(250), Duration::from_millis(1_000)];

/// Connection state, as `/mcp` shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerState {
    /// Connecting.
    Connecting,
    /// Connected; tools are known.
    Connected,
    /// The connection dropped; the next call reconnects.
    Disconnected,
    /// The server needs an OAuth sign-in.
    NeedsAuth,
    /// The last attempt failed.
    Failed,
    /// Shut down.
    Closed,
}

impl ServerState {
    /// Display name.
    pub fn as_str(self) -> &'static str {
        match self {
            ServerState::Connecting => "connecting",
            ServerState::Connected => "connected",
            ServerState::Disconnected => "disconnected",
            ServerState::NeedsAuth => "needs-auth",
            ServerState::Failed => "failed",
            ServerState::Closed => "closed",
        }
    }
}

/// Snapshot of a connection.
#[derive(Debug, Clone)]
pub struct ConnectionStatus {
    /// State.
    pub state: ServerState,
    /// Last error.
    pub error: Option<String>,
    /// Tools the server offers.
    pub tools: Vec<McpTool>,
    /// Whether the server offers resources.
    pub has_resources: bool,
    /// Server instructions.
    pub instructions: Option<String>,
}

/// A configured server and its (lazily opened) client.
pub struct McpServerConnection {
    /// The config entry.
    pub entry: McpServerEntry,
    cwd: PathBuf,
    agent_dir: PathBuf,
    status: parking_lot::Mutex<ConnectionStatus>,
    client: parking_lot::Mutex<Option<Arc<McpClient>>>,
    opening: tokio::sync::Mutex<()>,
    shutdown: CancellationToken,
    auth: Option<Arc<dyn AuthProvider>>,
    /// Last OAuth challenge from the server.
    pub challenge: Arc<parking_lot::Mutex<Option<OAuthChallenge>>>,
    credentials: CredentialStore,
    weak: Weak<McpServerConnection>,
}

fn expand_home(value: &str) -> String {
    let home = crate::paths::home_dir();
    match (value, home) {
        ("~", Some(home)) => home.display().to_string(),
        (v, Some(home)) if v.starts_with("~/") => home.join(&v[2..]).display().to_string(),
        (v, _) => v.to_string(),
    }
}

impl McpServerConnection {
    /// A connection for `entry`; nothing connects until [`Self::get_client`].
    pub fn new(
        entry: McpServerEntry,
        cwd: &Path,
        agent_dir: &Path,
        credentials: CredentialStore,
        provider_token: Option<ProviderTokenFn>,
    ) -> Arc<Self> {
        let challenge: Arc<parking_lot::Mutex<Option<OAuthChallenge>>> = Arc::default();
        let auth: Option<Arc<dyn AuthProvider>> = match &entry.config.transport {
            ServerTransport::Http {
                url,
                auth_provider: Some(provider),
                ..
            } => {
                let _ = url;
                let provider = provider.clone();
                let lookup = provider_token.clone();
                Some(Arc::new(ProviderTokenAuth {
                    token: Arc::new(move || {
                        let provider = provider.clone();
                        let lookup = lookup.clone();
                        Box::pin(async move {
                            match lookup {
                                Some(lookup) => lookup(provider).await,
                                None => None,
                            }
                        })
                    }),
                }))
            }
            _ => entry.config.oauth_url().map(|url| {
                let oauth = match &entry.config.transport {
                    ServerTransport::Http { oauth, .. } => oauth.clone(),
                    ServerTransport::Stdio { .. } => None,
                };
                let name = entry.name.clone();
                Arc::new(OAuthAuthProvider::new(
                    url,
                    credentials.for_server(&entry.name, url),
                    Arc::new(move || OAuthSettings::from_config(oauth.as_ref(), &name)),
                    challenge.clone(),
                )) as Arc<dyn AuthProvider>
            }),
        };
        Arc::new_cyclic(|weak| Self {
            entry,
            cwd: cwd.to_path_buf(),
            agent_dir: agent_dir.to_path_buf(),
            status: parking_lot::Mutex::new(ConnectionStatus {
                state: ServerState::Connecting,
                error: None,
                tools: Vec::new(),
                has_resources: false,
                instructions: None,
            }),
            client: parking_lot::Mutex::new(None),
            opening: tokio::sync::Mutex::new(()),
            shutdown: CancellationToken::new(),
            auth,
            challenge,
            credentials,
            weak: weak.clone(),
        })
    }

    /// Server name.
    pub fn name(&self) -> &str {
        &self.entry.name
    }

    /// Current status.
    pub fn status(&self) -> ConnectionStatus {
        self.status.lock().clone()
    }

    /// Request timeout.
    pub fn timeout(&self) -> Duration {
        self.entry.config.timeout()
    }

    /// The server URL when it authenticates with OAuth.
    pub fn oauth_url(&self) -> Option<String> {
        self.entry.config.oauth_url().map(str::to_string)
    }

    /// Resolved OAuth settings.
    pub fn oauth_settings(&self) -> Result<OAuthSettings, String> {
        let oauth = match &self.entry.config.transport {
            ServerTransport::Http { oauth, .. } => oauth.as_ref(),
            ServerTransport::Stdio { .. } => None,
        };
        OAuthSettings::from_config(oauth, &self.entry.name)
    }

    /// The credential store this connection reads.
    pub fn credentials(&self) -> &CredentialStore {
        &self.credentials
    }

    fn sign_in_message(&self) -> String {
        let provider = match &self.entry.config.transport {
            ServerTransport::Http { auth_provider, .. } => auth_provider.clone(),
            ServerTransport::Stdio { .. } => None,
        };
        match provider {
            Some(provider) => format!(
                "MCP server \"{}\" requires sign-in. Run /login {provider} to sign in.",
                self.entry.name
            ),
            None => format!(
                "MCP server \"{}\" requires sign-in. Run /mcp login {} or `pi mcp login {}`.",
                self.entry.name, self.entry.name, self.entry.name
            ),
        }
    }

    fn needs_sign_in(&self, error: &McpError) -> bool {
        matches!(error, McpError::SignInRequired)
            || (self.auth.is_some() && matches!(error, McpError::AuthRequired { .. }))
    }

    fn set_state(&self, state: ServerState, error: Option<String>) {
        let mut status = self.status.lock();
        status.state = state;
        status.error = error;
    }

    /// The connected client, connecting first when needed.
    pub async fn get_client(&self) -> Result<Arc<McpClient>, String> {
        if self.shutdown.is_cancelled() {
            return Err(format!("MCP server \"{}\" is shut down", self.entry.name));
        }
        if let Some(client) = self.current_client() {
            return Ok(client);
        }
        let _guard = self.opening.lock().await;
        if let Some(client) = self.current_client() {
            return Ok(client);
        }
        self.set_state(ServerState::Connecting, None);
        let http = matches!(self.entry.config.transport, ServerTransport::Http { .. });
        let mut attempt = 0;
        loop {
            match self.connect_once().await {
                Ok(client) => return Ok(client),
                Err((error, stderr)) => {
                    let delay = if http {
                        CONNECT_RETRY_DELAYS.get(attempt)
                    } else {
                        None
                    };
                    attempt += 1;
                    match delay {
                        Some(delay) if error.is_transient() && !self.shutdown.is_cancelled() => {
                            tokio::select! {
                                _ = tokio::time::sleep(*delay) => {}
                                _ = self.shutdown.cancelled() => {
                                    return Err(self.connect_failed(&error, stderr));
                                }
                            }
                        }
                        _ => return Err(self.connect_failed(&error, stderr)),
                    }
                }
            }
        }
    }

    fn current_client(&self) -> Option<Arc<McpClient>> {
        self.client
            .lock()
            .as_ref()
            .filter(|client| client.is_connected())
            .cloned()
    }

    fn connect_failed(&self, error: &McpError, stderr: Option<String>) -> String {
        if self.needs_sign_in(error) && !self.shutdown.is_cancelled() {
            self.set_state(ServerState::NeedsAuth, None);
            return self.sign_in_message();
        }
        let message = match stderr {
            Some(stderr) => format!("{error}\n{stderr}"),
            None => error.to_string(),
        };
        let state = if self.shutdown.is_cancelled() {
            ServerState::Closed
        } else {
            ServerState::Failed
        };
        self.set_state(state, Some(message.clone()));
        format!(
            "MCP server \"{}\" failed to connect: {message}",
            self.entry.name
        )
    }

    fn create_transport(
        &self,
        events: mpsc::UnboundedSender<super::transport::TransportEvent>,
    ) -> Result<Arc<dyn Transport>, McpError> {
        let name = &self.entry.name;
        match &self.entry.config.transport {
            ServerTransport::Stdio {
                command,
                args,
                env,
                cwd,
            } => {
                let mut resolved = Vec::new();
                for (key, value) in env {
                    resolved.push((
                        key.clone(),
                        super::resolve_config_value(
                            value,
                            &format!("MCP server \"{name}\" env \"{key}\""),
                        )
                        .map_err(McpError::Other)?,
                    ));
                }
                let options = StdioOptions {
                    command: expand_home(command),
                    args: args.iter().map(|a| expand_home(a)).collect(),
                    cwd: self.cwd.join(expand_home(cwd.as_deref().unwrap_or("."))),
                    env: resolved,
                };
                Ok(Arc::new(StdioTransport::start(&options, events)?))
            }
            ServerTransport::Http { url, headers, .. } => {
                let mut resolved = Vec::new();
                for (key, value) in headers {
                    resolved.push((
                        key.clone(),
                        super::resolve_config_value(
                            value,
                            &format!("MCP server \"{name}\" header \"{key}\""),
                        )
                        .map_err(McpError::Other)?,
                    ));
                }
                Ok(Arc::new(HttpTransport::new(
                    HttpOptions {
                        url: url.clone(),
                        headers: resolved,
                        auth: self.auth.clone(),
                    },
                    events,
                )?))
            }
        }
    }

    async fn connect_once(&self) -> Result<Arc<McpClient>, (McpError, Option<String>)> {
        let (events_tx, events_rx) = mpsc::unbounded_channel();
        let transport = self.create_transport(events_tx).map_err(|e| (e, None))?;
        let (notify_tx, notify_rx) = mpsc::unbounded_channel();
        let cwd_url = url::Url::from_directory_path(&self.cwd)
            .map(|u| u.to_string().trim_end_matches('/').to_string())
            .unwrap_or_else(|_| format!("file://{}", self.cwd.display()));
        let root_name = self
            .cwd
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        let roots = vec![json!({ "uri": cwd_url, "name": root_name })];
        let connect = McpClient::connect(
            transport.clone(),
            events_rx,
            notify_tx,
            roots,
            self.timeout(),
        );
        let client = tokio::select! {
            result = connect => result,
            _ = self.shutdown.cancelled() => Err(McpError::Other("shut down while connecting".to_string())),
        };
        let client = match client {
            Ok(client) => client,
            Err(error) => {
                transport.close().await;
                return Err((error, transport.stderr_tail()));
            }
        };
        let tools = if client
            .capabilities
            .get("tools")
            .is_some_and(|v| !v.is_null())
        {
            match client.list_tools().await {
                Ok(tools) => tools,
                Err(error) => {
                    client.close().await;
                    return Err((error, transport.stderr_tail()));
                }
            }
        } else {
            Vec::new()
        };
        if self.shutdown.is_cancelled() || !client.is_connected() {
            client.close().await;
            return Err((
                McpError::Other("connection closed during setup".to_string()),
                transport.stderr_tail(),
            ));
        }
        let client = Arc::new(client);
        *self.client.lock() = Some(client.clone());
        {
            let mut status = self.status.lock();
            status.state = ServerState::Connected;
            status.error = None;
            status.tools = tools;
            status.has_resources = client
                .capabilities
                .get("resources")
                .is_some_and(|v| !v.is_null());
            status.instructions = client.instructions.clone();
        }
        self.watch_client(&client, notify_rx);
        Ok(client)
    }

    /// Follow the client's notifications (tool list changes, log messages)
    /// and its close.
    fn watch_client(
        &self,
        client: &Arc<McpClient>,
        mut notifications: mpsc::UnboundedReceiver<(String, Value)>,
    ) {
        let weak = self.weak.clone();
        let watched = Arc::downgrade(client);
        let log_path = self.agent_dir.join("mcp.log");
        let server = self.entry.name.clone();
        tokio::spawn(async move {
            while let Some((method, params)) = notifications.recv().await {
                match method.as_str() {
                    "notifications/tools/list_changed" => {
                        let (Some(this), Some(client)) = (weak.upgrade(), watched.upgrade()) else {
                            return;
                        };
                        this.refresh_tools(&client).await;
                    }
                    "notifications/message" => write_log(&log_path, &server, &params),
                    _ => {}
                }
            }
        });
        let weak = self.weak.clone();
        let watched = Arc::downgrade(client);
        let mut closed = client.closed_watch();
        tokio::spawn(async move {
            while !*closed.borrow() {
                if closed.changed().await.is_err() {
                    break;
                }
            }
            let (Some(this), Some(client)) = (weak.upgrade(), watched.upgrade()) else {
                return;
            };
            let current = this
                .client
                .lock()
                .as_ref()
                .is_some_and(|c| Arc::ptr_eq(c, &client));
            if !current || this.shutdown.is_cancelled() {
                return;
            }
            *this.client.lock() = None;
            let stderr = client.transport().stderr_tail();
            this.set_state(
                ServerState::Disconnected,
                Some(match stderr {
                    Some(stderr) => format!("Connection closed\n{stderr}"),
                    None => "Connection closed".to_string(),
                }),
            );
        });
    }

    async fn refresh_tools(&self, client: &Arc<McpClient>) {
        match client.list_tools().await {
            Ok(tools) => {
                let current = self
                    .client
                    .lock()
                    .as_ref()
                    .is_some_and(|c| Arc::ptr_eq(c, client));
                if current {
                    self.status.lock().tools = tools;
                }
            }
            Err(error) => {
                self.status.lock().error = Some(format!("Failed to refresh tools: {error}"));
            }
        }
    }

    /// Run a request, reconnecting when needed. Read-only requests are
    /// retried once after a transient HTTP error; tool calls are not.
    async fn with_client<T, F, Fut>(&self, read_only: bool, run: F) -> Result<T, McpError>
    where
        F: Fn(Arc<McpClient>) -> Fut,
        Fut: Future<Output = Result<T, McpError>>,
    {
        let mut attempt = 1;
        loop {
            let client = self.get_client().await.map_err(McpError::Other)?;
            match run(client.clone()).await {
                Ok(value) => return Ok(value),
                Err(error)
                    if read_only
                        && attempt == 1
                        && matches!(error, McpError::Http { .. })
                        && error.is_transient() =>
                {
                    tokio::time::sleep(CONNECT_RETRY_DELAYS[0]).await;
                }
                Err(McpError::SessionExpired) if attempt == 1 => {
                    // The server no longer knows the session; it did not run
                    // the request. Retry once on a new session.
                    let mut current = self.client.lock();
                    if current.as_ref().is_some_and(|c| Arc::ptr_eq(c, &client)) {
                        *current = None;
                    }
                }
                Err(error) if self.needs_sign_in(&error) => {
                    self.drop_client(&client).await;
                    self.set_state(ServerState::NeedsAuth, None);
                    return Err(McpError::Other(self.sign_in_message()));
                }
                Err(error) => return Err(error),
            }
            attempt += 1;
        }
    }

    async fn drop_client(&self, client: &Arc<McpClient>) {
        {
            let mut current = self.client.lock();
            if current.as_ref().is_some_and(|c| Arc::ptr_eq(c, client)) {
                *current = None;
            }
        }
        client.close().await;
    }

    /// Call a tool.
    pub async fn call_tool(
        &self,
        name: &str,
        arguments: Value,
        cancel: CancellationToken,
    ) -> Result<CallToolResult, McpError> {
        let timeout = self.timeout();
        self.with_client(false, |client| {
            let arguments = arguments.clone();
            let cancel = cancel.clone();
            async move {
                // A progress channel makes the client send a progress token,
                // so progress notifications reset the timeout.
                let (progress_tx, _progress_rx) = mpsc::unbounded_channel();
                client
                    .call_tool(
                        name,
                        arguments,
                        RequestOptions {
                            timeout: Some(timeout),
                            cancel: Some(cancel),
                            progress: Some(progress_tx),
                        },
                    )
                    .await
            }
        })
        .await
    }

    fn request_options(&self, cancel: &CancellationToken) -> RequestOptions {
        RequestOptions {
            timeout: Some(self.timeout()),
            cancel: Some(cancel.clone()),
            progress: None,
        }
    }

    /// One page of resources.
    pub async fn resources_page(
        &self,
        cursor: Option<String>,
        cancel: &CancellationToken,
    ) -> Result<(Vec<Value>, Option<String>), McpError> {
        let options = self.request_options(cancel);
        self.with_client(true, |client| {
            let options = options.clone();
            let cursor = cursor.clone();
            async move { client.list_resources_page(cursor.as_deref(), options).await }
        })
        .await
    }

    /// One page of resource templates.
    pub async fn resource_templates_page(
        &self,
        cursor: Option<String>,
        cancel: &CancellationToken,
    ) -> Result<(Vec<Value>, Option<String>), McpError> {
        let options = self.request_options(cancel);
        self.with_client(true, |client| {
            let options = options.clone();
            let cursor = cursor.clone();
            async move {
                client
                    .list_resource_templates_page(cursor.as_deref(), options)
                    .await
            }
        })
        .await
    }

    /// Every resource.
    pub async fn all_resources(&self, cancel: &CancellationToken) -> Result<Vec<Value>, McpError> {
        let options = self.request_options(cancel);
        self.with_client(true, |client| {
            let options = options.clone();
            async move { client.list_resources(options).await }
        })
        .await
    }

    /// Every resource template.
    pub async fn all_resource_templates(
        &self,
        cancel: &CancellationToken,
    ) -> Result<Vec<Value>, McpError> {
        let options = self.request_options(cancel);
        self.with_client(true, |client| {
            let options = options.clone();
            async move { client.list_resource_templates(options).await }
        })
        .await
    }

    /// Read a resource's contents.
    pub async fn read_resource(
        &self,
        uri: &str,
        cancel: &CancellationToken,
    ) -> Result<Vec<Value>, McpError> {
        let options = self.request_options(cancel);
        self.with_client(true, |client| {
            let options = options.clone();
            async move { client.read_resource(uri, options).await }
        })
        .await
    }

    /// Connect again with fresh credentials.
    pub async fn reconnect(&self) -> Result<(), String> {
        {
            let _guard = self.opening.lock().await;
            let client = self.client.lock().take();
            if let Some(client) = client {
                client.close().await;
            }
        }
        self.get_client().await.map(|_| ())
    }

    /// Disconnect after the stored credentials were removed.
    pub async fn sign_out(&self) {
        let _guard = self.opening.lock().await;
        let client = self.client.lock().take();
        if let Some(client) = client {
            client.close().await;
        }
        if !self.shutdown.is_cancelled() {
            self.set_state(ServerState::NeedsAuth, None);
        }
    }

    /// Shut down; resolves once the transport is closed.
    pub async fn close(&self) {
        self.shutdown.cancel();
        self.set_state(ServerState::Closed, None);
        let client = self.client.lock().take();
        if let Some(client) = client {
            client.close().await;
        }
    }
}

/// Append a server log message (`notifications/message`) to `mcp.log`.
fn write_log(path: &Path, server: &str, params: &Value) {
    use std::io::Write as _;
    let level = params
        .get("level")
        .and_then(Value::as_str)
        .unwrap_or("info");
    let data = match params.get("data") {
        Some(Value::String(s)) => s.clone(),
        Some(other) => other.to_string(),
        None => String::new(),
    };
    let line = format!(
        "{} [{server}] {level}: {data}\n",
        chrono::Utc::now().to_rfc3339()
    );
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = file.write_all(line.as_bytes());
    }
}
