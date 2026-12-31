//! `listFiles` through the daemon (port of `list-files.ts`).
//!
//! Deviation: TS also exports `LocalExecutionEnv` (`NodeExecutionEnv` plus `listFiles` over a local daemon);
//! the Rust `LocalEnv` lives in `pi-durable` and is not wrapped here.

use json_helpers::object;
use pi_chord::context::Context;
use pi_durable::env::{
    FileError, FileErrorCode, FileKind, FileListEntry, FileListing, ListFilesOptions,
};
use serde_json::json;

use crate::connection::{Connection, RequestOptions};
use crate::errors::{abort_check, remote_to_file_error};

mod json_helpers {
    use serde_json::{Map, Value};

    /// An object from key/value pairs, leaving out `None`s (fields left undefined are not sent).
    pub fn object(fields: Vec<(&str, Option<Value>)>) -> Value {
        let mut map = Map::new();
        for (key, value) in fields {
            if let Some(value) = value {
                map.insert(key.to_owned(), value);
            }
        }
        Value::Object(map)
    }
}

/// `listFiles` of an absolute path through the daemon: fails with `not_supported` if the daemon does not list files
/// (a release before `listFiles`), so callers fall back to their own walk.
pub async fn list_files_over(
    connection: &Connection,
    path: &str,
    options: &ListFilesOptions,
    context: &Context,
) -> Result<FileListing, FileError> {
    abort_check(context, Some(path))?;
    let result = async {
        let info = connection.info().await?;
        if !info
            .features
            .as_ref()
            .is_some_and(|features| features.iter().any(|f| f == "listFiles"))
        {
            return Ok(Err(FileError::new(
                FileErrorCode::NotSupported,
                "The pi-env daemon does not list files; update it",
                Some(path),
            )));
        }
        let exclude = if options.exclude.is_empty() {
            None
        } else {
            Some(json!(options.exclude))
        };
        let reply = connection
            .request(
                "listFiles",
                object(vec![
                    ("path", Some(json!(path))),
                    ("hidden", options.hidden.map(|value| json!(value))),
                    ("gitignore", options.gitignore.map(|value| json!(value))),
                    ("exclude", exclude),
                    ("maxEntries", options.max_entries.map(|value| json!(value))),
                    ("maxBytes", options.max_bytes.map(|value| json!(value))),
                    ("timeoutMs", options.timeout_ms.map(|value| json!(value))),
                ]),
                RequestOptions {
                    signal: context.abort_signal().cloned(),
                    ..Default::default()
                },
            )
            .await?;
        Ok::<_, crate::connection::RemoteError>(Ok(reply))
    }
    .await;
    let reply = match result {
        Ok(Ok(reply)) => reply,
        Ok(Err(error)) => return Err(error),
        Err(error) => return Err(remote_to_file_error(&error, Some(path))),
    };
    abort_check(context, Some(path))?;
    // Records of a kind byte, the UTF-8 path, and a NUL.
    let mut entries = Vec::new();
    let bytes = &reply.payload;
    let mut start = 0;
    while start < bytes.len() {
        let Some(length) = bytes[start..].iter().position(|&byte| byte == 0) else {
            break;
        };
        let end = start + length;
        let kind = match bytes[start] {
            b'f' => Some(FileKind::File),
            b'd' => Some(FileKind::Directory),
            b'l' => Some(FileKind::Symlink),
            _ => None,
        };
        if let Some(kind) = kind {
            entries.push(FileListEntry {
                path: String::from_utf8_lossy(&bytes[start + 1..end]).into_owned(),
                kind,
            });
        }
        start = end + 1;
    }
    Ok(FileListing {
        entries,
        truncated: reply.json["truncated"].as_bool() == Some(true),
    })
}
