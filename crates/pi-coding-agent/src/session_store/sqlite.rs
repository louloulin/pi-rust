//! The SQLite backend, kept selectable with `--storage sqlite`.
//!
//! [`pi_session`] implements the upstream v4 layout and is what
//! `/tree`, `/fork` and the stats projection read. It is no longer the
//! default: the default is [`super::jsonl`], because a session the
//! TypeScript build cannot find is not a session.
//!
//! Everything here is a thin adapter. The SQL, the schema check and the
//! durability rules stay in `pi_session` — a second implementation of them
//! in this crate would be a second thing to keep correct.

use std::path::Path;

use pi_protocol::SessionEntry;
use pi_session::{SessionReader, SessionWriter};

use super::{SessionSummary, StorageKind};
use crate::session_store::jsonl::JsonlError;

/// Summarise a SQLite session database for a listing.
pub fn summarize(path: &Path) -> Result<SessionSummary, JsonlError> {
    let reader = SessionReader::open(path).map_err(|err| JsonlError::Parse {
        path: path.to_path_buf(),
        line: 0,
        message: err.to_string(),
    })?;
    let sessions = reader.list_sessions().map_err(|err| JsonlError::Parse {
        path: path.to_path_buf(),
        line: 0,
        message: err.to_string(),
    })?;
    let Some(session) = sessions.into_iter().next() else {
        return Err(JsonlError::NotASession {
            path: path.to_path_buf(),
        });
    };
    let session_id = session.id.clone();
    let entry_count = reader
        .count_entries(&session_id)
        .map_err(|err| JsonlError::Parse {
            path: path.to_path_buf(),
            line: 0,
            message: err.to_string(),
        })?;
    Ok(SessionSummary {
        path: path.to_path_buf(),
        id: session.id,
        created_at: session.created_at,
        version: session.version,
        cwd: session.cwd,
        entry_count,
        name: reader.session_name(&session_id).ok().flatten(),
        kind: StorageKind::Sqlite,
    })
}

/// Every session in `directory`, newest first.
///
/// The same scan shape as [`super::jsonl::list_sessions`], so a directory
/// holding both formats lists both without the caller special-casing.
pub fn list_sessions(directory: &Path) -> Result<Vec<SessionSummary>, JsonlError> {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if super::kind_of(&path) != Some(StorageKind::Sqlite) {
            continue;
        }
        if let Ok(summary) = summarize(&path) {
            out.push(summary);
        }
    }
    out.sort_by(|left, right| right.sort_key().cmp(&left.sort_key()));
    Ok(out)
}

/// Read the stored entries of `session_id`.
pub fn entries(path: &Path, session_id: &str) -> Result<Vec<SessionEntry>, JsonlError> {
    let reader = SessionReader::open(path).map_err(|err| JsonlError::Parse {
        path: path.to_path_buf(),
        line: 0,
        message: err.to_string(),
    })?;
    Ok(reader
        .iter_entries(session_id)
        .map_err(|err| JsonlError::Parse {
            path: path.to_path_buf(),
            line: 0,
            message: err.to_string(),
        })?
        .into_iter()
        .map(|decoded| decoded.entry)
        .collect())
}

/// Create (or open) a session database and write its header row.
///
/// Mirrors [`super::jsonl`]'s writer so the two backends can be selected
/// with the same call: the file exists and carries a header the moment
/// this returns.
pub fn create(path: &Path, header: &super::SessionHeader) -> Result<(), JsonlError> {
    let writer = writer(path)?;
    writer
        .write_header(pi_protocol::SessionEntry::Header {
            id: header.id.clone(),
            created_at: chrono::DateTime::<chrono::Utc>::from_timestamp_millis(
                header.created_at_millis(),
            )
            .unwrap_or_else(chrono::Utc::now),
            version: header
                .version
                .map(|version| version.to_string())
                .unwrap_or_else(|| super::SESSION_VERSION.to_string()),
        })
        .map_err(|err| JsonlError::Parse {
            path: path.to_path_buf(),
            line: 0,
            message: err.to_string(),
        })?;
    writer.checkpoint().map_err(|err| JsonlError::Parse {
        path: path.to_path_buf(),
        line: 0,
        message: err.to_string(),
    })?;
    Ok(())
}

/// Append one entry to an existing session database.
pub fn append(path: &Path, entry: &SessionEntry) -> Result<(), JsonlError> {
    let writer = writer(path)?;
    // The upstream schema hangs every entry off a `sessions` row, so the
    // writer has to attach to the session already in the file before
    // `append` has anywhere to put the entry. A file that holds no session
    // yet keeps the old behaviour and reports the writer's own error.
    if let Ok(reader) = SessionReader::open(path) {
        if let Ok(Some(session)) = reader.latest_session() {
            writer
                .resume(&session.id)
                .map_err(|err| JsonlError::Parse {
                    path: path.to_path_buf(),
                    line: 0,
                    message: err.to_string(),
                })?;
        }
    }
    writer
        .append(entry.clone())
        .map_err(|err| JsonlError::Parse {
            path: path.to_path_buf(),
            line: 0,
            message: err.to_string(),
        })?;
    writer.checkpoint().map_err(|err| JsonlError::Parse {
        path: path.to_path_buf(),
        line: 0,
        message: err.to_string(),
    })?;
    Ok(())
}

/// Open (or create) a writable session database.
pub fn writer(path: &Path) -> Result<SessionWriter, JsonlError> {
    SessionWriter::open(path).map_err(|err| JsonlError::Parse {
        path: path.to_path_buf(),
        line: 0,
        message: err.to_string(),
    })
}
