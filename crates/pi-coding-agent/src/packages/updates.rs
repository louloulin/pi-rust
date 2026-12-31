//! Package update checks: port of `checkForAvailableUpdates`,
//! `shouldUpdateNpmSource` and the npm / git probes in
//! `core/package-manager.ts`.
//!
//! An npm source is compared by version (`npm view <spec> version --json`,
//! honoring a range such as `^1.2`); a git source by `HEAD` against the
//! remote branch tip (`git ls-remote`). Every probe has a 10 second timeout
//! and failures read as "no update", so a flaky network never blocks
//! startup.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use super::manager::{parse_source, PackageManager, Scope, Source};
use super::npm_version::{greater_than, max_satisfying, satisfies, NpmRange};

const NETWORK_TIMEOUT: Duration = Duration::from_secs(10);
const UPDATE_CHECK_CONCURRENCY: usize = 4;

/// What kind of package has an update.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateKind {
    /// An `npm:` source.
    Npm,
    /// A git source.
    Git,
}

/// Upstream `PackageUpdate`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageUpdate {
    /// The configured source string.
    pub source: String,
    /// Name shown to the user (`name` or `host/path`).
    pub display_name: String,
    /// npm or git.
    pub kind: UpdateKind,
    /// The settings scope that configures it.
    pub scope: Scope,
}

/// Run a command and capture stdout, killing it after `timeout`.
pub(super) fn capture_with_timeout(
    command: &str,
    args: &[&str],
    cwd: Option<&Path>,
    timeout: Duration,
) -> Result<String, String> {
    let mut cmd = Command::new(command);
    cmd.args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    if let Some(cwd) = cwd {
        cmd.current_dir(cwd);
    }
    let mut child = cmd
        .spawn()
        .map_err(|err| format!("failed to run {command}: {err}"))?;
    let mut stdout = child.stdout.take();
    let reader = std::thread::spawn(move || {
        let mut text = String::new();
        if let Some(stdout) = stdout.as_mut() {
            let _ = stdout.read_to_string(&mut text);
        }
        text
    });

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = reader.join();
                return Err(format!("{command} timed out after {}s", timeout.as_secs()));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(err) => return Err(format!("failed to wait for {command}: {err}")),
        }
    };
    let text = reader.join().unwrap_or_default();
    if !status.success() {
        return Err(format!("{command} {} failed", args.join(" ")));
    }
    Ok(text)
}

/// The `version` field of an installed package's `package.json`.
pub(super) fn installed_npm_version(installed_path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(installed_path.join("package.json")).ok()?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let value: serde_json::Value = serde_json::from_str(text).ok()?;
    value.get("version")?.as_str().map(str::to_string)
}

/// The range an `npm:name@<version>` source asks for, when `version` is one.
pub(super) fn npm_range_of(version: Option<&str>) -> Option<String> {
    let version = version?;
    NpmRange::parse(version).map(|_| version.to_string())
}

impl PackageManager {
    fn run_npm_capture(&self, args: &[&str]) -> Result<String, String> {
        let (command, prefix) = self.npm_command.split_first().ok_or_else(|| {
            "Invalid npmCommand: first array entry must be a non-empty command".to_string()
        })?;
        let mut full: Vec<&str> = prefix.iter().map(String::as_str).collect();
        full.extend_from_slice(args);
        capture_with_timeout(command, &full, Some(&self.cwd), NETWORK_TIMEOUT)
    }

    /// Upstream `getLatestNpmVersion`: the newest version `spec` resolves to,
    /// limited to `range` when the registry answers with a list.
    pub(super) fn latest_npm_version(
        &self,
        spec: &str,
        range: Option<&str>,
    ) -> Result<String, String> {
        let stdout = self.run_npm_capture(&["view", spec, "version", "--json"])?;
        let raw = stdout.trim();
        if raw.is_empty() {
            return Err("Empty response from npm view".into());
        }
        let parsed: serde_json::Value =
            serde_json::from_str(raw).map_err(|err| format!("npm view: {err}"))?;
        match parsed {
            serde_json::Value::String(version) => Ok(version),
            serde_json::Value::Array(items) => {
                let versions: Vec<String> = items
                    .iter()
                    .filter_map(|item| item.as_str().filter(|v| !v.is_empty()).map(str::to_string))
                    .collect();
                max_satisfying(&versions, range)
                    .ok_or_else(|| "Unexpected response from npm view".into())
            }
            _ => Err("Unexpected response from npm view".into()),
        }
    }

    /// Whether the installed npm copy fails the configured range (so it must
    /// be reinstalled) — upstream `installedNpmMatchesConfiguredVersion`.
    pub(super) fn installed_npm_matches_range(
        &self,
        installed_path: &Path,
        range: Option<&str>,
    ) -> bool {
        let Some(installed) = installed_npm_version(installed_path) else {
            return false;
        };
        match range {
            Some(range) => satisfies(&installed, range),
            None => true,
        }
    }

    /// Upstream `shouldUpdateNpmSource`: update when nothing usable is
    /// installed, when the registry has something newer, or (on lookup
    /// failure) as before.
    pub(super) fn should_update_npm_source(
        &self,
        name: &str,
        version: Option<&str>,
        spec: &str,
        scope: Scope,
    ) -> bool {
        let installed_path = self.npm_install_root(scope).join("node_modules").join(name);
        let installed = installed_path
            .exists()
            .then(|| installed_npm_version(&installed_path))
            .flatten();
        let Some(installed) = installed else {
            return true;
        };
        let range = npm_range_of(version);
        let target_spec = if version.is_some() { spec } else { name };
        match self.latest_npm_version(target_spec, range.as_deref()) {
            Ok(target) => greater_than(&target, &installed),
            Err(_) => true,
        }
    }

    fn npm_has_available_update(
        &self,
        name: &str,
        version: Option<&str>,
        spec: &str,
        installed_path: &Path,
    ) -> bool {
        if self.offline {
            return false;
        }
        let Some(installed) = installed_npm_version(installed_path) else {
            return false;
        };
        let range = npm_range_of(version);
        let target_spec = if version.is_some() { spec } else { name };
        self.latest_npm_version(target_spec, range.as_deref())
            .map(|target| greater_than(&target, &installed))
            .unwrap_or(false)
    }

    fn git_upstream_ref(installed_path: &Path) -> Option<String> {
        let upstream = capture_with_timeout(
            "git",
            &["rev-parse", "--abbrev-ref", "@{upstream}"],
            Some(installed_path),
            NETWORK_TIMEOUT,
        )
        .ok()?;
        let branch = upstream.trim().strip_prefix("origin/")?;
        (!branch.is_empty()).then(|| format!("refs/heads/{branch}"))
    }

    fn remote_git_head(installed_path: &Path) -> Result<String, String> {
        let first_sha = |text: &str, suffix: Option<&str>| -> Option<String> {
            text.lines().find_map(|line| {
                let (sha, rest) = line.split_once(char::is_whitespace)?;
                let ok_sha = sha.len() == 40 && sha.chars().all(|c| c.is_ascii_hexdigit());
                let ok_ref = suffix.is_none_or(|suffix| rest.trim() == suffix);
                (ok_sha && ok_ref).then(|| sha.to_string())
            })
        };
        if let Some(upstream) = Self::git_upstream_ref(installed_path) {
            let output = capture_with_timeout(
                "git",
                &["ls-remote", "origin", upstream.as_str()],
                Some(installed_path),
                NETWORK_TIMEOUT,
            )?;
            if let Some(sha) = first_sha(&output, None) {
                return Ok(sha);
            }
        }
        let output = capture_with_timeout(
            "git",
            &["ls-remote", "origin", "HEAD"],
            Some(installed_path),
            NETWORK_TIMEOUT,
        )?;
        first_sha(&output, Some("HEAD"))
            .ok_or_else(|| "Failed to determine remote HEAD".to_string())
    }

    fn git_has_available_update(&self, installed_path: &Path) -> bool {
        if self.offline {
            return false;
        }
        let local = capture_with_timeout(
            "git",
            &["rev-parse", "HEAD"],
            Some(installed_path),
            NETWORK_TIMEOUT,
        );
        match (local, Self::remote_git_head(installed_path)) {
            (Ok(local), Ok(remote)) => local.trim() != remote.trim(),
            _ => false,
        }
    }

    /// Upstream `checkForAvailableUpdates`: configured, non-pinned npm / git
    /// packages whose installed copy is behind. Checks run four at a time.
    pub fn check_for_available_updates(&self) -> Vec<PackageUpdate> {
        if self.offline {
            return Vec::new();
        }
        let entries = self.dedupe_packages(self.configured_package_entries());

        let check = |entry: &super::resolver::PackageSourceEntry| -> Option<PackageUpdate> {
            match parse_source(&entry.source) {
                Source::Local { .. } => None,
                Source::Npm {
                    spec,
                    name,
                    version,
                    pinned,
                } => {
                    if pinned {
                        return None;
                    }
                    let installed = self
                        .npm_install_root(entry.scope)
                        .join("node_modules")
                        .join(&name);
                    if !installed.exists() {
                        return None;
                    }
                    self.npm_has_available_update(&name, version.as_deref(), &spec, &installed)
                        .then(|| PackageUpdate {
                            source: entry.source.clone(),
                            display_name: name,
                            kind: UpdateKind::Npm,
                            scope: entry.scope,
                        })
                }
                Source::Git {
                    host,
                    path,
                    reference,
                    ..
                } => {
                    // A pinned ref is a configured checkout target, not an
                    // update candidate.
                    if reference.is_some() {
                        return None;
                    }
                    let installed: PathBuf = self
                        .git_install_path(&host, &path, None, entry.scope)
                        .ok()?;
                    if !installed.exists() {
                        return None;
                    }
                    self.git_has_available_update(&installed)
                        .then(|| PackageUpdate {
                            source: entry.source.clone(),
                            display_name: format!("{host}/{path}"),
                            kind: UpdateKind::Git,
                            scope: entry.scope,
                        })
                }
            }
        };

        let mut updates = Vec::new();
        for chunk in entries.chunks(UPDATE_CHECK_CONCURRENCY) {
            let results: Vec<Option<PackageUpdate>> = std::thread::scope(|scope| {
                let handles: Vec<_> = chunk
                    .iter()
                    .map(|entry| scope.spawn(|| check(entry)))
                    .collect();
                handles
                    .into_iter()
                    .map(|handle| handle.join().ok().flatten())
                    .collect()
            });
            updates.extend(results.into_iter().flatten());
        }
        updates
    }
}
