//! Port of `test/sqlite-migrations.test.ts`.

use std::path::PathBuf;

use pi_chord::context::background_context;
use pi_durable::storage::sqlite::{
    apply_sqlite_migrations, create_sqlite_migrations, create_sqlite_schema,
    open_sqlite_connection, open_sqlite_storage, validate_sqlite_schema_prefix,
    NodeSqliteStorageOptions, SqliteMigration, SqliteSchema, CURRENT_SQLITE_SCHEMA_VERSION,
    SQLITE_MIGRATIONS,
};
use pi_durable::types::{Storage, StorageWrite};
use rusqlite::Connection;
use serde_json::json;

fn database_path(directory: &tempfile::TempDir) -> PathBuf {
    directory.path().join("storage.sqlite")
}

fn open_connection(path: &PathBuf) -> Connection {
    open_sqlite_connection(path, &NodeSqliteStorageOptions::default()).unwrap()
}

fn version(connection: &Connection) -> i64 {
    connection
        .query_row(
            "SELECT version FROM durable_schema WHERE singleton = 1",
            [],
            |row| row.get(0),
        )
        .unwrap()
}

fn migration(version: u32, statements: &[&str]) -> SqliteMigration {
    SqliteMigration {
        version,
        statements: statements
            .iter()
            .map(|statement| (*statement).to_owned())
            .collect(),
    }
}

// "creates the current schema and can be applied repeatedly"
#[test]
fn creates_the_current_schema_and_can_be_applied_repeatedly() {
    let directory = tempfile::tempdir().unwrap();
    let mut database = open_connection(&database_path(&directory));
    apply_sqlite_migrations(&mut database, &SQLITE_MIGRATIONS).unwrap();
    apply_sqlite_migrations(&mut database, &SQLITE_MIGRATIONS).unwrap();
    assert_eq!(version(&database), i64::from(CURRENT_SQLITE_SCHEMA_VERSION));
    let metadata: (String, i64) = database
        .query_row(
            "SELECT next_id, next_seq FROM durable_metadata WHERE singleton = 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(metadata, ("2".to_owned(), 1));
}

#[test]
fn the_current_version_is_the_last_migration() {
    assert_eq!(
        SQLITE_MIGRATIONS.last().map(|migration| migration.version),
        Some(CURRENT_SQLITE_SCHEMA_VERSION)
    );
}

// "rejects a database newer than the portable core"
#[tokio::test]
async fn rejects_a_database_newer_than_the_portable_core() {
    let directory = tempfile::tempdir().unwrap();
    let path = database_path(&directory);
    {
        let mut database = open_connection(&path);
        apply_sqlite_migrations(&mut database, &SQLITE_MIGRATIONS).unwrap();
        database
            .execute(
                "UPDATE durable_schema SET version = ? WHERE singleton = 1",
                [CURRENT_SQLITE_SCHEMA_VERSION + 1],
            )
            .unwrap();
    }
    let error = open_sqlite_storage(&path, NodeSqliteStorageOptions::default())
        .await
        .expect_err("newer schema is rejected");
    assert_eq!(
        error.to_string(),
        "Durable SQLite schema version 2 is newer than supported version 1"
    );
}

#[test]
fn rejects_non_contiguous_migration_versions() {
    let mut database = Connection::open_in_memory().unwrap();
    let error = apply_sqlite_migrations(
        &mut database,
        &[migration(2, &["CREATE TABLE skipped (v TEXT) STRICT"])],
    )
    .expect_err("versions must start at 1");
    assert_eq!(
        error.to_string(),
        "Durable SQLite migrations must have contiguous versions starting at 1"
    );
    let tables: i64 = database
        .query_row(
            "SELECT count(*) FROM sqlite_schema WHERE type = 'table'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(tables, 0);
}

// "rolls initial bootstrap and every pending migration back together"
#[test]
fn rolls_initial_bootstrap_and_every_pending_migration_back_together() {
    let directory = tempfile::tempdir().unwrap();
    let mut database = open_connection(&database_path(&directory));
    let first = migration(
        1,
        &[
            "CREATE TABLE migration_first (value TEXT) STRICT",
            "INSERT INTO migration_first (value) VALUES ('retained')",
        ],
    );
    let failed = [
        first.clone(),
        migration(
            2,
            &[
                "CREATE TABLE migration_second (value TEXT) STRICT",
                "THIS IS NOT SQL",
            ],
        ),
    ];
    apply_sqlite_migrations(&mut database, &failed).expect_err("second migration fails");
    let leftovers: i64 = database
        .query_row(
            "SELECT count(*) FROM sqlite_schema WHERE name IN ('durable_schema', 'migration_first', 'migration_second')",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(leftovers, 0);

    apply_sqlite_migrations(
        &mut database,
        &[
            first,
            migration(2, &["CREATE TABLE migration_second (value TEXT) STRICT"]),
        ],
    )
    .unwrap();
    assert_eq!(version(&database), 2);
    let value: String = database
        .query_row("SELECT value FROM migration_first", [], |row| row.get(0))
        .unwrap();
    assert_eq!(value, "retained");
}

// "rolls a failed migration back and preserves stored data for a successful retry"
#[tokio::test]
async fn rolls_a_failed_migration_back_and_preserves_stored_data_for_a_successful_retry() {
    let directory = tempfile::tempdir().unwrap();
    let path = database_path(&directory);
    let storage = open_sqlite_storage(&path, NodeSqliteStorageOptions::default())
        .await
        .unwrap();
    storage
        .commit(
            &[
                StorageWrite::Conversation {
                    value: serde_json::from_value(json!({ "id": 1 })).unwrap(),
                },
                StorageWrite::Entry {
                    value: serde_json::from_value(
                        json!({ "id": 2, "conversationId": 1, "kind": "retained", "data": { "retained": true } }),
                    )
                    .unwrap(),
                },
            ],
            background_context(),
        )
        .await
        .unwrap();
    storage.close(background_context()).await.unwrap();

    let mut database = open_connection(&path);
    let next_version = CURRENT_SQLITE_SCHEMA_VERSION + 1;
    let with_next = |statements: &[&str]| {
        let mut migrations = SQLITE_MIGRATIONS.clone();
        migrations.push(migration(next_version, statements));
        migrations
    };
    apply_sqlite_migrations(
        &mut database,
        &with_next(&[
            "CREATE TABLE migration_probe (value TEXT) STRICT",
            "THIS IS NOT SQL",
        ]),
    )
    .expect_err("probe migration fails");
    assert_eq!(version(&database), i64::from(CURRENT_SQLITE_SCHEMA_VERSION));
    let probes: i64 = database
        .query_row(
            "SELECT count(*) FROM sqlite_schema WHERE type = 'table' AND name = 'migration_probe'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(probes, 0);

    apply_sqlite_migrations(
        &mut database,
        &with_next(&["CREATE TABLE migration_probe (value TEXT) STRICT"]),
    )
    .unwrap();
    assert_eq!(version(&database), i64::from(next_version));
    let entry: (String, i64) = database
        .query_row(
            "SELECT record, commit_seq FROM entries WHERE id = 2",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(
        entry,
        (
            r#"{"id":2,"conversationId":1,"kind":"retained","data":{"retained":true}}"#.to_owned(),
            1
        )
    );
    let metadata: (String, i64) = database
        .query_row(
            "SELECT next_id, next_seq FROM durable_metadata WHERE singleton = 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(metadata, ("3".to_owned(), 2));
}

#[test]
fn prefixed_migrations_render_prefixed_identifiers() {
    let schema = create_sqlite_schema(Some("pi_")).unwrap();
    assert_eq!(schema.tables.durable_schema, "pi_durable_schema");
    assert_eq!(schema.indexes.tasks_by_status, "pi_tasks_by_status");
    assert_eq!(create_sqlite_schema(None).unwrap(), SqliteSchema::default());
    let migrations = create_sqlite_migrations(&schema);
    assert!(migrations[0].statements[0].starts_with("CREATE TABLE pi_durable_metadata ("));
    for bad in ["", "1abc", "a-b", "a b", "sqlite_x", "SQLite_x"] {
        assert!(
            validate_sqlite_schema_prefix(bad).is_err(),
            "{bad:?} must be rejected"
        );
    }
    for good in ["_", "a", "pi_", "A1_b2"] {
        assert!(
            validate_sqlite_schema_prefix(good).is_ok(),
            "{good:?} must be accepted"
        );
    }
}
