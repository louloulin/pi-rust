//! `/share` — publish the session through Radius, falling back to a secret
//! GitHub gist.
//!
//! Upstream `shareSession` (`modes/interactive/session-share.ts`): export the
//! current branch as JSONL (plus a trailing `pi.share` entry with the system
//! prompt and tool schemas for the viewer). Unless `sessionShareDestination`
//! is `"gist"`, upload it to the Radius gateway (`POST /v1/artifacts`) when a
//! Radius credential exists. `"radius"` without a credential is an error;
//! `auto` (the default) falls through to the gist path: export HTML, check
//! `gh auth status`, run `gh gist create --public=false <file>`, and print the
//! viewer URL (`PI_SHARE_VIEWER_URL` or `https://pi.dev/session/`, plus
//! `#<gist id>`) together with the gist URL.
//!
//! A Radius upload that was attempted never falls back: its failure is
//! reported as is. Deviation: the gateway honors `PI_RADIUS_GATEWAY` (upstream
//! always uses the default gateway here), so the upload goes where the Radius
//! provider's credential is valid and can be pointed at a mock gateway.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{json, Value};

use crate::commands::bug::radius_gateway_url;
use crate::export::{generate_jsonl, SessionData};

/// Upstream `DEFAULT_SHARE_VIEWER_URL` (`config.ts:592`).
pub const DEFAULT_SHARE_VIEWER_URL: &str = "https://pi.dev/session/";

/// Upstream `getShareViewerUrl`.
pub fn share_viewer_url(gist_id: &str) -> String {
    let base = std::env::var("PI_SHARE_VIEWER_URL")
        .ok()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| DEFAULT_SHARE_VIEWER_URL.to_string());
    format!("{base}#{gist_id}")
}

/// A created gist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedGist {
    /// Viewer URL (`…#<id>`).
    pub share_url: String,
    /// The gist itself.
    pub gist_url: String,
}

/// `sessionShareDestination` (upstream `getSessionShareDestination`: anything
/// but `gist` / `radius` is the default, `auto`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ShareDestination {
    /// Radius when a credential exists, otherwise a gist.
    #[default]
    Auto,
    /// Always a gist.
    Gist,
    /// Radius only.
    Radius,
}

impl ShareDestination {
    /// Parse the setting value.
    pub fn parse(value: Option<&str>) -> Self {
        match value {
            Some("gist") => Self::Gist,
            Some("radius") => Self::Radius,
            _ => Self::Auto,
        }
    }
}

/// Where a session was shared.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShareOutcome {
    /// Radius artifact (`canonical_url`).
    Radius(String),
    /// Secret gist.
    Gist(SharedGist),
}

/// The trailing `pi.share` entry (upstream `createShareTrailingEntries`):
/// system prompt and tool schemas for the session viewer.
pub fn share_trailing_entry(system_prompt: &str, tools: &[pi_protocol::ToolDefinition]) -> Value {
    json!({
        "type": "custom",
        "customType": "pi.share",
        "id": uuid::Uuid::new_v4().simple().to_string()[..8].to_string(),
        "parentId": Value::Null,
        "timestamp": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        "data": {
            "systemPrompt": system_prompt,
            "tools": tools.iter().map(|tool| json!({
                "name": tool.name,
                "description": tool.description,
                "parameters": tool.parameters,
            })).collect::<Vec<_>>(),
        },
    })
}

/// Export the branch for Radius (upstream `exportSessionForShare`): the
/// session JSONL with the trailing `pi.share` entry chained after the last
/// entry (the exporter rewrites `parentId` into a linear chain).
pub fn generate_share_jsonl(
    data: &SessionData,
    system_prompt: &str,
    tools: &[pi_protocol::ToolDefinition],
) -> String {
    let mut data = data.clone();
    data.entries
        .push(share_trailing_entry(system_prompt, tools));
    generate_jsonl(&data)
}

/// `POST <gateway>/v1/artifacts?visibility=organization&title=Pi+session`.
pub fn radius_artifacts_url(gateway: &str) -> String {
    format!(
        "{}/v1/artifacts?visibility=organization&title=Pi+session",
        gateway.trim_end_matches('/')
    )
}

/// Upload the session JSONL to Radius and return the artifact's canonical
/// URL (upstream `tryShareViaRadius`).
pub async fn upload_radius_artifact(
    body: Vec<u8>,
    token: &str,
    gateway: &str,
) -> Result<String, String> {
    let fail = |detail: String| format!("Failed to upload Radius artifact: {detail}");
    let response = pi_ai::http::client()
        .post(radius_artifacts_url(gateway))
        .bearer_auth(token)
        .header("Content-Type", "application/x-ndjson")
        .body(body)
        .send()
        .await
        .map_err(|err| fail(err.to_string()))?;
    let status = response.status();
    let json: Option<Value> = response.json().await.ok();
    let url = json
        .as_ref()
        .and_then(|j| j.pointer("/artifact/canonical_url"))
        .and_then(Value::as_str);
    match url {
        Some(url) if status.is_success() => Ok(url.to_string()),
        _ => Err(fail(
            json.as_ref()
                .and_then(|j| j.get("error"))
                .and_then(Value::as_str)
                .filter(|e| !e.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| status.to_string()),
        )),
    }
}

/// Upstream `shareSession`: Radius first unless the destination is `gist`,
/// then the gist. `export_html` runs only on the gist path (it is the
/// expensive half, and Radius takes the JSONL). `radius_token` is the Radius
/// credential, when one exists.
pub async fn share_session<F>(
    destination: ShareDestination,
    jsonl: Vec<u8>,
    radius_token: Option<String>,
    gateway: Option<&str>,
    export_html: F,
) -> Result<ShareOutcome, String>
where
    F: FnOnce() -> Result<PathBuf, String> + Send + 'static,
{
    if destination != ShareDestination::Gist {
        match radius_token {
            Some(token) => {
                let gateway = gateway.map_or_else(radius_gateway_url, str::to_string);
                return upload_radius_artifact(jsonl, &token, &gateway)
                    .await
                    .map(ShareOutcome::Radius);
            }
            None if destination == ShareDestination::Radius => {
                return Err(
                    "Radius authentication is not configured. Run '/login radius' first."
                        .to_string(),
                );
            }
            None => {}
        }
    }
    // `gh` talks to the network and blocks: keep it off the async workers.
    tokio::task::spawn_blocking(move || {
        check_gh()?;
        let html = export_html()?;
        share_via_gist_unchecked(&html)
    })
    .await
    .map_err(|err| format!("Failed to create gist: {err}"))?
    .map(ShareOutcome::Gist)
}

fn check_gh() -> Result<(), String> {
    match Command::new("gh").args(["auth", "status"]).output() {
        Ok(output) if output.status.success() => Ok(()),
        Ok(_) => Err("GitHub CLI is not logged in. Run 'gh auth login' first.".to_string()),
        Err(_) => Err(
            "GitHub CLI (gh) is not installed. Install it from https://cli.github.com/".to_string(),
        ),
    }
}

/// Check `gh`, then create a secret gist from `html_file`. Blocking: run it
/// off the frame loop.
pub fn share_via_gist(html_file: &Path) -> Result<SharedGist, String> {
    check_gh()?;
    share_via_gist_unchecked(html_file)
}

fn share_via_gist_unchecked(html_file: &Path) -> Result<SharedGist, String> {
    let output = Command::new("gh")
        .args(["gist", "create", "--public=false"])
        .arg(html_file)
        .output()
        .map_err(|err| format!("Failed to create gist: {err}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(format!(
            "Failed to create gist: {}",
            if stderr.is_empty() {
                "Unknown error"
            } else {
                stderr.as_str()
            }
        ));
    }
    parse_gist_output(&String::from_utf8_lossy(&output.stdout))
}

/// Turn `gh gist create`'s stdout (the gist URL) into the share result.
pub fn parse_gist_output(stdout: &str) -> Result<SharedGist, String> {
    let gist_url = stdout.trim().to_string();
    let gist_id = gist_url.rsplit('/').next().unwrap_or_default();
    if gist_id.is_empty() {
        return Err("Failed to parse gist ID from gh output".to_string());
    }
    Ok(SharedGist {
        share_url: share_viewer_url(gist_id),
        gist_url: gist_url.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_gist_url_into_a_viewer_url() {
        let shared = parse_gist_output("https://gist.github.com/u/abc123\n").expect("ok");
        assert_eq!(shared.gist_url, "https://gist.github.com/u/abc123");
        assert!(shared.share_url.ends_with("#abc123"));
        assert!(parse_gist_output("  ").is_err());
    }

    #[test]
    fn destination_parses_like_upstream() {
        assert_eq!(
            ShareDestination::parse(Some("gist")),
            ShareDestination::Gist
        );
        assert_eq!(
            ShareDestination::parse(Some("radius")),
            ShareDestination::Radius
        );
        assert_eq!(
            ShareDestination::parse(Some("auto")),
            ShareDestination::Auto
        );
        assert_eq!(ShareDestination::parse(Some("x")), ShareDestination::Auto);
        assert_eq!(ShareDestination::parse(None), ShareDestination::Auto);
    }

    #[test]
    fn artifacts_url_carries_visibility_and_title() {
        assert_eq!(
            radius_artifacts_url("https://radius.pi.dev/"),
            "https://radius.pi.dev/v1/artifacts?visibility=organization&title=Pi+session"
        );
    }

    #[test]
    fn share_jsonl_ends_with_the_pi_share_entry() {
        let data = crate::export::session_file::fixture_session_data();
        let jsonl = generate_share_jsonl(&data, "be helpful", &[]);
        let last: Value = serde_json::from_str(jsonl.lines().last().unwrap()).unwrap();
        assert_eq!(last["customType"], "pi.share");
        assert_eq!(last["data"]["systemPrompt"], "be helpful");
        let before: Value =
            serde_json::from_str(jsonl.lines().nth(jsonl.lines().count() - 2).unwrap()).unwrap();
        assert_eq!(last["parentId"], before["id"]);
    }

    /// One-shot HTTP server answering `response` to the first request; returns
    /// its base URL and the raw request it received.
    async fn mock_gateway(response: &'static str) -> (String, tokio::task::JoinHandle<String>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let handle = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buffer = Vec::new();
            let mut chunk = [0u8; 4096];
            loop {
                let read = socket.read(&mut chunk).await.unwrap();
                buffer.extend_from_slice(&chunk[..read]);
                let text = String::from_utf8_lossy(&buffer);
                if let Some(head_end) = text.find("\r\n\r\n") {
                    let length = text[..head_end]
                        .lines()
                        .find_map(|l| {
                            l.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .map(|v| v.trim().parse::<usize>().unwrap())
                        })
                        .unwrap_or(0);
                    if buffer.len() >= head_end + 4 + length || read == 0 {
                        break;
                    }
                }
                if read == 0 {
                    break;
                }
            }
            socket.write_all(response.as_bytes()).await.unwrap();
            let _ = socket.shutdown().await;
            String::from_utf8_lossy(&buffer).into_owned()
        });
        (url, handle)
    }

    #[tokio::test]
    async fn uploads_to_radius_and_returns_the_canonical_url() {
        let (gateway, request) = mock_gateway(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 54\r\nConnection: close\r\n\r\n{\"artifact\":{\"canonical_url\":\"https://r.example/a/1\"}}",
        )
        .await;
        let outcome = share_session(
            ShareDestination::Auto,
            b"{}\n".to_vec(),
            Some("tok".to_string()),
            Some(&gateway),
            || Err("html must not be exported".to_string()),
        )
        .await
        .expect("shared");
        assert_eq!(
            outcome,
            ShareOutcome::Radius("https://r.example/a/1".to_string())
        );
        let request = request.await.unwrap();
        assert!(
            request.starts_with("POST /v1/artifacts?visibility=organization&title=Pi+session "),
            "{request}"
        );
        assert!(
            request
                .to_ascii_lowercase()
                .contains("authorization: bearer tok"),
            "{request}"
        );
        assert!(
            request
                .to_ascii_lowercase()
                .contains("content-type: application/x-ndjson"),
            "{request}"
        );
    }

    #[tokio::test]
    async fn radius_failure_is_reported_without_a_gist_fallback() {
        let (gateway, _request) = mock_gateway(
            "HTTP/1.1 403 Forbidden\r\nContent-Type: application/json\r\nContent-Length: 18\r\nConnection: close\r\n\r\n{\"error\":\"denied\"}",
        )
        .await;
        let error = share_session(
            ShareDestination::Auto,
            Vec::new(),
            Some("tok".to_string()),
            Some(&gateway),
            || Err("html must not be exported".to_string()),
        )
        .await
        .unwrap_err();
        assert_eq!(error, "Failed to upload Radius artifact: denied");
    }

    #[tokio::test]
    async fn radius_destination_without_credential_is_an_error() {
        let error = share_session(ShareDestination::Radius, Vec::new(), None, None, || {
            Err("unused".to_string())
        })
        .await
        .unwrap_err();
        assert_eq!(
            error,
            "Radius authentication is not configured. Run '/login radius' first."
        );
    }
}
