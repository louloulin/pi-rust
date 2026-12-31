//! Crash records (upstream `core/crash-log.ts`).
//!
//! A fatal panic appends a record to `<agent dir>/crashes.json` (newest five
//! kept). The next interactive start announces the newest unseen record from
//! the last seven days and marks it `notified`; `/bug` attaches every record
//! to its diagnostics and clears the file once the report is sent.
//!
//! Upstream's `findExtensionStackMatches` scans a JS stack for extension
//! source paths. A Rust backtrace has no extension frames, so it has no
//! counterpart here.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Most records kept on disk.
const MAX_CRASH_RECORDS: usize = 5;
/// A record older than this is never announced.
const MAX_AGE_MS: i64 = 7 * 24 * 60 * 60 * 1000;

/// What kind of crash a record describes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CrashKind {
    /// A panic or exception nothing handled.
    UncaughtException,
    /// An error the app caught and treated as fatal.
    FatalError,
}

/// One crash (upstream `CrashRecord`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CrashRecord {
    /// RFC 3339 time of the crash.
    pub timestamp: String,
    /// Pi version that crashed.
    pub version: String,
    /// Crash kind.
    pub kind: CrashKind,
    /// Short message.
    pub message: String,
    /// Backtrace, when one was captured.
    pub stack: Option<String>,
    /// Session file that was open, when known.
    pub session_file: Option<String>,
    /// Working directory.
    pub cwd: String,
    /// Set once the user has been told about it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notified: Option<bool>,
}

/// `<agent dir>/crashes.json`.
pub fn crash_log_path() -> PathBuf {
    crate::paths::agent_dir_or_default().join("crashes.json")
}

static SESSION_FILE: Mutex<Option<String>> = Mutex::new(None);

/// Remember the open session file so a later crash record can name it.
pub fn set_crash_session_file(path: Option<&Path>) {
    if let Ok(mut slot) = SESSION_FILE.lock() {
        *slot = path.map(|p| p.display().to_string());
    }
}

fn current_session_file() -> Option<String> {
    SESSION_FILE.lock().ok().and_then(|slot| slot.clone())
}

/// Read the records; a missing or malformed file reads as empty, and an
/// entry without a string `timestamp` and `message` is dropped.
pub fn read_crash_log(path: &Path) -> Vec<CrashRecord> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let Ok(Value::Array(items)) = serde_json::from_str::<Value>(&text) else {
        return Vec::new();
    };
    items
        .into_iter()
        .filter_map(|item| serde_json::from_value::<CrashRecord>(item).ok())
        .collect()
}

fn write_crash_log(records: &[CrashRecord], path: &Path) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut text = serde_json::to_string_pretty(records).map_err(std::io::Error::other)?;
    text.push('\n');
    std::fs::write(path, text)
}

/// Best-effort persistence for callers that are already crashing. Returns
/// `None` when nothing could be written.
pub fn record_crash(
    kind: CrashKind,
    message: &str,
    stack: Option<String>,
    session_file: Option<String>,
    cwd: &Path,
    path: &Path,
) -> Option<CrashRecord> {
    let record = CrashRecord {
        timestamp: Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true),
        version: env!("CARGO_PKG_VERSION").to_string(),
        kind,
        message: message.to_string(),
        stack,
        session_file,
        cwd: cwd.display().to_string(),
        notified: None,
    };
    let mut records = read_crash_log(path);
    records.push(record.clone());
    let skip = records.len().saturating_sub(MAX_CRASH_RECORDS);
    records.drain(..skip);
    write_crash_log(&records, path).ok()?;
    Some(record)
}

/// Record a fatal panic from the panic hook, against the default path.
pub fn record_panic(message: &str, backtrace: Option<String>) {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let _ = record_crash(
        CrashKind::UncaughtException,
        message,
        backtrace,
        current_session_file(),
        &cwd,
        &crash_log_path(),
    );
}

/// The newest recent unannounced crash; every pending record is marked
/// announced.
pub fn take_unnotified_crash(path: &Path, now_ms: i64) -> Option<CrashRecord> {
    let mut records = read_crash_log(path);
    let crash = records
        .iter()
        .rev()
        .find(|record| {
            record.notified != Some(true)
                && DateTime::parse_from_rfc3339(&record.timestamp)
                    .map(|t| now_ms - t.timestamp_millis() <= MAX_AGE_MS)
                    .unwrap_or(false)
        })
        .cloned()?;
    for record in &mut records {
        if record.notified != Some(true) {
            record.notified = Some(true);
        }
    }
    // Showing the notice again is harmless when this fails.
    let _ = write_crash_log(&records, path);
    Some(crash)
}

/// The startup notice upstream shows for [`take_unnotified_crash`].
pub fn crash_notice(crash: &CrashRecord) -> String {
    let when = DateTime::parse_from_rfc3339(&crash.timestamp)
        .map(|t| {
            t.with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M:%S")
                .to_string()
        })
        .unwrap_or_else(|_| crash.timestamp.clone());
    format!(
        "pi crashed on {when} ({}). Run /bug to report it; the crash details are attached automatically.",
        crash.message
    )
}

/// Startup step: announce the newest unseen crash in the transcript.
pub fn show_pending_crash(app: &mut pi_tui::app::App) {
    let Some(crash) = take_unnotified_crash(&crash_log_path(), Utc::now().timestamp_millis())
    else {
        return;
    };
    let line: pi_tui::StyledLine = vec![pi_tui::StyledSpan::new(
        crash_notice(&crash),
        pi_tui::SpanStyle::fg(pi_tui::ThemeColor::Warning),
    )];
    app.messages_mut().push_notice(vec![line]);
}

/// Records as `/bug` attaches them (`notified` dropped).
pub fn crashes_for_bug_report(path: &Path) -> Vec<Value> {
    read_crash_log(path)
        .into_iter()
        .filter_map(|mut record| {
            record.notified = None;
            serde_json::to_value(record).ok()
        })
        .collect()
}

/// Delete the file; failure is ignored (records can be attached again).
pub fn clear_crash_log(path: &Path) {
    let _ = std::fs::remove_file(path);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(path: &Path, message: &str) -> Option<CrashRecord> {
        record_crash(
            CrashKind::FatalError,
            message,
            None,
            None,
            Path::new("/w"),
            path,
        )
    }

    #[test]
    fn keeps_only_the_newest_five() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested/crashes.json");
        for i in 0..7 {
            assert!(record(&path, &format!("boom {i}")).is_some());
        }
        let records = read_crash_log(&path);
        assert_eq!(records.len(), 5);
        assert_eq!(records[0].message, "boom 2");
        assert_eq!(records[4].message, "boom 6");
    }

    #[test]
    fn announces_once_and_ignores_old_records() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("crashes.json");
        record(&path, "first");
        record(&path, "second");
        let now = Utc::now().timestamp_millis();
        let crash = take_unnotified_crash(&path, now).unwrap();
        assert_eq!(crash.message, "second");
        assert!(take_unnotified_crash(&path, now).is_none());
        record(&path, "third");
        let eight_days = now + 8 * 24 * 60 * 60 * 1000;
        assert!(take_unnotified_crash(&path, eight_days).is_none());
    }

    #[test]
    fn malformed_file_and_entries_read_as_empty() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("crashes.json");
        assert!(read_crash_log(&path).is_empty());
        std::fs::write(&path, "not json").unwrap();
        assert!(read_crash_log(&path).is_empty());
        std::fs::write(&path, r#"[{"timestamp":1},{"nope":true}]"#).unwrap();
        assert!(read_crash_log(&path).is_empty());
    }

    #[test]
    fn bug_report_drops_notified_and_clear_removes_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("crashes.json");
        record(&path, "x");
        take_unnotified_crash(&path, Utc::now().timestamp_millis());
        let crashes = crashes_for_bug_report(&path);
        assert_eq!(crashes.len(), 1);
        assert!(crashes[0].get("notified").is_none());
        assert_eq!(crashes[0]["kind"], "fatal_error");
        assert_eq!(crashes[0]["sessionFile"], Value::Null);
        clear_crash_log(&path);
        assert!(!path.exists());
    }
}
