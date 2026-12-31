//! SQLite storage: schema identifiers, migrations, the storage itself and the file-backed opener.
//! Port of `src/storage/sqlite/` (the Node/Cloudflare database facade is not ported; see `storage`).

pub mod migrations;
pub mod node;
pub mod schema;
pub mod storage;

pub use migrations::{
    apply_current_sqlite_migrations, apply_sqlite_migrations, apply_sqlite_migrations_for_schema,
    create_sqlite_migrations, SqliteMigration, CURRENT_SQLITE_SCHEMA_VERSION, SQLITE_MIGRATIONS,
};
pub use node::{open_sqlite_connection, open_sqlite_storage, NodeSqliteStorageOptions};
pub use schema::{create_sqlite_schema, validate_sqlite_schema_prefix, SqliteSchema};
pub use storage::{SqliteStorage, SqliteStorageOptions};
