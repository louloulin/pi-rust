//! The filesystem operations JSONL storage consumes (the subset of the TypeScript `FileSystem`
//! interface it uses) and the local implementation.

use std::fmt;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use pi_chord::context::Context;
use tokio::fs;
use tokio::io::AsyncWriteExt;

/// Classification of a [`FileError`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FileErrorCode {
    /// The path does not exist.
    NotFound,
    /// Any other failure.
    Other,
}

/// A failed filesystem operation.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct FileError {
    /// Classification.
    pub code: FileErrorCode,
    /// Human-readable message.
    pub message: String,
    /// The path involved, when known.
    pub path: Option<String>,
}

impl FileError {
    /// A failure that is not `NotFound`.
    pub fn other(message: impl Into<String>, path: Option<&str>) -> Self {
        FileError {
            code: FileErrorCode::Other,
            message: message.into(),
            path: path.map(str::to_owned),
        }
    }

    fn from_io(error: std::io::Error, path: &str) -> Self {
        let code = if error.kind() == ErrorKind::NotFound {
            FileErrorCode::NotFound
        } else {
            FileErrorCode::Other
        };
        FileError {
            code,
            message: error.to_string(),
            path: Some(path.to_owned()),
        }
    }
}

impl fmt::Display for FileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for FileError {}

/// Kind of a directory entry.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FileKind {
    /// A regular file.
    File,
    /// A directory.
    Directory,
    /// Anything else (symlink to nothing, socket, ...).
    Other,
}

/// One entry of a directory listing.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct DirEntry {
    /// File name without directory.
    pub name: String,
    /// Full path, usable with the other operations.
    pub path: String,
    /// Entry kind.
    pub kind: FileKind,
}

/// The file operations JSONL storage needs.
#[async_trait]
pub trait JsonlFileSystem: Send + Sync {
    /// Resolve `path` against the working directory.
    async fn absolute_path(&self, path: &str, context: &Context) -> Result<String, FileError>;
    /// Create a directory and its missing parents.
    async fn create_dir_all(&self, path: &str, context: &Context) -> Result<(), FileError>;
    /// Join path segments.
    async fn join_path(&self, parts: &[&str], context: &Context) -> Result<String, FileError>;
    /// Append bytes, creating the file when missing.
    async fn append_file(
        &self,
        path: &str,
        content: &[u8],
        context: &Context,
    ) -> Result<(), FileError>;
    /// Flush a file's data to stable storage.
    async fn flush_file(&self, path: &str, context: &Context) -> Result<(), FileError>;
    /// Remove a file; a missing file is not an error.
    async fn remove_force(&self, path: &str, context: &Context) -> Result<(), FileError>;
    /// Replace a file's content, creating it when missing.
    async fn write_file(
        &self,
        path: &str,
        content: &[u8],
        context: &Context,
    ) -> Result<(), FileError>;
    /// Rename, replacing the destination.
    async fn rename_file(
        &self,
        source: &str,
        destination: &str,
        context: &Context,
    ) -> Result<(), FileError>;
    /// List a directory.
    async fn list_dir(&self, path: &str, context: &Context) -> Result<Vec<DirEntry>, FileError>;
    /// Shrink a file to `size` bytes.
    async fn truncate_file(
        &self,
        path: &str,
        size: u64,
        context: &Context,
    ) -> Result<(), FileError>;
    /// Read a whole file.
    async fn read_binary_file(&self, path: &str, context: &Context) -> Result<Vec<u8>, FileError>;
}

/// [`JsonlFileSystem`] over the local disk.
#[derive(Clone, Debug, Default)]
pub struct LocalFileSystem {
    cwd: Option<PathBuf>,
}

impl LocalFileSystem {
    /// Relative paths resolve against the process working directory.
    pub fn new() -> Self {
        LocalFileSystem { cwd: None }
    }

    /// Relative paths resolve against `cwd`.
    pub fn with_cwd(cwd: impl Into<PathBuf>) -> Self {
        LocalFileSystem {
            cwd: Some(cwd.into()),
        }
    }
}

fn to_string(path: PathBuf) -> String {
    path.to_string_lossy().into_owned()
}

#[async_trait]
impl JsonlFileSystem for LocalFileSystem {
    async fn absolute_path(&self, path: &str, _context: &Context) -> Result<String, FileError> {
        let path = Path::new(path);
        if path.is_absolute() {
            return Ok(to_string(path.to_path_buf()));
        }
        let base = match &self.cwd {
            Some(cwd) => cwd.clone(),
            None => std::env::current_dir()
                .map_err(|error| FileError::from_io(error, &path.to_string_lossy()))?,
        };
        Ok(to_string(base.join(path)))
    }

    async fn create_dir_all(&self, path: &str, _context: &Context) -> Result<(), FileError> {
        fs::create_dir_all(path)
            .await
            .map_err(|error| FileError::from_io(error, path))
    }

    async fn join_path(&self, parts: &[&str], _context: &Context) -> Result<String, FileError> {
        let mut joined = PathBuf::new();
        for part in parts {
            joined.push(part);
        }
        Ok(to_string(joined))
    }

    async fn append_file(
        &self,
        path: &str,
        content: &[u8],
        _context: &Context,
    ) -> Result<(), FileError> {
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .await
            .map_err(|error| FileError::from_io(error, path))?;
        file.write_all(content)
            .await
            .map_err(|error| FileError::from_io(error, path))?;
        file.flush()
            .await
            .map_err(|error| FileError::from_io(error, path))
    }

    async fn flush_file(&self, path: &str, _context: &Context) -> Result<(), FileError> {
        let file = fs::OpenOptions::new()
            .read(true)
            .open(path)
            .await
            .map_err(|error| FileError::from_io(error, path))?;
        file.sync_all()
            .await
            .map_err(|error| FileError::from_io(error, path))
    }

    async fn remove_force(&self, path: &str, _context: &Context) -> Result<(), FileError> {
        match fs::remove_file(path).await {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
            Err(error) => Err(FileError::from_io(error, path)),
        }
    }

    async fn write_file(
        &self,
        path: &str,
        content: &[u8],
        _context: &Context,
    ) -> Result<(), FileError> {
        fs::write(path, content)
            .await
            .map_err(|error| FileError::from_io(error, path))
    }

    async fn rename_file(
        &self,
        source: &str,
        destination: &str,
        _context: &Context,
    ) -> Result<(), FileError> {
        fs::rename(source, destination)
            .await
            .map_err(|error| FileError::from_io(error, source))
    }

    async fn list_dir(&self, path: &str, _context: &Context) -> Result<Vec<DirEntry>, FileError> {
        let mut reader = fs::read_dir(path)
            .await
            .map_err(|error| FileError::from_io(error, path))?;
        let mut entries = Vec::new();
        while let Some(entry) = reader
            .next_entry()
            .await
            .map_err(|error| FileError::from_io(error, path))?
        {
            let file_type = entry
                .file_type()
                .await
                .map_err(|error| FileError::from_io(error, path))?;
            let kind = if file_type.is_file() {
                FileKind::File
            } else if file_type.is_dir() {
                FileKind::Directory
            } else {
                FileKind::Other
            };
            entries.push(DirEntry {
                name: entry.file_name().to_string_lossy().into_owned(),
                path: to_string(entry.path()),
                kind,
            });
        }
        Ok(entries)
    }

    async fn truncate_file(
        &self,
        path: &str,
        size: u64,
        _context: &Context,
    ) -> Result<(), FileError> {
        let file = fs::OpenOptions::new()
            .write(true)
            .open(path)
            .await
            .map_err(|error| FileError::from_io(error, path))?;
        file.set_len(size)
            .await
            .map_err(|error| FileError::from_io(error, path))
    }

    async fn read_binary_file(&self, path: &str, _context: &Context) -> Result<Vec<u8>, FileError> {
        fs::read(path)
            .await
            .map_err(|error| FileError::from_io(error, path))
    }
}
