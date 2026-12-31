//! Schema history of the durable SQLite database. Port of `src/storage/sqlite/migrations.ts`.
//!
//! The DDL text is the TypeScript text: a database created by either implementation opens in the other.

use std::sync::LazyLock;

use rusqlite::{Connection, OptionalExtension, TransactionBehavior};

use super::schema::SqliteSchema;
use crate::error::{Error, Result};

/// One schema version and the statements that reach it from the previous one.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct SqliteMigration {
    /// Version number; versions start at 1 and are contiguous.
    pub version: u32,
    /// Statements run in order inside the migration transaction.
    pub statements: Vec<String>,
}

/// Build immutable, ordered schema history for a set of SQLite identifiers.
pub fn create_sqlite_migrations(schema: &SqliteSchema) -> Vec<SqliteMigration> {
    let t = &schema.tables;
    let i = &schema.indexes;
    // next_id is TEXT because node:sqlite rejects INTEGER results outside JavaScript's safe integer range.
    let statements = vec![
        format!(
            "CREATE TABLE {} (
			singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
			next_id TEXT NOT NULL,
			next_seq INTEGER NOT NULL
		) STRICT",
            t.durable_metadata
        ),
        format!(
            "INSERT INTO {} (singleton, next_id, next_seq) VALUES (1, '2', 1)",
            t.durable_metadata
        ),
        format!(
            "CREATE TABLE {} (
			id INTEGER PRIMARY KEY,
			record_type TEXT NOT NULL CHECK (record_type IN ('conversation', 'entry', 'task', 'submission', 'document'))
		) STRICT",
            t.record_ids
        ),
        format!(
            "CREATE TABLE {} (
			id INTEGER PRIMARY KEY,
			owner_conversation_id INTEGER,
			owner_task_id INTEGER,
			record TEXT NOT NULL CHECK (json_valid(record))
		) STRICT",
            t.conversations
        ),
        format!(
            "CREATE INDEX {} ON {} (owner_conversation_id, id)",
            i.conversations_by_owner_conversation, t.conversations
        ),
        format!(
            "CREATE INDEX {} ON {} (owner_task_id, id)",
            i.conversations_by_owner_task, t.conversations
        ),
        format!(
            "CREATE TABLE {} (
			id INTEGER PRIMARY KEY,
			conversation_id INTEGER NOT NULL,
			head INTEGER,
			commit_seq INTEGER NOT NULL,
			record TEXT NOT NULL CHECK (json_valid(record))
		) STRICT",
            t.entries
        ),
        format!(
            "CREATE INDEX {} ON {} (conversation_id, id DESC)",
            i.entries_by_conversation, t.entries
        ),
        format!(
            "CREATE INDEX {} ON {} (conversation_id, id DESC) WHERE head IS NOT NULL",
            i.entry_heads_by_conversation, t.entries
        ),
        format!(
            "CREATE TABLE {} (
			id INTEGER PRIMARY KEY,
			conversation_id INTEGER NOT NULL,
			kind TEXT NOT NULL,
			status TEXT NOT NULL CHECK (status IN ('pending', 'running', 'waiting', 'completing', 'terminal')),
			abort_requested INTEGER NOT NULL CHECK (abort_requested IN (0, 1)),
			background INTEGER NOT NULL CHECK (background IN (0, 1)),
			record TEXT NOT NULL CHECK (json_valid(record))
		) STRICT",
            t.tasks
        ),
        format!("CREATE INDEX {} ON {} (status, id)", i.tasks_by_status, t.tasks),
        format!(
            "CREATE INDEX {} ON {} (conversation_id, id)",
            i.tasks_by_conversation, t.tasks
        ),
        format!("CREATE INDEX {} ON {} (kind, id)", i.tasks_by_kind, t.tasks),
        format!(
            "CREATE INDEX {} ON {} (abort_requested, id)",
            i.tasks_by_abort_requested, t.tasks
        ),
        format!("CREATE INDEX {} ON {} (background, id)", i.tasks_by_background, t.tasks),
        format!(
            "CREATE TABLE {} (
			id INTEGER PRIMARY KEY,
			conversation_id INTEGER NOT NULL,
			request_id TEXT,
			status TEXT NOT NULL CHECK (status IN ('queued', 'placed', 'done', 'unanswered')),
			record TEXT NOT NULL CHECK (json_valid(record))
		) STRICT",
            t.submissions
        ),
        format!(
            "CREATE INDEX {} ON {} (conversation_id, request_id)",
            i.submissions_by_request, t.submissions
        ),
        format!(
            "CREATE INDEX {} ON {} (conversation_id, id)",
            i.submissions_by_conversation, t.submissions
        ),
        format!(
            "CREATE INDEX {} ON {} (status, id)",
            i.submissions_by_status, t.submissions
        ),
        format!(
            "CREATE TABLE {} (
			id INTEGER PRIMARY KEY,
			kind TEXT NOT NULL,
			family INTEGER NOT NULL CHECK (family IN (0, 1)),
			key_value TEXT NOT NULL,
			scope_kind TEXT NOT NULL CHECK (scope_kind IN ('session', 'conversation', 'task')),
			owner_id INTEGER NOT NULL,
			created_at INTEGER NOT NULL,
			retired_at INTEGER,
			record TEXT NOT NULL CHECK (json_valid(record))
		) STRICT",
            t.documents
        ),
        format!(
            "CREATE INDEX {}
			ON {} (kind, scope_kind, owner_id, family, key_value, created_at DESC, retired_at)",
            i.documents_by_address, t.documents
        ),
        format!(
            "CREATE INDEX {} ON {} (scope_kind, owner_id, id)",
            i.documents_by_scope, t.documents
        ),
        format!(
            "CREATE INDEX {} ON {} (scope_kind, owner_id, kind, id)",
            i.documents_by_scope_kind, t.documents
        ),
        format!(
            "CREATE TABLE {} (
			document_id INTEGER NOT NULL,
			seq INTEGER NOT NULL,
			kind TEXT NOT NULL CHECK (kind IN ('base', 'delta')),
			version INTEGER NOT NULL,
			content TEXT NOT NULL CHECK (json_valid(content)),
			PRIMARY KEY (document_id, seq)
		) STRICT",
            t.document_revisions
        ),
        format!(
            "CREATE INDEX {} ON {} (document_id, kind, seq DESC)",
            i.document_revisions_by_kind, t.document_revisions
        ),
    ];
    vec![SqliteMigration {
        version: 1,
        statements,
    }]
}

/// The migrations of the default (unprefixed) schema.
pub static SQLITE_MIGRATIONS: LazyLock<Vec<SqliteMigration>> =
    LazyLock::new(|| create_sqlite_migrations(&SqliteSchema::default()));

/// The newest schema version this implementation writes and understands.
pub const CURRENT_SQLITE_SCHEMA_VERSION: u32 = 1;

/// Apply all pending schema migrations of the default schema atomically.
pub fn apply_sqlite_migrations(
    connection: &mut Connection,
    migrations: &[SqliteMigration],
) -> Result<()> {
    apply_sqlite_migrations_for_schema(connection, &SqliteSchema::default(), migrations)
}

/// Apply the migrations of `create_sqlite_migrations(schema)` for a particular schema.
pub fn apply_current_sqlite_migrations(
    connection: &mut Connection,
    schema: &SqliteSchema,
) -> Result<()> {
    apply_sqlite_migrations_for_schema(connection, schema, &create_sqlite_migrations(schema))
}

/// Apply migrations rendered for a particular schema, atomically (one `BEGIN IMMEDIATE` transaction).
pub fn apply_sqlite_migrations_for_schema(
    connection: &mut Connection,
    schema: &SqliteSchema,
    migrations: &[SqliteMigration],
) -> Result<()> {
    for (index, migration) in migrations.iter().enumerate() {
        if migration.version as usize != index + 1 {
            return Err(Error::msg(
                "Durable SQLite migrations must have contiguous versions starting at 1",
            ));
        }
    }

    let durable_schema = &schema.tables.durable_schema;
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    transaction.execute_batch(&format!(
        "CREATE TABLE IF NOT EXISTS {durable_schema} (
			singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
			version INTEGER NOT NULL CHECK (version >= 0)
		) STRICT"
    ))?;
    transaction.execute(
        &format!("INSERT OR IGNORE INTO {durable_schema} (singleton, version) VALUES (1, 0)"),
        [],
    )?;
    let version: Option<i64> = transaction
        .query_row(
            &format!("SELECT version FROM {durable_schema} WHERE singleton = 1"),
            [],
            |row| row.get(0),
        )
        .optional()?;
    let Some(version) = version else {
        return Err(Error::msg("Durable SQLite schema metadata is missing"));
    };
    let current_version = migrations.last().map_or(0, |migration| migration.version) as i64;
    if version > current_version {
        return Err(Error::msg(format!(
            "Durable SQLite schema version {version} is newer than supported version {current_version}"
        )));
    }
    for migration in migrations {
        if i64::from(migration.version) <= version {
            continue;
        }
        for statement in &migration.statements {
            transaction.execute_batch(statement)?;
        }
        transaction.execute(
            &format!("UPDATE {durable_schema} SET version = ? WHERE singleton = 1"),
            [migration.version],
        )?;
    }
    transaction.commit()?;
    Ok(())
}
