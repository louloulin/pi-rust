//! Error mapping (port of `errors.ts`): `NodeExecutionEnv`'s mapping of Node error codes to `FileError` codes.

use pi_chord::context::Context;
use pi_durable::env::{FileError, FileErrorCode};

use crate::connection::RemoteError;

/// A failure inside a remote file operation: a daemon error or an already classified `FileError`.
#[derive(Debug)]
pub enum OpError {
    Remote(RemoteError),
    File(FileError),
}

impl From<RemoteError> for OpError {
    fn from(error: RemoteError) -> Self {
        OpError::Remote(error)
    }
}

impl From<FileError> for OpError {
    fn from(error: FileError) -> Self {
        OpError::File(error)
    }
}

/// An `aborted` error when the context's signal is aborted (`abortResult`).
pub fn abort_check(context: &Context, path: Option<&str>) -> Result<(), FileError> {
    if context
        .abort_signal()
        .is_some_and(|signal| signal.is_aborted())
    {
        return Err(FileError::new(FileErrorCode::Aborted, "aborted", path));
    }
    Ok(())
}

pub fn is_aborted(context: &Context) -> bool {
    context
        .abort_signal()
        .is_some_and(|signal| signal.is_aborted())
}

pub fn to_file_error(error: OpError, fallback_path: Option<&str>) -> FileError {
    match error {
        OpError::File(error) => error,
        OpError::Remote(error) => remote_to_file_error(&error, fallback_path),
    }
}

pub fn remote_to_file_error(error: &RemoteError, fallback_path: Option<&str>) -> FileError {
    let path = error.path.as_deref().or(fallback_path);
    let code = match error.code.as_str() {
        "aborted" => FileErrorCode::Aborted,
        "ENOENT" => FileErrorCode::NotFound,
        "EACCES" | "EPERM" => FileErrorCode::PermissionDenied,
        "ENOTDIR" => FileErrorCode::NotDirectory,
        "EISDIR" => FileErrorCode::IsDirectory,
        "EINVAL" | "SYMLINK" | "NOT_REGULAR" => FileErrorCode::Invalid,
        _ => FileErrorCode::Unknown,
    };
    FileError::new(code, error.message.clone(), path)
}
