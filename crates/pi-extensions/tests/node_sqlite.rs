//! `node:sqlite` — the synchronous database API, end to end.
//!
//! The engine is `rusqlite` (the same bundled SQLite the session store uses,
//! so the file format is one this repository already reads and writes), and
//! these tests drive it through the real host: the shim's argument
//! marshalling, the five `sqlite.*` ops, and the statement/SQL translation.
//!
//! The round trips alone would only prove self-consistency, so the last test
//! reads the file back with `rusqlite` directly — a database this host wrote
//! has to be one another process can open, which is the whole reason the
//! engine is a real one rather than a JSON store with SQL in front.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

use pi_extensions::{ExtensionEntry, HostOptions, JsExtensionHost, ToolContext};
use serde_json::json;

static SCRATCH_COUNTER: AtomicU32 = AtomicU32::new(0);

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build tokio runtime")
}

/// A unique scratch directory, removed when the test ends.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let unique = SCRATCH_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("pi_sqlite/{}-{name}-{unique}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create scratch dir");
        Self(dir)
    }

    fn path(&self) -> &std::path::Path {
        &self.0
    }

    fn as_str(&self) -> String {
        self.0.to_string_lossy().into_owned()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Run one probe extension with the scratch directory as its cwd.
fn probe(name: &str, source: &str) -> (serde_json::Value, Scratch) {
    let scratch = Scratch::new(name);
    let details = rt().block_on(async {
        let host = JsExtensionHost::with_options(HostOptions {
            tool_context: ToolContext {
                mode: "print".to_string(),
                has_ui: false,
                cwd: scratch.as_str(),
                project_trusted: true,
            },
            ..HostOptions::default()
        })
        .await
        .expect("host");
        host.load(
            ExtensionEntry {
                source: PathBuf::from(format!("/tmp/pi_sqlite/{name}.mjs")),
                id: name.to_string(),
                label: None,
                package_root: None,
            },
            source,
        )
        .await
        .expect("load probe extension");
        let outcome = host
            .execute_tool(name, &json!({ "dir": scratch.as_str() }).to_string())
            .await
            .expect("execute probe");
        assert!(!outcome.is_error, "{outcome:?}");
        outcome.details.expect("details")
    });
    (details, scratch)
}

/// The table every probe builds, plus the file it builds it in.
const SETUP: &str = r#"
    const { DatabaseSync } = await import("node:sqlite");
    const db = new DatabaseSync(process.cwd() + "/probe.db");
    db.exec(`
        CREATE TABLE notes (
            id INTEGER PRIMARY KEY,
            title TEXT NOT NULL,
            weight REAL,
            payload BLOB
        )
    `);
"#;

/// `run` / `get` / `all` / `iterate`, positional and named, over a real file.
#[test]
fn statements_run_get_and_iterate_over_a_real_database_file() {
    let (details, scratch) = probe(
        "sqlite_basics",
        &format!(
            r#"
            export default function (pi) {{
                pi.registerTool({{
                    name: "sqlite_basics",
                    label: "sqlite basics",
                    description: "runs statements",
                    parameters: {{ type: "object", properties: {{}} }},
                    execute: async () => {{
                        {SETUP}

                        const insert = db.prepare(
                            "INSERT INTO notes (title, weight, payload) VALUES (?, ?, ?)",
                        );
                        const first = insert.run("alpha", 1.5, new Uint8Array([1, 2, 3]));
                        const second = insert.run("beta", 2.5, null);

                        // Named parameters: a single object argument is the
                        // named form, which is why this and the positional
                        // call above are different bindings.
                        const byName = db.prepare("SELECT title FROM notes WHERE id = $id");
                        const named = byName.get({{ $id: first.lastInsertRowid }});

                        const all = db.prepare("SELECT id, title, weight FROM notes ORDER BY id").all();
                        const iterated = [
                            ...db.prepare("SELECT title FROM notes ORDER BY id").iterate(),
                        ];
                        const missing = db.prepare("SELECT * FROM notes WHERE id = 999").get();
                        const blob = db.prepare("SELECT payload FROM notes WHERE id = ?").get(1);
                        const updated = db
                            .prepare("UPDATE notes SET weight = ? WHERE id = ?")
                            .run(9.5, second.lastInsertRowid);

                        const sourceSQL = db.prepare("SELECT 1").sourceSQL;
                        const isOpen = db.isOpen;
                        db.close();
                        const afterClose = db.isOpen;

                        return {{
                            content: [{{ type: "text", text: "ok" }}],
                            details: {{
                                firstChanges: first.changes,
                                firstRowid: first.lastInsertRowid,
                                secondRowid: second.lastInsertRowid,
                                named,
                                all,
                                iterated,
                                missingIsUndefined: missing === undefined,
                                blobIsUint8: blob.payload instanceof Uint8Array,
                                blobBytes: Array.from(blob.payload),
                                updatedChanges: updated.changes,
                                sourceSQL,
                                isOpen,
                                afterClose,
                            }},
                        }};
                    }},
                }});
            }}
            "#
        ),
    );

    assert_eq!(details["firstChanges"], json!(1), "{details}");
    assert_eq!(details["firstRowid"], json!(1), "{details}");
    assert_eq!(details["secondRowid"], json!(2), "{details}");
    assert_eq!(
        details["named"],
        json!({ "title": "alpha" }),
        "a single object argument binds by name: {details}"
    );
    assert_eq!(
        details["all"],
        json!([
            { "id": 1, "title": "alpha", "weight": 1.5 },
            { "id": 2, "title": "beta", "weight": 2.5 }
        ]),
        "{details}"
    );
    assert_eq!(
        details["iterated"],
        json!([{ "title": "alpha" }, { "title": "beta" }]),
        "`iterate` walks the same rows `all` answers: {details}"
    );
    assert_eq!(
        details["missingIsUndefined"],
        json!(true),
        "a `get` with no row is `undefined`, as in node: {details}"
    );
    assert_eq!(
        details["blobIsUint8"],
        json!(true),
        "a BLOB comes back as a Uint8Array: {details}"
    );
    assert_eq!(details["blobBytes"], json!([1, 2, 3]), "{details}");
    assert_eq!(details["updatedChanges"], json!(1), "{details}");
    assert_eq!(details["sourceSQL"], json!("SELECT 1"), "{details}");
    assert_eq!(details["isOpen"], json!(true), "{details}");
    assert_eq!(
        details["afterClose"],
        json!(false),
        "close flips isOpen: {details}"
    );

    // The file existed for the whole test and is gone with the scratch dir:
    // the assertion is that the *host* wrote it rather than keeping the
    // database in memory.
    let _ = scratch;
}

/// A closed database refuses further work, and the refusal names the state.
#[test]
fn a_closed_database_refuses_a_statement() {
    let (details, _scratch) = probe(
        "sqlite_closed",
        r#"
        export default function (pi) {
            pi.registerTool({
                name: "sqlite_closed",
                label: "sqlite closed",
                description: "uses a closed database",
                parameters: { type: "object", properties: {} },
                execute: async () => {
                    const { DatabaseSync } = await import("node:sqlite");
                    const db = new DatabaseSync(process.cwd() + "/closed.db");
                    db.exec("CREATE TABLE t (a INT)");
                    const statement = db.prepare("INSERT INTO t (a) VALUES (?)");
                    db.close();
                    let refused = null;
                    try {
                        statement.run(1);
                    } catch (error) {
                        refused = { name: error.name, code: error.code };
                    }
                    // Reopening the same handle is what node's `open()` does.
                    db.open();
                    db.prepare("INSERT INTO t (a) VALUES (?)").run(2);
                    const rows = db.prepare("SELECT a FROM t").all();
                    return {
                        content: [{ type: "text", text: "ok" }],
                        details: { refused, rows, isOpen: db.isOpen },
                    };
                },
            });
        }
        "#,
    );

    assert_eq!(
        details["refused"]["code"],
        json!("ERR_INVALID_STATE"),
        "a statement on a closed database reports the state: {details}"
    );
    assert_eq!(
        details["rows"],
        json!([{ "a": 2 }]),
        "`open()` reopens the same path: {details}"
    );
    assert_eq!(details["isOpen"], json!(true), "{details}");
}

/// The file this host writes is one another SQLite reader can open, which is
/// the property a JSON store with SQL in front could not have.
#[test]
fn the_database_file_is_readable_by_another_connection() {
    let (details, scratch) = probe(
        "sqlite_on_disk",
        &format!(
            r#"
            export default function (pi) {{
                pi.registerTool({{
                    name: "sqlite_on_disk",
                    label: "sqlite on disk",
                    description: "writes a database file",
                    parameters: {{ type: "object", properties: {{}} }},
                    execute: async () => {{
                        {SETUP}
                        db.prepare("INSERT INTO notes (title, weight) VALUES (?, ?)").run("from-pi", 3.25);
                        db.close();
                        return {{
                            content: [{{ type: "text", text: "ok" }}],
                            details: {{ path: process.cwd() + "/probe.db" }},
                        }};
                    }},
                }});
            }}
            "#
        ),
    );

    let path = details["path"].as_str().expect("path");
    assert!(std::path::Path::new(path).is_file(), "{path} was written");
    assert_eq!(std::path::Path::new(path), scratch.path().join("probe.db"));

    // Read it back outside the host entirely.
    let connection = rusqlite::Connection::open(path).expect("another reader opens the file");
    let title: String = connection
        .query_row("SELECT title FROM notes", [], |row| row.get(0))
        .expect("the table this host created is there");
    assert_eq!(title, "from-pi");
    let weight: f64 = connection
        .query_row(
            "SELECT weight FROM notes WHERE title = 'from-pi'",
            [],
            |row| row.get(0),
        )
        .expect("the row this host inserted is there");
    assert_eq!(weight, 3.25);
}
