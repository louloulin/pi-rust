//! The `node:sqlite` backend — connections and prepared statements.
//!
//! # Why this is Rust
//!
//! SQLite is a C library with a handle-based API, and `rusqlite` is already
//! in the workspace (the session store uses it). A JavaScript implementation
//! would mean a second SQL engine; a bridge means one, shared with the
//! session backend, with the same bundled SQLite on every platform.
//!
//! # The shape of a connection
//!
//! Two handle tables, because node's API has two objects:
//! [`DatabaseRegistry::open`] hands out a database handle, `prepare` turns a
//! statement's SQL into a statement handle *owned by* that database, and the
//! statement handle carries the SQL rather than a prepared statement. That
//! last decision is deliberate: `rusqlite`'s `Statement` borrows its
//! `Connection`, which a handle table cannot hold across calls, so the SQL is
//! prepared per execution instead. The cost is a re-prepare per call; the
//! benefit is that a statement handle cannot dangle, cannot outlive its
//! database, and cannot be used after `close()` — the three failure modes
//! the alternative would have to invent an error for.
//!
//! Values cross as JSON. `null`, booleans, numbers and strings map directly;
//! a BLOB is the tagged form `{"$blob": "<base64>"}` in both directions,
//! because JSON has no byte type and a plain array of numbers per byte would
//! be both larger and ambiguous with a JSON array the caller meant to store.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// A failure the JS shim turns into node's error shape.
#[derive(Debug)]
pub(crate) struct SqliteError {
    pub(crate) message: String,
    /// Node's `code` for the class of failure, when it has one.
    pub(crate) code: Option<&'static str>,
}

impl SqliteError {
    fn coded(message: impl Into<String>, code: &'static str) -> Self {
        Self {
            message: message.into(),
            code: Some(code),
        }
    }
}

impl From<rusqlite::Error> for SqliteError {
    fn from(error: rusqlite::Error) -> Self {
        // The library's own message is what node's `ERR_SQLITE_ERROR` carries
        // too — SQLite's text, not a paraphrase — so it is passed through.
        Self::coded(error.to_string(), "ERR_SQLITE_ERROR")
    }
}

/// One open database, with the statements prepared against it.
struct Database {
    connection: rusqlite::Connection,
    /// Statement handles, keyed by handle. The value is the SQL text.
    statements: HashMap<u64, String>,
    next_statement: u64,
    closed: bool,
}

/// The connection and statement tables.
#[derive(Clone, Default)]
pub(crate) struct DatabaseRegistry {
    inner: Arc<Mutex<State>>,
}

#[derive(Default)]
struct State {
    next_database: u64,
    databases: HashMap<u64, Database>,
}

impl DatabaseRegistry {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// `new DatabaseSync(path[, options])` — open, or create.
    pub(crate) fn open(&self, path: &str) -> Result<u64, SqliteError> {
        let connection = if path == ":memory:" {
            rusqlite::Connection::open_in_memory()?
        } else {
            rusqlite::Connection::open(path)?
        };
        let mut state = self.inner.lock().expect("sqlite registry lock");
        state.next_database += 1;
        let handle = state.next_database;
        state.databases.insert(
            handle,
            Database {
                connection,
                statements: HashMap::new(),
                next_statement: 0,
                closed: false,
            },
        );
        Ok(handle)
    }

    /// The database a handle names, refusing a closed or unknown one the way
    /// node refuses an operation on a closed database.
    fn with_database<T>(
        &self,
        handle: u64,
        operation: impl FnOnce(&mut Database) -> Result<T, SqliteError>,
    ) -> Result<T, SqliteError> {
        let mut state = self.inner.lock().expect("sqlite registry lock");
        let database = state.databases.get_mut(&handle).ok_or_else(|| {
            SqliteError::coded("The database connection is not open", "ERR_INVALID_STATE")
        })?;
        if database.closed {
            return Err(SqliteError::coded(
                "The database connection is not open",
                "ERR_INVALID_STATE",
            ));
        }
        operation(database)
    }

    /// `db.exec(sql)` — run one or more statements, discarding any rows.
    pub(crate) fn exec(&self, handle: u64, sql: &str) -> Result<(), SqliteError> {
        self.with_database(handle, |database| {
            database.connection.execute_batch(sql)?;
            Ok(())
        })
    }

    /// `db.prepare(sql)` — a statement handle carrying the SQL.
    pub(crate) fn prepare(&self, handle: u64, sql: &str) -> Result<u64, SqliteError> {
        self.with_database(handle, |database| {
            // Prepared once here so a syntax error is reported at `prepare`,
            // where node reports it, and not on the first `run`.
            database.connection.prepare(sql)?;
            database.next_statement += 1;
            let statement = database.next_statement;
            database.statements.insert(statement, sql.to_string());
            Ok(statement)
        })
    }

    /// The SQL a statement handle names, from a database that is still open.
    fn sql_of(&self, handle: u64, statement: u64) -> Result<String, SqliteError> {
        self.with_database(handle, |database| {
            database.statements.get(&statement).cloned().ok_or_else(|| {
                SqliteError::coded("The statement is not prepared", "ERR_INVALID_STATE")
            })
        })
    }

    /// Bind the caller's JSON parameters and run one statement.
    ///
    /// `rows` decides whether the answer carries the rows (`all` / `get`) or
    /// the mutation summary (`run`), because that is the only difference
    /// between node's three statement methods.
    pub(crate) fn execute(
        &self,
        handle: u64,
        statement: u64,
        params: &serde_json::Value,
        mode: StatementMode,
    ) -> Result<serde_json::Value, SqliteError> {
        let sql = self.sql_of(handle, statement)?;
        self.with_database(handle, |database| {
            let mut prepared = database.connection.prepare(&sql)?;
            match mode {
                StatementMode::Run => {
                    let changes =
                        prepared.execute(rusqlite::params_from_iter(bound_values(params)?))?;
                    Ok(serde_json::json!({
                        "changes": changes as i64,
                        "lastInsertRowid": database.connection.last_insert_rowid(),
                    }))
                }
                StatementMode::All => {
                    let mut rows =
                        prepared.query(rusqlite::params_from_iter(bound_values(params)?))?;
                    let mut out = Vec::new();
                    while let Some(row) = rows.next()? {
                        out.push(row_to_json(row)?);
                    }
                    Ok(serde_json::json!({ "rows": out }))
                }
                StatementMode::Get => {
                    let mut rows =
                        prepared.query(rusqlite::params_from_iter(bound_values(params)?))?;
                    let first = match rows.next()? {
                        Some(row) => row_to_json(row)?,
                        None => serde_json::Value::Null,
                    };
                    Ok(serde_json::json!({ "row": first }))
                }
            }
        })
    }

    /// `db.close()` — drop the connection and its statements.
    ///
    /// Marked closed rather than removed: a later call on the handle has to
    /// report "not open", which is what node reports, and an unknown handle
    /// would report the same thing for the wrong reason.
    pub(crate) fn close(&self, handle: u64) -> Result<(), SqliteError> {
        self.with_database(handle, |database| {
            database.closed = true;
            database.statements.clear();
            Ok(())
        })
    }
}

/// Which of node's three statement methods is running.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StatementMode {
    Run,
    All,
    Get,
}

/// The parameters, as owned SQLite values.
///
/// Collected first and bound from the slice so both the `run` and the query
/// paths bind identically: `params_from_iter` consumes its iterator, and the
/// two paths would otherwise need two conversions that could drift.
fn bound_values(params: &serde_json::Value) -> Result<Vec<rusqlite::types::Value>, SqliteError> {
    let list: &[serde_json::Value] = match params {
        serde_json::Value::Array(values) => values,
        serde_json::Value::Null => &[],
        // A named-parameter object is bound in key order, which is what
        // `rusqlite`'s named binding wants and what node's does too.
        serde_json::Value::Object(map) => {
            let mut out = Vec::with_capacity(map.len());
            for value in map.values() {
                out.push(json_to_sqlite(value)?);
            }
            return Ok(out);
        }
        _ => {
            return Err(SqliteError::coded(
                "The parameters must be an array or an object",
                "ERR_INVALID_ARG_TYPE",
            ))
        }
    };
    let mut out = Vec::with_capacity(list.len());
    for value in list {
        out.push(json_to_sqlite(value)?);
    }
    Ok(out)
}

/// One JSON value as a SQLite value, blobs included.
fn json_to_sqlite(value: &serde_json::Value) -> Result<rusqlite::types::Value, SqliteError> {
    use rusqlite::types::Value as Sql;
    Ok(match value {
        serde_json::Value::Null => Sql::Null,
        serde_json::Value::Bool(flag) => Sql::Integer(i64::from(*flag)),
        serde_json::Value::Number(number) => {
            if let Some(integer) = number.as_i64() {
                Sql::Integer(integer)
            } else {
                Sql::Real(number.as_f64().unwrap_or(0.0))
            }
        }
        serde_json::Value::String(text) => Sql::Text(text.clone()),
        serde_json::Value::Object(map) => match map.get("$blob").and_then(|v| v.as_str()) {
            Some(encoded) => Sql::Blob(base64_decode(encoded)?),
            None => {
                return Err(SqliteError::coded(
                    "An object parameter must be the {\"$blob\": \"<base64>\"} form",
                    "ERR_INVALID_ARG_TYPE",
                ))
            }
        },
        serde_json::Value::Array(_) => {
            return Err(SqliteError::coded(
                "An array is not a bindable parameter",
                "ERR_INVALID_ARG_TYPE",
            ))
        }
    })
}

/// One SQLite row as a JSON object, blobs tagged on the way out.
fn row_to_json(row: &rusqlite::Row<'_>) -> Result<serde_json::Value, SqliteError> {
    use rusqlite::types::ValueRef;
    let mut out = serde_json::Map::new();
    for (index, name) in row.as_ref().column_names().iter().enumerate() {
        let value = match row.get_ref(index)? {
            ValueRef::Null => serde_json::Value::Null,
            ValueRef::Integer(integer) => serde_json::Value::from(integer),
            ValueRef::Real(real) => serde_json::Value::from(real),
            ValueRef::Text(bytes) => {
                serde_json::Value::from(String::from_utf8_lossy(bytes).into_owned())
            }
            ValueRef::Blob(bytes) => serde_json::json!({ "$blob": base64_encode(bytes) }),
        };
        out.insert((*name).to_string(), value);
    }
    Ok(serde_json::Value::Object(out))
}

/// Base64, local so this module has no other dependency for two calls.
fn base64_encode(bytes: &[u8]) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        out.push(ALPHABET[((n >> 18) & 63) as usize] as char);
        out.push(ALPHABET[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            ALPHABET[((n >> 6) & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            ALPHABET[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

fn base64_decode(text: &str) -> Result<Vec<u8>, SqliteError> {
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    let mut buffer = 0u32;
    let mut bits = 0u32;
    for byte in text.bytes() {
        let value = match byte {
            b'A'..=b'Z' => u32::from(byte - b'A'),
            b'a'..=b'z' => u32::from(byte - b'a') + 26,
            b'0'..=b'9' => u32::from(byte - b'0') + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            _ => {
                return Err(SqliteError::coded(
                    "The blob parameter is not valid base64",
                    "ERR_INVALID_ARG_VALUE",
                ))
            }
        };
        buffer = (buffer << 6) | value;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buffer >> bits) & 0xff) as u8);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_statement_round_trips_through_the_registry() {
        let registry = DatabaseRegistry::new();
        let db = registry.open(":memory:").expect("open");
        registry
            .exec(db, "CREATE TABLE t (id INTEGER PRIMARY KEY, name TEXT)")
            .expect("create");
        let insert = registry
            .prepare(db, "INSERT INTO t (name) VALUES (?)")
            .expect("prepare");
        let summary = registry
            .execute(
                db,
                insert,
                &serde_json::json!(["first"]),
                StatementMode::Run,
            )
            .expect("insert");
        assert_eq!(summary["changes"], serde_json::json!(1));
        assert_eq!(summary["lastInsertRowid"], serde_json::json!(1));

        let select = registry
            .prepare(db, "SELECT id, name FROM t")
            .expect("select");
        let all = registry
            .execute(db, select, &serde_json::Value::Null, StatementMode::All)
            .expect("all");
        assert_eq!(all["rows"][0]["name"], serde_json::json!("first"));

        // `get` answers the first row, and `null` when there is none.
        let one = registry
            .prepare(db, "SELECT name FROM t WHERE id = ?")
            .expect("one");
        let found = registry
            .execute(db, one, &serde_json::json!([1]), StatementMode::Get)
            .expect("get");
        assert_eq!(found["row"]["name"], serde_json::json!("first"));
        let missing = registry
            .execute(db, one, &serde_json::json!([99]), StatementMode::Get)
            .expect("get");
        assert_eq!(missing["row"], serde_json::Value::Null);
    }

    #[test]
    fn blobs_round_trip_through_the_tagged_form() {
        let registry = DatabaseRegistry::new();
        let db = registry.open(":memory:").expect("open");
        registry
            .exec(db, "CREATE TABLE b (data BLOB)")
            .expect("create");
        let encoded = base64_encode(&[0, 1, 254, 255]);
        let insert = registry
            .prepare(db, "INSERT INTO b (data) VALUES (?)")
            .expect("prepare");
        registry
            .execute(
                db,
                insert,
                &serde_json::json!([{ "$blob": encoded }]),
                StatementMode::Run,
            )
            .expect("insert");
        let select = registry.prepare(db, "SELECT data FROM b").expect("select");
        let all = registry
            .execute(db, select, &serde_json::Value::Null, StatementMode::All)
            .expect("all");
        assert_eq!(all["rows"][0]["data"]["$blob"], serde_json::json!(encoded));
    }

    #[test]
    fn a_closed_database_refuses_further_calls() {
        let registry = DatabaseRegistry::new();
        let db = registry.open(":memory:").expect("open");
        registry.close(db).expect("close");
        let error = registry
            .exec(db, "CREATE TABLE t (a INT)")
            .expect_err("a closed database must refuse");
        assert_eq!(error.code, Some("ERR_INVALID_STATE"));
    }

    #[test]
    fn base64_round_trips_every_length_modulo_three() {
        for length in 0..12usize {
            let bytes: Vec<u8> = (0..length).map(|index| index as u8).collect();
            let encoded = base64_encode(&bytes);
            assert_eq!(
                base64_decode(&encoded).expect("decode"),
                bytes,
                "len {length}"
            );
        }
    }
}
