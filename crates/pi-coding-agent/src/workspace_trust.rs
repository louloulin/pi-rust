//! Workspace trust: what the workspace declares that can execute code.
//!
//! [`crate::trust`] decides *whether a path was trusted*. That is necessary
//! and not sufficient, because a trusted path is not a fixed thing: a
//! repository checked out yesterday and the repository on disk today share a
//! path and may share nothing else. `.pi/settings.json` can select npm
//! packages (whose lifecycle scripts run as the user during install),
//! `.pi/extensions/**` is JavaScript that calls `pi.exec` at session startup,
//! and seven project-local MCP configs are read by other tools in the same
//! directory. All of it is authored by whoever wrote the repository, not by
//! the model.
//!
//! So the decision here is keyed to a **content digest** of those surfaces as
//! well as to the path. Change any of them and the saved decision stops
//! matching, which re-opens the question rather than silently carrying an old
//! answer forward.
//!
//! # Precedence
//!
//! [`establish`] walks these in order, and the order is the security
//! property — several of these are ways to *widen* authority, so the narrowest
//! durable one is asked first:
//!
//! 1. [`TrustSource::NoSurface`] — nothing to trust, trusted. Checking this
//!    first is what makes an ordinary directory free.
//! 2. [`TrustSource::EnvOverride`] — `PI_WORKSPACE_TRUST`, for automation.
//!    Not persisted: an env var is a per-run decision, and persisting it
//!    would let a CI job silently authorize a developer's machine.
//! 3. [`TrustSource::CliFlag`] — `--approve` / `--no-approve`. `--approve`
//!    persists, because the user named the directory on the command line.
//! 4. [`TrustSource::TrustAllConfig`] — `defaultProjectTrust: "always"` (or
//!    the deprecated `trustAllWorkspaces: true`) in the **global** settings
//!    only. A project settings file that could grant itself trust
//!    would not be a gate, so this key is deliberately not read from
//!    `<cwd>/.pi/settings.json`.
//! 5. [`TrustSource::Store`] — a saved decision whose digest still matches.
//! 6. [`TrustSource::Prompt`] — interactive first use; the answer is
//!    persisted *with* the digest, so the next launch is silent and any
//!    later edit re-prompts.
//! 7. [`TrustSource::NonInteractive`] — no answer available. Fails closed.
//!
//! # What this deliberately does not do
//!
//! A saved decision applies to the directory it was made for, not to its
//! subtree. That is a change from [`crate::trust`]'s ancestor walk, and it is
//! the price of the digest: an ancestor's answer records a digest of the
//! *ancestor's* surface, and a subproject's `.pi/extensions/` is not in it.
//! Honouring the ancestor would re-introduce exactly the hole the digest
//! closes — code the user never saw, running because a parent directory
//! happened to be trusted. A subdirectory with no surface of its own is
//! still trusted, via [`TrustSource::NoSurface`], so the ordinary monorepo
//! case costs nothing.
//!
//! Reading is bounded ([`MAX_SURFACE_CONFIG_BYTES`] /
//! [`MAX_SURFACE_EXTENSION_BYTES`]): the scan runs before the extension host
//! exists, so an unbounded read of a hostile file is a denial of service on
//! startup that a trust prompt cannot get in front of.

use std::io::Read as _;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::paths::{absolute, canonicalize, CONFIG_DIR_NAME};
use crate::trust::{ProjectTrustStore, TrustError};

/// Environment override for automation: `trusted` (or `1`) forces trust for
/// this run, `untrusted` (or `0`) forces the untrusted path.
pub const TRUST_ENV_VAR: &str = "PI_WORKSPACE_TRUST";

/// Cap on a project settings file or a project-local MCP config.
pub const MAX_SURFACE_CONFIG_BYTES: usize = 1024 * 1024;

/// Cap on one file under `.pi/extensions/`.
pub const MAX_SURFACE_EXTENSION_BYTES: usize = 16 * 1024 * 1024;

/// Project-local MCP configuration, in scan order.
///
/// These are read by *other* tools that operate on the project, and a
/// repository that ships one is shipping executable configuration whether or
/// not pi itself ever opens it. Explicit CLI paths and the global MCP file
/// are operator inputs and are not project surfaces.
///
/// pi-rust opens none of these seven today, so the scan is deliberately a
/// superset of what this binary loads. That is the cheap direction: the
/// cost of a listed-but-unread path is a prompt the user can dismiss, while
/// the cost of an unlisted path is code from a repository that was never
/// approved. It also means
/// `crate::trust::has_trust_requiring_project_resources` is *narrower* than
/// the surface — do not use it as the gate for an untrusted notice or a
/// repository holding only `.cursor/mcp.json` goes quietly untrusted.
pub const PROJECT_MCP_CONFIGS: [&str; 7] = [
    ".agents/mcp.json",
    ".claude/mcp.json",
    ".codex/config.toml",
    ".cursor/mcp.json",
    ".gemini/settings.json",
    ".pi/mcp.json",
    ".windsurf/mcp.json",
];

/// Domain separator. A digest of trust-surface content is only meaningful
/// next to the thing that produced it, so the domain travels with it — the
/// same way, and for the same reason, a hash of a password travels with a
/// user id.
const SURFACE_DIGEST_DOMAIN: &[u8] = b"pi:workspace-trust-surface:v1";

/// What the workspace declares that could execute local code.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceTrustSurface {
    /// Canonical workspace path, escaped for display.
    pub workspace_display: String,
    /// Whether `.pi/settings.json` exists.
    pub has_project_settings: bool,
    /// `packages` entries declared in `.pi/settings.json`.
    pub package_count: usize,
    /// Files under `.pi/extensions/`, relative to the workspace root, sorted.
    pub extension_entries: Vec<String>,
    /// Project-local MCP configuration, relative to the workspace root.
    pub mcp_config_entries: Vec<String>,
    /// Hex sha256 over the surface.
    pub digest: String,
}

impl WorkspaceTrustSurface {
    /// Scan `cwd` for project-controlled executable surfaces.
    ///
    /// `Ok(None)` means the workspace declares nothing that needs a
    /// decision. That is deliberately *not* an error case: an empty
    /// repository must not raise a trust prompt.
    pub fn scan(cwd: &Path) -> Result<Option<Self>, TrustError> {
        let project_dir = cwd.join(CONFIG_DIR_NAME);
        let settings_path = project_dir.join("settings.json");
        let extensions_dir = project_dir.join("extensions");

        let settings_bytes = read_bounded_regular_file(&settings_path, MAX_SURFACE_CONFIG_BYTES)?;

        let mut extension_files = Vec::new();
        collect_files_recursive(&extensions_dir, &extensions_dir, &mut extension_files)?;
        extension_files.sort_by(|a, b| a.relative.cmp(&b.relative));

        let mut mcp_config_files = Vec::new();
        for relative in PROJECT_MCP_CONFIGS {
            let absolute_path = cwd.join(relative);
            if let Some(bytes) =
                read_bounded_regular_file(&absolute_path, MAX_SURFACE_CONFIG_BYTES)?
            {
                mcp_config_files.push((PathBuf::from(relative), bytes));
            }
        }

        if settings_bytes.is_none() && extension_files.is_empty() && mcp_config_files.is_empty() {
            return Ok(None);
        }

        let package_count = settings_bytes
            .as_deref()
            .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(bytes).ok())
            .and_then(|value| {
                value
                    .get("packages")
                    .and_then(|packages| packages.as_array().map(Vec::len))
            })
            .unwrap_or(0);

        // Versioned, domain-separated, length-prefixed records over raw path
        // bytes: without the explicit lengths, a surface whose names contain
        // control characters could be arranged to hash the same as a
        // different surface.
        let mut hasher = Sha256::new();
        hasher.update(SURFACE_DIGEST_DOMAIN);
        if let Some(bytes) = &settings_bytes {
            hash_surface_record(
                &mut hasher,
                b"settings",
                Path::new(".pi/settings.json"),
                bytes,
            );
        }
        let mut extension_entries = Vec::with_capacity(extension_files.len());
        for found in &extension_files {
            let bytes = read_bounded_regular_file(&found.absolute, MAX_SURFACE_EXTENSION_BYTES)?
                .ok_or_else(|| TrustError::Scan {
                    path: found.absolute.clone(),
                    message: "disappeared while scanning the trust surface".to_string(),
                })?;
            let relative = Path::new(".pi").join("extensions").join(&found.relative);
            hash_surface_record(&mut hasher, b"extension", &relative, &bytes);
            extension_entries.push(escaped_path(&relative));
        }
        let mut mcp_config_entries = Vec::with_capacity(mcp_config_files.len());
        for (relative, bytes) in mcp_config_files {
            hash_surface_record(&mut hasher, b"mcp", &relative, &bytes);
            mcp_config_entries.push(escaped_path(&relative));
        }

        Ok(Some(Self {
            workspace_display: escaped_path(&canonicalize(&absolute(cwd))),
            has_project_settings: settings_bytes.is_some(),
            package_count,
            extension_entries,
            mcp_config_entries,
            digest: hex_encode(&hasher.finalize()),
        }))
    }

    /// A one-line summary for the trust prompt.
    pub fn summary(&self) -> String {
        let mut parts = Vec::new();
        if self.has_project_settings {
            parts.push(format!(
                ".pi/settings.json ({} package{})",
                self.package_count,
                if self.package_count == 1 { "" } else { "s" }
            ));
        }
        if !self.extension_entries.is_empty() {
            parts.push(format!(
                ".pi/extensions/ ({} files)",
                self.extension_entries.len()
            ));
        }
        if !self.mcp_config_entries.is_empty() {
            parts.push(format!(
                "project MCP config ({} files)",
                self.mcp_config_entries.len()
            ));
        }
        parts.join(", ")
    }
}

/// How the effective trust decision was reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrustSource {
    /// The workspace declares nothing that could execute code.
    NoSurface,
    /// `--approve` (persisted) or `--no-approve` (not persisted).
    CliFlag,
    /// `trustAllWorkspaces` in the global settings. Not persisted.
    TrustAllConfig,
    /// [`TRUST_ENV_VAR`]. Not persisted.
    EnvOverride,
    /// A saved decision whose digest still matches.
    Store,
    /// The interactive first-use prompt. Persisted with the digest.
    Prompt,
    /// No answer available and no way to ask. Fails closed.
    NonInteractive,
}

impl TrustSource {
    /// Whether this source persists its answer.
    ///
    /// Not a decision — a fact about the store, for callers that warn about
    /// a one-shot override. Persistence is per-source rather than inferred,
    /// because three of the seven widen trust and two of those must not
    /// survive the process.
    pub fn persists(self) -> bool {
        matches!(self, Self::CliFlag | Self::Store | Self::Prompt)
    }
}

/// The effective trust state for this launch.
#[derive(Debug, Clone)]
pub struct WorkspaceTrustState {
    /// Whether project-controlled resources may be loaded this run.
    pub trusted: bool,
    /// How the decision was reached.
    pub source: TrustSource,
    /// The scanned surface, absent when the workspace declares nothing.
    pub surface: Option<WorkspaceTrustSurface>,
    /// Why the scan failed, when it did. `trusted` is `false` in that case,
    /// and it is a *different* false from "no decision" — one means the
    /// surface exists and the user has not answered, the other means the
    /// surface could not be read at all. Collapsing them would report a
    /// filesystem error as a decision the user made.
    pub scan_error: Option<String>,
}

impl WorkspaceTrustState {
    /// A state whose surface could not be scanned.
    pub fn with_scan_error(mut self, error: String) -> Self {
        self.scan_error = Some(error);
        self
    }
}

/// Inputs to [`establish`] that the caller resolves from CLI, global config
/// and environment.
#[derive(Debug, Clone, Default)]
pub struct TrustInputs {
    /// `--approve` / `--no-approve`. `Some(false)` is an explicit refusal and
    /// is deliberately *not* persisted: `--no-approve` on one run should not
    /// become a standing decision.
    pub cli_trust: Option<bool>,
    /// `trustAllWorkspaces` from the **global** settings file only.
    pub trust_all_workspaces: bool,
    /// [`TRUST_ENV_VAR`], if set.
    pub env_override: Option<String>,
    /// Whether a first-use prompt may be shown.
    pub interactive: bool,
}

/// Decide whether the workspace at `cwd` is trusted, asking `prompt` when
/// that is both permitted and necessary. `prompt` returns `Ok(true)` to trust.
///
/// The scan and the store lookup happen here, so the caller can only get a
/// digest-bound answer — there is no way to reach the store and read a
/// decision without the content check that validates it.
pub fn establish(
    cwd: &Path,
    store: &ProjectTrustStore,
    inputs: &TrustInputs,
    prompt: impl FnOnce(&WorkspaceTrustSurface) -> Result<bool, TrustError>,
) -> Result<WorkspaceTrustState, TrustError> {
    let Some(surface) = WorkspaceTrustSurface::scan(cwd)? else {
        return Ok(WorkspaceTrustState {
            trusted: true,
            source: TrustSource::NoSurface,
            surface: None,
            scan_error: None,
        });
    };

    if let Some(value) = inputs.env_override.as_deref() {
        let trusted = match value.trim().to_ascii_lowercase().as_str() {
            "1" | "true" | "trusted" => true,
            "0" | "false" | "untrusted" => false,
            other => {
                return Err(TrustError::Scan {
                    path: PathBuf::from(TRUST_ENV_VAR),
                    message: format!("{other:?} is not a decision: expected trusted or untrusted"),
                });
            }
        };
        return Ok(WorkspaceTrustState {
            trusted,
            source: TrustSource::EnvOverride,
            surface: Some(surface),
            scan_error: None,
        });
    }

    if let Some(decision) = inputs.cli_trust {
        if decision {
            store.set_digested(cwd, true, &surface.digest)?;
        }
        return Ok(WorkspaceTrustState {
            trusted: decision,
            source: TrustSource::CliFlag,
            surface: Some(surface),
            scan_error: None,
        });
    }

    if inputs.trust_all_workspaces {
        return Ok(WorkspaceTrustState {
            trusted: true,
            source: TrustSource::TrustAllConfig,
            surface: Some(surface),
            scan_error: None,
        });
    }

    if let Some(decision) = stored_decision(store, cwd, &surface)? {
        return Ok(WorkspaceTrustState {
            trusted: decision,
            source: TrustSource::Store,
            surface: Some(surface),
            scan_error: None,
        });
    }

    if inputs.interactive {
        let granted = prompt(&surface)?;
        store.set_digested(cwd, granted, &surface.digest)?;
        return Ok(WorkspaceTrustState {
            trusted: granted,
            source: TrustSource::Prompt,
            surface: Some(surface),
            scan_error: None,
        });
    }

    Ok(WorkspaceTrustState {
        trusted: false,
        source: TrustSource::NonInteractive,
        surface: Some(surface),
        scan_error: None,
    })
}

/// The saved decision for exactly `cwd`, if one matches `surface`.
///
/// Exactly, and not the ancestor chain: see the module docs. A record whose
/// digest is absent — the pre-digest `true` / `false` shape — is not a miss
/// to be worked around, it is the absence of the evidence this needs, so it
/// reads as no decision and the caller re-asks.
fn stored_decision(
    store: &ProjectTrustStore,
    cwd: &Path,
    surface: &WorkspaceTrustSurface,
) -> Result<Option<bool>, TrustError> {
    let Some(entry) = store.get_own_entry(cwd)? else {
        return Ok(None);
    };
    Ok(entry
        .digest
        .as_deref()
        .filter(|digest| *digest == surface.digest)
        .map(|_| entry.decision))
}

/// Read a file that must be a regular file no larger than `max_bytes`.
///
/// `Ok(None)` is "not a surface": missing, or a regular file where a
/// directory was expected, which makes the join below `ENOTDIR` rather than
/// absent. Neither is a reason to refuse startup. Anything else *is* — a
/// surface that cannot be read cannot be hashed, and an unhashed surface
/// cannot be trusted.
fn read_bounded_regular_file(path: &Path, max_bytes: usize) -> Result<Option<Vec<u8>>, TrustError> {
    let metadata = match std::fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(err)
            if matches!(
                err.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            return Ok(None);
        }
        Err(err) => {
            return Err(TrustError::Scan {
                path: path.to_path_buf(),
                message: err.to_string(),
            });
        }
    };
    if !metadata.is_file() {
        return Err(TrustError::Scan {
            path: path.to_path_buf(),
            message: "trust surface is not a regular file".to_string(),
        });
    }
    if metadata.len() > max_bytes as u64 {
        return Err(TrustError::Scan {
            path: path.to_path_buf(),
            message: format!("trust surface exceeds {max_bytes} bytes"),
        });
    }

    let file = std::fs::File::open(path).map_err(|err| TrustError::Scan {
        path: path.to_path_buf(),
        message: err.to_string(),
    })?;
    // The take() is the real bound: `len()` is a hint the file can grow past
    // between the stat and the read.
    let mut bytes = Vec::new();
    file.take(max_bytes as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|err| TrustError::Scan {
            path: path.to_path_buf(),
            message: err.to_string(),
        })?;
    if bytes.len() > max_bytes {
        return Err(TrustError::Scan {
            path: path.to_path_buf(),
            message: format!("trust surface exceeds {max_bytes} bytes"),
        });
    }
    Ok(Some(bytes))
}

fn hash_surface_record(hasher: &mut Sha256, kind: &[u8], path: &Path, bytes: &[u8]) {
    hash_length_prefixed(hasher, kind);
    hash_length_prefixed(hasher, path.as_os_str().as_encoded_bytes());
    hash_length_prefixed(hasher, bytes);
}

fn hash_length_prefixed(hasher: &mut Sha256, bytes: &[u8]) {
    hasher.update((bytes.len() as u64).to_be_bytes());
    hasher.update(bytes);
}

fn hex_encode(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut out, byte| {
        let _ = write!(out, "{byte:02x}");
        out
    })
}

/// Escape a path for a prompt or a log line: control characters in a
/// filename are a terminal-escape vector, and the surface is
/// repository-controlled.
fn escaped_path(path: &Path) -> String {
    path.to_string_lossy()
        .chars()
        .flat_map(char::escape_default)
        .collect()
}

/// A file found under `.pi/extensions/`.
struct FoundSurfaceFile {
    /// Relative to the extensions directory, for the manifest and the digest.
    relative: PathBuf,
    /// Straight from directory traversal, never re-derived by joining.
    absolute: PathBuf,
}

fn collect_files_recursive(
    root: &Path,
    dir: &Path,
    out: &mut Vec<FoundSurfaceFile>,
) -> Result<(), TrustError> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => {
            return Err(TrustError::Scan {
                path: dir.to_path_buf(),
                message: err.to_string(),
            });
        }
    };
    for entry in entries {
        let entry = entry.map_err(|err| TrustError::Scan {
            path: dir.to_path_buf(),
            message: err.to_string(),
        })?;
        let path = entry.path();
        let file_type = entry.file_type().map_err(|err| TrustError::Scan {
            path: path.clone(),
            message: err.to_string(),
        })?;
        if file_type.is_dir() {
            collect_files_recursive(root, &path, out)?;
        } else if file_type.is_file() || file_type.is_symlink() {
            // A symlink is hashed by its target's content, so a link that
            // points outside the tree still contributes what it would run.
            if let Ok(relative) = path.strip_prefix(root) {
                out.push(FoundSurfaceFile {
                    relative: relative.to_path_buf(),
                    absolute: path,
                });
            }
        }
    }
    Ok(())
}

/// Whether the **user** settings file says "trust every workspace":
/// `defaultProjectTrust: "always"` (upstream), or the deprecated pi-rust
/// alias `trustAllWorkspaces: true` when `defaultProjectTrust` is absent.
///
/// Not a merged read, and that is the whole point: a project settings file
/// that could turn trust on for itself is not a gate, it is a checkbox the
/// repository ships. The key is honoured from the global file, where only the
/// user writes. `defaultProjectTrust: "never"` needs no handling here: the
/// startup path never prompts, so `"never"` and `"ask"` both fall through to
/// a saved decision and then to untrusted.
pub fn load_trust_all_workspaces(user_settings: Option<&Path>) -> bool {
    matches!(
        crate::config::load_default_project_trust(user_settings),
        crate::trust::DefaultProjectTrust::Always
    )
}

/// Read the `PI_WORKSPACE_TRUST` override out of the environment.
pub fn trust_env_override() -> Option<String> {
    std::env::var(TRUST_ENV_VAR).ok()
}
