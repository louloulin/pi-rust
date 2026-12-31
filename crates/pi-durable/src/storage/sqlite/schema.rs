//! Immutable identifier history for migrations and runtime queries. Port of `src/storage/sqlite/schema.ts`.
//!
//! Never change or remove an existing value; a rename adds a new entry so historical migrations keep
//! rendering their original object names.

use crate::error::{Error, Result};

macro_rules! identifiers {
    ($(#[$meta:meta])* $name:ident { $($field:ident => $value:literal,)* }) => {
        $(#[$meta])*
        #[derive(Clone, PartialEq, Eq, Debug)]
        pub struct $name {
            $(
                #[doc = concat!("`", $value, "`")]
                pub $field: String,
            )*
        }

        impl $name {
            fn prefixed(prefix: &str) -> Self {
                $name { $($field: format!("{prefix}{}", $value),)* }
            }
        }
    };
}

identifiers!(
    /// Table names of the durable schema.
    SqliteTables {
        durable_schema => "durable_schema",
        durable_metadata => "durable_metadata",
        record_ids => "record_ids",
        conversations => "conversations",
        entries => "entries",
        tasks => "tasks",
        submissions => "submissions",
        documents => "documents",
        document_revisions => "document_revisions",
    }
);

identifiers!(
    /// Index names of the durable schema.
    SqliteIndexes {
        conversations_by_owner_conversation => "conversations_by_owner_conversation",
        conversations_by_owner_task => "conversations_by_owner_task",
        entries_by_conversation => "entries_by_conversation",
        entry_heads_by_conversation => "entry_heads_by_conversation",
        tasks_by_status => "tasks_by_status",
        tasks_by_conversation => "tasks_by_conversation",
        tasks_by_kind => "tasks_by_kind",
        tasks_by_abort_requested => "tasks_by_abort_requested",
        tasks_by_background => "tasks_by_background",
        submissions_by_request => "submissions_by_request",
        submissions_by_conversation => "submissions_by_conversation",
        submissions_by_status => "submissions_by_status",
        documents_by_address => "documents_by_address",
        documents_by_scope => "documents_by_scope",
        documents_by_scope_kind => "documents_by_scope_kind",
        document_revisions_by_kind => "document_revisions_by_kind",
    }
);

/// Identifiers used by every migration and storage query.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct SqliteSchema {
    /// Table names.
    pub tables: SqliteTables,
    /// Index names.
    pub indexes: SqliteIndexes,
}

/// Validate a prefix before using it as part of a SQLite identifier.
pub fn validate_sqlite_schema_prefix(prefix: &str) -> Result<()> {
    let mut chars = prefix.chars();
    let valid = chars
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_');
    if !valid {
        return Err(Error::msg(format!(
            "Invalid SQLite schema prefix {}",
            json_string(prefix)
        )));
    }
    if prefix.to_ascii_lowercase().starts_with("sqlite_") {
        return Err(Error::msg(format!(
            "SQLite schema prefix {} is reserved",
            json_string(prefix)
        )));
    }
    Ok(())
}

fn json_string(text: &str) -> String {
    serde_json::to_string(text).unwrap_or_else(|_| format!("\"{text}\""))
}

/// Build the identifiers used by every migration and storage query.
pub fn create_sqlite_schema(prefix: Option<&str>) -> Result<SqliteSchema> {
    if let Some(prefix) = prefix {
        validate_sqlite_schema_prefix(prefix)?;
    }
    let actual = prefix.unwrap_or("");
    Ok(SqliteSchema {
        tables: SqliteTables::prefixed(actual),
        indexes: SqliteIndexes::prefixed(actual),
    })
}

impl Default for SqliteSchema {
    /// The unprefixed schema (`DEFAULT_SQLITE_SCHEMA`).
    fn default() -> Self {
        SqliteSchema {
            tables: SqliteTables::prefixed(""),
            indexes: SqliteIndexes::prefixed(""),
        }
    }
}
