//! Project trust store.
//!
//! Rust port of `packages/coding-agent/src/core/trust-manager.ts`. pi only
//! loads project-local `.pi` resources (`.pi/SYSTEM.md`, `.pi/skills`,
//! `.pi/prompts`, `.pi/extensions`, …) after the user has trusted the
//! project directory, so a cloned repository cannot inject a system
//! prompt or a skill by checking in a `.pi/` folder.
//!
//! Trust decisions live in `<agent_dir>/trust.json` — a flat
//! `{ "<canonical-path>": true | false }` map. A decision applies to its
//! directory *and every descendant*, which is why [`ProjectTrustStore::get`]
//! walks up the parent chain until it finds an entry.
//!
//! This module is filesystem-only (no UI, no extension hook). The CLI
//! resolves the final boolean with [`resolve_project_trusted`] using, in
//! order: the `--approve` / `--no-approve` override, the saved decision,
//! and finally [`DefaultProjectTrust::Ask`] (which is "untrusted" for the
//! non-interactive entry points, mirroring upstream's `hasUI: false`
//! fallback). Interactive `/trust yes|no` persists a decision.

use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::paths::{absolute, canonicalize, home_dir, strip_bom, CONFIG_DIR_NAME};

/// File name of the trust store inside the agent directory.
pub const TRUST_FILE_NAME: &str = "trust.json";

/// Sidecar holding surface digests for `trust.json` decisions.
///
/// TS only accepts `true` / `false` / `null` values in `trust.json` and
/// throws on object records, so Rust writes plain booleans there and keeps
/// the digest binding here: `{ "<path>": { "decision": bool, "digest": str } }`.
/// A digest only applies while its recorded decision still equals the
/// `trust.json` value, so a TS edit that flips or removes a decision
/// invalidates the binding.
pub const TRUST_DIGEST_FILE_NAME: &str = "trust-digests.json";

fn digest_path(trust_path: &Path) -> PathBuf {
    trust_path.with_file_name(TRUST_DIGEST_FILE_NAME)
}

/// Project `.pi` entries that require trust before they are loaded.
///
/// Mirrors `TRUST_REQUIRING_PROJECT_CONFIG_RESOURCES` in
/// `core/trust-manager.ts`; `.agents/skills` in the project or an
/// ancestor is checked separately.
pub const TRUST_REQUIRING_PROJECT_CONFIG_RESOURCES: [&str; 8] = [
    "settings.json",
    "mcp.json",
    "extensions",
    "skills",
    "prompts",
    "themes",
    "SYSTEM.md",
    "APPEND_SYSTEM.md",
];

/// A saved trust decision: `Some(true)` trusted, `Some(false)` untrusted,
/// `None` no decision for this directory or any ancestor.
pub type ProjectTrustDecision = Option<bool>;

/// One stored entry.
///
/// Two shapes decode, and the difference is load-bearing rather than
/// cosmetic. A [`TrustRecord::Bound`] carries the digest of the project's
/// executable surface at the moment the user answered, so a later launch can
/// tell "the code I approved" from "different code at the same path". A
/// [`TrustRecord::Legacy`] is a bare `true` / `false` written before the
/// surface scan existed: it says the user trusted *a path*, with no record of
/// what was in it, so there is nothing to compare a later launch against.
///
/// [`crate::workspace_trust`] therefore never accepts a `Legacy` record as a
/// hit — it re-prompts once and writes a `Bound` record. Silently honouring
/// it would make the digest decorative, and a digest that does not gate
/// anything is worse than no digest because it reads as a control.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum TrustRecord {
    /// A digest-less decision. `None` is an explicit "no decision" marker and
    /// is skipped by lookups, matching upstream's `null` entry.
    Legacy(ProjectTrustDecision),
    /// A decision bound to the surface digest it was made against.
    Bound {
        /// Digest of the surface at decision time. `None` on a record
        /// written by a caller that had no surface to hash.
        #[serde(default)]
        digest: Option<String>,
        /// `true` = trusted, `false` = untrusted.
        decision: bool,
    },
}

impl TrustRecord {
    /// A record with no surface behind it.
    pub fn legacy(decision: ProjectTrustDecision) -> Self {
        Self::Legacy(decision)
    }

    /// A record bound to the surface digest it was made against.
    pub fn bound(digest: Option<String>, decision: bool) -> Self {
        Self::Bound { digest, decision }
    }

    /// The decision, with `None` meaning "no decision recorded".
    pub fn decision(&self) -> ProjectTrustDecision {
        match self {
            Self::Legacy(decision) => *decision,
            Self::Bound { decision, .. } => Some(*decision),
        }
    }

    /// The surface digest this record was written against, if any.
    pub fn digest(&self) -> Option<&str> {
        match self {
            Self::Legacy(_) => None,
            Self::Bound { digest, .. } => digest.as_deref(),
        }
    }
}

/// One entry found while walking up from a working directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectTrustStoreEntry {
    /// Canonical directory the decision was saved for.
    pub path: PathBuf,
    /// `true` = trusted, `false` = untrusted.
    pub decision: bool,
    /// The surface digest the decision was bound to, if it was bound to one.
    pub digest: Option<String>,
}

/// A pending write to the trust store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectTrustUpdate {
    /// Directory the decision applies to.
    pub path: PathBuf,
    /// New decision (`None` removes the entry).
    pub decision: ProjectTrustDecision,
    /// Surface digest to bind the new decision to. A `None` decision removes
    /// the entry and the digest with it.
    pub digest: Option<String>,
}

impl ProjectTrustUpdate {
    /// An update that is **not** bound to a surface digest.
    ///
    /// Only correct where the caller provably has no surface to hash — a
    /// `session_only` row, or a caller outside the startup path. Anything
    /// that answers a real trust question must go through
    /// [`ProjectTrustUpdate::bound`], or the saved decision cannot be
    /// re-validated on the next launch.
    pub fn unbound(path: PathBuf, decision: ProjectTrustDecision) -> Self {
        Self {
            path,
            decision,
            digest: None,
        }
    }

    /// An update bound to the surface digest it was decided against.
    pub fn bound(path: PathBuf, decision: bool, digest: String) -> Self {
        Self {
            path,
            decision: Some(decision),
            digest: Some(digest),
        }
    }
}

/// User-facing trust prompt choice.
///
/// Mirrors upstream `ProjectTrustOption` from
/// `core/trust-manager.ts`. The interactive prompt lists one row per
/// option; selecting one either persists a [`ProjectTrustUpdate`]
/// (`updates` non-empty) or holds the decision in memory for the current
/// session (`updates` empty + `session_only`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectTrustOption {
    /// Label shown to the user.
    pub label: String,
    /// Resulting trust state when the user picks this row.
    pub trusted: bool,
    /// Writes the trust store will receive on accept.
    pub updates: Vec<ProjectTrustUpdate>,
    /// Decision applies to the current session only (no writes).
    pub session_only: bool,
}

/// What to do when a project needs a trust decision but none is saved.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DefaultProjectTrust {
    /// Trust without asking (`defaultProjectTrust: "always"`).
    Always,
    /// Never trust without a saved decision (`"never"`).
    Never,
    /// Ask the user; without a UI this resolves to untrusted.
    #[default]
    Ask,
}

impl DefaultProjectTrust {
    /// Parse the `defaultProjectTrust` settings literal (`ask` / `always` /
    /// `never`). Read it with [`crate::config::load_default_project_trust`],
    /// which honours the global file only.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "ask" => Some(Self::Ask),
            "always" => Some(Self::Always),
            "never" => Some(Self::Never),
            _ => None,
        }
    }

    /// The settings literal.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ask => "ask",
            Self::Always => "always",
            Self::Never => "never",
        }
    }
}

/// Errors surfaced by [`ProjectTrustStore`].
#[derive(Debug, thiserror::Error)]
pub enum TrustError {
    /// The trust file exists but could not be read.
    #[error("failed to read trust store {path}: {source}")]
    Read {
        /// Trust file path.
        path: PathBuf,
        /// Underlying I/O error.
        source: std::io::Error,
    },
    /// The trust file is not a JSON object of `true` / `false` / `null`.
    #[error("invalid trust store {path}: {message}")]
    Invalid {
        /// Trust file path.
        path: PathBuf,
        /// Why the file was rejected.
        message: String,
    },
    /// The trust file could not be written.
    #[error("failed to write trust store {path}: {source}")]
    Write {
        /// Trust file path.
        path: PathBuf,
        /// Underlying I/O error.
        source: std::io::Error,
    },
    /// Another process held the trust file lock for too long.
    #[error("failed to acquire trust store lock {path}")]
    Lock {
        /// Lock file path.
        path: PathBuf,
    },
    /// A project trust surface could not be read.
    ///
    /// Distinct from a *denial*. A surface that cannot be read cannot be
    /// hashed, and an unhashed surface cannot be trusted, so the caller has
    /// to treat this as "untrusted" rather than "no surface" — the two have
    /// opposite outcomes and the difference is a symlink or a fifo where a
    /// file was expected.
    #[error("failed to read trust surface {path}: {message}")]
    Scan {
        /// The surface that could not be read.
        path: PathBuf,
        /// What went wrong.
        message: String,
    },
}

/// Canonicalise a working directory the way upstream `normalizeCwd` does.
fn normalize_cwd(cwd: &Path) -> PathBuf {
    canonicalize(&absolute(cwd))
}

/// Nearest saved decision for `cwd`, walking up the parent chain.
///
/// A `null` entry is deliberately ignored: it marks "no decision", not
/// "untrusted" (upstream `findNearestTrustEntry`).
fn find_nearest_trust_entry(
    data: &BTreeMap<String, TrustRecord>,
    cwd: &Path,
) -> Option<ProjectTrustStoreEntry> {
    let mut current = normalize_cwd(cwd);
    loop {
        if let Some(record) = data.get(current.to_string_lossy().as_ref()) {
            if let Some(decision) = record.decision() {
                return Some(ProjectTrustStoreEntry {
                    path: current,
                    decision,
                    digest: record.digest().map(str::to_string),
                });
            }
        }
        match current.parent() {
            Some(parent) if parent != current => current = parent.to_path_buf(),
            _ => return None,
        }
    }
}

/// Parent directory of the canonical `cwd`, for the "trust parent folder"
/// option. `None` at the filesystem root.
pub fn get_project_trust_parent_path(cwd: &Path) -> Option<PathBuf> {
    let trust_path = normalize_cwd(cwd);
    trust_path
        .parent()
        .filter(|parent| *parent != trust_path)
        .map(Path::to_path_buf)
}

/// Build the options shown to the user when a project needs a trust
/// decision.
///
/// Mirrors `getProjectTrustOptions` from `core/trust-manager.ts`. The
/// caller picks the option whose `label` matches the user's selection and
/// then either applies its `updates` to the trust store (a persisted
/// decision) or holds the `trusted` boolean in memory (`session_only`).
/// Passing `include_session_only = true` interleaves the two
/// session-scoped rows (no writes) so the user can opt out without
/// touching the store.
pub fn get_project_trust_options(
    cwd: &Path,
    include_session_only: bool,
) -> Vec<ProjectTrustOption> {
    let trust_path = normalize_cwd(cwd);
    let mut options = Vec::with_capacity(5);
    options.push(ProjectTrustOption {
        label: "Trust".to_string(),
        trusted: true,
        updates: vec![ProjectTrustUpdate::unbound(trust_path.clone(), Some(true))],
        session_only: false,
    });
    if let Some(parent_path) = get_project_trust_parent_path(cwd) {
        let parent_display = parent_path.to_string_lossy().into_owned();
        options.push(ProjectTrustOption {
            label: format!("Trust parent folder ({parent_display})"),
            trusted: true,
            updates: vec![
                ProjectTrustUpdate::unbound(parent_path, Some(true)),
                ProjectTrustUpdate::unbound(trust_path, None),
            ],
            session_only: false,
        });
    }
    if include_session_only {
        options.push(ProjectTrustOption {
            label: "Trust (this session only)".to_string(),
            trusted: true,
            updates: Vec::new(),
            session_only: true,
        });
    }
    options.push(ProjectTrustOption {
        label: "Do not trust".to_string(),
        trusted: false,
        updates: vec![ProjectTrustUpdate::unbound(normalize_cwd(cwd), Some(false))],
        session_only: false,
    });
    if include_session_only {
        options.push(ProjectTrustOption {
            label: "Do not trust (this session only)".to_string(),
            trusted: false,
            updates: Vec::new(),
            session_only: true,
        });
    }
    options
}

/// Whether `cwd` has project resources that must be gated by trust:
/// trust-requiring entries under `cwd/.pi`, or `.agents/skills` in `cwd`
/// or an ancestor.
///
/// The user-level `~/.agents/skills` directory is always treated as a
/// trusted resource and is skipped even when `cwd` is `$HOME`.
pub fn has_trust_requiring_project_resources(cwd: &Path) -> bool {
    has_trust_requiring_project_resources_with_home(cwd, home_dir().as_deref())
}

/// [`has_trust_requiring_project_resources`] with an explicit home
/// directory, so tests do not have to mutate the process environment.
pub fn has_trust_requiring_project_resources_with_home(cwd: &Path, home: Option<&Path>) -> bool {
    let user_agents_skills = home.map(|home| canonicalize(home).join(".agents").join("skills"));
    let mut current = normalize_cwd(cwd);

    let config_dir = current.join(CONFIG_DIR_NAME);
    if TRUST_REQUIRING_PROJECT_CONFIG_RESOURCES
        .iter()
        .any(|entry| config_dir.join(entry).exists())
    {
        return true;
    }

    loop {
        let agents_skills = current.join(".agents").join("skills");
        if user_agents_skills.as_deref() != Some(agents_skills.as_path()) && agents_skills.exists()
        {
            return true;
        }
        match current.parent() {
            Some(parent) if parent != current => current = parent.to_path_buf(),
            _ => return false,
        }
    }
}

/// Persistent `trust.json` store rooted at an agent directory.
#[derive(Debug, Clone)]
pub struct ProjectTrustStore {
    trust_path: PathBuf,
}

impl ProjectTrustStore {
    /// Open (or lazily create) the store at `<agent_dir>/trust.json`.
    pub fn new(agent_dir: &Path) -> Self {
        Self {
            trust_path: absolute(agent_dir).join(TRUST_FILE_NAME),
        }
    }

    /// Path of the backing file.
    pub fn path(&self) -> &Path {
        &self.trust_path
    }

    /// Saved decision applying to `cwd`, or `None` when nothing is saved.
    ///
    /// Read errors are surfaced as `Err`; a corrupt store is a real
    /// condition the caller may want to report, not silently "untrusted".
    pub fn get(&self, cwd: &Path) -> Result<ProjectTrustDecision, TrustError> {
        Ok(self.get_entry(cwd)?.map(|entry| entry.decision))
    }

    /// Nearest saved entry (path + decision) applying to `cwd`.
    pub fn get_entry(&self, cwd: &Path) -> Result<Option<ProjectTrustStoreEntry>, TrustError> {
        let _lock = TrustLock::acquire(&self.trust_path)?;
        let data = read_trust_file(&self.trust_path)?;
        Ok(find_nearest_trust_entry(&data, cwd))
    }

    /// Save a decision for `cwd` (`None` removes it).
    ///
    /// The record is **not** bound to a surface digest, so
    /// [`crate::workspace_trust::establish`] will not treat it as a hit: it
    /// carries no way to tell one surface from another. Callers that are
    /// answering a real trust question must use
    /// [`Self::set_digested`] instead.
    pub fn set(&self, cwd: &Path, decision: ProjectTrustDecision) -> Result<(), TrustError> {
        self.set_many(&[ProjectTrustUpdate::unbound(cwd.to_path_buf(), decision)])
    }

    /// Save a decision bound to the digest of the surface it was made
    /// against. This is the form the startup path writes.
    pub fn set_digested(&self, cwd: &Path, decision: bool, digest: &str) -> Result<(), TrustError> {
        self.set_many(&[ProjectTrustUpdate::bound(
            cwd.to_path_buf(),
            decision,
            digest.to_string(),
        )])
    }

    /// The record stored for exactly this directory, with no walk up the
    /// ancestor chain.
    ///
    /// [`Self::get_entry`]'s inheritance is the upstream behavior and is
    /// still what `/trust` displays. It is the wrong lookup for the startup
    /// decision, though: an inherited record names a different directory, so
    /// its digest describes a surface this one does not have.
    /// [`crate::workspace_trust::stored_decision`] reads this instead.
    pub fn get_own_entry(&self, cwd: &Path) -> Result<Option<ProjectTrustStoreEntry>, TrustError> {
        let _lock = TrustLock::acquire(&self.trust_path)?;
        let data = read_trust_file(&self.trust_path)?;
        let key = normalize_cwd(cwd).to_string_lossy().into_owned();
        Ok(data.get(&key).and_then(|record| {
            record.decision().map(|decision| ProjectTrustStoreEntry {
                path: normalize_cwd(cwd),
                decision,
                digest: record.digest().map(str::to_string),
            })
        }))
    }

    /// Save several decisions under one lock acquisition.
    pub fn set_many(&self, decisions: &[ProjectTrustUpdate]) -> Result<(), TrustError> {
        let _lock = TrustLock::acquire(&self.trust_path)?;
        let mut data = read_trust_file(&self.trust_path)?;
        for update in decisions {
            let key = normalize_cwd(&update.path).to_string_lossy().into_owned();
            match update.decision {
                Some(decision) => {
                    data.insert(key, TrustRecord::bound(update.digest.clone(), decision));
                }
                None => {
                    data.remove(&key);
                }
            }
        }
        write_trust_file(&self.trust_path, &data)
    }
}

/// Resolve the effective project-trust boolean.
///
/// A thin wrapper over [`crate::workspace_trust::establish`] for callers that
/// only need the boolean. It deliberately passes `interactive: false` and a
/// prompt that cannot be reached: this entry point has no UI, so the
/// fail-closed [`crate::workspace_trust::TrustSource::NonInteractive`] path is
/// the correct outcome, and a wrapper that silently became interactive would
/// block a non-interactive caller on a prompt it cannot answer.
///
/// The interactive answer is `/trust`, which persists a digest-bound record —
/// so the prompt happens one launch later rather than not at all.
pub fn resolve_project_trusted(
    cwd: &Path,
    store: &ProjectTrustStore,
    trust_override: Option<bool>,
    default_project_trust: DefaultProjectTrust,
) -> bool {
    let inputs = crate::workspace_trust::TrustInputs {
        cli_trust: trust_override,
        trust_all_workspaces: matches!(default_project_trust, DefaultProjectTrust::Always),
        env_override: crate::workspace_trust::trust_env_override(),
        interactive: false,
    };
    crate::workspace_trust::establish(cwd, store, &inputs, |_| {
        Err(TrustError::Scan {
            path: cwd.to_path_buf(),
            message: "resolve_project_trusted has no prompt to offer".to_string(),
        })
    })
    // A surface that cannot be read is untrusted, and a corrupt store is
    // "no decision" so the user still has to opt in explicitly. Neither is a
    // reason to crash the agent.
    .is_ok_and(|state| state.trusted)
}

/// Read the trust file, returning an empty map when it does not exist.
fn read_trust_file(path: &Path) -> Result<BTreeMap<String, TrustRecord>, TrustError> {
    if !path.exists() {
        return Ok(BTreeMap::new());
    }
    let raw = std::fs::read_to_string(path).map_err(|source| TrustError::Read {
        path: path.to_path_buf(),
        source,
    })?;
    let parsed: Value =
        serde_json::from_str(strip_bom(&raw)).map_err(|error| TrustError::Invalid {
            path: path.to_path_buf(),
            message: error.to_string(),
        })?;
    let Some(object) = parsed.as_object() else {
        return Err(TrustError::Invalid {
            path: path.to_path_buf(),
            message: "expected an object".to_string(),
        });
    };

    let mut data = BTreeMap::new();
    for (key, value) in object {
        // Decode through `Value` rather than straight into the store map: a
        // file mixing a bare `true` with a bound record has to load, and
        // `serde(untagged)` cannot be reached for one value of a map that
        // another value does not match.
        let record = match value {
            Value::Bool(decision) => TrustRecord::legacy(Some(*decision)),
            Value::Null => TrustRecord::legacy(None),
            Value::Object(_) => {
                serde_json::from_value::<TrustRecord>(value.clone()).map_err(|error| {
                    TrustError::Invalid {
                        path: path.to_path_buf(),
                        message: format!("value for {key:?} is not a trust record: {error}"),
                    }
                })?
            }
            _ => {
                return Err(TrustError::Invalid {
                    path: path.to_path_buf(),
                    message: format!("value for {key:?} must be a decision or a trust record"),
                });
            }
        };
        data.insert(key.clone(), record);
    }

    // Re-attach digests from the sidecar to plain boolean decisions.
    let sidecar = read_digest_sidecar(&digest_path(path));
    for (key, record) in data.iter_mut() {
        if let (TrustRecord::Legacy(Some(decision)), Some((bound_decision, digest))) =
            (record.clone(), sidecar.get(key))
        {
            if decision == *bound_decision {
                *record = TrustRecord::bound(Some(digest.clone()), decision);
            }
        }
    }
    Ok(data)
}

/// Best-effort read of the digest sidecar; a missing or malformed file means
/// "no digests", which fails closed (the project is simply re-prompted).
fn read_digest_sidecar(path: &Path) -> BTreeMap<String, (bool, String)> {
    let mut out = BTreeMap::new();
    let Ok(raw) = std::fs::read_to_string(path) else {
        return out;
    };
    let Ok(Value::Object(object)) = serde_json::from_str::<Value>(strip_bom(&raw)) else {
        return out;
    };
    for (key, value) in object {
        if let (Some(decision), Some(digest)) = (
            value.get("decision").and_then(Value::as_bool),
            value.get("digest").and_then(Value::as_str),
        ) {
            out.insert(key, (decision, digest.to_string()));
        }
    }
    out
}

/// Write the trust file with sorted keys, two-space indent, and a
/// trailing newline (byte-for-byte the upstream `writeTrustFile` shape).
fn write_trust_file(path: &Path, data: &BTreeMap<String, TrustRecord>) -> Result<(), TrustError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|source| TrustError::Write {
            path: path.to_path_buf(),
            source,
        })?;
    }
    // trust.json: only the shapes TS can read (`true` / `false` / `null`).
    let mut plain: BTreeMap<&str, Option<bool>> = BTreeMap::new();
    let mut digests = serde_json::Map::new();
    for (key, record) in data {
        plain.insert(key.as_str(), record.decision());
        if let (Some(decision), Some(digest)) = (record.decision(), record.digest()) {
            digests.insert(
                key.clone(),
                serde_json::json!({ "decision": decision, "digest": digest }),
            );
        }
    }
    let write = |target: &Path, text: String| {
        std::fs::write(target, text).map_err(|source| TrustError::Write {
            path: target.to_path_buf(),
            source,
        })
    };
    let mut text = serde_json::to_string_pretty(&plain).map_err(|error| TrustError::Invalid {
        path: path.to_path_buf(),
        message: error.to_string(),
    })?;
    text.push('\n');
    write(path, text)?;

    let sidecar = digest_path(path);
    if digests.is_empty() {
        let _ = std::fs::remove_file(&sidecar);
        return Ok(());
    }
    let mut text = serde_json::to_string_pretty(&Value::Object(digests)).map_err(|error| {
        TrustError::Invalid {
            path: sidecar.clone(),
            message: error.to_string(),
        }
    })?;
    text.push('\n');
    write(&sidecar, text)
}

/// Create-exclusive lock file guard.
///
/// Upstream uses `proper-lockfile`; the Rust port only needs mutual
/// exclusion inside one machine, so a `<trust.json>.lock` file created
/// with `create_new` and retried for ~200 ms is enough. The guard removes
/// the lock on drop; a crashed process leaves it behind, which at worst
/// makes a later write wait and then fail.
struct TrustLock {
    lock_path: PathBuf,
}

impl TrustLock {
    fn acquire(trust_path: &Path) -> Result<Self, TrustError> {
        if let Some(parent) = trust_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let lock_path = PathBuf::from(format!("{}.lock", trust_path.display()));
        for attempt in 1..=10 {
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&lock_path)
            {
                Ok(_) => return Ok(Self { lock_path }),
                Err(error) if error.kind() == ErrorKind::AlreadyExists && attempt < 10 => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(_) => {
                    return Err(TrustError::Lock { path: lock_path });
                }
            }
        }
        Err(TrustError::Lock { path: lock_path })
    }
}

impl Drop for TrustLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.lock_path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn stores_decisions_and_inherits_from_parent_directories() {
        let temp = tempfile::TempDir::with_prefix("pi-trust-").expect("tempdir");
        let agent_dir = temp.path().join("agent");
        let parent = temp.path().join("trusted-parent");
        let child = parent.join("project");
        fs::create_dir_all(&child).expect("mkdir");

        let store = ProjectTrustStore::new(&agent_dir);
        assert_eq!(store.get(&child).expect("read"), None);

        store.set(&parent, Some(true)).expect("set parent");
        assert_eq!(store.get(&child).expect("read"), Some(true));

        store.set(&child, Some(false)).expect("set child");
        assert_eq!(store.get(&child).expect("read"), Some(false));

        store.set(&child, None).expect("clear child");
        assert_eq!(store.get(&child).expect("read"), Some(true));
    }

    #[test]
    fn saves_one_update_per_path_and_ignores_null_in_lookups() {
        let temp = tempfile::TempDir::with_prefix("pi-trust-many-").expect("tempdir");
        let agent_dir = temp.path().join("agent");
        let project = temp.path().join("project");
        fs::create_dir_all(&project).expect("mkdir");

        let store = ProjectTrustStore::new(&agent_dir);
        store
            .set_many(&[
                ProjectTrustUpdate::unbound(project.clone(), Some(false)),
                ProjectTrustUpdate::unbound(project.clone(), Some(true)),
            ])
            .expect("set many");
        assert_eq!(store.get(&project).expect("read"), Some(true));

        // A file written with an explicit null decodes but does not match.
        fs::write(
            store.path(),
            format!(
                "{{\n  {:?}: null\n}}\n",
                project.canonicalize().unwrap().to_string_lossy()
            ),
        )
        .expect("write");
        assert_eq!(store.get(&project).expect("read"), None);
    }

    #[test]
    fn rejects_a_malformed_store() {
        let temp = tempfile::TempDir::with_prefix("pi-trust-bad-").expect("tempdir");
        let agent_dir = temp.path().join("agent");
        fs::create_dir_all(&agent_dir).expect("mkdir");
        let store = ProjectTrustStore::new(&agent_dir);
        fs::write(store.path(), "{\"/x\": 1}").expect("write");
        assert!(matches!(
            store.get(Path::new("/x")),
            Err(TrustError::Invalid { .. })
        ));
    }

    #[test]
    fn detects_trust_requiring_project_resources() {
        let temp = tempfile::TempDir::with_prefix("pi-trust-resources-").expect("tempdir");
        let home = temp.path().join("home");
        let cwd = temp.path().join("home").join("project");
        fs::create_dir_all(&cwd).expect("mkdir");

        // A user-level `.agents/skills` under $HOME is trusted, not gated.
        fs::create_dir_all(temp.path().join("home/.agents/skills")).expect("mkdir");
        assert!(!has_trust_requiring_project_resources_with_home(
            &cwd,
            Some(&home)
        ));

        fs::create_dir_all(cwd.join(".pi")).expect("mkdir");
        fs::write(cwd.join(".pi/settings.json"), "{}").expect("write");
        assert!(has_trust_requiring_project_resources_with_home(
            &cwd,
            Some(&home)
        ));

        fs::remove_dir_all(cwd.join(".pi")).expect("rm");
        fs::create_dir_all(cwd.join(".agents/skills")).expect("mkdir");
        assert!(has_trust_requiring_project_resources_with_home(
            &cwd,
            Some(&home)
        ));
    }

    #[test]
    fn has_no_trust_requiring_resources_in_an_empty_project() {
        let temp = tempfile::TempDir::with_prefix("pi-trust-empty-").expect("tempdir");
        let home = temp.path().join("home");
        let cwd = temp.path().join("home").join("empty");
        fs::create_dir_all(&cwd).expect("mkdir");
        assert!(!has_trust_requiring_project_resources_with_home(
            &cwd,
            Some(&home)
        ));
    }

    #[test]
    fn resolve_prefers_override_then_saved_decision() {
        let temp = tempfile::TempDir::with_prefix("pi-trust-resolve-").expect("tempdir");
        let agent_dir = temp.path().join("agent");
        let project = temp.path().join("project");
        fs::create_dir_all(project.join(".pi")).expect("mkdir");
        fs::write(project.join(".pi/settings.json"), "{}").expect("write");

        let store = ProjectTrustStore::new(&agent_dir);
        let cwd = project.as_path();

        // No decision, Ask without a UI -> untrusted.
        assert!(!resolve_project_trusted(
            cwd,
            &store,
            None,
            DefaultProjectTrust::Ask
        ));
        // Explicit override wins.
        assert!(resolve_project_trusted(
            cwd,
            &store,
            Some(true),
            DefaultProjectTrust::Never
        ));
        // A saved decision wins over the default — but only when it is bound
        // to the digest of the surface it was made against. `set` writes the
        // unbound shape, which carries no evidence of *what* was approved, so
        // it reads as no decision and the answer falls back to the default.
        store.set(cwd, Some(true)).expect("set unbound");
        assert!(
            !resolve_project_trusted(cwd, &store, None, DefaultProjectTrust::Never),
            "an unbound record was honoured",
        );

        let digest = crate::workspace_trust::WorkspaceTrustSurface::scan(cwd)
            .expect("scan")
            .expect("surface")
            .digest;
        store.set_digested(cwd, true, &digest).expect("set bound");
        assert!(resolve_project_trusted(
            cwd,
            &store,
            None,
            DefaultProjectTrust::Never
        ));
        store
            .set_digested(cwd, false, &digest)
            .expect("set bound refusal");
        assert!(!resolve_project_trusted(
            cwd,
            &store,
            None,
            DefaultProjectTrust::Never
        ));

        // `Always` outranks the store. That ordering is the plan's, and it
        // inverts what this test asserted before 阶段 6.2: `trustAllWorkspaces`
        // is a "stop asking" switch, so a per-project refusal does not get to
        // re-ask under it. The cost is that turning the global switch on
        // silently retires any project someone had explicitly distrusted.
        assert!(resolve_project_trusted(
            cwd,
            &store,
            None,
            DefaultProjectTrust::Always
        ));
    }

    #[test]
    fn resolve_short_circuits_when_no_resources_need_trust() {
        let temp = tempfile::TempDir::with_prefix("pi-trust-noresources-").expect("tempdir");
        let agent_dir = temp.path().join("agent");
        let project = temp.path().join("project");
        fs::create_dir_all(&project).expect("mkdir");
        let store = ProjectTrustStore::new(&agent_dir);
        assert!(resolve_project_trusted(
            &project,
            &store,
            None,
            DefaultProjectTrust::Ask
        ));
    }

    #[test]
    fn trust_options_list_trust_parent_trust_session_and_deny() {
        let temp = tempfile::TempDir::with_prefix("pi-trust-options-").expect("tempdir");
        let project = temp.path().join("project");
        fs::create_dir_all(&project).expect("mkdir");

        let persisted = get_project_trust_options(&project, false);
        assert_eq!(persisted.len(), 3, "without session-only, three rows");
        assert_eq!(persisted[0].label, "Trust");
        assert!(persisted[0].trusted);
        assert!(!persisted[0].session_only);
        assert_eq!(persisted[0].updates.len(), 1);
        assert_eq!(persisted[0].updates[0].decision, Some(true));
        // "Trust parent folder (...)" carries two writes: parent=true, project cleared.
        assert!(persisted[1].label.starts_with("Trust parent folder ("));
        assert!(persisted[1].trusted);
        assert_eq!(persisted[1].updates.len(), 2);
        assert_eq!(persisted[1].updates[1].decision, None);
        assert_eq!(persisted[2].label, "Do not trust");
        assert!(!persisted[2].trusted);
        assert_eq!(persisted[2].updates[0].decision, Some(false));

        let with_session = get_project_trust_options(&project, true);
        assert_eq!(with_session.len(), 5, "session-only adds two rows");
        // Session-only rows have empty updates and never persist.
        assert_eq!(with_session[2].label, "Trust (this session only)");
        assert!(with_session[2].trusted);
        assert!(with_session[2].session_only);
        assert!(with_session[2].updates.is_empty());
        assert_eq!(with_session[4].label, "Do not trust (this session only)");
        assert!(!with_session[4].trusted);
        assert!(with_session[4].session_only);
        assert!(with_session[4].updates.is_empty());
    }

    #[test]
    fn trust_options_skip_parent_folder_at_filesystem_root() {
        // `/` is its own parent, so the "Trust parent folder" row must be
        // absent; the rest of the list is unchanged.
        let persisted = get_project_trust_options(Path::new("/"), false);
        assert_eq!(persisted.len(), 2);
        assert_eq!(persisted[0].label, "Trust");
        assert_eq!(persisted[1].label, "Do not trust");
    }

    #[test]
    fn trust_options_apply_to_a_project_with_an_ancestor_decision() {
        // When the parent already has a saved "trusted" decision the
        // "Trust parent folder" option's update list still names the
        // canonical parent path; both the parent's `Some(true)` and the
        // project's `None` are present so a /trust prompt that lands on
        // this row "promotes" the project while keeping the parent entry
        // intact.
        let temp = tempfile::TempDir::with_prefix("pi-trust-options-parent-").expect("tempdir");
        let parent = temp.path().join("trusted-parent");
        let project = parent.join("project");
        fs::create_dir_all(&project).expect("mkdir");

        let options = get_project_trust_options(&project, false);
        let parent_row = options
            .iter()
            .find(|opt| opt.label.starts_with("Trust parent folder ("))
            .expect("parent row exists");
        assert_eq!(parent_row.updates.len(), 2);
        assert_eq!(parent_row.updates[0].path, parent.canonicalize().unwrap());
        assert_eq!(parent_row.updates[0].decision, Some(true));
        assert_eq!(parent_row.updates[1].decision, None);
    }

    #[test]
    fn project_trust_option_session_only_does_not_mutate_the_store() {
        // A `session_only` row carries no updates; selecting it must leave
        // the trust store untouched.
        let temp = tempfile::TempDir::with_prefix("pi-trust-session-only-").expect("tempdir");
        let agent_dir = temp.path().join("agent");
        let project = temp.path().join("project");
        fs::create_dir_all(&project).expect("mkdir");
        let store = ProjectTrustStore::new(&agent_dir);

        let options = get_project_trust_options(&project, true);
        let session_only: Vec<_> = options.iter().filter(|opt| opt.session_only).collect();
        assert_eq!(session_only.len(), 2);
        for option in session_only {
            assert!(option.updates.is_empty());
        }
        // Selecting either session-only row does not change the store.
        assert_eq!(store.get(&project).expect("read"), None);
    }
}
