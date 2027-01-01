//! File-backed SQLite storage setup. Port of `src/storage/sqlite/node.ts` (named for parity).
//!
//! The TypeScript file also contains the Node database facade (operation queue, transaction handles);
//! the Rust storage owns a `rusqlite::Connection` directly, so only the connection settings and the
//! open functions remain here.

use std::path::Path;

use rusqlite::Connection;

use super::schema::validate_sqlite_schema_prefix;
use super::storage::{SqliteStorage, SqliteStorageOptions};
use crate::error::{Error, Result};

/// SQLite connection settings plus durable storage options.
#[derive(Clone, Debug)]
pub struct NodeSqliteStorageOptions {
    /// Prefix for every table and index (see [`SqliteStorageOptions::prefix`]).
    pub prefix: Option<String>,
    /// SQLite WAL auto-checkpoint threshold. SQLite and this adapter default to 1,000 pages; 0 disables it.
    pub wal_auto_checkpoint_pages: u32,
    /// Time SQLite waits for a competing file lock. SQLite defaults to 0; this adapter defaults to 5,000 ms.
    pub busy_timeout_ms: u64,
}

/// Default of [`NodeSqliteStorageOptions::wal_auto_checkpoint_pages`].
pub const DEFAULT_WAL_AUTO_CHECKPOINT_PAGES: u32 = 1_000;
/// Default of [`NodeSqliteStorageOptions::busy_timeout_ms`].
pub const DEFAULT_BUSY_TIMEOUT_MS: u64 = 5_000;

impl Default for NodeSqliteStorageOptions {
    fn default() -> Self {
        NodeSqliteStorageOptions {
            prefix: None,
            wal_auto_checkpoint_pages: DEFAULT_WAL_AUTO_CHECKPOINT_PAGES,
            busy_timeout_ms: DEFAULT_BUSY_TIMEOUT_MS,
        }
    }
}

/// Open and configure a connection (`openNodeSqliteDatabase`): create parent directories, then set
/// WAL journaling, `synchronous = NORMAL`, the auto-checkpoint threshold and the busy timeout.
/// `":memory:"` opens a private in-memory database.
pub fn open_sqlite_connection(
    path: impl AsRef<Path>,
    options: &NodeSqliteStorageOptions,
) -> Result<Connection> {
    let path = path.as_ref();
    let in_memory = path == Path::new(":memory:");
    if !in_memory {
        if let Some(parent) = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            std::fs::create_dir_all(parent)?;
        }
    }
    let connection = if in_memory {
        Connection::open_in_memory()?
    } else {
        Connection::open(path)?
    };
    connection
        .busy_timeout(std::time::Duration::from_millis(options.busy_timeout_ms))
        .map_err(Error::from)?;
    connection.query_row("PRAGMA journal_mode = WAL", [], |_| Ok(()))?;
    connection.execute_batch("PRAGMA synchronous = NORMAL")?;
    connection.execute_batch(&format!(
        "PRAGMA wal_autocheckpoint = {}",
        options.wal_auto_checkpoint_pages
    ))?;
    Ok(connection)
}

/// Open or create file-backed durable storage, optionally under a table prefix
/// (`openNodeSqliteStorage`). An invalid prefix is rejected before anything is created on disk.
pub async fn open_sqlite_storage(
    path: impl AsRef<Path>,
    options: NodeSqliteStorageOptions,
) -> Result<SqliteStorage> {
    if let Some(prefix) = &options.prefix {
        validate_sqlite_schema_prefix(prefix)?;
    }
    let path = path.as_ref().to_path_buf();
    let storage_options = SqliteStorageOptions {
        prefix: options.prefix.clone(),
    };
    let connection = tokio::task::spawn_blocking(move || open_sqlite_connection(path, &options))
        .await
        .map_err(|error| Error::msg(format!("SQLite task failed: {error}")))??;
    SqliteStorage::open_connection(connection, storage_options).await
}
