//! An `ExecutionEnv` on another machine, reached through a pi-env daemon (port of `remote-env.ts`). Results match
//! `LocalEnv` running on that machine: the daemon performs the system calls, and this module applies Node's path,
//! error and result rules.

use std::collections::{HashMap, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use pi_chord::context::{AbortController, AbortSignal, Context};
use pi_durable::env::{
    BinaryReader, CreateDirOptions, DirPage, DirReader, ExecutionError, ExecutionErrorCode,
    FileContent, FileError, FileErrorCode, FileInfo, FileKind, FileListing, FileSystem,
    FileWatcher, LineScan, ListFilesOptions, OutputStream, RemoveOptions, Shell, ShellCommand,
    ShellExecOptions, ShellExecResult, ShellOutputInfo, ShellOutputSkip, StreamDecoder,
    TempFileOptions, TextLine, TextLineReader, WatchCallback, WatchTarget,
};
use serde_json::{Map, Value, json};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use crate::connection::{
    Connection, RemoteError, RemoteInfo, Reply, RequestOptions, node_platform,
};
use crate::errors::{OpError, abort_check, is_aborted, remote_to_file_error, to_file_error};
use crate::list_files::list_files_over;
use crate::paths::{PathRules, file_url_to_path};
use crate::watch::{RemoteWatchOptions, RemoteWatcher};

const MAX_TIMEOUT_MS: u64 = 2_147_483_647;
/// Bytes per `pread` request of a binary reader; several are in flight at once.
const READ_CHUNK: u64 = 256 * 1024;
const READ_DEPTH: usize = 8;
/// Node's `writeFile` writes at most this much per call and checks for an abort before each.
const WRITE_CHUNK: usize = 512 * 1024;
const WRITE_DEPTH: usize = 8;
/// Node's `readFile`: chunk of known-size reads, chunk of unknown-size reads, and the largest file it reads.
const READ_FILE_CHUNK: u64 = 512 * 1024;
const READ_FILE_UNKNOWN_CHUNK: usize = 64 * 1024;
const READ_FILE_MAX: u64 = (1 << 31) - 1;
/// The line reader's read size.
const LINE_CHUNK: usize = 64 * 1024;

pub struct RemoteExecutionEnvOptions {
    pub connection: Arc<Connection>,
    /// The file namespace: equal ids see the same files (`FileSystem::id`), e.g. `pi-env:<env name>`.
    pub id: String,
    pub cwd: String,
    pub shell_path: Option<String>,
    /// Added to the remote environment of every command that inherits it.
    pub shell_env: HashMap<String, String>,
    /// How the daemon watches.
    pub watch: RemoteWatchOptions,
}

/// Node's path rules of the remote system.
pub async fn remote_path(connection: &Connection) -> Result<PathRules, RemoteError> {
    Ok(rules_of(&*connection.info().await?))
}

fn rules_of(info: &RemoteInfo) -> PathRules {
    if node_platform(&info.os, &info.arch).0 == "win32" {
        PathRules::Win32
    } else {
        PathRules::Posix
    }
}

fn to_info(path: &str, remote: &Value, rules: PathRules) -> Result<FileInfo, FileError> {
    let kind = match remote["kind"].as_str() {
        Some("file") => FileKind::File,
        Some("directory") => FileKind::Directory,
        Some("symlink") => FileKind::Symlink,
        _ => {
            return Err(FileError::new(
                FileErrorCode::Invalid,
                "Unsupported file type",
                Some(path),
            ));
        }
    };
    Ok(FileInfo {
        name: rules.basename(path),
        path: path.to_owned(),
        kind,
        size: remote["size"].as_u64().unwrap_or(0),
        mtime_ms: remote["mtimeSec"].as_f64().unwrap_or(0.0) * 1000.0
            + remote["mtimeNsec"].as_f64().unwrap_or(0.0) / 1e6,
    })
}

fn lost() -> RemoteError {
    RemoteError::lost("pi-env connection lost")
}

fn invalid(message: &str, path: &str) -> FileError {
    FileError::new(FileErrorCode::Invalid, message, Some(path))
}

type ReadResult = Result<Vec<u8>, RemoteError>;

/// A daemon handle: valid only in the session that opened it.
#[derive(Clone)]
struct Handle {
    connection: Arc<Connection>,
    id: u64,
    session: u64,
    path: String,
}

impl Handle {
    async fn request(
        &self,
        op: &str,
        mut json: Value,
        signal: Option<AbortSignal>,
    ) -> Result<Reply, RemoteError> {
        json["handle"] = json!(self.id);
        self.connection
            .request(
                op,
                json,
                RequestOptions {
                    signal,
                    session: Some(self.session),
                    ..Default::default()
                },
            )
            .await
    }

    async fn pread(&self, offset: Option<u64>, length: usize) -> ReadResult {
        let mut json = json!({ "length": length });
        if let Some(offset) = offset {
            json["offset"] = json!(offset);
        }
        Ok(self.request("pread", json, None).await?.payload)
    }

    async fn close(&self) {
        let _ = self.request("close", json!({}), None).await;
    }
}

/// Read `length` bytes from `offset` as consecutive reads of at most `chunk` bytes, several in flight. Ends early at
/// the end of the file. A short read continues from where it ended, as sequential reads would. `Ok(None)`: aborted.
async fn read_range(
    handle: &Handle,
    offset: u64,
    length: u64,
    chunk: u64,
    aborted: &(dyn Fn() -> bool + Sync),
) -> Result<Option<Vec<u8>>, RemoteError> {
    let mut data: Vec<u8> = Vec::new();
    let mut next = offset;
    let mut in_flight: VecDeque<(u64, JoinHandle<ReadResult>)> = VecDeque::new();
    while (data.len() as u64) < length {
        while in_flight.len() < READ_DEPTH && next < offset + length {
            let size = (offset + length - next).min(chunk);
            let reader = handle.clone();
            let at = next;
            in_flight.push_back((
                size,
                tokio::spawn(async move { reader.pread(Some(at), size as usize).await }),
            ));
            next += size;
        }
        let (requested, task) = in_flight.pop_front().expect("a read is in flight");
        let bytes = task.await.unwrap_or_else(|_| Err(lost()))?;
        if aborted() {
            return Ok(None);
        }
        if bytes.is_empty() {
            break;
        }
        let short = (bytes.len() as u64) < requested;
        data.extend_from_slice(&bytes);
        if short {
            // Reads already in flight assumed a full read; continue right after this one.
            in_flight.clear();
            next = offset + data.len() as u64;
        }
    }
    Ok(Some(data))
}

struct RemoteBinaryReader {
    handle: Handle,
    closed: AtomicBool,
}

impl RemoteBinaryReader {
    fn early(&self, context: &Context) -> Result<(), FileError> {
        abort_check(context, Some(&self.handle.path))?;
        if self.closed.load(Ordering::SeqCst) {
            return Err(invalid("Binary reader is closed", &self.handle.path));
        }
        Ok(())
    }
}

#[async_trait]
impl BinaryReader for RemoteBinaryReader {
    async fn info(&self, context: &Context) -> Result<FileInfo, FileError> {
        self.early(context)?;
        let path = &self.handle.path;
        let reply = self
            .handle
            .request("fstat", json!({}), None)
            .await
            .map_err(|e| remote_to_file_error(&e, Some(path)))?;
        let rules = remote_path(&self.handle.connection)
            .await
            .map_err(|e| remote_to_file_error(&e, Some(path)))?;
        to_info(path, &reply.json, rules)
    }

    async fn read(
        &self,
        offset: u64,
        length: usize,
        context: &Context,
    ) -> Result<Vec<u8>, FileError> {
        self.early(context)?;
        let path = &self.handle.path;
        let aborted = || is_aborted(context);
        match read_range(&self.handle, offset, length as u64, READ_CHUNK, &aborted).await {
            Ok(Some(bytes)) => Ok(bytes),
            Ok(None) => Err(FileError::new(
                FileErrorCode::Aborted,
                "aborted",
                Some(path),
            )),
            Err(error) => Err(remote_to_file_error(&error, Some(path))),
        }
    }

    async fn scan_lines(
        &self,
        start_line: u64,
        end_line: Option<u64>,
        context: &Context,
    ) -> Result<LineScan, FileError> {
        self.early(context)?;
        let path = &self.handle.path;
        if end_line.is_some_and(|end| end <= start_line) {
            return Err(invalid("Invalid line range", path));
        }
        let mut json = json!({ "startLine": start_line });
        if let Some(end) = end_line {
            json["endLine"] = json!(end);
        }
        let reply = self
            .handle
            .request("scanLines", json, context.abort_signal().cloned())
            .await
            .map_err(|e| remote_to_file_error(&e, Some(path)))?;
        let field = |key: &str| reply.json[key].as_u64().unwrap_or(0);
        Ok(LineScan {
            newlines: field("newlines"),
            start: field("start"),
            end: field("end"),
            first_line_end: field("firstLineEnd"),
            last_line_start: field("lastLineStart"),
            selected_bytes: field("selectedBytes"),
            first_line_bytes: field("firstLineBytes"),
        })
    }

    async fn close(&self, _context: &Context) {
        if self.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        self.handle.close().await;
    }
}

struct RemoteDirReader {
    handle: Handle,
    done: bool,
    closed: bool,
}

#[async_trait]
impl DirReader for RemoteDirReader {
    async fn next(&mut self, max_entries: usize, context: &Context) -> Result<DirPage, FileError> {
        let path = self.handle.path.clone();
        abort_check(context, Some(&path))?;
        if self.closed {
            return Err(invalid("Directory reader is closed", &path));
        }
        if max_entries == 0 {
            return Err(invalid("maxEntries must be a positive safe integer", &path));
        }
        let mut entries: Vec<FileInfo> = Vec::new();
        let rules = remote_path(&self.handle.connection)
            .await
            .map_err(|e| remote_to_file_error(&e, Some(&path)))?;
        // Count only entries that are part of the listing.
        while !self.done && entries.len() < max_entries {
            let reply = self
                .handle
                .request(
                    "readdir",
                    json!({ "max": max_entries - entries.len() }),
                    None,
                )
                .await
                .map_err(|e| remote_to_file_error(&e, Some(&path)))?;
            abort_check(context, Some(&path))?;
            for entry in reply.json["entries"].as_array().into_iter().flatten() {
                let entry_path = rules.resolve(&path, entry["name"].as_str().unwrap_or(""));
                if let Some(error) = entry.get("error") {
                    // Removed between enumeration and lstat: not part of the listing any more.
                    if error["code"].as_str() == Some("ENOENT") {
                        continue;
                    }
                    return Err(remote_to_file_error(
                        &RemoteError::from_fields(error.clone()),
                        Some(&entry_path),
                    ));
                }
                if let Ok(info) = to_info(&entry_path, &entry["info"], rules) {
                    entries.push(info);
                }
            }
            self.done = reply.json["done"].as_bool() == Some(true);
        }
        Ok(DirPage {
            entries,
            done: self.done,
        })
    }

    async fn close(&mut self, _context: &Context) {
        if self.closed {
            return;
        }
        self.closed = true;
        self.handle.close().await;
    }
}

/// Positional reads of a file opened like `open(path, "r")`.
struct RemoteTextLineReader {
    handle: Handle,
    decoder: StreamDecoder,
    offset: u64,
    buffered: String,
    ended: bool,
    closed: bool,
}

#[async_trait]
impl TextLineReader for RemoteTextLineReader {
    async fn read_line(&mut self, context: &Context) -> Result<Option<TextLine>, FileError> {
        let path = self.handle.path.clone();
        abort_check(context, Some(&path))?;
        if self.closed {
            return Err(invalid("Text line reader is closed", &path));
        }
        loop {
            if let Some(newline) = self.buffered.find('\n') {
                let text = self.buffered[..newline].to_owned();
                self.buffered.drain(..=newline);
                return Ok(Some(TextLine {
                    text,
                    terminated: true,
                }));
            }
            if self.ended {
                if self.buffered.is_empty() {
                    return Ok(None);
                }
                return Ok(Some(TextLine {
                    text: std::mem::take(&mut self.buffered),
                    terminated: false,
                }));
            }
            let bytes = self
                .handle
                .pread(Some(self.offset), LINE_CHUNK)
                .await
                .map_err(|e| remote_to_file_error(&e, Some(&path)))?;
            abort_check(context, Some(&path))?;
            self.offset += bytes.len() as u64;
            if bytes.is_empty() {
                let rest = self.decoder.finish();
                self.buffered.push_str(&rest);
                self.ended = true;
            } else {
                let text = self.decoder.decode(&bytes);
                self.buffered.push_str(&text);
            }
        }
    }

    async fn close(&mut self, _context: &Context) {
        if self.closed {
            return;
        }
        self.closed = true;
        self.buffered.clear();
        self.handle.close().await;
    }
}

pub struct RemoteExecutionEnv {
    id: String,
    cwd: String,
    connection: Arc<Connection>,
    shell_path: Option<String>,
    shell_env: HashMap<String, String>,
    watch_options: RemoteWatchOptions,
    /// Running commands this environment started, for `cleanup()`: request id to session.
    running: Arc<Mutex<HashMap<u32, u64>>>,
}

fn unix_text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

impl RemoteExecutionEnv {
    pub fn new(options: RemoteExecutionEnvOptions) -> Self {
        RemoteExecutionEnv {
            id: options.id,
            cwd: options.cwd,
            connection: options.connection,
            shell_path: options.shell_path,
            shell_env: options.shell_env,
            watch_options: options.watch,
            running: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn connection(&self) -> &Arc<Connection> {
        &self.connection
    }

    /// Node's `resolvePath` on the remote system, with its home directory and working directories.
    async fn resolve(&self, path: &str) -> Result<String, RemoteError> {
        let info = self.connection.info().await?;
        let rules = rules_of(&info);
        let windows = rules == PathRules::Win32;
        let mut normalized = path.to_owned();
        if normalized == "~" {
            normalized = info.home.clone();
        } else if normalized.starts_with("~/") || (windows && normalized.starts_with("~\\")) {
            normalized = rules.join(&[info.home.clone(), normalized[2..].to_owned()]);
        } else if normalized.starts_with("file://") {
            // Keep malformed URLs as ordinary paths, as Node does.
            if let Some(converted) = file_url_to_path(&normalized, windows) {
                normalized = converted;
            }
        }
        if rules.is_absolute(&normalized) {
            return Ok(rules.resolve(&info.cwd, &normalized));
        }
        if windows {
            // A drive-relative path on another drive resolves against that drive's working directory (`=D:`), else the
            // daemon's own working directory if on that drive, else the drive's root.
            let bytes = normalized.as_bytes();
            let drive_relative = bytes.len() >= 2
                && bytes[0].is_ascii_alphabetic()
                && bytes[1] == b':'
                && !matches!(bytes.get(2), Some(b'\\') | Some(b'/'));
            if drive_relative {
                let drive = &normalized[..2];
                if !drive.eq_ignore_ascii_case(self.cwd.get(..2).unwrap_or("")) {
                    let mut base = info
                        .drive_cwds
                        .get(&drive.to_uppercase())
                        .cloned()
                        .unwrap_or_else(|| info.cwd.clone());
                    if !base.get(..2).unwrap_or("").eq_ignore_ascii_case(drive)
                        && base.as_bytes().get(2) == Some(&b'\\')
                    {
                        base = format!("{drive}\\");
                    }
                    return Ok(rules.resolve(&base, &normalized));
                }
            }
        }
        Ok(rules.resolve(&self.cwd, &normalized))
    }

    /// Resolve `path` and check for an abort, before the work of a file operation.
    async fn pre(&self, path: &str, context: &Context) -> Result<String, FileError> {
        let resolved = self
            .resolve(path)
            .await
            .map_err(|e| remote_to_file_error(&e, Some(path)))?;
        abort_check(context, Some(&resolved))?;
        Ok(resolved)
    }

    /// Map the outcome of a file operation; with `both`, an abort during the work also fails it.
    fn post<T>(
        result: Result<T, OpError>,
        resolved: &str,
        context: &Context,
        both: bool,
    ) -> Result<T, FileError> {
        let value = result.map_err(|e| to_file_error(e, Some(resolved)))?;
        if both {
            abort_check(context, Some(resolved))?;
        }
        Ok(value)
    }

    async fn open(&self, resolved: &str, extra: Value) -> Result<(Handle, Value), RemoteError> {
        let mut json = json!({ "path": resolved });
        if let (Value::Object(target), Value::Object(extra)) = (&mut json, extra) {
            target.extend(extra);
        }
        let reply = self
            .connection
            .request("open", json, RequestOptions::default())
            .await?;
        let handle = Handle {
            connection: self.connection.clone(),
            id: reply.json["handle"].as_u64().unwrap_or(0),
            session: reply.session,
            path: resolved.to_owned(),
        };
        Ok((handle, reply.json))
    }

    async fn open_dir(&self, resolved: &str) -> Result<Handle, RemoteError> {
        let reply = self
            .connection
            .request(
                "opendir",
                json!({ "path": resolved }),
                RequestOptions::default(),
            )
            .await?;
        Ok(Handle {
            connection: self.connection.clone(),
            id: reply.json["handle"].as_u64().unwrap_or(0),
            session: reply.session,
            path: resolved.to_owned(),
        })
    }

    /// Node's `readFile` over a file opened like `open(path, "r")`.
    async fn read_file(&self, path: &str, context: &Context) -> Result<Vec<u8>, FileError> {
        let resolved = self.pre(path, context).await?;
        let result = async {
            let (handle, json) = self.open(&resolved, json!({ "mode": "read" })).await?;
            let outcome = async {
                let aborted = || is_aborted(context);
                let abort = || {
                    FileError::new(
                        FileErrorCode::Aborted,
                        "The operation was aborted",
                        Some(&resolved),
                    )
                };
                if let Some(error) = json.get("statError") {
                    return Err(OpError::Remote(RemoteError::from_fields(error.clone())));
                }
                if aborted() {
                    return Err(abort().into());
                }
                let stat = &json["stat"];
                let size = if stat["kind"].as_str() == Some("file") {
                    stat["size"].as_u64().unwrap_or(0)
                } else {
                    0
                };
                if size > READ_FILE_MAX {
                    return Err(FileError::new(
                        FileErrorCode::Unknown,
                        format!("File size ({size}) is greater than 2 GiB"),
                        Some(&resolved),
                    )
                    .into());
                }
                if size == 0 {
                    // Unknown size: sequential reads until the end, as for FIFOs and devices.
                    let mut data = Vec::new();
                    loop {
                        if aborted() {
                            return Err(abort().into());
                        }
                        let bytes = handle.pread(None, READ_FILE_UNKNOWN_CHUNK).await?;
                        if bytes.is_empty() {
                            break;
                        }
                        data.extend_from_slice(&bytes);
                    }
                    return Ok(data);
                }
                match read_range(&handle, 0, size, READ_FILE_CHUNK, &aborted).await? {
                    Some(data) => Ok(data),
                    None => Err(abort().into()),
                }
            }
            .await;
            handle.close().await;
            outcome
        }
        .await;
        Self::post(result, &resolved, context, false)
    }

    /// `writeFile` (abort checked before each 512 KiB write) or `appendFile` (no checks, one after): the first request
    /// creates parents, opens, and writes the first chunk; later chunks go to the same open file.
    async fn write(
        &self,
        path: &str,
        content: &FileContent,
        append: bool,
        context: &Context,
    ) -> Result<(), FileError> {
        let bytes = content.as_bytes();
        let resolved = self.pre(path, context).await?;
        let check_abort = !append;
        let result = async {
            let first = &bytes[..bytes.len().min(WRITE_CHUNK)];
            let keep = bytes.len() > WRITE_CHUNK;
            let reply = self
                .connection
                .request(
                    "write",
                    json!({ "path": resolved, "append": append, "keep": keep }),
                    RequestOptions {
                        payload: first.to_vec(),
                        ..Default::default()
                    },
                )
                .await?;
            if !keep {
                return Ok(());
            }
            let handle = Handle {
                connection: self.connection.clone(),
                id: reply.json["handle"].as_u64().unwrap_or(0),
                session: reply.session,
                path: resolved.clone(),
            };
            let mut in_flight: VecDeque<oneshot::Receiver<Result<Reply, RemoteError>>> =
                VecDeque::new();
            let outcome = async {
                let mut offset = WRITE_CHUNK;
                while offset < bytes.len() {
                    if check_abort && is_aborted(context) {
                        // A chunk that failed before this check fails the write, as it would have in sequence.
                        while let Some(rx) = in_flight.pop_front() {
                            rx.await.unwrap_or_else(|_| Err(lost()))?;
                        }
                        return Err(FileError::new(
                            FileErrorCode::Aborted,
                            "The operation was aborted",
                            Some(&resolved),
                        )
                        .into());
                    }
                    let end = (offset + WRITE_CHUNK).min(bytes.len());
                    // Sent in order: the frames reach the daemon in call order.
                    let rx = self.connection.send_on_session(
                        "writeChunk",
                        json!({ "handle": handle.id }),
                        &bytes[offset..end],
                        handle.session,
                    )?;
                    in_flight.push_back(rx);
                    if in_flight.len() >= WRITE_DEPTH {
                        let rx = in_flight.pop_front().expect("non-empty");
                        rx.await.unwrap_or_else(|_| Err(lost()))?;
                    }
                    offset = end;
                }
                // The first failure; later chunks are refused by the daemon, so the file has no gaps.
                while let Some(rx) = in_flight.pop_front() {
                    rx.await.unwrap_or_else(|_| Err(lost()))?;
                }
                Ok::<(), OpError>(())
            }
            .await;
            for rx in in_flight.drain(..) {
                let _ = rx.await;
            }
            handle.close().await;
            outcome
        }
        .await;
        Self::post(result, &resolved, context, append)
    }

    fn kill_running(&self) {
        // Kill without aborting, so the commands settle with their killed status.
        let running: Vec<(u32, u64)> = self.running.lock().unwrap().drain().collect();
        for (id, session) in running {
            self.connection.kill(id, session);
        }
    }
}

#[async_trait]
impl FileSystem for RemoteExecutionEnv {
    fn id(&self) -> &str {
        &self.id
    }

    fn cwd(&self) -> String {
        self.cwd.clone()
    }

    async fn absolute_path(&self, path: &str, _context: &Context) -> Result<String, FileError> {
        self.resolve(path)
            .await
            .map_err(|e| remote_to_file_error(&e, Some(path)))
    }

    async fn join_path(&self, parts: &[String], _context: &Context) -> Result<String, FileError> {
        let rules = remote_path(&self.connection)
            .await
            .map_err(|e| remote_to_file_error(&e, None))?;
        Ok(rules.join(parts))
    }

    async fn read_text_file(&self, path: &str, context: &Context) -> Result<String, FileError> {
        // Byte-order mark kept, invalid sequences become U+FFFD.
        Ok(unix_text(&self.read_file(path, context).await?))
    }

    async fn read_binary_file(&self, path: &str, context: &Context) -> Result<Vec<u8>, FileError> {
        self.read_file(path, context).await
    }

    async fn open_binary_reader(
        &self,
        path: &str,
        no_follow: bool,
        context: &Context,
    ) -> Result<Arc<dyn BinaryReader>, FileError> {
        let resolved = self.pre(path, context).await?;
        let opened = self
            .open(&resolved, json!({ "noFollow": no_follow }))
            .await
            .map(|(handle, _)| handle);
        let handle = Self::post(opened.map_err(OpError::from), &resolved, context, false)?;
        if let Err(error) = abort_check(context, Some(&handle.path)) {
            handle.close().await;
            return Err(error);
        }
        Ok(Arc::new(RemoteBinaryReader {
            handle,
            closed: AtomicBool::new(false),
        }))
    }

    async fn open_text_line_reader(
        &self,
        path: &str,
        context: &Context,
    ) -> Result<Box<dyn TextLineReader>, FileError> {
        let resolved = self.pre(path, context).await?;
        let opened = self
            .open(&resolved, json!({ "mode": "read" }))
            .await
            .map(|(handle, _)| handle);
        let handle = Self::post(opened.map_err(OpError::from), &resolved, context, false)?;
        if let Err(error) = abort_check(context, Some(&handle.path)) {
            handle.close().await;
            return Err(error);
        }
        Ok(Box::new(RemoteTextLineReader {
            handle,
            decoder: StreamDecoder::new(),
            offset: 0,
            buffered: String::new(),
            ended: false,
            closed: false,
        }))
    }

    async fn read_text_lines(
        &self,
        path: &str,
        max_lines: Option<usize>,
        context: &Context,
    ) -> Result<Vec<String>, FileError> {
        if max_lines == Some(0) {
            return Ok(Vec::new());
        }
        let mut reader = self.open_text_line_reader(path, context).await?;
        let mut lines = Vec::new();
        let outcome = async {
            while max_lines.is_none_or(|max| lines.len() < max) {
                match reader.read_line(context).await? {
                    Some(line) => lines.push(line.text),
                    None => break,
                }
            }
            Ok::<(), FileError>(())
        }
        .await;
        reader.close(context).await;
        outcome?;
        Ok(lines)
    }

    async fn write_file(
        &self,
        path: &str,
        content: FileContent,
        context: &Context,
    ) -> Result<(), FileError> {
        self.write(path, &content, false, context).await
    }

    async fn append_file(
        &self,
        path: &str,
        content: FileContent,
        context: &Context,
    ) -> Result<(), FileError> {
        self.write(path, &content, true, context).await
    }

    async fn truncate_file(
        &self,
        path: &str,
        size: u64,
        context: &Context,
    ) -> Result<(), FileError> {
        let resolved = self.pre(path, context).await?;
        let result = self
            .connection
            .request(
                "truncate",
                json!({ "path": resolved, "size": size }),
                RequestOptions::default(),
            )
            .await
            .map(|_| ())
            .map_err(OpError::from);
        Self::post(result, &resolved, context, true)
    }

    async fn flush_file(&self, path: &str, context: &Context) -> Result<(), FileError> {
        let resolved = self.pre(path, context).await?;
        let result = self
            .connection
            .request(
                "fsync",
                json!({ "path": resolved }),
                RequestOptions::default(),
            )
            .await
            .map(|_| ())
            .map_err(OpError::from);
        Self::post(result, &resolved, context, true)
    }

    async fn rename_file(
        &self,
        source: &str,
        destination: &str,
        context: &Context,
    ) -> Result<(), FileError> {
        let source_path = self
            .resolve(source)
            .await
            .map_err(|e| remote_to_file_error(&e, Some(source)))?;
        let destination_path = self
            .resolve(destination)
            .await
            .map_err(|e| remote_to_file_error(&e, Some(source)))?;
        abort_check(context, Some(&destination_path))?;
        self.connection
            .request(
                "rename",
                json!({ "path": source_path, "to": destination_path }),
                RequestOptions::default(),
            )
            .await
            .map(|_| ())
            .map_err(|e| remote_to_file_error(&e, Some(&source_path)))
    }

    async fn file_info(&self, path: &str, context: &Context) -> Result<FileInfo, FileError> {
        let resolved = self.pre(path, context).await?;
        let result = async {
            let reply = self
                .connection
                .request(
                    "lstat",
                    json!({ "path": resolved }),
                    RequestOptions::default(),
                )
                .await?;
            let rules = remote_path(&self.connection).await?;
            Ok::<_, OpError>(to_info(&resolved, &reply.json, rules)?)
        }
        .await;
        Self::post(result, &resolved, context, false)
    }

    async fn list_dir(&self, path: &str, context: &Context) -> Result<Vec<FileInfo>, FileError> {
        let resolved = self.pre(path, context).await?;
        let result = async {
            let handle = self.open_dir(&resolved).await?;
            let mut entries: Vec<Value> = Vec::new();
            let listed = async {
                loop {
                    let reply = handle
                        .request("readdir", json!({ "max": 1000 }), None)
                        .await?;
                    entries.extend(
                        reply.json["entries"]
                            .as_array()
                            .cloned()
                            .unwrap_or_default(),
                    );
                    if reply.json["done"].as_bool() == Some(true) {
                        return Ok::<(), RemoteError>(());
                    }
                }
            }
            .await;
            handle.close().await;
            listed?;
            // Node's `readdir` fails on any entry it cannot lstat. libuv sorts names by their bytes on POSIX; on
            // Windows it keeps the file system's order, which the daemon reports.
            let rules = remote_path(&self.connection).await?;
            if rules == PathRules::Posix {
                let key = |entry: &Value| -> Vec<u8> {
                    match entry["raw"].as_array() {
                        Some(raw) => raw
                            .iter()
                            .map(|byte| byte.as_u64().unwrap_or(0) as u8)
                            .collect(),
                        None => entry["name"].as_str().unwrap_or("").as_bytes().to_vec(),
                    }
                };
                entries.sort_by_key(|entry| key(entry));
            }
            let mut infos = Vec::new();
            for entry in &entries {
                if is_aborted(context) {
                    return Err(
                        FileError::new(FileErrorCode::Aborted, "aborted", Some(&resolved)).into(),
                    );
                }
                let entry_path = rules.resolve(&resolved, entry["name"].as_str().unwrap_or(""));
                if let Some(error) = entry.get("error") {
                    return Err(OpError::File(remote_to_file_error(
                        &RemoteError::from_fields(error.clone()),
                        Some(&entry_path),
                    )));
                }
                if let Ok(info) = to_info(&entry_path, &entry["info"], rules) {
                    infos.push(info);
                }
            }
            Ok::<_, OpError>(infos)
        }
        .await;
        Self::post(result, &resolved, context, false)
    }

    /// Through the daemon; `not_supported` with a daemon released before `listFiles`.
    async fn list_files(
        &self,
        path: &str,
        options: &ListFilesOptions,
        context: &Context,
    ) -> Result<FileListing, FileError> {
        let resolved = self
            .resolve(path)
            .await
            .map_err(|e| remote_to_file_error(&e, Some(path)))?;
        list_files_over(&self.connection, &resolved, options, context).await
    }

    async fn open_dir_reader(
        &self,
        path: &str,
        context: &Context,
    ) -> Result<Box<dyn DirReader>, FileError> {
        let resolved = self.pre(path, context).await?;
        let opened = self.open_dir(&resolved).await;
        let handle = Self::post(opened.map_err(OpError::from), &resolved, context, false)?;
        if let Err(error) = abort_check(context, Some(&handle.path)) {
            handle.close().await;
            return Err(error);
        }
        Ok(Box::new(RemoteDirReader {
            handle,
            done: false,
            closed: false,
        }))
    }

    async fn watch(
        &self,
        targets: &[WatchTarget],
        on_change: WatchCallback,
        context: &Context,
    ) -> Result<Box<dyn FileWatcher>, FileError> {
        abort_check(context, None)?;
        let mut resolved = Vec::with_capacity(targets.len());
        for target in targets {
            let path = self
                .resolve(&target.path)
                .await
                .map_err(|e| remote_to_file_error(&e, None))?;
            resolved.push(WatchTarget {
                path,
                ..target.clone()
            });
        }
        abort_check(context, None)?;
        let watcher = RemoteWatcher::open(
            self.connection.clone(),
            resolved,
            on_change,
            self.watch_options,
        )
        .await
        .map_err(|e| remote_to_file_error(&e, None))?;
        if let Err(error) = abort_check(context, None) {
            FileWatcher::close(&watcher, context).await;
            return Err(error);
        }
        Ok(Box::new(watcher))
    }

    async fn canonical_path(&self, path: &str, context: &Context) -> Result<String, FileError> {
        let resolved = self.pre(path, context).await?;
        let result = self
            .connection
            .request(
                "realpath",
                json!({ "path": resolved }),
                RequestOptions::default(),
            )
            .await
            .map(|reply| reply.json["path"].as_str().unwrap_or_default().to_owned())
            .map_err(OpError::from);
        Self::post(result, &resolved, context, false)
    }

    async fn exists(&self, path: &str, context: &Context) -> Result<bool, FileError> {
        match self.file_info(path, context).await {
            Ok(_) => Ok(true),
            Err(error) if error.code == FileErrorCode::NotFound => Ok(false),
            Err(error) => Err(error),
        }
    }

    async fn create_dir(
        &self,
        path: &str,
        options: CreateDirOptions,
        context: &Context,
    ) -> Result<(), FileError> {
        let resolved = self.pre(path, context).await?;
        let result = self
            .connection
            .request(
                "mkdir",
                json!({ "path": resolved, "recursive": options.recursive }),
                RequestOptions::default(),
            )
            .await
            .map(|_| ())
            .map_err(OpError::from);
        Self::post(result, &resolved, context, false)
    }

    async fn remove(
        &self,
        path: &str,
        options: RemoveOptions,
        context: &Context,
    ) -> Result<(), FileError> {
        let resolved = self.pre(path, context).await?;
        let result = self
            .connection
            .request(
                "rm",
                json!({ "path": resolved, "recursive": options.recursive, "force": options.force }),
                RequestOptions::default(),
            )
            .await
            .map(|_| ())
            .map_err(OpError::from);
        Self::post(result, &resolved, context, false)
    }

    async fn create_temp_dir(
        &self,
        prefix: Option<&str>,
        context: &Context,
    ) -> Result<String, FileError> {
        abort_check(context, None)?;
        let result = async {
            let info = self.connection.info().await?;
            let rules = rules_of(&info);
            let reply = self
                .connection
                .request(
                    "mkdtemp",
                    json!({ "path": rules.join(&[info.tmpdir.clone(), prefix.unwrap_or("tmp-").to_owned()]) }),
                    RequestOptions::default(),
                )
                .await?;
            Ok::<_, RemoteError>(reply.json["path"].as_str().unwrap_or_default().to_owned())
        }
        .await;
        result.map_err(|e| remote_to_file_error(&e, None))
    }

    async fn create_temp_file(
        &self,
        options: &TempFileOptions,
        context: &Context,
    ) -> Result<String, FileError> {
        let dir = self.create_temp_dir(Some("tmp-"), context).await?;
        let rules = remote_path(&self.connection)
            .await
            .map_err(|e| remote_to_file_error(&e, None))?;
        let name = format!(
            "{}{}{}",
            options.prefix.as_deref().unwrap_or(""),
            uuid::Uuid::new_v4(),
            options.suffix.as_deref().unwrap_or("")
        );
        let file_path = rules.join(&[dir, name]);
        // `writeFile(filePath, "")`, which does not create parents.
        self.connection
            .request(
                "write",
                json!({ "path": file_path, "append": false, "parents": false }),
                RequestOptions::default(),
            )
            .await
            .map_err(|e| remote_to_file_error(&e, Some(&file_path)))?;
        Ok(file_path)
    }

    async fn cleanup(&self, _context: &Context) {
        self.kill_running();
    }
}

#[async_trait]
impl Shell for RemoteExecutionEnv {
    async fn exec(
        &self,
        command: &ShellCommand,
        options: &ShellExecOptions,
        context: &Context,
    ) -> Result<ShellExecResult, ExecutionError> {
        let aborted = || ExecutionError::new(ExecutionErrorCode::Aborted, "aborted");
        if is_aborted(context) {
            return Err(aborted());
        }
        if let Some(timeout_ms) = options.timeout_ms {
            if timeout_ms == 0 {
                return Err(ExecutionError::new(
                    ExecutionErrorCode::Timeout,
                    "Invalid timeout: must be a positive number of milliseconds",
                ));
            }
            if timeout_ms > MAX_TIMEOUT_MS {
                return Err(ExecutionError::new(
                    ExecutionErrorCode::Timeout,
                    format!("Invalid timeout: maximum is {MAX_TIMEOUT_MS} milliseconds"),
                ));
            }
        }
        let inherit_env = options.inherit_env.unwrap_or(true);
        let cwd = match options.cwd.as_deref().filter(|cwd| !cwd.is_empty()) {
            Some(cwd) => self
                .resolve(cwd)
                .await
                .map_err(|e| ExecutionError::new(ExecutionErrorCode::Unknown, e.message))?,
            None => self.cwd.clone(),
        };
        if is_aborted(context) {
            return Err(aborted());
        }
        let mut env = Map::new();
        if inherit_env {
            for (key, value) in &self.shell_env {
                env.insert(key.clone(), json!(value));
            }
        }
        for (key, value) in &options.env {
            env.insert(key.clone(), json!(value));
        }
        let mut request =
            json!({ "cwd": cwd, "env": Value::Object(env), "inheritEnv": inherit_env });
        match command {
            ShellCommand::Line(line) => request["command"] = json!(line),
            ShellCommand::Argv(argv) => request["argv"] = json!(argv),
        }
        if let Some(shell_path) = &self.shell_path {
            request["shellPath"] = json!(shell_path);
        }
        if let Some(timeout_ms) = options.timeout_ms {
            request["timeoutMs"] = json!(timeout_ms);
        }
        if let Some(spill) = options.spill {
            request["spill"] =
                json!({ "afterBytes": spill.after_bytes, "afterLines": spill.after_lines });
        }
        if let Some(window) = options.window {
            request["window"] = json!({
                "maxBytes": window.max_bytes,
                "maxLines": window.max_lines,
                "minIntervalMs": window.min_interval_ms,
                "bytesPerSecond": window.bytes_per_second,
            });
        }

        let callback_error: Arc<Mutex<Option<ExecutionError>>> = Arc::new(Mutex::new(None));
        let settled = Arc::new(AtomicBool::new(false));
        let controller = AbortController::new();
        let signal = match context.abort_signal() {
            Some(parent) => AbortSignal::any([parent.clone(), controller.signal()]),
            None => controller.signal(),
        };
        let on_event: crate::connection::EventCallback = {
            let callback_error = callback_error.clone();
            let settled = settled.clone();
            let controller = controller.clone();
            let on_output = options.on_output.clone();
            let context = context.clone();
            Arc::new(move |event: &Value, payload: &[u8]| {
                if settled.load(Ordering::SeqCst)
                    || callback_error.lock().unwrap().is_some()
                    || event["kind"].as_str() != Some("output")
                {
                    return;
                }
                let text = String::from_utf8_lossy(payload);
                let Some(on_output) = &on_output else { return };
                if text.is_empty() {
                    return;
                }
                let mut info = ShellOutputInfo {
                    stream: if event["stream"].as_str() == Some("stderr") {
                        OutputStream::Stderr
                    } else {
                        OutputStream::Stdout
                    },
                    skipped: None,
                };
                if let Some(skipped) = event.get("skipped") {
                    info.skipped = Some(ShellOutputSkip {
                        bytes: skipped["bytes"].as_u64().unwrap_or(0),
                        newlines: skipped["newlines"].as_u64().unwrap_or(0),
                        ends_with_newline: skipped["endsWithNewline"].as_bool() == Some(true),
                    });
                }
                if let Err(panic) =
                    catch_unwind(AssertUnwindSafe(|| on_output(&text, &context, &info)))
                {
                    let message = panic
                        .downcast_ref::<&str>()
                        .map(|text| (*text).to_owned())
                        .or_else(|| panic.downcast_ref::<String>().cloned())
                        .unwrap_or_else(|| "output callback failed".to_owned());
                    *callback_error.lock().unwrap() = Some(ExecutionError::new(
                        ExecutionErrorCode::CallbackError,
                        message,
                    ));
                    controller.abort("output callback failed");
                }
            })
        };
        let running_id: Arc<Mutex<Option<u32>>> = Arc::new(Mutex::new(None));
        let on_start: Box<dyn FnOnce(u32, u64) + Send> = {
            let running = self.running.clone();
            let running_id = running_id.clone();
            Box::new(move |id, session| {
                *running_id.lock().unwrap() = Some(id);
                running.lock().unwrap().insert(id, session);
            })
        };
        let outcome = self
            .connection
            .request(
                "exec",
                request,
                RequestOptions {
                    signal: Some(signal),
                    on_event: Some(on_event),
                    on_start: Some(on_start),
                    ..Default::default()
                },
            )
            .await;
        settled.store(true, Ordering::SeqCst);
        if let Some(id) = *running_id.lock().unwrap() {
            self.running.lock().unwrap().remove(&id);
        }
        if let Some(error) = callback_error.lock().unwrap().take() {
            return Err(error);
        }
        match outcome {
            Ok(reply) => Ok(ShellExecResult {
                exit_code: reply.json["exitCode"].as_i64().unwrap_or(-1) as i32,
                spill_path: reply.json["spillPath"].as_str().map(str::to_owned),
            }),
            Err(error) => {
                let mut failure = match error.code.as_str() {
                    "timeout" => {
                        let seconds = options.timeout_ms.unwrap_or(0) as f64 / 1000.0;
                        ExecutionError::new(
                            ExecutionErrorCode::Timeout,
                            format!("timeout:{seconds}"),
                        )
                    }
                    "aborted" => aborted(),
                    "shell_unavailable" => ExecutionError::new(
                        ExecutionErrorCode::ShellUnavailable,
                        error.message.clone(),
                    ),
                    "spawn_error" => {
                        ExecutionError::new(ExecutionErrorCode::SpawnError, error.message.clone())
                    }
                    _ => ExecutionError::new(ExecutionErrorCode::Unknown, error.message.clone()),
                };
                if let Some(spill) = error.fields["spillPath"].as_str() {
                    failure.spill_path = Some(spill.to_owned());
                }
                Err(failure)
            }
        }
    }

    async fn cleanup(&self, _context: &Context) {
        self.kill_running();
    }
}
