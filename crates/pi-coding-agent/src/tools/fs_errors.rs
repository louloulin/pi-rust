//! Node-style filesystem error texts.
//!
//! Upstream tools surface Node's `fs` errors verbatim, e.g.
//! `ENOENT: no such file or directory, access '/abs/path'`, and `edit`
//! reports `Error code: ENOENT.`. The model has learned those strings, so
//! the Rust tools format [`std::io::Error`] the same way.

#![cfg(not(target_arch = "wasm32"))]

use std::io::{Error, ErrorKind};
use std::path::Path;

/// The errno code and Node's description for an I/O error, when it maps to
/// one of the codes the tools can hit.
pub fn error_code(error: &Error) -> Option<(&'static str, &'static str)> {
    Some(match error.kind() {
        ErrorKind::NotFound => ("ENOENT", "no such file or directory"),
        ErrorKind::PermissionDenied => ("EACCES", "permission denied"),
        ErrorKind::IsADirectory => ("EISDIR", "illegal operation on a directory"),
        ErrorKind::NotADirectory => ("ENOTDIR", "not a directory"),
        ErrorKind::AlreadyExists => ("EEXIST", "file already exists"),
        ErrorKind::ReadOnlyFilesystem => ("EROFS", "read-only file system"),
        ErrorKind::StorageFull => ("ENOSPC", "no space left on device"),
        ErrorKind::DirectoryNotEmpty => ("ENOTEMPTY", "directory not empty"),
        _ => return None,
    })
}

/// `CODE: description, syscall 'path'` like a Node `fs` error message.
pub fn node_fs_message(error: &Error, syscall: &str, path: &Path) -> String {
    match error_code(error) {
        Some((code, description)) => {
            format!("{code}: {description}, {syscall} '{}'", path.display())
        }
        None => format!("{error}, {syscall} '{}'", path.display()),
    }
}

/// `Error code: CODE` (upstream `edit`'s access failure), falling back to
/// the error text.
pub fn error_code_text(error: &Error) -> String {
    match error_code(error) {
        Some((code, _)) => format!("Error code: {code}"),
        None => error.to_string(),
    }
}

/// `access(path, mode)` the way Node checks it: existence first, then the
/// requested permissions. `write` additionally requires the file not to be
/// read-only.
pub fn check_access(path: &Path, write: bool) -> Result<(), Error> {
    let metadata = std::fs::metadata(path)?;
    if write && metadata.permissions().readonly() {
        return Err(Error::from(ErrorKind::PermissionDenied));
    }
    #[cfg(unix)]
    {
        // Readability: an open is the only portable check that respects
        // ACLs and the effective uid; directories are readable via
        // `read_dir`, files via `File::open`.
        if metadata.is_dir() {
            std::fs::read_dir(path)?;
        } else {
            std::fs::File::open(path)?;
        }
    }
    Ok(())
}
