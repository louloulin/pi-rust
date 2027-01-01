//! The local execution environment. Port of `env/node.ts` (`NodeExecutionEnv`), on tokio.
//!
//! Deviations from TS (see `docs/ENV_PORT.md`): `timeout` is `timeout_ms`; `window` is ignored as in TS;
//! `LocalEnvOptions::temp_dir` is new (base for temp dirs, lets tests make spills fail); `cwd` is fixed at
//! construction; no `statfs` probe for watches.

use std::collections::{HashMap, HashSet};
use std::fs::Metadata;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::Mutex;
use pi_chord::context::Context;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;

use super::decode::StreamDecoder;
use super::line_scan::LineScanner;
use super::watch::{LocalFileWatcher, WatchOptions};
use super::{
    BinaryReader, CreateDirOptions, DirPage, DirReader, ExecutionError, ExecutionErrorCode,
    FileContent, FileError, FileErrorCode, FileInfo, FileKind, FileSystem, FileWatcher, LineScan,
    OutputStream, RemoveOptions, Shell, ShellCommand, ShellExecOptions, ShellExecResult,
    ShellOutputInfo, TempFileOptions, TextLine, TextLineReader, WatchCallback, WatchTarget,
};

/// Every local environment sees the same files.
pub const LOCAL_ENV_ID: &str = "node:local";

const MAX_TIMEOUT_MS: u64 = 2_147_483_647;
const EXIT_STDIO_GRACE: Duration = Duration::from_millis(100);
const CHUNK: usize = 64 * 1024;
/// Largest single read of a `BinaryReader`.
const BINARY_READ_CHUNK: usize = 1024 * 1024;

/// `NodeExecutionEnv` constructor options.
#[derive(Clone, Default)]
pub struct LocalEnvOptions {
    pub cwd: String,
    pub shell_path: Option<String>,
    pub shell_env: HashMap<String, String>,
    pub watch: WatchOptions,
    /// Base directory of temporary directories and files; default the system temp dir.
    pub temp_dir: Option<PathBuf>,
}

impl LocalEnvOptions {
    pub fn new(cwd: impl Into<String>) -> Self {
        LocalEnvOptions {
            cwd: cwd.into(),
            ..Default::default()
        }
    }
}

pub struct LocalEnv {
    cwd: String,
    shell_path: Option<String>,
    shell_env: HashMap<String, String>,
    watch: WatchOptions,
    temp_dir: Option<PathBuf>,
    active: Arc<Mutex<HashSet<u32>>>,
}

impl LocalEnv {
    pub fn new(options: LocalEnvOptions) -> Self {
        LocalEnv {
            cwd: options.cwd,
            shell_path: options.shell_path,
            shell_env: options.shell_env,
            watch: options.watch,
            temp_dir: options.temp_dir,
            active: Arc::new(Mutex::new(HashSet::new())),
        }
    }

    fn resolve(&self, path: &str) -> String {
        resolve_path(&self.cwd, path)
    }

    fn temp_base(&self) -> PathBuf {
        self.temp_dir.clone().unwrap_or_else(std::env::temp_dir)
    }

    fn kill_active(&self) {
        let pids: Vec<u32> = self.active.lock().drain().collect();
        for pid in pids {
            kill_process_tree(pid);
        }
    }
}

// ─── paths and errors ──────────────────────────────────────────────────────────────────────────────

fn home_dir() -> Option<String> {
    std::env::var("HOME")
        .ok()
        .or_else(|| std::env::var("USERPROFILE").ok())
}

fn percent_decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let hex = text.get(index + 1..index + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    Some(String::from_utf8_lossy(&out).into_owned())
}

fn file_url_to_path(url: &str) -> Option<String> {
    let rest = url.strip_prefix("file://")?;
    let path = if rest.starts_with('/') {
        rest
    } else {
        let slash = rest.find('/')?;
        let host = &rest[..slash];
        if !host.is_empty() && host != "localhost" {
            return None;
        }
        &rest[slash..]
    };
    let decoded = percent_decode(path)?;
    if cfg!(windows) {
        return Some(decoded.trim_start_matches('/').replace('/', "\\"));
    }
    Some(decoded)
}

/// Lexical normalization (`path.resolve` / `path.join` without touching the file system).
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() && !out.has_root() {
                    out.push("..");
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    if out.as_os_str().is_empty() {
        out.push(".");
    }
    out
}

/// `resolvePath`: `~`, `~/x` and `file://` expansion, then absolute or relative to `cwd`.
pub fn resolve_path(cwd: &str, path: &str) -> String {
    let mut normalized = path.to_owned();
    if path == "~" {
        if let Some(home) = home_dir() {
            normalized = home;
        }
    } else if let Some(rest) = path.strip_prefix("~/").or_else(|| {
        if cfg!(windows) {
            path.strip_prefix("~\\")
        } else {
            None
        }
    }) {
        if let Some(home) = home_dir() {
            normalized = Path::new(&home).join(rest).to_string_lossy().into_owned();
        }
    } else if path.starts_with("file://") {
        // Malformed URLs stay ordinary paths so filesystem methods keep their non-throwing contract.
        if let Some(converted) = file_url_to_path(path) {
            normalized = converted;
        }
    }
    let candidate = Path::new(&normalized);
    let joined = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        Path::new(cwd).join(candidate)
    };
    normalize(&joined).to_string_lossy().into_owned()
}

fn base_name(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// libuv's `uv_strerror` texts, which Node puts in every filesystem error message.
fn node_description(code: &str) -> Option<&'static str> {
    Some(match code {
        "EACCES" => "permission denied",
        "EAGAIN" => "resource temporarily unavailable",
        "EBADF" => "bad file descriptor",
        "EBUSY" => "resource busy or locked",
        "EEXIST" => "file already exists",
        "EFBIG" => "file too large",
        "EINVAL" => "invalid argument",
        "EIO" => "i/o error",
        "EISDIR" => "illegal operation on a directory",
        "ELOOP" => "too many symbolic links encountered",
        "EMFILE" => "too many open files",
        "EMLINK" => "too many links",
        "ENAMETOOLONG" => "name too long",
        "ENFILE" => "file table overflow",
        "ENOENT" => "no such file or directory",
        "ENOMEM" => "not enough memory",
        "ENOSPC" => "no space left on device",
        "ENOSYS" => "function not implemented",
        "ENOTDIR" => "not a directory",
        "ENOTEMPTY" => "directory not empty",
        "EPERM" => "operation not permitted",
        "EROFS" => "read-only file system",
        "ETXTBSY" => "text file is busy",
        "EXDEV" => "cross-device link not permitted",
        _ => return None,
    })
}

/// Node's message for a failed `syscall`: `CODE: description, syscall 'path'` (`from' -> 'to` for two paths).
/// An error without a known errno keeps the OS text.
fn node_message(error: &io::Error, syscall: &str, target: &str) -> String {
    #[cfg(unix)]
    {
        if let Some(raw) = error.raw_os_error() {
            let code = format!("{:?}", nix::errno::Errno::from_raw(raw));
            if let Some(description) = node_description(&code) {
                return format!("{code}: {description}, {syscall} '{target}'");
            }
        }
    }
    let _ = (syscall, target);
    error.to_string()
}

fn file_error_code(error: &io::Error) -> FileErrorCode {
    match error.kind() {
        io::ErrorKind::NotFound => FileErrorCode::NotFound,
        io::ErrorKind::PermissionDenied => FileErrorCode::PermissionDenied,
        io::ErrorKind::NotADirectory => FileErrorCode::NotDirectory,
        io::ErrorKind::IsADirectory => FileErrorCode::IsDirectory,
        io::ErrorKind::InvalidInput => FileErrorCode::Invalid,
        _ => FileErrorCode::Unknown,
    }
}

/// The `FileError` `NodeExecutionEnv` builds from a failed `syscall` on `path`, message included.
fn to_file_error(error: &io::Error, syscall: &str, path: &str) -> FileError {
    FileError::new(
        file_error_code(error),
        node_message(error, syscall, path),
        Some(path),
    )
}

fn is_aborted(context: &Context) -> bool {
    context
        .abort_signal()
        .is_some_and(|signal| signal.is_aborted())
}

fn aborted_error(path: Option<&str>) -> FileError {
    FileError::new(FileErrorCode::Aborted, "aborted", path)
}

fn check_abort(context: &Context, path: Option<&str>) -> Result<(), FileError> {
    if is_aborted(context) {
        Err(aborted_error(path))
    } else {
        Ok(())
    }
}

fn closed_error(what: &str, path: &str) -> FileError {
    FileError::new(
        FileErrorCode::Invalid,
        format!("{what} is closed"),
        Some(path),
    )
}

fn file_kind(metadata: &Metadata) -> Option<FileKind> {
    let file_type = metadata.file_type();
    if file_type.is_file() {
        Some(FileKind::File)
    } else if file_type.is_dir() {
        Some(FileKind::Directory)
    } else if file_type.is_symlink() {
        Some(FileKind::Symlink)
    } else {
        None
    }
}

fn file_info_from(path: &str, metadata: &Metadata) -> Result<FileInfo, FileError> {
    let Some(kind) = file_kind(metadata) else {
        return Err(FileError::new(
            FileErrorCode::Invalid,
            "Unsupported file type",
            Some(path),
        ));
    };
    let mtime_ms = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_secs_f64() * 1000.0)
        .unwrap_or(0.0);
    Ok(FileInfo {
        name: base_name(path),
        path: path.to_owned(),
        kind,
        size: metadata.len(),
        mtime_ms,
    })
}

#[cfg(unix)]
fn read_at(file: &std::fs::File, buf: &mut [u8], offset: u64) -> io::Result<usize> {
    std::os::unix::fs::FileExt::read_at(file, buf, offset)
}

#[cfg(windows)]
fn read_at(file: &std::fs::File, buf: &mut [u8], offset: u64) -> io::Result<usize> {
    std::os::windows::fs::FileExt::seek_read(file, buf, offset)
}

async fn read_at_async(file: &Arc<std::fs::File>, len: usize, offset: u64) -> io::Result<Vec<u8>> {
    let file = file.clone();
    tokio::task::spawn_blocking(move || {
        let mut buf = vec![0u8; len];
        let read = read_at(&file, &mut buf, offset)?;
        buf.truncate(read);
        Ok(buf)
    })
    .await
    .map_err(|error| io::Error::other(error.to_string()))?
}

// ─── readers ───────────────────────────────────────────────────────────────────────────────────────

/// Strict LF reader that reports whether the final line was newline-terminated.
struct LocalTextLineReader {
    file: Option<Arc<std::fs::File>>,
    path: String,
    decoder: StreamDecoder,
    offset: u64,
    buffered: String,
    ended: bool,
}

#[async_trait]
impl TextLineReader for LocalTextLineReader {
    async fn read_line(&mut self, context: &Context) -> Result<Option<TextLine>, FileError> {
        check_abort(context, Some(&self.path))?;
        let Some(file) = self.file.clone() else {
            return Err(FileError::new(
                FileErrorCode::Invalid,
                "Text line reader is closed",
                Some(&self.path),
            ));
        };
        loop {
            if let Some(newline) = self.buffered.find('\n') {
                let rest = self.buffered.split_off(newline + 1);
                let mut text = std::mem::replace(&mut self.buffered, rest);
                text.pop();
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
            // Explicit positions allow an aborted read to be retried without skipping bytes.
            let bytes = read_at_async(&file, CHUNK, self.offset)
                .await
                .map_err(|error| to_file_error(&error, "read", &self.path))?;
            check_abort(context, Some(&self.path))?;
            self.offset += bytes.len() as u64;
            if bytes.is_empty() {
                let tail = self.decoder.finish();
                self.buffered.push_str(&tail);
                self.ended = true;
            } else {
                let text = self.decoder.decode(&bytes);
                self.buffered.push_str(&text);
            }
        }
    }

    async fn close(&mut self, _context: &Context) {
        self.file = None;
        self.buffered.clear();
    }
}

struct LocalBinaryReader {
    file: Mutex<Option<Arc<std::fs::File>>>,
    path: String,
}

impl LocalBinaryReader {
    fn file(&self, context: &Context) -> Result<Arc<std::fs::File>, FileError> {
        check_abort(context, Some(&self.path))?;
        self.file
            .lock()
            .clone()
            .ok_or_else(|| closed_error("Binary reader", &self.path))
    }
}

#[async_trait]
impl BinaryReader for LocalBinaryReader {
    async fn info(&self, context: &Context) -> Result<FileInfo, FileError> {
        let file = self.file(context)?;
        let metadata = file
            .metadata()
            .map_err(|error| to_file_error(&error, "fstat", &self.path))?;
        file_info_from(&self.path, &metadata)
    }

    async fn read(
        &self,
        offset: u64,
        length: usize,
        context: &Context,
    ) -> Result<Vec<u8>, FileError> {
        let file = self.file(context)?;
        let mut out: Vec<u8> = Vec::new();
        while out.len() < length {
            let want = (length - out.len()).min(BINARY_READ_CHUNK);
            let bytes = read_at_async(&file, want, offset + out.len() as u64)
                .await
                .map_err(|error| to_file_error(&error, "read", &self.path))?;
            check_abort(context, Some(&self.path))?;
            if bytes.is_empty() {
                break;
            }
            out.extend_from_slice(&bytes);
        }
        Ok(out)
    }

    async fn scan_lines(
        &self,
        start_line: u64,
        end_line: Option<u64>,
        context: &Context,
    ) -> Result<LineScan, FileError> {
        let file = self.file(context)?;
        let mut scanner = LineScanner::new(start_line, end_line).map_err(|_| {
            FileError::new(
                FileErrorCode::Invalid,
                "Invalid line range",
                Some(&self.path),
            )
        })?;
        let mut position = 0u64;
        loop {
            let bytes = read_at_async(&file, CHUNK, position)
                .await
                .map_err(|error| to_file_error(&error, "read", &self.path))?;
            check_abort(context, Some(&self.path))?;
            if bytes.is_empty() {
                return Ok(scanner.finish());
            }
            scanner.push(&bytes);
            position += bytes.len() as u64;
        }
    }

    async fn close(&self, _context: &Context) {
        *self.file.lock() = None;
    }
}

struct LocalDirReader {
    dir: Option<tokio::fs::ReadDir>,
    path: String,
    done: bool,
}

#[async_trait]
impl DirReader for LocalDirReader {
    async fn next(&mut self, max_entries: usize, context: &Context) -> Result<DirPage, FileError> {
        check_abort(context, Some(&self.path))?;
        if self.dir.is_none() {
            return Err(closed_error("Directory reader", &self.path));
        }
        if max_entries == 0 {
            return Err(FileError::new(
                FileErrorCode::Invalid,
                "maxEntries must be a positive safe integer",
                Some(&self.path),
            ));
        }
        let mut entries = Vec::new();
        while !self.done && entries.len() < max_entries {
            let next = self.dir.as_mut().expect("checked above").next_entry().await;
            let entry = match next {
                Ok(Some(entry)) => entry,
                Ok(None) => {
                    self.done = true;
                    break;
                }
                Err(error) => return Err(to_file_error(&error, "scandir", &self.path)),
            };
            check_abort(context, Some(&self.path))?;
            let entry_path = normalize(&Path::new(&self.path).join(entry.file_name()))
                .to_string_lossy()
                .into_owned();
            match tokio::fs::symlink_metadata(&entry_path).await {
                // Removed between enumeration and lstat: not part of the listing any more.
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(to_file_error(&error, "lstat", &entry_path)),
                Ok(metadata) => {
                    if let Ok(info) = file_info_from(&entry_path, &metadata) {
                        entries.push(info);
                    }
                }
            }
        }
        Ok(DirPage {
            entries,
            done: self.done,
        })
    }

    async fn close(&mut self, _context: &Context) {
        self.dir = None;
    }
}

// ─── processes ─────────────────────────────────────────────────────────────────────────────────────

#[cfg(unix)]
fn kill_process_tree(pid: u32) {
    use nix::sys::signal::{kill, killpg, Signal};
    use nix::unistd::Pid;
    let pid = Pid::from_raw(pid as i32);
    if killpg(pid, Signal::SIGKILL).is_err() {
        let _ = kill(pid, Signal::SIGKILL);
    }
}

#[cfg(not(unix))]
fn kill_process_tree(pid: u32) {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".to_owned());
    let _ = std::process::Command::new(Path::new(&root).join("System32").join("taskkill.exe"))
        .args(["/F", "/T", "/PID", &pid.to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
}

struct ShellConfig {
    shell: String,
    args: Vec<String>,
    stdin_transport: bool,
}

fn is_legacy_wsl_bash(path: &str) -> bool {
    let normalized = path.replace('/', "\\").to_lowercase();
    [
        "c:\\windows\\system32\\bash.exe",
        "c:\\windows\\sysnative\\bash.exe",
    ]
    .iter()
    .any(|legacy| {
        normalized.len() == legacy.len()
            && normalized.ends_with(&legacy[1..])
            && normalized.as_bytes()[0].is_ascii_lowercase()
    })
}

fn bash_config(shell: String) -> ShellConfig {
    if is_legacy_wsl_bash(&shell) {
        ShellConfig {
            shell,
            args: vec!["-s".to_owned()],
            stdin_transport: true,
        }
    } else {
        ShellConfig {
            shell,
            args: vec!["-c".to_owned()],
            stdin_transport: false,
        }
    }
}

async fn path_exists(path: &str) -> bool {
    tokio::fs::metadata(path).await.is_ok()
}

async fn find_bash_on_path() -> Option<String> {
    let finder = if cfg!(windows) {
        ("where", "bash.exe")
    } else {
        ("which", "bash")
    };
    let output = tokio::time::timeout(
        Duration::from_secs(5),
        Command::new(finder.0)
            .arg(finder.1)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    let first = text.trim().lines().next()?.to_owned();
    if !first.is_empty() && path_exists(&first).await {
        Some(first)
    } else {
        None
    }
}

async fn shell_config(custom: Option<&str>) -> Result<ShellConfig, ExecutionError> {
    if let Some(custom) = custom {
        if path_exists(custom).await {
            return Ok(bash_config(custom.to_owned()));
        }
        return Err(ExecutionError::new(
            ExecutionErrorCode::ShellUnavailable,
            format!("Custom shell path not found: {custom}"),
        ));
    }
    if cfg!(windows) {
        let mut candidates = Vec::new();
        if let Ok(root) = std::env::var("ProgramFiles") {
            candidates.push(format!("{root}\\Git\\bin\\bash.exe"));
        }
        if let Ok(root) = std::env::var("ProgramFiles(x86)") {
            candidates.push(format!("{root}\\Git\\bin\\bash.exe"));
        }
        for candidate in &candidates {
            if path_exists(candidate).await {
                return Ok(bash_config(candidate.clone()));
            }
        }
        if let Some(found) = find_bash_on_path().await {
            return Ok(bash_config(found));
        }
        let searched: Vec<String> = candidates.iter().map(|path| format!("  {path}")).collect();
        return Err(ExecutionError::new(
            ExecutionErrorCode::ShellUnavailable,
            format!(
                "No bash shell found. Options:\n  1. Install Git for Windows: https://git-scm.com/download/win\n  2. Add your bash to PATH (Cygwin, MSYS2, etc.)\n  3. Configure an explicit shellPath\n\nSearched Git Bash in:\n{}",
                searched.join("\n")
            ),
        ));
    }
    if path_exists("/bin/bash").await {
        return Ok(bash_config("/bin/bash".to_owned()));
    }
    if let Some(found) = find_bash_on_path().await {
        return Ok(bash_config(found));
    }
    Ok(ShellConfig {
        shell: "sh".to_owned(),
        args: vec!["-c".to_owned()],
        stdin_transport: false,
    })
}

fn exit_code(status: &ExitStatus) -> i32 {
    if let Some(code) = status.code() {
        return code;
    }
    // A process killed by a signal has no exit code; map it to the conventional 128 + signal number.
    #[cfg(unix)]
    {
        if let Some(signal) = std::os::unix::process::ExitStatusExt::signal(status) {
            return 128 + signal;
        }
    }
    1
}

fn panic_message(panic: &(dyn std::any::Any + Send)) -> String {
    panic
        .downcast_ref::<String>()
        .cloned()
        .or_else(|| panic.downcast_ref::<&str>().map(|text| (*text).to_owned()))
        .unwrap_or_else(|| "callback panicked".to_owned())
}

/// Spill file state of one `exec`.
struct SpillState {
    started: bool,
    file: Option<tokio::fs::File>,
    path: Option<String>,
    prefix: Vec<Vec<u8>>,
    seen_bytes: u64,
    seen_newlines: u64,
    error: Option<ExecutionError>,
}

#[async_trait]
impl Shell for LocalEnv {
    async fn exec(
        &self,
        command: &ShellCommand,
        options: &ShellExecOptions,
        context: &Context,
    ) -> Result<ShellExecResult, ExecutionError> {
        let signal = context.abort_signal().cloned();
        if signal.as_ref().is_some_and(|signal| signal.is_aborted()) {
            return Err(ExecutionError::new(ExecutionErrorCode::Aborted, "aborted"));
        }
        let timeout_ms = match options.timeout_ms {
            None => None,
            Some(0) => {
                return Err(ExecutionError::new(
                    ExecutionErrorCode::Timeout,
                    "Invalid timeout: must be a finite number of seconds",
                ))
            }
            Some(ms) if ms > MAX_TIMEOUT_MS => {
                return Err(ExecutionError::new(
                    ExecutionErrorCode::Timeout,
                    format!(
                        "Invalid timeout: maximum is {} seconds",
                        MAX_TIMEOUT_MS as f64 / 1000.0
                    ),
                ))
            }
            Some(ms) => Some(ms),
        };
        let cwd = match &options.cwd {
            Some(cwd) if !cwd.is_empty() => self.resolve(cwd),
            _ => self.cwd.clone(),
        };
        // A string runs through the shell; an argv vector runs its program directly, without shell parsing.
        let (program, args, stdin_command): (String, Vec<String>, Option<String>) = match command {
            ShellCommand::Line(line) => {
                let config = shell_config(self.shell_path.as_deref()).await?;
                if config.stdin_transport {
                    (config.shell, config.args, Some(line.clone()))
                } else {
                    let mut args = config.args;
                    args.push(line.clone());
                    (config.shell, args, None)
                }
            }
            ShellCommand::Argv(argv) => match argv.split_first() {
                None => {
                    return Err(ExecutionError::new(
                        ExecutionErrorCode::SpawnError,
                        "Empty argv: no program to run",
                    ))
                }
                Some((first, rest)) => (first.clone(), rest.to_vec(), None),
            },
        };
        if tokio::fs::metadata(&cwd).await.is_err() {
            return Err(ExecutionError::new(
                ExecutionErrorCode::SpawnError,
                format!("Working directory does not exist: {cwd}\nCannot execute bash commands."),
            ));
        }

        let mut cmd = Command::new(&program);
        cmd.args(&args)
            .current_dir(&cwd)
            .stdin(if stdin_command.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if options.inherit_env.unwrap_or(true) {
            cmd.envs(&self.shell_env).envs(&options.env);
        } else {
            cmd.env_clear().envs(&options.env);
        }
        #[cfg(unix)]
        cmd.process_group(0);
        let mut child = cmd.spawn().map_err(|error| {
            ExecutionError::new(ExecutionErrorCode::SpawnError, error.to_string())
        })?;
        let pid = child.id();
        if let Some(pid) = pid {
            self.active.lock().insert(pid);
        }
        if let (Some(text), Some(mut stdin)) = (stdin_command, child.stdin.take()) {
            tokio::spawn(async move {
                let _ = stdin.write_all(text.as_bytes()).await;
            });
        }
        let outcome = self
            .drive(&mut child, pid, options, context, timeout_ms, signal)
            .await;
        if let Some(pid) = pid {
            self.active.lock().remove(&pid);
        }
        outcome
    }

    async fn cleanup(&self, _context: &Context) {
        self.kill_active();
    }
}

impl LocalEnv {
    #[allow(clippy::too_many_arguments)]
    async fn drive(
        &self,
        child: &mut tokio::process::Child,
        pid: Option<u32>,
        options: &ShellExecOptions,
        context: &Context,
        timeout_ms: Option<u64>,
        signal: Option<pi_chord::context::AbortSignal>,
    ) -> Result<ShellExecResult, ExecutionError> {
        let mut stdout = child.stdout.take().expect("piped stdout");
        let mut stderr = child.stderr.take().expect("piped stderr");
        let mut out_buf = vec![0u8; CHUNK];
        let mut err_buf = vec![0u8; CHUNK];
        let (mut out_done, mut err_done) = (false, false);
        let mut out_decoder = StreamDecoder::new();
        let mut err_decoder = StreamDecoder::new();
        let mut exit: Option<ExitStatus> = None;
        let mut grace: Option<tokio::time::Instant> = None;
        let mut killed = false;
        let mut timed_out = false;
        let mut callback_error: Option<ExecutionError> = None;
        let mut spill = SpillState {
            started: false,
            file: None,
            path: None,
            prefix: Vec::new(),
            seen_bytes: 0,
            seen_newlines: 0,
            error: None,
        };

        let kill = |killed: &mut bool| {
            *killed = true;
            if let Some(pid) = pid {
                kill_process_tree(pid);
            }
        };
        let abort_future = async {
            match &signal {
                Some(signal) => {
                    signal.wait().await;
                }
                None => std::future::pending::<()>().await,
            }
        };
        tokio::pin!(abort_future);
        let timeout_future =
            tokio::time::sleep(Duration::from_millis(timeout_ms.unwrap_or(u64::MAX / 4)));
        tokio::pin!(timeout_future);
        let has_timeout = timeout_ms.is_some();

        loop {
            if exit.is_some() && out_done && err_done {
                break;
            }
            let grace_sleep = async {
                match grace {
                    Some(at) => tokio::time::sleep_until(at).await,
                    None => std::future::pending::<()>().await,
                }
            };
            // (stream, bytes) of a read that completed this iteration.
            let mut read: Option<(OutputStream, Vec<u8>)> = None;
            tokio::select! {
                biased;
                _ = &mut abort_future, if !killed => {
                    kill(&mut killed);
                }
                _ = &mut timeout_future, if has_timeout && !killed => {
                    timed_out = true;
                    kill(&mut killed);
                }
                status = child.wait(), if exit.is_none() => {
                    exit = Some(status.map_err(|error| ExecutionError::new(ExecutionErrorCode::SpawnError, error.to_string()))?);
                    grace = Some(tokio::time::Instant::now() + EXIT_STDIO_GRACE);
                }
                // The read branches come before the grace branch, and that
                // order is the whole point of `biased`.
                //
                // The grace is an idle timer: it says "stop waiting for a
                // descendant that has gone quiet", not "throw away what the
                // descendant already wrote". Node's own rule is the same --
                // every chunk that arrives re-arms the timer, and the timer
                // only ends the wait -- but node has no race to lose: a chunk
                // that reached the pipe is already in the stream, and the
                // 'data' event that delivers it has fired before the timer
                // callback that finalizes the streams.
                //
                // Here the chunk can be in the pipe while the runtime is
                // still busy, and the timer can expire in the meantime. With
                // the grace branch first, `select!` would take the expired
                // timer, leave the chunk in the pipe and drop it: a
                // descendant that wrote *inside* the window would lose its
                // output. Reading first means a chunk that is already there
                // is always taken, and the grace re-arms on it below -- the
                // same thing node does.
                result = stdout.read(&mut out_buf), if !out_done => {
                    match result {
                        Ok(0) | Err(_) => out_done = true,
                        Ok(n) => read = Some((OutputStream::Stdout, out_buf[..n].to_vec())),
                    }
                }
                result = stderr.read(&mut err_buf), if !err_done => {
                    match result {
                        Ok(0) | Err(_) => err_done = true,
                        Ok(n) => read = Some((OutputStream::Stderr, err_buf[..n].to_vec())),
                    }
                }
                _ = grace_sleep, if grace.is_some() => {
                    break;
                }
            }
            let Some((stream, chunk)) = read else {
                continue;
            };
            if exit.is_some() {
                grace = Some(tokio::time::Instant::now() + EXIT_STDIO_GRACE);
            }
            let decoder = if stream == OutputStream::Stdout {
                &mut out_decoder
            } else {
                &mut err_decoder
            };
            let text = decoder.decode(&chunk);
            if self.emit(&text, stream, options, context, &mut callback_error) {
                kill(&mut killed);
            }
            if let Some(config) = options.spill {
                if chunk.is_empty() || spill.error.is_some() {
                    continue;
                }
                if spill.started {
                    self.write_spill(&mut spill, &chunk, context).await;
                } else {
                    spill.seen_bytes += chunk.len() as u64;
                    spill.seen_newlines +=
                        chunk.iter().filter(|&&byte| byte == b'\n').count() as u64;
                    let lines = spill.seen_newlines + u64::from(chunk.last() != Some(&b'\n'));
                    if spill.seen_bytes <= config.after_bytes && lines <= config.after_lines {
                        spill.prefix.push(chunk);
                    } else {
                        spill.started = true;
                        match self
                            .create_temp_file(
                                &TempFileOptions {
                                    prefix: Some("pi-output-".into()),
                                    suffix: Some(".log".into()),
                                },
                                context,
                            )
                            .await
                        {
                            Err(error) => spill.error = Some(spill_failure(&error.message)),
                            Ok(path) => {
                                match tokio::fs::OpenOptions::new().append(true).open(&path).await {
                                    Ok(file) => spill.file = Some(file),
                                    Err(error) => {
                                        spill.error = Some(spill_failure(&error.to_string()))
                                    }
                                }
                                spill.path = Some(path);
                                for prefix in std::mem::take(&mut spill.prefix) {
                                    self.write_spill(&mut spill, &prefix, context).await;
                                }
                                self.write_spill(&mut spill, &chunk, context).await;
                            }
                        }
                    }
                }
                if spill.error.is_some() && !killed {
                    kill(&mut killed);
                }
            }
        }

        if let Some(mut file) = spill.file.take() {
            if spill.error.is_none() {
                if let Err(error) = file.flush().await {
                    spill.error = Some(spill_failure(&error.to_string()));
                }
            }
        }
        let tail = out_decoder.finish();
        self.emit(
            &tail,
            OutputStream::Stdout,
            options,
            context,
            &mut callback_error,
        );
        let tail = err_decoder.finish();
        self.emit(
            &tail,
            OutputStream::Stderr,
            options,
            context,
            &mut callback_error,
        );

        if let Some(error) = callback_error {
            return Err(error);
        }
        let interrupted = if timed_out {
            let seconds = timeout_ms.unwrap_or(0) as f64 / 1000.0;
            Some(ExecutionError::new(
                ExecutionErrorCode::Timeout,
                format!("timeout:{seconds}"),
            ))
        } else if signal.as_ref().is_some_and(|signal| signal.is_aborted()) {
            Some(ExecutionError::new(ExecutionErrorCode::Aborted, "aborted"))
        } else {
            None
        };
        if let Some(mut error) = interrupted {
            error.spill_path = spill.path.clone();
            return Err(error);
        }
        if let Some(error) = spill.error {
            return Err(error);
        }
        let exit_code = exit.as_ref().map(exit_code).unwrap_or(1);
        Ok(ShellExecResult {
            exit_code,
            spill_path: spill.path,
        })
    }

    /// Deliver decoded text; returns true when the callback failed (the command is to be killed).
    fn emit(
        &self,
        text: &str,
        stream: OutputStream,
        options: &ShellExecOptions,
        context: &Context,
        callback_error: &mut Option<ExecutionError>,
    ) -> bool {
        let Some(callback) = &options.on_output else {
            return false;
        };
        if text.is_empty() || callback_error.is_some() {
            return false;
        }
        let info = ShellOutputInfo {
            stream,
            skipped: None,
        };
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            callback(text, context, &info)
        }));
        if let Err(panic) = result {
            *callback_error = Some(ExecutionError::new(
                ExecutionErrorCode::CallbackError,
                panic_message(panic.as_ref()),
            ));
            return true;
        }
        false
    }

    async fn write_spill(&self, spill: &mut SpillState, chunk: &[u8], _context: &Context) {
        if spill.error.is_some() || chunk.is_empty() {
            return;
        }
        if let Some(file) = spill.file.as_mut() {
            if let Err(error) = file.write_all(chunk).await {
                spill.error = Some(spill_failure(&error.to_string()));
            }
        }
    }
}

fn spill_failure(message: &str) -> ExecutionError {
    ExecutionError::new(
        ExecutionErrorCode::Unknown,
        format!("Failed to preserve complete shell output: {message}"),
    )
}

// ─── file system ───────────────────────────────────────────────────────────────────────────────────

#[async_trait]
impl FileSystem for LocalEnv {
    fn id(&self) -> &str {
        LOCAL_ENV_ID
    }

    fn cwd(&self) -> String {
        self.cwd.clone()
    }

    async fn absolute_path(&self, path: &str, _context: &Context) -> Result<String, FileError> {
        Ok(self.resolve(path))
    }

    async fn join_path(&self, parts: &[String], _context: &Context) -> Result<String, FileError> {
        let sep = std::path::MAIN_SEPARATOR.to_string();
        let joined = parts
            .iter()
            .filter(|part| !part.is_empty())
            .cloned()
            .collect::<Vec<_>>()
            .join(&sep);
        Ok(normalize(Path::new(&joined)).to_string_lossy().into_owned())
    }

    async fn read_text_file(&self, path: &str, context: &Context) -> Result<String, FileError> {
        let bytes = self.read_binary_file(path, context).await?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    async fn open_text_line_reader(
        &self,
        path: &str,
        context: &Context,
    ) -> Result<Box<dyn TextLineReader>, FileError> {
        let resolved = self.resolve(path);
        check_abort(context, Some(&resolved))?;
        let file = std::fs::File::open(&resolved)
            .map_err(|error| to_file_error(&error, "open", &resolved))?;
        check_abort(context, Some(&resolved))?;
        Ok(Box::new(LocalTextLineReader {
            file: Some(Arc::new(file)),
            path: resolved,
            decoder: StreamDecoder::new(),
            offset: 0,
            buffered: String::new(),
            ended: false,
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
        let result = loop {
            if max_lines.is_some_and(|max| lines.len() >= max) {
                break Ok(());
            }
            match reader.read_line(context).await {
                Err(error) => break Err(error),
                Ok(None) => break Ok(()),
                Ok(Some(line)) => lines.push(line.text),
            }
        };
        reader.close(context).await;
        result.map(|()| lines)
    }

    async fn read_binary_file(&self, path: &str, context: &Context) -> Result<Vec<u8>, FileError> {
        let resolved = self.resolve(path);
        check_abort(context, Some(&resolved))?;
        let bytes = tokio::fs::read(&resolved)
            .await
            .map_err(|error| to_file_error(&error, "open", &resolved))?;
        check_abort(context, Some(&resolved))?;
        Ok(bytes)
    }

    async fn open_binary_reader(
        &self,
        path: &str,
        no_follow: bool,
        context: &Context,
    ) -> Result<Arc<dyn BinaryReader>, FileError> {
        let resolved = self.resolve(path);
        check_abort(context, Some(&resolved))?;
        let target = resolved.clone();
        let opened = tokio::task::spawn_blocking(move || -> Result<std::fs::File, FileError> {
            let mut options = std::fs::OpenOptions::new();
            options.read(true);
            #[cfg(unix)]
            {
                use nix::fcntl::OFlag;
                use std::os::unix::fs::OpenOptionsExt;
                // Nonblocking, so opening a FIFO does not wait for a writer.
                let mut flags = OFlag::O_NONBLOCK.bits();
                if no_follow {
                    flags |= OFlag::O_NOFOLLOW.bits();
                }
                options.custom_flags(flags);
            }
            #[cfg(not(unix))]
            {
                // Windows has no O_NOFOLLOW; check the final component before opening (not race-free).
                if no_follow
                    && std::fs::symlink_metadata(&target).is_ok_and(|m| m.file_type().is_symlink())
                {
                    return Err(symlink_refused(&target));
                }
            }
            match options.open(&target) {
                Ok(file) => Ok(file),
                Err(error) => {
                    // O_NOFOLLOW reports a final-component symlink as ELOOP (EMLINK on some BSDs).
                    #[cfg(unix)]
                    if no_follow {
                        let code = error.raw_os_error();
                        if code == Some(nix::errno::Errno::ELOOP as i32)
                            || code == Some(nix::errno::Errno::EMLINK as i32)
                        {
                            return Err(symlink_refused(&target));
                        }
                    }
                    Err(to_file_error(&error, "open", &target))
                }
            }
        })
        .await
        .map_err(|error| {
            FileError::new(FileErrorCode::Unknown, error.to_string(), Some(&resolved))
        })??;
        let metadata = opened
            .metadata()
            .map_err(|error| to_file_error(&error, "fstat", &resolved))?;
        if !metadata.is_file() {
            return Err(if metadata.is_dir() {
                FileError::new(
                    FileErrorCode::IsDirectory,
                    "EISDIR: illegal operation on a directory, read",
                    Some(&resolved),
                )
            } else {
                FileError::new(
                    FileErrorCode::Invalid,
                    "Not a regular file",
                    Some(&resolved),
                )
            });
        }
        check_abort(context, Some(&resolved))?;
        Ok(Arc::new(LocalBinaryReader {
            file: Mutex::new(Some(Arc::new(opened))),
            path: resolved,
        }))
    }

    async fn write_file(
        &self,
        path: &str,
        content: FileContent,
        context: &Context,
    ) -> Result<(), FileError> {
        let resolved = self.resolve(path);
        check_abort(context, Some(&resolved))?;
        if let Some(parent) = Path::new(&resolved).parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(|error| to_file_error(&error, "mkdir", &resolved))?;
        }
        check_abort(context, Some(&resolved))?;
        tokio::fs::write(&resolved, content.as_bytes())
            .await
            .map_err(|error| to_file_error(&error, "open", &resolved))
    }

    async fn append_file(
        &self,
        path: &str,
        content: FileContent,
        context: &Context,
    ) -> Result<(), FileError> {
        let resolved = self.resolve(path);
        check_abort(context, Some(&resolved))?;
        if let Some(parent) = Path::new(&resolved).parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(|error| to_file_error(&error, "mkdir", &resolved))?;
        }
        check_abort(context, Some(&resolved))?;
        let mut file = tokio::fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(&resolved)
            .await
            .map_err(|error| to_file_error(&error, "open", &resolved))?;
        file.write_all(content.as_bytes())
            .await
            .map_err(|error| to_file_error(&error, "write", &resolved))?;
        file.flush()
            .await
            .map_err(|error| to_file_error(&error, "fsync", &resolved))?;
        check_abort(context, Some(&resolved))
    }

    async fn truncate_file(
        &self,
        path: &str,
        size: u64,
        context: &Context,
    ) -> Result<(), FileError> {
        let resolved = self.resolve(path);
        check_abort(context, Some(&resolved))?;
        let file = tokio::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&resolved)
            .await
            .map_err(|error| to_file_error(&error, "open", &resolved))?;
        file.set_len(size)
            .await
            .map_err(|error| to_file_error(&error, "ftruncate", &resolved))?;
        check_abort(context, Some(&resolved))
    }

    async fn flush_file(&self, path: &str, context: &Context) -> Result<(), FileError> {
        let resolved = self.resolve(path);
        check_abort(context, Some(&resolved))?;
        let file = tokio::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&resolved)
            .await
            .map_err(|error| to_file_error(&error, "open", &resolved))?;
        // POSIX refuses to open a directory for writing; Windows opens it, so check explicitly.
        let metadata = file
            .metadata()
            .await
            .map_err(|error| to_file_error(&error, "fstat", &resolved))?;
        if metadata.is_dir() {
            return Err(FileError::new(
                FileErrorCode::IsDirectory,
                "Is a directory",
                Some(&resolved),
            ));
        }
        file.sync_all()
            .await
            .map_err(|error| to_file_error(&error, "fsync", &resolved))?;
        check_abort(context, Some(&resolved))
    }

    async fn rename_file(
        &self,
        source: &str,
        destination: &str,
        context: &Context,
    ) -> Result<(), FileError> {
        let source = self.resolve(source);
        let destination = self.resolve(destination);
        check_abort(context, Some(&destination))?;
        tokio::fs::rename(&source, &destination)
            .await
            .map_err(|error| {
                let message =
                    node_message(&error, "rename", &format!("{source}' -> '{destination}"));
                FileError::new(file_error_code(&error), message, Some(&source))
            })
    }

    async fn file_info(&self, path: &str, context: &Context) -> Result<FileInfo, FileError> {
        let resolved = self.resolve(path);
        check_abort(context, Some(&resolved))?;
        let metadata = tokio::fs::symlink_metadata(&resolved)
            .await
            .map_err(|error| to_file_error(&error, "lstat", &resolved))?;
        file_info_from(&resolved, &metadata)
    }

    async fn list_dir(&self, path: &str, context: &Context) -> Result<Vec<FileInfo>, FileError> {
        let resolved = self.resolve(path);
        check_abort(context, Some(&resolved))?;
        let mut dir = tokio::fs::read_dir(&resolved)
            .await
            .map_err(|error| to_file_error(&error, "scandir", &resolved))?;
        let mut infos = Vec::new();
        loop {
            let entry = match dir.next_entry().await {
                Ok(Some(entry)) => entry,
                Ok(None) => break,
                Err(error) => return Err(to_file_error(&error, "readdir", &resolved)),
            };
            check_abort(context, Some(&resolved))?;
            let entry_path = normalize(&Path::new(&resolved).join(entry.file_name()))
                .to_string_lossy()
                .into_owned();
            let metadata = tokio::fs::symlink_metadata(&entry_path)
                .await
                .map_err(|error| to_file_error(&error, "lstat", &entry_path))?;
            if let Ok(info) = file_info_from(&entry_path, &metadata) {
                infos.push(info);
            }
        }
        Ok(infos)
    }

    async fn open_dir_reader(
        &self,
        path: &str,
        context: &Context,
    ) -> Result<Box<dyn DirReader>, FileError> {
        let resolved = self.resolve(path);
        check_abort(context, Some(&resolved))?;
        let dir = tokio::fs::read_dir(&resolved)
            .await
            .map_err(|error| to_file_error(&error, "opendir", &resolved))?;
        check_abort(context, Some(&resolved))?;
        Ok(Box::new(LocalDirReader {
            dir: Some(dir),
            path: resolved,
            done: false,
        }))
    }

    async fn watch(
        &self,
        targets: &[WatchTarget],
        on_change: WatchCallback,
        context: &Context,
    ) -> Result<Box<dyn FileWatcher>, FileError> {
        check_abort(context, None)?;
        let cwd = self.cwd.clone();
        let targets = targets.to_vec();
        let options = self.watch;
        let watcher = tokio::task::spawn_blocking(move || {
            LocalFileWatcher::open(
                &targets,
                |path| resolve_path(&cwd, path),
                on_change,
                options,
            )
        })
        .await
        .map_err(|error| FileError::new(FileErrorCode::Unknown, error.to_string(), None))??;
        if is_aborted(context) {
            FileWatcher::close(&watcher, context).await;
            return Err(aborted_error(None));
        }
        Ok(Box::new(watcher))
    }

    async fn canonical_path(&self, path: &str, context: &Context) -> Result<String, FileError> {
        let resolved = self.resolve(path);
        check_abort(context, Some(&resolved))?;
        tokio::fs::canonicalize(&resolved)
            .await
            .map(|path| path.to_string_lossy().into_owned())
            .map_err(|error| to_file_error(&error, "realpath", &resolved))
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
        let resolved = self.resolve(path);
        check_abort(context, Some(&resolved))?;
        let result = if options.recursive {
            tokio::fs::create_dir_all(&resolved).await
        } else {
            tokio::fs::create_dir(&resolved).await
        };
        result.map_err(|error| to_file_error(&error, "mkdir", &resolved))
    }

    async fn remove(
        &self,
        path: &str,
        options: RemoveOptions,
        context: &Context,
    ) -> Result<(), FileError> {
        let resolved = self.resolve(path);
        check_abort(context, Some(&resolved))?;
        let result = match tokio::fs::symlink_metadata(&resolved).await {
            Err(error) => Err(error),
            Ok(metadata) if metadata.is_dir() => {
                if options.recursive {
                    tokio::fs::remove_dir_all(&resolved).await
                } else {
                    return Err(FileError::new(
                        FileErrorCode::Unknown,
                        format!(
                            "Path is a directory: rm returned EISDIR (is a directory) {resolved}"
                        ),
                        Some(&resolved),
                    ));
                }
            }
            Ok(_) => tokio::fs::remove_file(&resolved).await,
        };
        match result {
            Err(error) if error.kind() == io::ErrorKind::NotFound && options.force => Ok(()),
            Err(error) => Err(to_file_error(&error, "rm", &resolved)),
            Ok(()) => Ok(()),
        }
    }

    async fn create_temp_dir(
        &self,
        prefix: Option<&str>,
        context: &Context,
    ) -> Result<String, FileError> {
        check_abort(context, None)?;
        let prefix = prefix.unwrap_or("tmp-").to_owned();
        let base = self.temp_base();
        tokio::task::spawn_blocking(move || {
            tempfile::Builder::new()
                .prefix(&prefix)
                .tempdir_in(&base)
                .map(|dir| dir.keep().to_string_lossy().into_owned())
                .map_err(|error| to_file_error(&error, "mkdtemp", ""))
        })
        .await
        .map_err(|error| FileError::new(FileErrorCode::Unknown, error.to_string(), None))?
    }

    async fn create_temp_file(
        &self,
        options: &TempFileOptions,
        context: &Context,
    ) -> Result<String, FileError> {
        let dir = self.create_temp_dir(Some("tmp-"), context).await?;
        let name = format!(
            "{}{}{}",
            options.prefix.as_deref().unwrap_or(""),
            uuid::Uuid::new_v4(),
            options.suffix.as_deref().unwrap_or("")
        );
        let path = normalize(&Path::new(&dir).join(name))
            .to_string_lossy()
            .into_owned();
        tokio::fs::write(&path, b"")
            .await
            .map_err(|error| to_file_error(&error, "open", &path))?;
        Ok(path)
    }

    async fn cleanup(&self, _context: &Context) {
        self.kill_active();
    }
}

fn symlink_refused(path: &str) -> FileError {
    FileError::new(
        FileErrorCode::Invalid,
        "Refusing to follow a symbolic link",
        Some(path),
    )
}
