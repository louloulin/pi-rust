//! `pi session` subcommand handlers.
//!
//! Every command here works on *either* storage backend. `--database`
//! accepts a `.jsonl` transcript or a `.sqlite` database and the extension
//! picks the reader; `pi session list` with no `--database` walks the
//! upstream session tree (`~/.pi/agent/sessions/--<cwd>--/`) and reports
//! both formats, tagged with which one each session is stored in.
//!
//! JSONL is the default backend ([`crate::session_store::StorageKind::Jsonl`])
//! and the only one the TypeScript build reads, so it gets first-class
//! support here rather than being treated as a legacy import. `pi session
//! migrate` keeps its other job: converting a Stage 4 JSONL file or a
//! pre-Stage-55 **Rust legacy** SQLite database (detected from the
//! `SQLite format 3` magic) into the upstream v4 layout. In both cases the
//! source stays on disk.

use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::Context;
use pi_protocol::{SessionEntry, Usage};
use pi_session::{
    default_destination, export_jsonl, migrate_file, migrate_jsonl, render_jsonl, ExportReport,
    FileMigrationReport, MigrationReport, SessionError, SessionReader,
};

use crate::cli::SessionCommand;
use crate::paths;
use crate::session_store::{self, jsonl, StorageKind};

/// First 16 bytes of every SQLite database file.
const SQLITE_MAGIC: &[u8] = b"SQLite format 3\0";

/// Generate a fresh session identifier.
///
/// The `session-<hex nanos>` shape is what the Stage 4 JSONL writer used
/// and what both `main.rs` and the interactive `/new` command use, so a
/// TUI-started session id is unique across modes.
pub fn new_session_id() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("session-{nanos:x}")
}

/// Run a `pi session ...` subcommand. Returns 0 on success, non-zero on
/// error.
pub fn run(action: SessionCommand) -> anyhow::Result<()> {
    match action {
        SessionCommand::List { database } => list(database.as_deref()),
        SessionCommand::Show {
            session_id,
            database,
        } => show(&database, &session_id),
        SessionCommand::Stats {
            session_id,
            database,
        } => stats(&database, &session_id),
        SessionCommand::Export {
            session_id,
            database,
            output,
        } => export(&database, &session_id, output.as_deref()),
        SessionCommand::Migrate { jsonl_path, to } => migrate(&jsonl_path, to.as_deref()),
    }
}

fn list(database: Option<&Path>) -> anyhow::Result<()> {
    let sessions = match database {
        Some(path) => sessions_in_file(path)?,
        None => session_store::list_all(&default_session_root()),
    };
    if sessions.is_empty() {
        eprintln!("no session files found");
        return Ok(());
    }
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    for session in sessions {
        let entry = serde_json::json!({
            "database": session.path.display().to_string(),
            "id": session.id,
            "created_at": session.created_at,
            "version": session.version,
            "cwd": session.cwd,
            "storage": session.kind,
            // `name` is what the picker shows, so a listing that omits it
            // makes a named session unidentifiable.
            "name": session.name,
            "entries": session.entry_count,
        });
        writeln!(out, "{entry}")?;
    }
    Ok(())
}

/// Every session held by one file, whichever backend owns it.
///
/// A file that is not a session at all is an error rather than an empty
/// list: the user named it explicitly, so silently printing nothing would
/// read like "this session has no turns".
fn sessions_in_file(path: &Path) -> anyhow::Result<Vec<session_store::SessionSummary>> {
    let kind = session_store::kind_of(path).ok_or_else(|| {
        anyhow::anyhow!(
            "{} is not a session file; expected a .jsonl transcript or a .sqlite database",
            path.display()
        )
    })?;
    let summary = match kind {
        StorageKind::Jsonl => jsonl::summarize(path),
        StorageKind::Sqlite => session_store::sqlite::summarize(path),
    };
    Ok(match summary {
        Ok(summary) => vec![summary],
        Err(err) => {
            eprintln!("skipping {}: {err}", path.display());
            Vec::new()
        }
    })
}

fn show(database: &Path, session_id: &str) -> anyhow::Result<()> {
    let entries = read_entries(database, session_id)?;
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    for entry in entries {
        let json = serde_json::to_string(&entry)
            .with_context(|| format!("serialising entry for session {session_id:?}"))?;
        writeln!(out, "{json}")?;
    }
    Ok(())
}

/// Read a session's entries from either backend.
fn read_entries(database: &Path, session_id: &str) -> anyhow::Result<Vec<SessionEntry>> {
    if database.extension().and_then(|ext| ext.to_str()) == Some("sqlite") {
        // The SQLite reader keeps its own error type, whose messages name
        // the session and the database; passing them through beats
        // flattening them into `session not found`.
        let reader = SessionReader::open(database)
            .with_context(|| format!("opening session database {}", database.display()))?;
        return reader
            .iter_entries(session_id)
            .map(|rows| rows.into_iter().map(|row| row.entry).collect())
            .with_context(|| {
                format!(
                    "reading entries for session {session_id:?} in {}",
                    database.display()
                )
            });
    }
    if database.extension().and_then(|ext| ext.to_str()) != Some("jsonl") {
        anyhow::bail!(
            "{} is not a session file; expected a .jsonl transcript or a .sqlite database",
            database.display()
        );
    }
    let (header, wire, _) = jsonl::read_lines(database)
        .with_context(|| format!("reading session {}", database.display()))?;
    let Some(header) = header else {
        anyhow::bail!(
            "{} has no session header; it is not a session transcript",
            database.display()
        );
    };
    if header.id != session_id {
        anyhow::bail!(
            "session {session_id:?} not found in {} (it holds {:?})",
            database.display(),
            header.id
        );
    }
    Ok(jsonl::to_protocol_entries(&wire))
}

/// Print one JSON object with the session's message count and aggregated
/// usage.
///
/// The `sessions` cache is read and recomputed from the durable tables at
/// the same time; a disagreement is logged by [`SessionReader::verify_stats`]
/// and reported as `"consistent": false` plus a `recomputed` object, so a
/// stale cache is never silently passed off as the truth.
///
/// The `usage` object uses the Rust `pi_protocol::Usage` shape, which is
/// serialised in upstream's camelCase (`cacheRead` / `cacheWrite` /
/// `totalTokens`); upstream's `cost` / `cacheWrite1h` / `reasoning`
/// counters are not tracked by the port.
fn stats(database: &Path, session_id: &str) -> anyhow::Result<()> {
    if database.extension().and_then(|ext| ext.to_str()) == Some("jsonl") {
        return stats_jsonl(database, session_id);
    }
    let reader = SessionReader::open(database)
        .with_context(|| format!("opening session database {}", database.display()))?;
    let check = reader
        .verify_stats(session_id)
        .with_context(|| {
            format!(
                "reading stats for session {session_id:?} in {}",
                database.display()
            )
        })?
        .with_context(|| format!("session {session_id:?} not found in {}", database.display()))?;

    let mut payload = serde_json::json!({
        "session_id": session_id,
        "database": database.display().to_string(),
        "message_count": check.cached.message_count,
        "usage": check.cached.usage,
        "consistent": check.is_consistent(),
    });
    if !check.is_consistent() {
        payload["recomputed"] = serde_json::json!({
            "message_count": check.recomputed.message_count,
            "usage": check.recomputed.usage,
        });
    }
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    writeln!(out, "{payload}")?;
    Ok(())
}

/// Recompute the stats projection from a JSONL transcript.
///
/// SQLite has a cached `sessions` projection that can drift, which is why
/// `verify_stats` exists. A JSONL file has no cache to drift — the entries
/// are the only truth — so the numbers are computed directly and the
/// result is unconditionally `"consistent": true`. Reporting a cached
/// value that does not exist would be inventing it.
fn stats_jsonl(database: &Path, session_id: &str) -> anyhow::Result<()> {
    let entries = read_entries(database, session_id)?;
    // Same counting rule the SQLite recompute uses: upstream's
    // `incrementMessageCount` runs for `entry.type === "message"` only, so
    // the folded `ToolCall` / `ToolResult` rows that `to_protocol_entries`
    // derives from one assistant entry must not be counted again.
    let mut message_count = 0i64;
    let mut usage = Usage::default();
    for entry in &entries {
        match entry {
            SessionEntry::UserMessage(_) | SessionEntry::AssistantMessage(_) => {
                message_count += 1;
            }
            _ => {}
        }
        if let SessionEntry::AssistantMessage(message) = entry {
            usage = pi_session::add_usage(usage, message.usage);
        }
    }
    let payload = serde_json::json!({
        "session_id": session_id,
        "database": database.display().to_string(),
        "storage": StorageKind::Jsonl,
        "message_count": message_count,
        "usage": usage,
        "consistent": true,
    });
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    writeln!(out, "{payload}")?;
    Ok(())
}

fn export(database: &Path, session_id: &str, output: Option<&Path>) -> anyhow::Result<()> {
    if database.extension().and_then(|ext| ext.to_str()) == Some("jsonl") {
        return export_jsonl_file(database, session_id, output);
    }
    let reader = SessionReader::open(database)
        .with_context(|| format!("opening session database {}", database.display()))?;
    let context = || {
        format!(
            "exporting session {session_id:?} from {}",
            database.display()
        )
    };
    let Some(destination) = output else {
        // No destination given — stream the JSONL to stdout.
        let jsonl = render_jsonl(&reader, session_id).with_context(context)?;
        let stdout = std::io::stdout();
        let mut out = stdout.lock();
        out.write_all(jsonl.as_bytes())?;
        return Ok(());
    };

    let report: ExportReport =
        export_jsonl(&reader, session_id, destination).with_context(context)?;
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    writeln!(
        out,
        "{}",
        serde_json::json!({
            "session_id": report.session_id,
            "destination": report.destination.display().to_string(),
            "entries_written": report.entries_written,
            "bytes_written": report.bytes_written,
        })
    )?;
    Ok(())
}

fn migrate(source: &Path, to: Option<&Path>) -> anyhow::Result<()> {
    if source.exists() && is_sqlite_file(source)? {
        return migrate_sqlite_layout(source, to);
    }
    migrate_jsonl_command(source, to)
}

/// True when the file starts with the SQLite magic header.
fn is_sqlite_file(path: &Path) -> anyhow::Result<bool> {
    use std::io::Read as _;

    let mut file =
        std::fs::File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut magic = [0u8; 16];
    let read = file.read(&mut magic).unwrap_or(0);
    Ok(read >= SQLITE_MAGIC.len() && &magic[..SQLITE_MAGIC.len()] == SQLITE_MAGIC)
}

/// Convert a Rust legacy SQLite database into the upstream v4 layout.
/// The source is never modified; the default destination is a sibling
/// `<stem>.upstream.sqlite`.
fn migrate_sqlite_layout(source: &Path, to: Option<&Path>) -> anyhow::Result<()> {
    let report: FileMigrationReport = match migrate_file(source, to) {
        Ok(report) => report,
        Err(SessionError::NotFound(path)) => {
            anyhow::bail!("session file not found: {}", path.display());
        }
        Err(SessionError::AlreadyExists(path)) => {
            anyhow::bail!(
                "destination already exists, refusing to overwrite: {}",
                path.display()
            );
        }
        Err(other) => {
            anyhow::bail!("session migration failed; original preserved: {other}");
        }
    };
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    writeln!(
        out,
        "{}",
        serde_json::json!({
            "kind": "sqlite-layout",
            "source": report.source.display().to_string(),
            "destination": report.destination.display().to_string(),
            "sessions_migrated": report.sessions_migrated,
            "entries_migrated": report.entries_migrated,
            "layout_before": format!("{:?}", report.layout_before),
            "layout_after": format!("{:?}", report.layout_after),
            "already_upstream": report.already_upstream,
            "source_preserved": report.source_preserved,
        })
    )?;
    Ok(())
}

fn migrate_jsonl_command(jsonl_path: &Path, to: Option<&Path>) -> anyhow::Result<()> {
    let destination = match to {
        Some(path) => path.to_path_buf(),
        None => default_destination(jsonl_path),
    };
    // Non-blocking: on error, leave the JSONL on disk untouched. The
    // [`migrate_jsonl`] helper guarantees that the destination is only
    // removed (when pre-existing) before the first successful write, so
    // a crash mid-migration leaves both files in place.
    let report: MigrationReport = match migrate_jsonl(jsonl_path, &destination) {
        Ok(report) => report,
        Err(SessionError::NotFound(path)) => {
            anyhow::bail!("jsonl file not found: {}", path.display());
        }
        Err(other) => {
            anyhow::bail!("migration failed; original jsonl preserved: {other}");
        }
    };
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    writeln!(
        out,
        "{}",
        serde_json::json!({
            "kind": "jsonl",
            "source": report.source.display().to_string(),
            "destination": report.destination.display().to_string(),
            "entries_migrated": report.entries_migrated,
            "header_id": report.header_id,
        })
    )?;
    Ok(())
}

/// Export a JSONL session.
///
/// The export format *is* the storage format, so this is a verified copy
/// rather than a re-render: the entries are decoded and re-encoded through
/// the same [`jsonl`] mapping every other reader uses, which means the
/// output cannot drift from what `--continue` would read back. When there
/// is no destination the file's own bytes are streamed instead, so a
/// round-trip export is byte-identical.
fn export_jsonl_file(
    database: &Path,
    session_id: &str,
    output: Option<&Path>,
) -> anyhow::Result<()> {
    let _ = read_entries(database, session_id).with_context(|| {
        format!(
            "exporting session {session_id:?} from {}",
            database.display()
        )
    })?;
    let Some(destination) = output else {
        let stdout = std::io::stdout();
        let mut out = stdout.lock();
        std::io::copy(
            &mut std::fs::File::open(database)
                .with_context(|| format!("opening {}", database.display()))?,
            &mut out,
        )
        .with_context(|| format!("streaming {}", database.display()))?;
        return Ok(());
    };
    if let Some(parent) = destination.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating export directory {}", parent.display()))?;
        }
    }
    std::fs::copy(database, destination)
        .with_context(|| format!("writing {}", destination.display()))?;
    let bytes_written = std::fs::metadata(destination)
        .with_context(|| format!("reading back {}", destination.display()))?
        .len();
    let entries_written = read_entries(database, session_id)
        .with_context(|| format!("counting entries in {}", database.display()))?
        .len();
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    writeln!(
        out,
        "{}",
        serde_json::json!({
            "session_id": session_id,
            "destination": destination.display().to_string(),
            "entries_written": entries_written,
            "bytes_written": bytes_written,
        })
    )?;
    Ok(())
}

/// The root the session tree hangs off: `~/.pi/agent/sessions`.
///
/// This is the *parent* of the per-cwd directories
/// (`sessions/--<encoded-cwd>--/`), which is why
/// [`session_store::list_all`] also walks one level down. The interactive
/// exit hint in [`crate::interactive`] appends `--session-dir` only when a
/// session lives elsewhere, so this default has to match the CLI's.
fn default_session_root() -> PathBuf {
    paths::agent_dir_or_default().join("sessions")
}
