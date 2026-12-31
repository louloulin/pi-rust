//! `/bug` — the TUI-independent half (upstream `core/bug-report.ts`,
//! `core/bug-report-upload.ts`, `utils/zip.ts`).
//!
//! The interactive flow (description editor, transcript/summary consent
//! dialogs, loader) lives in the TUI layer. This module owns everything it
//! calls: credential redaction, the report metadata and diagnostics JSON, the
//! report file set, the zip export, and the multipart upload to the Radius
//! gateway.

use std::path::Path;

use serde_json::{json, Map, Value};

/// Custom session entry type recorded after a report is delivered.
pub const BUG_REPORT_CUSTOM_ENTRY_TYPE: &str = "pi.bug-report";
const SCHEMA_VERSION: u32 = 1;
const REDACTED: &str = "<redacted>";
/// Default Radius gateway origin (`DEFAULT_RADIUS_GATEWAY`).
pub const DEFAULT_RADIUS_GATEWAY: &str = "https://radius.pi.dev";
/// Provider id whose credential attributes an uploaded report.
pub const RADIUS_PROVIDER_ID: &str = "radius";

const SENSITIVE_WORDS: [&str; 10] = [
    "api_key",
    "api-key",
    "apikey",
    "secret",
    "token",
    "password",
    "passwd",
    "credential",
    "authorization",
    "cookie",
];

/// `camelCase` to `camel_case`, lowercased, so `apiKey` and `api_key` agree.
fn snake(key: &str) -> String {
    let mut out = String::with_capacity(key.len() + 4);
    let mut prev_lower = false;
    for c in key.chars() {
        if c.is_ascii_uppercase() && prev_lower {
            out.push('_');
        }
        prev_lower = c.is_ascii_lowercase() || c.is_ascii_digit();
        out.push(c.to_ascii_lowercase());
    }
    out
}

fn is_sensitive_key(key: &str) -> bool {
    let key = snake(key);
    let bytes = key.as_bytes();
    let boundary = |index: Option<usize>| match index {
        None => true,
        Some(i) => bytes.get(i).is_none_or(|b| *b == b'-' || *b == b'_'),
    };
    SENSITIVE_WORDS.iter().any(|word| {
        key.match_indices(word).any(|(start, _)| {
            let before = start.checked_sub(1);
            let before_ok = before.is_none() || boundary(before);
            before_ok && boundary(Some(start + word.len()))
        })
    })
}

/// Strip credentials and secret-looking query parameters from a URL.
pub fn redact_url(value: &str) -> String {
    // `scheme:https://...` wrappers (for example `git+https` style prefixes).
    if let Some(index) = value.find("://") {
        let head = &value[..index];
        if let Some(colon) = head.find(':') {
            let (prefix, rest) = value.split_at(colon + 1);
            if rest.contains("://") && !prefix.contains('/') {
                return format!("{prefix}{}", redact_url(rest));
            }
        }
    }
    let Ok(mut url) = url::Url::parse(value) else {
        return value.to_string();
    };
    let mut changed = false;
    if !url.username().is_empty() || url.password().is_some() {
        let _ = url.set_username("");
        let _ = url.set_password(None);
        changed = true;
    }
    let pairs: Vec<(String, String)> = url
        .query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    if pairs.iter().any(|(k, _)| is_sensitive_key(k)) {
        url.query_pairs_mut().clear().extend_pairs(
            pairs
                .iter()
                .map(|(k, v)| (k.as_str(), if is_sensitive_key(k) { REDACTED } else { v })),
        );
        changed = true;
    }
    if changed {
        url.to_string()
    } else {
        value.to_string()
    }
}

/// Copy a JSON value while removing values that may contain credentials.
pub fn redact_json_value(value: &Value) -> Value {
    match value {
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(key, child)| {
                    let redacted = if !child.is_null() && is_sensitive_key(key) {
                        Value::String(REDACTED.into())
                    } else {
                        redact_json_value(child)
                    };
                    (key.clone(), redacted)
                })
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.iter().map(redact_json_value).collect()),
        Value::String(text) => Value::String(redact_url(text)),
        other => other.clone(),
    }
}

/// Settings without the identifiers (`trackingId`, `deviceId`) and with
/// credential-looking values redacted.
pub fn redact_settings(settings: &Map<String, Value>) -> Value {
    let mut rest = settings.clone();
    rest.remove("trackingId");
    rest.remove("deviceId");
    redact_json_value(&Value::Object(rest))
}

fn env_name(name: &str) -> Value {
    std::env::var(name)
        .ok()
        .filter(|v| !v.is_empty())
        .map_or(Value::Null, Value::String)
}

/// Environment block of the report. Env var values never leave the machine,
/// only the names of `PI_*` variables.
pub fn collect_environment() -> Value {
    let mut pi_vars: Vec<String> = std::env::vars()
        .map(|(name, _)| name)
        .filter(|name| name.starts_with("PI_"))
        .collect();
    pi_vars.sort();
    let shell = std::env::var("SHELL")
        .ok()
        .and_then(|s| s.rsplit(['/', '\\']).next().map(str::to_string))
        .filter(|s| !s.is_empty());
    let any_set = |names: &[&str]| names.iter().any(|n| std::env::var_os(n).is_some());
    json!({
        "version": env!("CARGO_PKG_VERSION"),
        "userAgent": format!("pi/{}", env!("CARGO_PKG_VERSION")),
        "runtime": "rust",
        "platform": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "shell": shell,
        "terminal": {
            "term": env_name("TERM"),
            "program": env_name("TERM_PROGRAM"),
            "programVersion": env_name("TERM_PROGRAM_VERSION"),
            "colorterm": env_name("COLORTERM"),
            "tmux": std::env::var_os("TMUX").is_some(),
            "ssh": any_set(&["SSH_CONNECTION", "SSH_CLIENT", "SSH_TTY"]),
            "ci": std::env::var_os("CI").is_some(),
        },
        "piEnvironmentVariables": pi_vars,
    })
}

/// A model as the report describes it (no keys, header names only).
pub struct ModelInfo<'a> {
    /// Provider id.
    pub provider: &'a str,
    /// Model id.
    pub id: &'a str,
    /// Display name.
    pub name: &'a str,
    /// API kind.
    pub api: &'a str,
    /// Base URL (redacted on the way in).
    pub base_url: &'a str,
    /// Whether the model reasons.
    pub reasoning: bool,
    /// Context window in tokens.
    pub context_window: u64,
    /// Max output tokens.
    pub max_tokens: u64,
    /// Header names only.
    pub header_names: Vec<String>,
}

/// Everything the metadata needs from the live session.
pub struct MetadataInputs<'a> {
    /// Free-form description from the user.
    pub hint: Option<&'a str>,
    /// Session id.
    pub session_id: &'a str,
    /// Session working directory (only included with the transcript).
    pub cwd: &'a str,
    /// Whether the transcript is attached.
    pub include_session: bool,
    /// Whether a model-written summary is attached.
    pub include_summary: bool,
    /// Messages in the session.
    pub message_count: usize,
    /// The active model.
    pub model: Option<ModelInfo<'a>>,
    /// Thinking level name.
    pub thinking_level: &'a str,
    /// Loaded extensions: `{ path, source, scope, origin, hidden }`.
    pub extensions: Vec<Value>,
    /// Extension load failures: `(path, error)`.
    pub extension_errors: Vec<(String, String)>,
    /// Global settings layer.
    pub global_settings: &'a Map<String, Value>,
    /// Project settings layer.
    pub project_settings: &'a Map<String, Value>,
}

/// Report id (`uuid`), also the zip file name stem.
pub fn new_report_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// Upstream `collectBugReportMetadata`.
pub fn collect_metadata(id: &str, inputs: &MetadataInputs<'_>) -> Value {
    let hint = inputs.hint.map(str::trim).filter(|h| !h.is_empty());
    let mut session = json!({
        "id": inputs.session_id,
        "included": inputs.include_session,
        "summaryIncluded": inputs.include_summary,
        "messageCount": inputs.message_count,
    });
    if inputs.include_session {
        session["cwd"] = json!(inputs.cwd);
    }
    let model = inputs.model.as_ref().map_or(Value::Null, |m| {
        let mut names = m.header_names.clone();
        names.sort();
        json!({
            "provider": m.provider,
            "id": m.id,
            "name": m.name,
            "api": m.api,
            "baseUrl": redact_url(m.base_url),
            "reasoning": m.reasoning,
            "contextWindow": m.context_window,
            "maxTokens": m.max_tokens,
            "headerNames": names,
        })
    });
    json!({
        "schemaVersion": SCHEMA_VERSION,
        "id": id,
        "createdAt": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        "hint": hint,
        "environment": collect_environment(),
        "session": session,
        "model": model,
        "thinkingLevel": inputs.thinking_level,
        "extensions": inputs.extensions.iter().map(|e| {
            let mut e = e.clone();
            if let Some(source) = e.get("source").and_then(Value::as_str).map(redact_url) {
                e["source"] = Value::String(source);
            }
            e
        }).collect::<Vec<_>>(),
        "extensionErrors": inputs.extension_errors.iter()
            .map(|(path, error)| json!({ "path": path, "error": error }))
            .collect::<Vec<_>>(),
        "settings": {
            "global": redact_settings(inputs.global_settings),
            "project": redact_settings(inputs.project_settings),
        },
    })
}

/// Upstream `collectBugReportDiagnostics`. `assistant` holds one object per
/// failed assistant turn (entry id, timestamp, provider, model, api,
/// stopReason, errorMessage, diagnostics) with no conversation content.
pub fn collect_diagnostics(
    session_id: &str,
    entry_count: usize,
    assistant_message_count: usize,
    assistant: Vec<Value>,
    crashes: Vec<Value>,
) -> Value {
    json!({
        "schemaVersion": SCHEMA_VERSION,
        "sessionId": session_id,
        "entryCount": entry_count,
        "assistantMessageCount": assistant_message_count,
        "assistant": assistant,
        "crashes": crashes,
    })
}

/// The report as it is delivered.
pub struct BugReportBundle {
    /// `report.json`.
    pub metadata: Value,
    /// `diagnostics.json`.
    pub diagnostics: Value,
    /// `session.jsonl`, when the user shares the transcript.
    pub session_jsonl: Option<String>,
    /// `summary.md`, when a summary was generated.
    pub summary: Option<String>,
}

impl BugReportBundle {
    /// The report id.
    pub fn id(&self) -> &str {
        self.metadata
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_default()
    }
}

/// One file of the report.
pub struct BugReportFile {
    /// File name inside the archive / multipart field name.
    pub name: &'static str,
    /// MIME type.
    pub content_type: &'static str,
    /// Contents.
    pub data: String,
}

/// Files shared by upload and zip export.
pub fn bug_report_files(bundle: &BugReportBundle) -> Vec<BugReportFile> {
    let pretty = |value: &Value| {
        format!(
            "{}\n",
            serde_json::to_string_pretty(value).unwrap_or_default()
        )
    };
    let mut files = vec![
        BugReportFile {
            name: "report.json",
            content_type: "application/json",
            data: pretty(&bundle.metadata),
        },
        BugReportFile {
            name: "diagnostics.json",
            content_type: "application/json",
            data: pretty(&bundle.diagnostics),
        },
    ];
    if let Some(jsonl) = &bundle.session_jsonl {
        files.push(BugReportFile {
            name: "session.jsonl",
            content_type: "application/x-ndjson",
            data: jsonl.clone(),
        });
    }
    if let Some(summary) = &bundle.summary {
        files.push(BugReportFile {
            name: "summary.md",
            content_type: "text/markdown",
            data: if summary.ends_with('\n') {
                summary.clone()
            } else {
                format!("{summary}\n")
            },
        });
    }
    files
}

/// Upstream `bugReportArchiveFileName`.
pub fn archive_file_name(id: &str) -> String {
    format!("pi-bug-report-{id}.zip")
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for byte in data {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = if crc & 1 == 1 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

/// A classic ZIP archive (entries stored uncompressed, UTF-8 names).
pub fn zip_archive(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let now = chrono::Local::now();
    use chrono::{Datelike, Timelike};
    let time = ((now.hour() << 11) | (now.minute() << 5) | (now.second() >> 1)) as u16;
    let day = (((now.year().max(1980) - 1980) as u32) << 9 | (now.month() << 5) | now.day()) as u16;
    let mut body: Vec<u8> = Vec::new();
    let mut directory: Vec<u8> = Vec::new();
    for (name, data) in entries {
        let offset = body.len() as u32;
        let checksum = crc32(data);
        let size = data.len() as u32;
        let name_bytes = name.as_bytes();
        let le16 = |v: u16| v.to_le_bytes();
        let le32 = |v: u32| v.to_le_bytes();

        body.extend(le32(0x0403_4b50));
        body.extend(le16(20));
        body.extend(le16(0x0800));
        body.extend(le16(0)); // stored
        body.extend(le16(time));
        body.extend(le16(day));
        body.extend(le32(checksum));
        body.extend(le32(size));
        body.extend(le32(size));
        body.extend(le16(name_bytes.len() as u16));
        body.extend(le16(0));
        body.extend(name_bytes);
        body.extend(*data);

        directory.extend(le32(0x0201_4b50));
        directory.extend(le16(20));
        directory.extend(le16(20));
        directory.extend(le16(0x0800));
        directory.extend(le16(0));
        directory.extend(le16(time));
        directory.extend(le16(day));
        directory.extend(le32(checksum));
        directory.extend(le32(size));
        directory.extend(le32(size));
        directory.extend(le16(name_bytes.len() as u16));
        directory.extend([0u8; 8]); // extra, comment, disk, internal attrs
        directory.extend([0u8; 4]); // external attrs
        directory.extend(le32(offset));
        directory.extend(name_bytes);
    }
    let dir_offset = body.len() as u32;
    let dir_len = directory.len() as u32;
    body.extend(directory);
    body.extend(0x0605_4b50u32.to_le_bytes());
    body.extend([0u8; 4]);
    body.extend((entries.len() as u16).to_le_bytes());
    body.extend((entries.len() as u16).to_le_bytes());
    body.extend(dir_len.to_le_bytes());
    body.extend(dir_offset.to_le_bytes());
    body.extend([0u8; 2]);
    body
}

/// Write the report as a zip archive at `path`.
pub fn write_archive(bundle: &BugReportBundle, path: &Path) -> std::io::Result<()> {
    let files = bug_report_files(bundle);
    let entries: Vec<(&str, &[u8])> = files.iter().map(|f| (f.name, f.data.as_bytes())).collect();
    std::fs::write(path, zip_archive(&entries))
}

/// The gateway origin: `PI_RADIUS_GATEWAY` or the default, without a
/// trailing slash.
pub fn radius_gateway_url() -> String {
    std::env::var("PI_RADIUS_GATEWAY")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_RADIUS_GATEWAY.to_string())
        .trim_end_matches('/')
        .to_string()
}

/// Upload a report as multipart form data, anonymously or attributed to a
/// Radius account (`token`). Returns the report id the gateway assigned.
pub async fn upload_bug_report(
    bundle: &BugReportBundle,
    token: Option<&str>,
    gateway_url: Option<&str>,
) -> Result<String, String> {
    let boundary = format!("----pi-bug-{}", new_report_id());
    let mut body: Vec<u8> = Vec::new();
    for file in bug_report_files(bundle) {
        body.extend(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"{0}\"; filename=\"{0}\"\r\nContent-Type: {1}\r\n\r\n",
                file.name, file.content_type
            )
            .into_bytes(),
        );
        body.extend(file.data.as_bytes());
        body.extend(b"\r\n");
    }
    body.extend(format!("--{boundary}--\r\n").into_bytes());

    let base = gateway_url.map_or_else(radius_gateway_url, str::to_string);
    let mut request = pi_ai::http::client()
        .post(format!("{base}/v1/bug-reports"))
        .header(
            "Content-Type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(body);
    if let Some(token) = token {
        request = request.bearer_auth(token);
    }
    let response = request
        .send()
        .await
        .map_err(|err| format!("Bug report upload failed: {err}"))?;
    let status = response.status();
    let json: Option<Value> = response.json().await.ok();
    if status.is_success() {
        if let Some(id) = json
            .as_ref()
            .filter(|j| j.get("ok").and_then(Value::as_bool) == Some(true))
            .and_then(|j| j.pointer("/bug_report/id"))
            .and_then(Value::as_str)
        {
            return Ok(id.to_string());
        }
    }
    let detail = json
        .as_ref()
        .filter(|j| j.get("ok").and_then(Value::as_bool) != Some(true))
        .and_then(|j| {
            j.get("description")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .or_else(|| j.get("error").and_then(Value::as_str))
        })
        .map(str::to_string)
        .unwrap_or_else(|| status.to_string());
    Err(format!("Bug report upload failed: {detail}"))
}

/// Intro shown above the description prompt.
pub const DISCLAIMER: &str = "This report goes to the Pi developers (Earendil) and is not shared publicly. It includes your pi version, operating system, the current model and provider configuration (without API keys), loaded extensions, settings, and provider error diagnostics from this session.";
/// Note shown with the transcript question.
pub const TRANSCRIPT_NOTE: &str = "The transcript contains your messages, model output, tool calls and their results, including file contents and command output read during this session.";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_url_credentials_and_query() {
        assert_eq!(
            redact_url("https://user:pw@example.com/a?api_key=1&x=2"),
            "https://example.com/a?api_key=%3Credacted%3E&x=2"
        );
        assert_eq!(redact_url("not a url"), "not a url");
    }

    #[test]
    fn redacts_sensitive_keys() {
        let v = json!({ "apiKey": "k", "nested": { "authToken": "t", "ok": "v" }, "empty": null });
        let r = redact_json_value(&v);
        assert_eq!(r["apiKey"], REDACTED);
        assert_eq!(r["nested"]["authToken"], REDACTED);
        assert_eq!(r["nested"]["ok"], "v");
    }

    #[test]
    fn zip_has_signatures() {
        let z = zip_archive(&[("a.txt", b"hi")]);
        assert_eq!(&z[..4], &0x0403_4b50u32.to_le_bytes());
        assert_eq!(
            &z[z.len() - 22..z.len() - 18],
            &0x0605_4b50u32.to_le_bytes()
        );
    }
}
