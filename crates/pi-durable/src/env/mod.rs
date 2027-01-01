//! Execution environment: portable filesystem and shell capabilities. Port of
//! `packages/durable/src/env/index.ts`.
//!
//! Operations return `Result<_, FileError>` / `Result<_, ExecutionError>` (expected failures are values,
//! like the TS `Result` type). Readers and watchers are boxed trait objects. Callbacks (`on_output`,
//! watch `on_change`) are `Arc<dyn Fn ..>`.
//!
//! Deviations from TS: `cwd` is a getter only (`FileSystem::cwd`); `exec` takes a [`ShellCommand`]
//! enum instead of `string | string[]`; `list_files` has a default `not_supported` implementation
//! (TS: the optional method is absent).

use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;

use async_trait::async_trait;
use pi_chord::context::Context;

pub mod decode;
pub mod line_scan;
pub mod local;
pub mod watch;

pub use decode::{range_decoder, starts_with_bom, StreamDecoder};
pub use line_scan::LineScanner;
pub use local::{LocalEnv, LocalEnvOptions, LOCAL_ENV_ID};
pub use watch::{LocalFileWatcher, WatchOptions};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FileKind {
    File,
    Directory,
    Symlink,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FileErrorCode {
    Aborted,
    NotFound,
    PermissionDenied,
    NotDirectory,
    IsDirectory,
    Invalid,
    NotSupported,
    Unknown,
}

impl FileErrorCode {
    /// The TS string form (`"not_found"`, ...), also the daemon wire form.
    pub fn as_str(self) -> &'static str {
        match self {
            FileErrorCode::Aborted => "aborted",
            FileErrorCode::NotFound => "not_found",
            FileErrorCode::PermissionDenied => "permission_denied",
            FileErrorCode::NotDirectory => "not_directory",
            FileErrorCode::IsDirectory => "is_directory",
            FileErrorCode::Invalid => "invalid",
            FileErrorCode::NotSupported => "not_supported",
            FileErrorCode::Unknown => "unknown",
        }
    }

    pub fn parse(code: &str) -> Option<Self> {
        Some(match code {
            "aborted" => FileErrorCode::Aborted,
            "not_found" => FileErrorCode::NotFound,
            "permission_denied" => FileErrorCode::PermissionDenied,
            "not_directory" => FileErrorCode::NotDirectory,
            "is_directory" => FileErrorCode::IsDirectory,
            "invalid" => FileErrorCode::Invalid,
            "not_supported" => FileErrorCode::NotSupported,
            "unknown" => FileErrorCode::Unknown,
            _ => return None,
        })
    }
}

/// A failed filesystem operation (`FileError`).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct FileError {
    pub code: FileErrorCode,
    pub message: String,
    pub path: Option<String>,
}

impl FileError {
    pub fn new(code: FileErrorCode, message: impl Into<String>, path: Option<&str>) -> Self {
        FileError {
            code,
            message: message.into(),
            path: path.map(str::to_owned),
        }
    }
}

impl fmt::Display for FileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for FileError {}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ExecutionErrorCode {
    Aborted,
    Timeout,
    ShellUnavailable,
    SpawnError,
    CallbackError,
    Unknown,
}

impl ExecutionErrorCode {
    pub fn as_str(self) -> &'static str {
        match self {
            ExecutionErrorCode::Aborted => "aborted",
            ExecutionErrorCode::Timeout => "timeout",
            ExecutionErrorCode::ShellUnavailable => "shell_unavailable",
            ExecutionErrorCode::SpawnError => "spawn_error",
            ExecutionErrorCode::CallbackError => "callback_error",
            ExecutionErrorCode::Unknown => "unknown",
        }
    }

    pub fn parse(code: &str) -> Option<Self> {
        Some(match code {
            "aborted" => ExecutionErrorCode::Aborted,
            "timeout" => ExecutionErrorCode::Timeout,
            "shell_unavailable" => ExecutionErrorCode::ShellUnavailable,
            "spawn_error" => ExecutionErrorCode::SpawnError,
            "callback_error" => ExecutionErrorCode::CallbackError,
            "unknown" => ExecutionErrorCode::Unknown,
            _ => return None,
        })
    }
}

/// A failed command execution (`ExecutionError`).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ExecutionError {
    pub code: ExecutionErrorCode,
    pub message: String,
    /// Spill file of a command that timed out or was aborted after its output crossed the spill thresholds.
    pub spill_path: Option<String>,
}

impl ExecutionError {
    pub fn new(code: ExecutionErrorCode, message: impl Into<String>) -> Self {
        ExecutionError {
            code,
            message: message.into(),
            spill_path: None,
        }
    }
}

impl fmt::Display for ExecutionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ExecutionError {}

#[derive(Clone, PartialEq, Debug)]
pub struct FileInfo {
    pub name: String,
    pub path: String,
    pub kind: FileKind,
    pub size: u64,
    pub mtime_ms: f64,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct TextLine {
    pub text: String,
    pub terminated: bool,
}

#[async_trait]
pub trait TextLineReader: Send {
    /// The next line, or `None` at end of file.
    async fn read_line(&mut self, context: &Context) -> Result<Option<TextLine>, FileError>;
    async fn close(&mut self, context: &Context);
}

/// Where lines of a file are, as `BinaryReader::scan_lines` found them.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct LineScan {
    /// Newline bytes in the whole file; it has `newlines + 1` lines.
    pub newlines: u64,
    /// Byte range of the selected lines, without the newline that ends the last one.
    pub start: u64,
    pub end: u64,
    pub first_line_end: u64,
    pub last_line_start: u64,
    /// UTF-8 byte length of the decoded selection and of its first line.
    pub selected_bytes: u64,
    pub first_line_bytes: u64,
}

/// Positional reads from one opened regular file.
#[async_trait]
pub trait BinaryReader: Send + Sync {
    async fn info(&self, context: &Context) -> Result<FileInfo, FileError>;
    /// Up to `length` bytes at `offset`; fewer only at end of file.
    async fn read(
        &self,
        offset: u64,
        length: usize,
        context: &Context,
    ) -> Result<Vec<u8>, FileError>;
    /// Locate lines `[start_line, end_line)` (`end_line` `None`: to the end), 0-based.
    async fn scan_lines(
        &self,
        start_line: u64,
        end_line: Option<u64>,
        context: &Context,
    ) -> Result<LineScan, FileError>;
    async fn close(&self, context: &Context);
}

/// Names excluded from a watch.
#[derive(Clone, Default, PartialEq, Eq, Debug)]
pub struct WatchExclude {
    pub hidden: bool,
    pub names: Vec<String>,
}

/// A file or directory to watch. It may be missing; creating it is a change.
#[derive(Clone, Default, PartialEq, Eq, Debug)]
pub struct WatchTarget {
    pub path: String,
    pub recursive: bool,
    pub exclude: Option<WatchExclude>,
}

/// What changed (`WatchChange`).
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum WatchChange {
    /// Something at or below each path may have changed.
    Paths(Vec<String>),
    /// Coverage was uncertain for a while; rescan everything watched.
    Overflow,
    /// The watcher stopped; no calls follow.
    Error(FileError),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum WatchMode {
    Native,
    Polling,
}

#[async_trait]
pub trait FileWatcher: Send + Sync {
    fn mode(&self) -> WatchMode;
    /// Stop watching; no `on_change` call starts after this resolves. Idempotent.
    async fn close(&self, context: &Context);
}

pub type WatchCallback = Arc<dyn Fn(WatchChange) + Send + Sync>;

#[derive(Clone, PartialEq, Debug, Default)]
pub struct DirPage {
    pub entries: Vec<FileInfo>,
    pub done: bool,
}

#[async_trait]
pub trait DirReader: Send {
    async fn next(&mut self, max_entries: usize, context: &Context) -> Result<DirPage, FileError>;
    async fn close(&mut self, context: &Context);
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ListFilesOptions {
    /// Include hidden names; default true. `.git` is never listed.
    pub hidden: Option<bool>,
    /// Skip what git ignores inside work trees; default true.
    pub gitignore: Option<bool>,
    pub exclude: Vec<String>,
    /// Default 50 000.
    pub max_entries: Option<usize>,
    /// Default 4 MiB, at most 15.9 MiB.
    pub max_bytes: Option<usize>,
    /// Default 10 000 ms.
    pub timeout_ms: Option<u64>,
}

impl Default for ListFilesOptions {
    fn default() -> Self {
        ListFilesOptions {
            hidden: None,
            gitignore: None,
            exclude: Vec::new(),
            max_entries: None,
            max_bytes: None,
            timeout_ms: None,
        }
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct FileListEntry {
    /// Relative to the listed directory, with `/` separators.
    pub path: String,
    pub kind: FileKind,
}

#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct FileListing {
    pub entries: Vec<FileListEntry>,
    pub truncated: bool,
}

/// `recursive` defaults to true, as in TS.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct CreateDirOptions {
    pub recursive: bool,
}

impl Default for CreateDirOptions {
    fn default() -> Self {
        CreateDirOptions { recursive: true }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct RemoveOptions {
    pub recursive: bool,
    pub force: bool,
}

#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct TempFileOptions {
    pub prefix: Option<String>,
    pub suffix: Option<String>,
}

/// File content for `write_file` / `append_file`.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum FileContent {
    Text(String),
    Bytes(Vec<u8>),
}

impl FileContent {
    pub fn as_bytes(&self) -> &[u8] {
        match self {
            FileContent::Text(text) => text.as_bytes(),
            FileContent::Bytes(bytes) => bytes,
        }
    }
}

impl From<&str> for FileContent {
    fn from(value: &str) -> Self {
        FileContent::Text(value.to_owned())
    }
}
impl From<String> for FileContent {
    fn from(value: String) -> Self {
        FileContent::Text(value)
    }
}
impl From<Vec<u8>> for FileContent {
    fn from(value: Vec<u8>) -> Self {
        FileContent::Bytes(value)
    }
}
impl From<&[u8]> for FileContent {
    fn from(value: &[u8]) -> Self {
        FileContent::Bytes(value.to_vec())
    }
}

/// Portable filesystem capability.
#[async_trait]
pub trait FileSystem: Send + Sync {
    /// The file namespace: equal ids see the same files at the same paths, whatever their `cwd`.
    fn id(&self) -> &str;
    fn cwd(&self) -> String;
    async fn absolute_path(&self, path: &str, context: &Context) -> Result<String, FileError>;
    async fn join_path(&self, parts: &[String], context: &Context) -> Result<String, FileError>;
    async fn read_text_file(&self, path: &str, context: &Context) -> Result<String, FileError>;
    async fn open_text_line_reader(
        &self,
        path: &str,
        context: &Context,
    ) -> Result<Box<dyn TextLineReader>, FileError>;
    async fn read_text_lines(
        &self,
        path: &str,
        max_lines: Option<usize>,
        context: &Context,
    ) -> Result<Vec<String>, FileError>;
    async fn read_binary_file(&self, path: &str, context: &Context) -> Result<Vec<u8>, FileError>;
    /// Open a regular file for bounded positional reads. With `no_follow`, a symbolic link as the final
    /// component fails with `invalid`.
    async fn open_binary_reader(
        &self,
        path: &str,
        no_follow: bool,
        context: &Context,
    ) -> Result<Arc<dyn BinaryReader>, FileError>;
    async fn write_file(
        &self,
        path: &str,
        content: FileContent,
        context: &Context,
    ) -> Result<(), FileError>;
    async fn append_file(
        &self,
        path: &str,
        content: FileContent,
        context: &Context,
    ) -> Result<(), FileError>;
    async fn truncate_file(
        &self,
        path: &str,
        size: u64,
        context: &Context,
    ) -> Result<(), FileError>;
    async fn flush_file(&self, path: &str, context: &Context) -> Result<(), FileError>;
    async fn rename_file(
        &self,
        source: &str,
        destination: &str,
        context: &Context,
    ) -> Result<(), FileError>;
    async fn file_info(&self, path: &str, context: &Context) -> Result<FileInfo, FileError>;
    async fn list_dir(&self, path: &str, context: &Context) -> Result<Vec<FileInfo>, FileError>;
    /// Optional; the default fails with `not_supported`.
    async fn list_files(
        &self,
        path: &str,
        options: &ListFilesOptions,
        context: &Context,
    ) -> Result<FileListing, FileError> {
        let _ = (options, context);
        Err(FileError::new(
            FileErrorCode::NotSupported,
            "listFiles is not supported",
            Some(path),
        ))
    }
    async fn open_dir_reader(
        &self,
        path: &str,
        context: &Context,
    ) -> Result<Box<dyn DirReader>, FileError>;
    async fn watch(
        &self,
        targets: &[WatchTarget],
        on_change: WatchCallback,
        context: &Context,
    ) -> Result<Box<dyn FileWatcher>, FileError>;
    async fn canonical_path(&self, path: &str, context: &Context) -> Result<String, FileError>;
    async fn exists(&self, path: &str, context: &Context) -> Result<bool, FileError>;
    async fn create_dir(
        &self,
        path: &str,
        options: CreateDirOptions,
        context: &Context,
    ) -> Result<(), FileError>;
    async fn remove(
        &self,
        path: &str,
        options: RemoveOptions,
        context: &Context,
    ) -> Result<(), FileError>;
    async fn create_temp_dir(
        &self,
        prefix: Option<&str>,
        context: &Context,
    ) -> Result<String, FileError>;
    async fn create_temp_file(
        &self,
        options: &TempFileOptions,
        context: &Context,
    ) -> Result<String, FileError>;
    async fn cleanup(&self, context: &Context);
}

/// Spill the complete output to a temporary file once it exceeds either threshold.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ShellSpillOptions {
    pub after_bytes: u64,
    /// Complete or partial lines.
    pub after_lines: u64,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ShellExecResult {
    pub exit_code: i32,
    pub spill_path: Option<String>,
}

/// The tail of the combined output a caller keeps, and how often it samples it.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct ShellOutputWindow {
    pub max_bytes: u64,
    pub max_lines: u64,
    pub min_interval_ms: u64,
    pub bytes_per_second: f64,
}

/// Output an environment omitted (`ShellOutputSkip`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ShellOutputSkip {
    pub bytes: u64,
    pub newlines: u64,
    pub ends_with_newline: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum OutputStream {
    Stdout,
    Stderr,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ShellOutputInfo {
    pub stream: OutputStream,
    pub skipped: Option<ShellOutputSkip>,
}

pub type OutputCallback = Arc<dyn Fn(&str, &Context, &ShellOutputInfo) + Send + Sync>;

#[derive(Clone, Default)]
pub struct ShellExecOptions {
    pub cwd: Option<String>,
    pub env: HashMap<String, String>,
    /// Default true.
    pub inherit_env: Option<bool>,
    pub timeout_ms: Option<u64>,
    pub on_output: Option<OutputCallback>,
    pub spill: Option<ShellSpillOptions>,
    pub window: Option<ShellOutputWindow>,
}

/// A command: a string runs through the shell, a vector runs `argv[0]` directly.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum ShellCommand {
    Line(String),
    Argv(Vec<String>),
}

impl From<&str> for ShellCommand {
    fn from(value: &str) -> Self {
        ShellCommand::Line(value.to_owned())
    }
}
impl From<String> for ShellCommand {
    fn from(value: String) -> Self {
        ShellCommand::Line(value)
    }
}
impl From<Vec<String>> for ShellCommand {
    fn from(value: Vec<String>) -> Self {
        ShellCommand::Argv(value)
    }
}

#[async_trait]
pub trait Shell: Send + Sync {
    async fn exec(
        &self,
        command: &ShellCommand,
        options: &ShellExecOptions,
        context: &Context,
    ) -> Result<ShellExecResult, ExecutionError>;
    /// Kill every command this environment still runs.
    async fn cleanup(&self, context: &Context);
}

/// `FileSystem + Shell`. Both traits have a `cleanup`; call it as `FileSystem::cleanup(&env, ..)` or
/// `Shell::cleanup(&env, ..)` when both are in scope.
pub trait ExecutionEnv: FileSystem + Shell {}
impl<T: FileSystem + Shell + ?Sized> ExecutionEnv for T {}
