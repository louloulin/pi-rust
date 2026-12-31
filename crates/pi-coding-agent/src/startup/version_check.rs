//! The background "new version available" check — upstream
//! `utils/version-check.ts` (`checkForNewPiVersion`) and
//! `showNewVersionNotification`.
//!
//! Upstream asks `https://pi.dev/api/latest-version` for the npm package's
//! latest release. This Rust build has no published release feed of its
//! own, so the endpoint is configuration: `PI_VERSION_CHECK_URL` names a
//! URL answering upstream's JSON shape (`{ "version", "packageName"?,
//! "note"? }`). Unset means no request is ever made. `PI_OFFLINE` /
//! `PI_SKIP_VERSION_CHECK` (also set by `--offline`) disable the check even
//! when the URL is set.
//!
//! The check runs on its own task; the frame loop polls
//! [`VersionCheck::take_ready`] and shows the notice when the answer lands,
//! so a slow endpoint never delays startup.

use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use serde_json::Value;

use crate::process_env::{is_truthy_env_flag, ENV_OFFLINE, ENV_SKIP_VERSION_CHECK};

/// The endpoint answering upstream's latest-version JSON. No default.
pub const ENV_VERSION_CHECK_URL: &str = "PI_VERSION_CHECK_URL";

/// Upstream `DEFAULT_VERSION_CHECK_TIMEOUT_MS`.
const TIMEOUT: Duration = Duration::from_secs(10);

/// Where the notice points for release notes.
pub const CHANGELOG_URL: &str = "https://github.com/badlogic/pi-mono/releases";

/// Upstream `LatestPiRelease`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LatestRelease {
    /// The latest version.
    pub version: String,
    /// The package that ships it, when the endpoint says.
    pub package_name: Option<String>,
    /// A short note shown under the notice.
    pub note: Option<String>,
}

/// Parse `major.minor.patch` (pre-release / build suffixes ignored).
fn parse_semver(version: &str) -> Option<(u64, u64, u64)> {
    let core = version.trim().trim_start_matches('v');
    let core = core.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let parsed = (
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
    );
    parts.next().is_none().then_some(parsed)
}

/// Upstream `isNewerPackageVersion`: a semver comparison when both parse,
/// otherwise "different means newer".
pub fn is_newer_version(candidate: &str, current: &str) -> bool {
    match (parse_semver(candidate), parse_semver(current)) {
        (Some(candidate), Some(current)) => candidate > current,
        _ => candidate.trim() != current.trim(),
    }
}

/// Read upstream's response shape.
pub fn parse_release(body: &Value) -> Option<LatestRelease> {
    let text = |key: &str| {
        body.get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    };
    Some(LatestRelease {
        version: text("version")?,
        package_name: text("packageName"),
        note: text("note"),
    })
}

/// The configured endpoint, or `None` when the check is disabled.
pub fn check_url() -> Option<String> {
    let flag = |name: &str| is_truthy_env_flag(std::env::var(name).ok().as_deref());
    if flag(ENV_OFFLINE) || flag(ENV_SKIP_VERSION_CHECK) {
        return None;
    }
    std::env::var(ENV_VERSION_CHECK_URL)
        .ok()
        .map(|url| url.trim().to_string())
        .filter(|url| !url.is_empty())
}

/// Upstream `checkForNewPiVersion`: the latest release when it is newer
/// than `current`. Every failure is "no update".
pub async fn check_for_new_version(url: &str, current: &str) -> Option<LatestRelease> {
    let response = pi_ai::http::client()
        .get(url)
        .header("User-Agent", format!("pi/{current}"))
        .header("accept", "application/json")
        .timeout(TIMEOUT)
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let body: Value = serde_json::from_str(&response.text().await.ok()?).ok()?;
    parse_release(&body).filter(|release| is_newer_version(&release.version, current))
}

/// A check running in the background.
#[derive(Debug, Default)]
pub struct VersionCheck {
    slot: Option<Arc<Mutex<Option<LatestRelease>>>>,
}

impl VersionCheck {
    /// Start the check on the current runtime. Does nothing (and makes no
    /// request) when [`check_url`] is `None`.
    pub fn spawn() -> Self {
        let Some(url) = check_url() else {
            return Self::default();
        };
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return Self::default();
        };
        let slot = Arc::new(Mutex::new(None));
        let writer = slot.clone();
        handle.spawn(async move {
            if let Some(release) = check_for_new_version(&url, env!("CARGO_PKG_VERSION")).await {
                *writer.lock() = Some(release);
            }
        });
        Self { slot: Some(slot) }
    }

    /// The release, once, when the check found a newer one.
    pub fn take_ready(&mut self) -> Option<LatestRelease> {
        let release = self.slot.as_ref()?.lock().take();
        if release.is_some() {
            self.slot = None;
        }
        release
    }
}

/// Push upstream's "Update Available" notice for `release`.
pub fn push_notice(app: &mut pi_tui::app::App, release: &LatestRelease) {
    app.messages_mut().push_update_notice(
        &release.version,
        release.note.as_deref(),
        CHANGELOG_URL,
        "pi",
        80,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_compare_as_semver_with_a_string_fallback() {
        assert!(is_newer_version("0.2.0", "0.1.9"));
        assert!(!is_newer_version("0.1.0", "0.1.0"));
        assert!(!is_newer_version("0.0.9", "0.1.0"));
        assert!(is_newer_version("nightly", "0.1.0"));
    }

    #[test]
    fn the_response_needs_a_version() {
        let release =
            parse_release(&serde_json::json!({"version": " 1.2.3 ", "note": ""})).unwrap();
        assert_eq!(release.version, "1.2.3");
        assert_eq!(release.note, None);
        assert!(parse_release(&serde_json::json!({"note": "x"})).is_none());
    }
}
