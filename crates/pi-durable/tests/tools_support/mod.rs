//! Test support of the tools tests: a `ToolHost` that records what a tool streams, and an environment that wraps
//! `LocalEnv` with hooks (the TypeScript tests subclass `NodeExecutionEnv` instead).
#![allow(dead_code)]

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures::future::BoxFuture;
use parking_lot::Mutex;
use pi_chord::context::{background_context, Context};
use pi_durable::env::{
    BinaryReader, CreateDirOptions, DirReader, ExecutionEnv, ExecutionError, FileContent,
    FileError, FileInfo, FileListing, FileSystem, FileWatcher, LineScan, ListFilesOptions,
    LocalEnv, LocalEnvOptions, RemoveOptions, Shell, ShellCommand, ShellExecOptions,
    ShellExecResult, TempFileOptions, TextLineReader, WatchCallback, WatchTarget,
};
use pi_durable::harness::output::OutputSkip;
use pi_durable::harness::tool::OutputWindow;
use pi_durable::harness::{ToolDiagnostic, ToolExecutionResult};
use pi_durable::tools::{ImageModel, OutputSink, ToolHost, DEFAULT_IMAGE_LIMITS};
use pi_durable::Result;
use serde_json::Value;
use tempfile::TempDir;

pub fn ctx() -> &'static Context {
    background_context()
}

pub fn temp_dir() -> (TempDir, String) {
    let dir = tempfile::Builder::new()
        .prefix("pi-durable-tools-")
        .tempdir()
        .unwrap();
    let root = std::fs::canonicalize(dir.path())
        .unwrap()
        .to_string_lossy()
        .into_owned();
    (dir, root)
}

pub fn local(root: &str) -> LocalEnv {
    LocalEnv::new(LocalEnvOptions::new(root))
}

/// A minimal tool host: the environment, collected output and diagnostics, and nothing durable.
pub struct FakeHost {
    pub env: Option<Arc<dyn ExecutionEnv>>,
    pub output: Arc<Mutex<Vec<(String, Option<OutputSkip>)>>>,
    pub diagnostics: Mutex<Vec<ToolDiagnostic>>,
    pub window: Option<OutputWindow>,
    pub model: ImageModel,
}

impl FakeHost {
    pub fn new(env: Option<Arc<dyn ExecutionEnv>>) -> FakeHost {
        FakeHost {
            env,
            output: Arc::new(Mutex::new(Vec::new())),
            diagnostics: Mutex::new(Vec::new()),
            window: None,
            model: ImageModel {
                vision: true,
                limits: DEFAULT_IMAGE_LIMITS,
            },
        }
    }

    pub fn of(env: impl ExecutionEnv + 'static) -> FakeHost {
        FakeHost::new(Some(Arc::new(env)))
    }

    /// Everything streamed, concatenated.
    pub fn streamed(&self) -> String {
        self.output
            .lock()
            .iter()
            .map(|(text, _)| text.as_str())
            .collect()
    }

    pub fn reported(&self) -> Vec<ToolDiagnostic> {
        self.diagnostics.lock().clone()
    }
}

#[async_trait]
impl ToolHost for FakeHost {
    fn env(&self) -> Option<Arc<dyn ExecutionEnv>> {
        self.env.clone()
    }

    fn output_sink(&self) -> OutputSink {
        let output = self.output.clone();
        Arc::new(move |text, skipped| {
            output.lock().push((text.to_owned(), skipped));
            Ok(())
        })
    }

    fn retained_output(&self) -> Result<(String, bool)> {
        Ok((self.streamed(), false))
    }

    fn diagnostic(&self, diagnostic: ToolDiagnostic) -> Result<()> {
        self.diagnostics.lock().push(diagnostic);
        Ok(())
    }

    fn output_window(&self) -> Option<OutputWindow> {
        self.window
    }

    async fn image_model(&self, _context: &Context) -> Result<ImageModel> {
        Ok(self.model)
    }
}

pub fn text_output(result: &ToolExecutionResult) -> String {
    result
        .output
        .iter()
        .flatten()
        .filter(|block| block["type"] == "text")
        .filter_map(|block| block["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn diagnostic_text(result: &ToolExecutionResult) -> String {
    result
        .diagnostics
        .iter()
        .flatten()
        .map(|diagnostic| diagnostic.message.as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

pub type WriteHook = Arc<dyn Fn(&str, &FileContent) -> BoxFuture<'static, ()> + Send + Sync>;
pub type ReadHook = Arc<dyn Fn(u64, usize) + Send + Sync>;
pub type ExecHook = Arc<
    dyn Fn(
            ShellCommand,
            ShellExecOptions,
            Context,
        ) -> BoxFuture<'static, std::result::Result<ShellExecResult, ExecutionError>>
        + Send
        + Sync,
>;

/// `LocalEnv` with hooks: a hook before each `write_file`, a delay before `read_text_file`, a callback after each
/// positional read of an opened reader (with the largest read recorded), another file system id, and a replacement
/// for `exec`.
pub struct HookedEnv {
    pub inner: LocalEnv,
    pub id: Option<String>,
    pub before_write: Option<WriteHook>,
    pub read_text_delay: Option<Duration>,
    pub after_read: Option<ReadHook>,
    pub largest_read: Arc<Mutex<usize>>,
    pub exec: Option<ExecHook>,
    /// Write with the background context, so a write that began before an abort still completes.
    pub write_in_background: bool,
}

impl HookedEnv {
    pub fn new(root: &str) -> HookedEnv {
        HookedEnv {
            inner: local(root),
            id: None,
            before_write: None,
            read_text_delay: None,
            after_read: None,
            largest_read: Arc::new(Mutex::new(0)),
            exec: None,
            write_in_background: false,
        }
    }
}

struct HookedReader {
    inner: Arc<dyn BinaryReader>,
    after_read: Option<ReadHook>,
    largest: Arc<Mutex<usize>>,
}

#[async_trait]
impl BinaryReader for HookedReader {
    async fn info(&self, context: &Context) -> std::result::Result<FileInfo, FileError> {
        self.inner.info(context).await
    }

    async fn read(
        &self,
        offset: u64,
        length: usize,
        context: &Context,
    ) -> std::result::Result<Vec<u8>, FileError> {
        {
            let mut largest = self.largest.lock();
            *largest = (*largest).max(length);
        }
        let bytes = self.inner.read(offset, length, context).await;
        if let Some(hook) = &self.after_read {
            hook(offset, length);
        }
        bytes
    }

    async fn scan_lines(
        &self,
        start_line: u64,
        end_line: Option<u64>,
        context: &Context,
    ) -> std::result::Result<LineScan, FileError> {
        self.inner.scan_lines(start_line, end_line, context).await
    }

    async fn close(&self, context: &Context) {
        self.inner.close(context).await
    }
}

type FsResult<T> = std::result::Result<T, FileError>;

#[async_trait]
impl FileSystem for HookedEnv {
    fn id(&self) -> &str {
        self.id.as_deref().unwrap_or_else(|| self.inner.id())
    }
    fn cwd(&self) -> String {
        FileSystem::cwd(&self.inner)
    }
    async fn absolute_path(&self, path: &str, context: &Context) -> FsResult<String> {
        self.inner.absolute_path(path, context).await
    }
    async fn join_path(&self, parts: &[String], context: &Context) -> FsResult<String> {
        self.inner.join_path(parts, context).await
    }
    async fn read_text_file(&self, path: &str, context: &Context) -> FsResult<String> {
        if let Some(delay) = self.read_text_delay {
            tokio::time::sleep(delay).await;
        }
        self.inner.read_text_file(path, context).await
    }
    async fn open_text_line_reader(
        &self,
        path: &str,
        context: &Context,
    ) -> FsResult<Box<dyn TextLineReader>> {
        self.inner.open_text_line_reader(path, context).await
    }
    async fn read_text_lines(
        &self,
        path: &str,
        max_lines: Option<usize>,
        context: &Context,
    ) -> FsResult<Vec<String>> {
        self.inner.read_text_lines(path, max_lines, context).await
    }
    async fn read_binary_file(&self, path: &str, context: &Context) -> FsResult<Vec<u8>> {
        self.inner.read_binary_file(path, context).await
    }
    async fn open_binary_reader(
        &self,
        path: &str,
        no_follow: bool,
        context: &Context,
    ) -> FsResult<Arc<dyn BinaryReader>> {
        let inner = self
            .inner
            .open_binary_reader(path, no_follow, context)
            .await?;
        Ok(Arc::new(HookedReader {
            inner,
            after_read: self.after_read.clone(),
            largest: self.largest_read.clone(),
        }))
    }
    async fn write_file(
        &self,
        path: &str,
        content: FileContent,
        context: &Context,
    ) -> FsResult<()> {
        if let Some(hook) = &self.before_write {
            hook(path, &content).await;
        }
        self.inner
            .write_file(
                path,
                content,
                if self.write_in_background {
                    background_context()
                } else {
                    context
                },
            )
            .await
    }
    async fn append_file(
        &self,
        path: &str,
        content: FileContent,
        context: &Context,
    ) -> FsResult<()> {
        self.inner.append_file(path, content, context).await
    }
    async fn truncate_file(&self, path: &str, size: u64, context: &Context) -> FsResult<()> {
        self.inner.truncate_file(path, size, context).await
    }
    async fn flush_file(&self, path: &str, context: &Context) -> FsResult<()> {
        self.inner.flush_file(path, context).await
    }
    async fn rename_file(
        &self,
        source: &str,
        destination: &str,
        context: &Context,
    ) -> FsResult<()> {
        self.inner.rename_file(source, destination, context).await
    }
    async fn file_info(&self, path: &str, context: &Context) -> FsResult<FileInfo> {
        self.inner.file_info(path, context).await
    }
    async fn list_dir(&self, path: &str, context: &Context) -> FsResult<Vec<FileInfo>> {
        self.inner.list_dir(path, context).await
    }
    async fn list_files(
        &self,
        path: &str,
        options: &ListFilesOptions,
        context: &Context,
    ) -> FsResult<FileListing> {
        self.inner.list_files(path, options, context).await
    }
    async fn open_dir_reader(&self, path: &str, context: &Context) -> FsResult<Box<dyn DirReader>> {
        self.inner.open_dir_reader(path, context).await
    }
    async fn watch(
        &self,
        targets: &[WatchTarget],
        on_change: WatchCallback,
        context: &Context,
    ) -> FsResult<Box<dyn FileWatcher>> {
        self.inner.watch(targets, on_change, context).await
    }
    async fn canonical_path(&self, path: &str, context: &Context) -> FsResult<String> {
        self.inner.canonical_path(path, context).await
    }
    async fn exists(&self, path: &str, context: &Context) -> FsResult<bool> {
        self.inner.exists(path, context).await
    }
    async fn create_dir(
        &self,
        path: &str,
        options: CreateDirOptions,
        context: &Context,
    ) -> FsResult<()> {
        self.inner.create_dir(path, options, context).await
    }
    async fn remove(&self, path: &str, options: RemoveOptions, context: &Context) -> FsResult<()> {
        self.inner.remove(path, options, context).await
    }
    async fn create_temp_dir(&self, prefix: Option<&str>, context: &Context) -> FsResult<String> {
        self.inner.create_temp_dir(prefix, context).await
    }
    async fn create_temp_file(
        &self,
        options: &TempFileOptions,
        context: &Context,
    ) -> FsResult<String> {
        self.inner.create_temp_file(options, context).await
    }
    async fn cleanup(&self, context: &Context) {
        FileSystem::cleanup(&self.inner, context).await
    }
}

#[async_trait]
impl Shell for HookedEnv {
    async fn exec(
        &self,
        command: &ShellCommand,
        options: &ShellExecOptions,
        context: &Context,
    ) -> std::result::Result<ShellExecResult, ExecutionError> {
        match &self.exec {
            Some(exec) => exec(command.clone(), options.clone(), context.clone()).await,
            None => self.inner.exec(command, options, context).await,
        }
    }
    async fn cleanup(&self, context: &Context) {
        Shell::cleanup(&self.inner, context).await
    }
}

pub fn block_text(value: &Value) -> String {
    value["text"].as_str().unwrap_or("").to_owned()
}
