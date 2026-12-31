//! One connection to a pi-env daemon (port of `connection.ts`): the daemon is started lazily on the first request,
//! framed requests and replies travel over its stdin/stdout, and a lost connection is started again on the next
//! request.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use pi_chord::context::AbortSignal;
use serde_json::{Map, Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;
use tokio::sync::{Notify, mpsc, oneshot};
use tokio::task::JoinHandle;

/// Frame types (docs/protocol.md).
const REQUEST: u8 = 1;
const RESULT: u8 = 2;
const ERROR: u8 = 3;
const EVENT: u8 = 4;
const CANCEL: u8 = 5;
const PING: u8 = 6;

const MAX_FRAME: usize = 16 * 1024 * 1024;
const PING_INTERVAL: Duration = Duration::from_secs(5);
/// The daemon pings every five seconds; this much silence means the connection is gone.
const SILENCE_LIMIT: Duration = Duration::from_secs(30);
/// How long starting the daemon and its `hello` may take.
const START_TIMEOUT: Duration = Duration::from_secs(60);

pub type Json = Value;

/// A failure reported by the daemon, with its Node-style code (`RemoteError`).
#[derive(Clone, Debug)]
pub struct RemoteError {
    pub code: String,
    pub message: String,
    pub path: Option<String>,
    /// The error object as the daemon sent it (`lost`, `spillPath`, ...).
    pub fields: Value,
}

impl RemoteError {
    pub fn from_fields(fields: Value) -> Self {
        let message = fields
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("Remote operation failed")
            .to_owned();
        let code = fields
            .get("code")
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_owned();
        let path = fields
            .get("path")
            .and_then(Value::as_str)
            .map(str::to_owned);
        RemoteError {
            code,
            message,
            path,
            fields,
        }
    }

    fn with(code: &str, message: impl Into<String>, lost: bool) -> Self {
        let message = message.into();
        let mut fields = json!({ "code": code, "message": message });
        if lost {
            fields["lost"] = json!(true);
        }
        RemoteError::from_fields(fields)
    }

    /// The connection failed or ended; a request may succeed once it is started again.
    pub fn lost(message: impl Into<String>) -> Self {
        Self::with("unknown", message, true)
    }

    pub fn spawn_error(message: impl Into<String>, lost: bool) -> Self {
        Self::with("spawn_error", message, lost)
    }

    pub fn new(code: &str, message: impl Into<String>) -> Self {
        Self::with(code, message, false)
    }

    /// Whether this error means the connection was lost, not that the daemon refused the request.
    pub fn is_lost(&self) -> bool {
        self.fields.get("lost").and_then(Value::as_bool) == Some(true)
    }
}

impl std::fmt::Display for RemoteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for RemoteError {}

/// Whether an error means the connection was lost (`isConnectionLost`).
pub fn is_connection_lost(error: &RemoteError) -> bool {
    error.is_lost()
}

fn closed() -> RemoteError {
    RemoteError::new("unknown", "Connection closed")
}

/// What `hello` reports about the remote machine.
#[derive(Clone, Debug, PartialEq)]
pub struct RemoteInfo {
    pub protocol: u64,
    pub version: String,
    pub os: String,
    pub arch: String,
    pub home: String,
    pub tmpdir: String,
    /// Path separator: `/`, or `\` on Windows.
    pub separator: String,
    /// The daemon's working directory.
    pub cwd: String,
    /// Windows: per-drive working directories (`C:` to `C:\work`).
    pub drive_cwds: HashMap<String, String>,
    pub pid: u64,
    /// Operations added to protocol 1 that this daemon supports; absent from older daemons.
    pub features: Option<Vec<String>>,
}

impl RemoteInfo {
    fn from_json(json: &Value) -> RemoteInfo {
        let text = |key: &str| {
            json.get(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        RemoteInfo {
            protocol: json.get("protocol").and_then(Value::as_u64).unwrap_or(0),
            version: text("version"),
            os: text("os"),
            arch: text("arch"),
            home: text("home"),
            tmpdir: text("tmpdir"),
            separator: text("separator"),
            cwd: text("cwd"),
            drive_cwds: json
                .get("driveCwds")
                .and_then(Value::as_object)
                .map(|map| {
                    map.iter()
                        .filter_map(|(key, value)| {
                            value.as_str().map(|value| (key.clone(), value.to_owned()))
                        })
                        .collect()
                })
                .unwrap_or_default(),
            pid: json.get("pid").and_then(Value::as_u64).unwrap_or(0),
            features: json.get("features").and_then(Value::as_array).map(|list| {
                list.iter()
                    .filter_map(|value| value.as_str().map(str::to_owned))
                    .collect()
            }),
        }
    }
}

/// Node's names for the daemon's system and architecture, which `hello` reports in Rust's spelling (`nodePlatform`).
pub fn node_platform(os: &str, arch: &str) -> (String, String) {
    let platform = match os {
        "windows" => "win32",
        "macos" => "darwin",
        other => other,
    };
    let arch = match arch {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        "x86" => "ia32",
        other => other,
    };
    (platform.to_owned(), arch.to_owned())
}

pub type LogCallback = Arc<dyn Fn(&str) + Send + Sync>;
pub type CommandFuture = Pin<Box<dyn Future<Output = Result<Vec<String>, String>> + Send>>;

/// The command that starts the daemon, before its `serve --token <hex>` arguments.
#[derive(Clone)]
pub enum DaemonCommand {
    Fixed(Vec<String>),
    /// Computed at each start (detecting and deploying first, for example); its failure fails that start and the
    /// next request tries again.
    Dynamic(Arc<dyn Fn() -> CommandFuture + Send + Sync>),
}

#[derive(Clone)]
pub struct ConnectionOptions {
    pub command: DaemonCommand,
    /// Receives the daemon's and the transport's diagnostic output.
    pub on_log: Option<LogCallback>,
}

impl ConnectionOptions {
    pub fn fixed(command: Vec<String>) -> Self {
        ConnectionOptions {
            command: DaemonCommand::Fixed(command),
            on_log: None,
        }
    }
}

#[derive(Debug)]
pub struct Reply {
    pub json: Value,
    pub payload: Vec<u8>,
    /// The daemon session that answered; handles from it are only valid while it lives.
    pub session: u64,
}

pub type EventCallback = Arc<dyn Fn(&Value, &[u8]) + Send + Sync>;

#[derive(Default)]
pub struct RequestOptions {
    pub payload: Vec<u8>,
    /// Aborting sends `cancel`; the request still settles with the daemon's result or error.
    pub signal: Option<AbortSignal>,
    /// Progress events of the request, such as `exec` output.
    pub on_event: Option<EventCallback>,
    /// The request's id and session, for `kill`.
    pub on_start: Option<Box<dyn FnOnce(u32, u64) + Send>>,
    /// Only run in this daemon session, for requests on handles it opened.
    pub session: Option<u64>,
}

struct Pending {
    tx: oneshot::Sender<Result<Reply, RemoteError>>,
    on_event: Option<EventCallback>,
}

fn frame(kind: u8, id: u32, json: &Value, payload: &[u8]) -> Vec<u8> {
    let body = serde_json::to_vec(json).unwrap_or_else(|_| b"{}".to_vec());
    let mut out = Vec::with_capacity(13 + body.len() + payload.len());
    out.extend_from_slice(&((9 + body.len() + payload.len()) as u32).to_be_bytes());
    out.push(kind);
    out.extend_from_slice(&id.to_be_bytes());
    out.extend_from_slice(&(body.len() as u32).to_be_bytes());
    out.extend_from_slice(&body);
    out.extend_from_slice(payload);
    out
}

/// One running daemon.
struct Session {
    id: u64,
    live: AtomicBool,
    ready: AtomicBool,
    next_id: AtomicU32,
    pending: Mutex<HashMap<u32, Pending>>,
    writer: Mutex<Option<mpsc::UnboundedSender<Vec<u8>>>>,
    kill: Notify,
    tasks: Mutex<Vec<JoinHandle<()>>>,
    last_seen: Mutex<Instant>,
    info: OnceLock<Arc<RemoteInfo>>,
}

impl Session {
    fn write(&self, data: Vec<u8>) {
        if !self.live.load(Ordering::SeqCst) {
            return;
        }
        if let Some(writer) = self.writer.lock().unwrap().as_ref() {
            let _ = writer.send(data);
        }
    }

    fn teardown(&self, error: RemoteError) {
        if !self.live.swap(false, Ordering::SeqCst) {
            return;
        }
        for task in self.tasks.lock().unwrap().drain(..) {
            task.abort();
        }
        // Dropping the sender ends the writer task, which closes the daemon's stdin.
        self.writer.lock().unwrap().take();
        self.kill.notify_one();
        let pending: Vec<Pending> = self
            .pending
            .lock()
            .unwrap()
            .drain()
            .map(|(_, pending)| pending)
            .collect();
        for request in pending {
            let _ = request.tx.send(Err(error.clone()));
        }
    }

    fn dispatch(&self, kind: u8, id: u32, json: Value, payload: Vec<u8>) {
        if kind == EVENT {
            let callback = self
                .pending
                .lock()
                .unwrap()
                .get(&id)
                .and_then(|pending| pending.on_event.clone());
            if let Some(callback) = callback {
                callback(&json, &payload);
            }
            return;
        }
        if kind != RESULT && kind != ERROR {
            return;
        }
        let Some(pending) = self.pending.lock().unwrap().remove(&id) else {
            return;
        };
        let reply = if kind == RESULT {
            Ok(Reply {
                json,
                payload,
                session: self.id,
            })
        } else {
            Err(RemoteError::from_fields(json))
        };
        let _ = pending.tx.send(reply);
    }

    /// Register a request and write its frame; returns its id and the reply channel.
    fn submit(
        &self,
        op: &str,
        json: Value,
        payload: &[u8],
        on_event: Option<EventCallback>,
        on_start: Option<Box<dyn FnOnce(u32, u64) + Send>>,
    ) -> Result<(u32, oneshot::Receiver<Result<Reply, RemoteError>>), RemoteError> {
        if !self.live.load(Ordering::SeqCst) {
            return Err(RemoteError::lost("pi-env connection lost"));
        }
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        self.pending
            .lock()
            .unwrap()
            .insert(id, Pending { tx, on_event });
        if let Some(on_start) = on_start {
            on_start(id, self.id);
        }
        let mut object = match json {
            Value::Object(map) => map,
            _ => Map::new(),
        };
        object.insert("op".to_owned(), json!(op));
        self.write(frame(REQUEST, id, &Value::Object(object), payload));
        Ok((id, rx))
    }
}

/// One connection to a pi-env daemon. Requests in flight when it is lost fail with code `unknown`; for mutations
/// their outcome is then unknown.
pub struct Connection {
    options: ConnectionOptions,
    current: Mutex<Option<Arc<Session>>>,
    start_lock: tokio::sync::Mutex<()>,
    sessions: AtomicU64,
    closed: AtomicBool,
}

impl Connection {
    pub fn new(options: ConnectionOptions) -> Arc<Connection> {
        Arc::new(Connection {
            options,
            current: Mutex::new(None),
            start_lock: tokio::sync::Mutex::new(()),
            sessions: AtomicU64::new(0),
            closed: AtomicBool::new(false),
        })
    }

    /// A connection that starts the daemon binary at `program`.
    pub fn from_program(program: impl Into<String>) -> Arc<Connection> {
        Connection::new(ConnectionOptions::fixed(vec![program.into()]))
    }

    /// Connect if needed and return what the daemon reported about its machine.
    pub async fn info(&self) -> Result<Arc<RemoteInfo>, RemoteError> {
        let session = self.connect().await?;
        Ok(session
            .info
            .get()
            .cloned()
            .expect("a connected session has info"))
    }

    /// Connect if needed and return the live session's id.
    pub async fn session(&self) -> Result<u64, RemoteError> {
        Ok(self.connect().await?.id)
    }

    pub async fn request(
        &self,
        op: &str,
        json: Value,
        mut options: RequestOptions,
    ) -> Result<Reply, RemoteError> {
        let session = match options.session {
            Some(wanted) => {
                let current = self.current.lock().unwrap().clone();
                match current {
                    Some(current)
                        if current.id == wanted && current.live.load(Ordering::SeqCst) =>
                    {
                        current
                    }
                    _ => return Err(RemoteError::lost("pi-env connection lost")),
                }
            }
            None => self.connect().await?,
        };
        let payload = std::mem::take(&mut options.payload);
        let (id, mut rx) = session.submit(
            op,
            json,
            &payload,
            options.on_event.take(),
            options.on_start.take(),
        )?;
        let signal = options.signal;
        let mut cancel_sent = false;
        loop {
            let aborted = async {
                match &signal {
                    Some(signal) if !cancel_sent => {
                        signal.wait().await;
                    }
                    _ => std::future::pending::<()>().await,
                }
            };
            tokio::select! {
                reply = &mut rx => return reply.unwrap_or_else(|_| Err(RemoteError::lost("pi-env connection lost"))),
                _ = aborted => {
                    cancel_sent = true;
                    session.write(frame(CANCEL, id, &json!({}), &[]));
                }
            }
        }
    }

    /// Write a request now and return the channel of its answer: frames of calls made one after another reach the
    /// daemon in call order (chunked writes, terminal keystrokes). Fails unless `session` is the live session.
    pub fn send_on_session(
        &self,
        op: &str,
        json: Value,
        payload: &[u8],
        session: u64,
    ) -> Result<oneshot::Receiver<Result<Reply, RemoteError>>, RemoteError> {
        let current = self.current.lock().unwrap().clone();
        match current {
            Some(current) if current.id == session && current.live.load(Ordering::SeqCst) => {
                current
                    .submit(op, json, payload, None, None)
                    .map(|(_, rx)| rx)
            }
            _ => Err(RemoteError::lost("pi-env connection lost")),
        }
    }

    /// Like `send_on_session`, without waiting for or needing the answer (keystrokes of a terminal).
    pub fn fire(&self, op: &str, json: Value, payload: &[u8], session: u64) {
        let _ = self.send_on_session(op, json, payload, session);
    }

    /// Stop the daemon; it kills everything it started.
    pub fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        let current = self.current.lock().unwrap().take();
        if let Some(session) = current {
            session.teardown(closed());
        }
    }

    /// Kill one `exec` without aborting it.
    pub fn kill(&self, id: u32, session: u64) {
        let current = self.current.lock().unwrap().clone();
        if let Some(current) = current {
            if current.id == session && current.live.load(Ordering::SeqCst) {
                current.write(frame(CANCEL, id, &json!({ "mode": "kill" }), &[]));
            }
        }
    }

    async fn connect(&self) -> Result<Arc<Session>, RemoteError> {
        if self.closed.load(Ordering::SeqCst) {
            return Err(closed());
        }
        if let Some(session) = self.live_session() {
            return Ok(session);
        }
        let _guard = self.start_lock.lock().await;
        if self.closed.load(Ordering::SeqCst) {
            return Err(closed());
        }
        if let Some(session) = self.live_session() {
            return Ok(session);
        }
        // A failed start is not remembered: the next request tries again.
        let session = self.start().await?;
        *self.current.lock().unwrap() = Some(session.clone());
        Ok(session)
    }

    fn live_session(&self) -> Option<Arc<Session>> {
        let current = self.current.lock().unwrap().clone();
        current.filter(|session| session.live.load(Ordering::SeqCst))
    }

    async fn start(&self) -> Result<Arc<Session>, RemoteError> {
        let command = match &self.options.command {
            DaemonCommand::Fixed(command) => command.clone(),
            DaemonCommand::Dynamic(compute) => compute()
                .await
                .map_err(|message| RemoteError::spawn_error(message, true))?,
        };
        if self.closed.load(Ordering::SeqCst) {
            return Err(closed());
        }
        let Some((program, args)) = command.split_first() else {
            return Err(RemoteError::spawn_error("No daemon command", false));
        };
        let token = random_token();
        let mut child = Command::new(program)
            .args(args)
            .arg("serve")
            .arg("--token")
            .arg(&token)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|error| RemoteError::spawn_error(error.to_string(), true))?;
        let mut stdin = child.stdin.take().expect("piped stdin");
        let mut stdout = child.stdout.take().expect("piped stdout");
        let mut stderr = child.stderr.take().expect("piped stderr");
        let (writer, mut queue) = mpsc::unbounded_channel::<Vec<u8>>();
        let session = Arc::new(Session {
            id: self.sessions.fetch_add(1, Ordering::SeqCst) + 1,
            live: AtomicBool::new(true),
            ready: AtomicBool::new(false),
            next_id: AtomicU32::new(1),
            pending: Mutex::new(HashMap::new()),
            writer: Mutex::new(Some(writer)),
            kill: Notify::new(),
            tasks: Mutex::new(Vec::new()),
            last_seen: Mutex::new(Instant::now()),
            info: OnceLock::new(),
        });
        let mut tasks = Vec::new();
        // Writer.
        tasks.push(tokio::spawn(async move {
            while let Some(data) = queue.recv().await {
                if stdin.write_all(&data).await.is_err() || stdin.flush().await.is_err() {
                    return;
                }
            }
            let _ = stdin.shutdown().await;
        }));
        // Process watcher: kills the daemon on teardown, tears down when it exits.
        {
            let session = session.clone();
            tasks.push(tokio::spawn(async move {
                tokio::select! {
                    status = child.wait() => {
                        let message = if session.ready.load(Ordering::SeqCst) {
                            "pi-env connection lost".to_owned()
                        } else {
                            let code = status.ok().and_then(|status| status.code());
                            match code {
                                Some(code) => format!("pi-env exited with code {code} before it was ready"),
                                None => "pi-env exited before it was ready".to_owned(),
                            }
                        };
                        session.teardown(RemoteError::lost(message));
                    }
                    _ = session.kill.notified() => {
                        let _ = child.kill().await;
                    }
                }
            }));
        }
        // Diagnostics.
        {
            let on_log = self.options.on_log.clone();
            tasks.push(tokio::spawn(async move {
                let mut buffer = vec![0u8; 8192];
                loop {
                    match stderr.read(&mut buffer).await {
                        Ok(0) | Err(_) => return,
                        Ok(read) => {
                            if let Some(on_log) = &on_log {
                                on_log(&String::from_utf8_lossy(&buffer[..read]));
                            }
                        }
                    }
                }
            }));
        }
        // Reader.
        {
            let session = session.clone();
            let on_log = self.options.on_log.clone();
            let marker = format!("PI-ENV {token}\n").into_bytes();
            tasks.push(tokio::spawn(async move {
                let mut buffer: Vec<u8> = Vec::new();
                let mut synced = false;
                let mut chunk = vec![0u8; 256 * 1024];
                loop {
                    let read = match stdout.read(&mut chunk).await {
                        Ok(0) | Err(_) => {
                            session.teardown(RemoteError::lost("pi-env connection lost"));
                            return;
                        }
                        Ok(read) => read,
                    };
                    *session.last_seen.lock().unwrap() = Instant::now();
                    buffer.extend_from_slice(&chunk[..read]);
                    if !synced {
                        // Shell startup files may print before the daemon runs; skip everything before its sync line.
                        match find(&buffer, &marker) {
                            None => {
                                if buffer.len() > 1024 * 1024 {
                                    let keep = buffer.len() - marker.len();
                                    buffer.drain(..keep);
                                }
                                continue;
                            }
                            Some(index) => {
                                let noise =
                                    String::from_utf8_lossy(&buffer[..index]).trim().to_owned();
                                if !noise.is_empty() {
                                    if let Some(on_log) = &on_log {
                                        on_log(&noise);
                                    }
                                }
                                buffer.drain(..index + marker.len());
                                synced = true;
                            }
                        }
                    }
                    let mut offset = 0usize;
                    while buffer.len() - offset >= 4 {
                        let length =
                            u32::from_be_bytes(buffer[offset..offset + 4].try_into().unwrap())
                                as usize;
                        if !(9..=MAX_FRAME).contains(&length) {
                            session.teardown(RemoteError::lost("Corrupt frame from pi-env"));
                            return;
                        }
                        if buffer.len() - offset < 4 + length {
                            break;
                        }
                        let body = &buffer[offset + 4..offset + 4 + length];
                        let kind = body[0];
                        let id = u32::from_be_bytes(body[1..5].try_into().unwrap());
                        let json_length =
                            u32::from_be_bytes(body[5..9].try_into().unwrap()) as usize;
                        let parsed = if 9 + json_length > length {
                            None
                        } else {
                            serde_json::from_slice::<Value>(&body[9..9 + json_length])
                                .ok()
                                .filter(Value::is_object)
                        };
                        let Some(json) = parsed else {
                            session.teardown(RemoteError::lost("Corrupt frame from pi-env"));
                            return;
                        };
                        let payload = body[9 + json_length..].to_vec();
                        offset += 4 + length;
                        session.dispatch(kind, id, json, payload);
                    }
                    buffer.drain(..offset);
                }
            }));
        }
        // Pings and liveness.
        {
            let session = session.clone();
            tasks.push(tokio::spawn(async move {
                loop {
                    tokio::time::sleep(PING_INTERVAL).await;
                    session.write(frame(PING, 0, &json!({}), &[]));
                    if session.last_seen.lock().unwrap().elapsed() > SILENCE_LIMIT {
                        session.teardown(RemoteError::lost("pi-env connection timed out"));
                        return;
                    }
                }
            }));
        }
        session.tasks.lock().unwrap().extend(tasks);
        let hello = async {
            let (_, rx) = session.submit("hello", json!({ "protocol": 1 }), &[], None, None)?;
            rx.await
                .unwrap_or_else(|_| Err(RemoteError::lost("pi-env connection lost")))
        };
        let result = match tokio::time::timeout(START_TIMEOUT, hello).await {
            Ok(result) => result,
            Err(_) => Err(RemoteError::lost(format!(
                "pi-env did not answer within {} s",
                START_TIMEOUT.as_secs()
            ))),
        };
        match result {
            Ok(reply) => {
                if reply.json.get("protocol").and_then(Value::as_u64) != Some(1) {
                    let error = RemoteError::lost(format!(
                        "Unsupported protocol {}",
                        reply.json["protocol"]
                    ));
                    session.teardown(error.clone());
                    return Err(error);
                }
                let _ = session
                    .info
                    .set(Arc::new(RemoteInfo::from_json(&reply.json)));
                session.ready.store(true, Ordering::SeqCst);
                Ok(session)
            }
            Err(error) => {
                session.teardown(error.clone());
                Err(error)
            }
        }
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        if let Some(session) = self.current.lock().unwrap().take() {
            session.teardown(closed());
        }
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn random_token() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}
