//! Compiled capability policy — the table the host consults on every
//! side-effecting hostcall.
//!
//! The design is borrowed from `pi_agent_rust` (`ExtensionPolicy` /
//! `PolicySnapshot`, `src/extensions.rs:2332` / `:9734`) because the
//! *mechanism* is the one thing pi-rust genuinely lacks. The vocabulary is
//! not: pi-rust manifests already declare richer names (`fs` with a `scope`,
//! `secret` with `intents`), so this module keeps pi-rust's schema and
//! borrows only the enforcement shape.
//!
//! ## What this buys over re-evaluating a policy per call
//!
//! 1. **Compiled once at load time.** The five-layer resolution below runs
//!    per `(extension, capability)` when the snapshot is built. A hostcall
//!    does one array index and one hash lookup — it never re-walks a
//!    manifest.
//! 2. **O(1) lookup.** [`Capability::index`] is a match over 12 variants
//!    that the compiler folds to a `usize`; the per-extension row is a
//!    fixed-size array behind a `HashMap` lookup.
//! 3. **Interned reasons.** Every [`SnapshotEntry::reason`] is a
//!    `&'static str` chosen at compile time, so the denial path allocates
//!    nothing.
//! 4. **Default is deny, structurally.** [`SnapshotEntry`]'s `Default` is
//!    `{ Deny, "not_computed" }`. A slot the compiler failed to write
//!    denies rather than allows — a bug in the compiler is a closed gate,
//!    not an open one.
//!
//! ## Five-layer resolution
//!
//! For each `(extension, capability)`, in order:
//!
//! 1. per-extension `deny` list
//! 2. global `deny_caps`
//! 3. the extension's manifest declares the capability
//! 4. global `default_caps`
//! 5. `mode` fallback
//!
//! The first match wins and the result is frozen into the array. The
//! global row skips layers 1 and 3 (no actor, no manifest).
//!
//! ## Security posture
//!
//! [`ExtensionPolicy::default`] is **permissive with empty allow and deny
//! lists**, so every capability resolves to `Allow("mode_permissive")`.
//! That is deliberate: 69 of the upstream example extensions ship no
//! `manifest.json`, and `DriftPolicy::default()` is `excess_is_reject`.
//! Turning on deny-by-default before the baseline exists would reject all
//! of them. The gate exists and reports from this version; the deny lists
//! are populated once the measured baseline is committed.
//!
//! **A `PolicySnapshot` existing is not a policy protecting anything.**
//! Until the deny lists are populated, this table authorises everything.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::capability_manifest::{CapabilityRequirement, ValidatedManifest};

/// Reason stored in a slot the compiler never wrote. Distinguished from a
/// real decision by [`SnapshotEntry::is_computed`].
const NOT_COMPUTED: &str = "not_computed";

/// One enforceable axis of extension authority.
///
/// Closed on purpose: the array-index lookup in [`PolicySnapshot::lookup`]
/// is only O(1) because the set is. A capability the host has no gate for
/// does not belong here.
// `Ord` follows declaration order, which is the same order as
// [`Capability::ALL`] — so sorting capabilities and indexing them agree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Capability {
    /// Read a path: `fs.readFile` / `stat` / `lstat` / `readdir` / `realpath`.
    FsRead,
    /// Mutate the filesystem: `fs.writeFile` / `appendFile` / `mkdir` /
    /// `unlink` / `rmdir` / `rm` / `rename` / `copyFile`.
    FsWrite,
    /// Spawn a process (`pi.exec`).
    Exec,
    /// Read the process environment (`process.env`), which carries every
    /// credential the host was started with.
    Env,
    /// Network egress (`pi.fetch`).
    Http,
    /// Named secret retrieval.
    Secret,
    /// Mutate the session: `pi.sendMessage` / `sendUserMessage` /
    /// `setSessionName` / `appendEntry`.
    Session,
    /// Subscribe to lifecycle events.
    Events,
    /// Draw on the UI surface.
    Ui,
    /// Write to the extension log.
    Log,
    /// Register a tool.
    Tool,
    /// Register a provider.
    Provider,
}

impl Capability {
    /// Every capability, in array order. The index into this array *is*
    /// the capability's index.
    pub const ALL: [Capability; 12] = [
        Capability::FsRead,
        Capability::FsWrite,
        Capability::Exec,
        Capability::Env,
        Capability::Http,
        Capability::Secret,
        Capability::Session,
        Capability::Events,
        Capability::Ui,
        Capability::Log,
        Capability::Tool,
        Capability::Provider,
    ];

    /// Position in [`Capability::ALL`], usable as an array subscript.
    pub const fn index(self) -> usize {
        match self {
            Capability::FsRead => 0,
            Capability::FsWrite => 1,
            Capability::Exec => 2,
            Capability::Env => 3,
            Capability::Http => 4,
            Capability::Secret => 5,
            Capability::Session => 6,
            Capability::Events => 7,
            Capability::Ui => 8,
            Capability::Log => 9,
            Capability::Tool => 10,
            Capability::Provider => 11,
        }
    }

    /// Manifest spelling of this capability.
    pub const fn as_str(self) -> &'static str {
        match self {
            Capability::FsRead => "fs",
            Capability::FsWrite => "fs",
            Capability::Exec => "exec",
            Capability::Env => "env",
            Capability::Http => "http",
            Capability::Secret => "secret",
            Capability::Session => "session",
            Capability::Events => "events",
            Capability::Ui => "ui",
            Capability::Log => "log",
            Capability::Tool => "tool",
            Capability::Provider => "provider",
        }
    }

    /// Diagnostic name for this capability, unique across the enum.
    ///
    /// [`as_str`](Self::as_str) is the *manifest* spelling, under which
    /// `FsRead` and `FsWrite` are both `"fs"` (one declaration with a
    /// `methods` list covers both axes). That is the right key for
    /// round-tripping policy config and the wrong one for a denial
    /// message, which has to say which axis was refused.
    pub const fn label(self) -> &'static str {
        match self {
            Capability::FsRead => "fs.read",
            Capability::FsWrite => "fs.write",
            other => other.as_str(),
        }
    }

    /// Resolve a single-axis manifest name.
    ///
    /// Accepts pi-rust's names plus the `read` / `write` aliases
    /// `pi_agent_rust` manifests use for the two filesystem axes. `"fs"` is
    /// *not* handled here: it is a two-axis name whose split depends on the
    /// declared `methods`, so it belongs to
    /// [`declared_capabilities`](Self::declared_capabilities) instead.
    pub fn parse(name: &str) -> Option<Capability> {
        Some(match name {
            "read" => Capability::FsRead,
            "write" => Capability::FsWrite,
            "exec" => Capability::Exec,
            "env" => Capability::Env,
            "http" => Capability::Http,
            "secret" => Capability::Secret,
            "session" => Capability::Session,
            "events" => Capability::Events,
            "ui" => Capability::Ui,
            "log" => Capability::Log,
            "tool" => Capability::Tool,
            "provider" => Capability::Provider,
            _ => return None,
        })
    }

    /// Inverse of [`label`](Self::label).
    ///
    /// `parse` is the *manifest* vocabulary, where `"fs"` is one
    /// two-axis name; a capability baseline is per-axis, so it needs the
    /// spelling that distinguishes the axes. Kept here rather than in
    /// the baseline so the two names live in one place — a second,
    /// divergent copy of the vocabulary is how a baseline ends up
    /// naming a capability the binary cannot resolve.
    pub fn from_label(label: &str) -> Option<Capability> {
        Some(match label {
            "fs.read" => Capability::FsRead,
            "fs.write" => Capability::FsWrite,
            "exec" => Capability::Exec,
            "env" => Capability::Env,
            "http" => Capability::Http,
            "secret" => Capability::Secret,
            "session" => Capability::Session,
            "events" => Capability::Events,
            "ui" => Capability::Ui,
            "log" => Capability::Log,
            "tool" => Capability::Tool,
            "provider" => Capability::Provider,
            _ => return None,
        })
    }

    /// Which axes one declared [`CapabilityRequirement`] authorises.
    ///
    /// `"fs"` is the only two-axis name. It splits on the declared
    /// `methods`; an empty list means "all methods" and so authorises both
    /// axes.
    ///
    /// A method this build does not gate — `exists` today, anything new
    /// tomorrow — contributes **no** axis, rather than falling back to
    /// both. Granting both would let a manifest written against a newer
    /// schema silently acquire read and write authority; granting nothing
    /// only ever costs the extension the access it did not spell out. An
    /// extension that needs a real axis must declare a real one.
    pub fn declared_capabilities(req: &CapabilityRequirement) -> Vec<Capability> {
        if req.capability != "fs" {
            return Capability::parse(&req.capability).into_iter().collect();
        }
        if req.methods.is_empty() {
            return vec![Capability::FsRead, Capability::FsWrite];
        }
        let mut read = false;
        let mut write = false;
        for method in &req.methods {
            match fs_method_axis(method) {
                Some(true) => read = true,
                Some(false) => write = true,
                None => {}
            }
        }
        let mut out = Vec::with_capacity(2);
        if read {
            out.push(Capability::FsRead);
        }
        if write {
            out.push(Capability::FsWrite);
        }
        out
    }
}

/// `Some(true)` for a gated read method, `Some(false)` for a gated write,
/// `None` for a method this build does not gate.
fn fs_method_axis(method: &str) -> Option<bool> {
    Some(match method {
        "readFile" | "read" | "stat" | "lstat" | "readdir" | "realpath" => true,
        "writeFile" | "appendFile" | "write" | "mkdir" | "unlink" | "rmdir" | "rm" | "rename"
        | "copyFile" => false,
        _ => return None,
    })
}

/// Number of capabilities in [`Capability::ALL`], and the array width.
pub const NUM_CAPABILITIES: usize = Capability::ALL.len();

/// What a hostcall may do, once the policy has spoken.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PolicyDecision {
    /// Proceed.
    Allow,
    /// Ask the user first.
    ///
    /// **Never observed on a synchronous hostcall path.** pi-rust's host
    /// imports are synchronous, so a `Prompt` that cannot be answered
    /// inline degrades to [`PolicyDecision::Deny`] at the call site — the
    /// same call `pi_agent_rust` makes in `check_exec_capability`
    /// (`extensions_js.rs:85`). The variant is kept so the compiled table
    /// stays faithful to the policy that produced it and so an async
    /// surface can honour it later.
    Prompt,
    /// Refuse. The reason is interned and free.
    Deny,
}

/// One resolved `(extension, capability)` decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SnapshotEntry {
    decision: PolicyDecision,
    reason: &'static str,
}

impl SnapshotEntry {
    const fn allow(reason: &'static str) -> Self {
        Self {
            decision: PolicyDecision::Allow,
            reason,
        }
    }

    const fn prompt(reason: &'static str) -> Self {
        Self {
            decision: PolicyDecision::Prompt,
            reason,
        }
    }

    const fn deny(reason: &'static str) -> Self {
        Self {
            decision: PolicyDecision::Deny,
            reason,
        }
    }

    /// Whether the compiler wrote this slot, as opposed to it still holding
    /// the `Default`.
    pub fn is_computed(self) -> bool {
        self.reason != NOT_COMPUTED
    }

    /// The resolved decision.
    pub fn decision(self) -> PolicyDecision {
        self.decision
    }

    /// Interned explanation, safe to interpolate into a log line without
    /// allocating.
    pub fn reason(self) -> &'static str {
        self.reason
    }
}

/// Deny-by-default: an unwritten slot refuses.
impl Default for SnapshotEntry {
    fn default() -> Self {
        Self::deny(NOT_COMPUTED)
    }
}

/// What an unmatched capability resolves to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PolicyMode {
    /// Unmatched means no.
    Strict,
    /// Unmatched means ask — which a synchronous hostcall turns into no.
    Prompt,
    /// Unmatched means yes. The default; see the module docs.
    Permissive,
}

/// Per-extension overrides applied ahead of every global rule.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExtensionOverride {
    /// Denied for this extension regardless of manifest or global defaults.
    pub deny: Vec<Capability>,
    /// Allowed for this extension regardless of global defaults.
    pub allow: Vec<Capability>,
}

/// The declared shape of authority across all extensions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtensionPolicy {
    mode: PolicyMode,
    /// Allowed for every extension that does not declare them.
    default_caps: Vec<Capability>,
    /// Denied for every extension, manifest or not.
    deny_caps: Vec<Capability>,
    per_extension: HashMap<String, ExtensionOverride>,
}

impl Default for ExtensionPolicy {
    /// Permissive, with both lists empty — every capability reaches layer 5
    /// and resolves to `Allow("mode_permissive")`.
    ///
    /// See the module docs for why this is not yet deny-by-default.
    fn default() -> Self {
        Self {
            mode: PolicyMode::Permissive,
            default_caps: Vec::new(),
            deny_caps: Vec::new(),
            per_extension: HashMap::new(),
        }
    }
}

impl ExtensionPolicy {
    /// Build a policy with an explicit mode, no allow or deny lists.
    pub fn new(mode: PolicyMode) -> Self {
        Self {
            mode,
            ..Self::default()
        }
    }

    /// Deny these capabilities for every extension.
    ///
    /// This is the list that turns the snapshot from a formality into a
    /// gate. It is empty today because the measured baseline does not exist
    /// yet; populating it is the last step of the staged rollout.
    pub fn deny_caps(mut self, caps: impl IntoIterator<Item = Capability>) -> Self {
        self.deny_caps = caps.into_iter().collect();
        self
    }

    /// Allow these capabilities for every extension that does not declare
    /// them itself.
    pub fn default_caps(mut self, caps: impl IntoIterator<Item = Capability>) -> Self {
        self.default_caps = caps.into_iter().collect();
        self
    }

    /// Attach overrides for one extension.
    pub fn per_extension(mut self, id: impl Into<String>, over: ExtensionOverride) -> Self {
        self.per_extension.insert(id.into(), over);
        self
    }

    /// What an unmatched capability resolves to.
    pub fn mode(&self) -> PolicyMode {
        self.mode
    }

    /// What the mode alone decides, used as the last resolution layer.
    fn mode_entry(&self) -> SnapshotEntry {
        match self.mode {
            PolicyMode::Strict => SnapshotEntry::deny("mode_strict"),
            PolicyMode::Prompt => SnapshotEntry::prompt("mode_prompt"),
            PolicyMode::Permissive => SnapshotEntry::allow("mode_permissive"),
        }
    }
}

/// The frozen decision table. Built once, read many times.
#[derive(Debug, Clone)]
pub struct PolicySnapshot {
    global: [SnapshotEntry; NUM_CAPABILITIES],
    per_extension: HashMap<String, [SnapshotEntry; NUM_CAPABILITIES]>,
    /// Exactly the ids `compile` was given a manifest for.
    ///
    /// Carried here rather than recomputed by the caller because
    /// [`crate::policy_rollout`] needs to tell a manifest-governed
    /// extension from a manifest-less one, and the only trustworthy
    /// source for that is the set this table was compiled from. Two
    /// independently-read manifest directories could disagree, and the
    /// rollout would then enforce the baseline against an extension
    /// whose declared capabilities the snapshot believes in.
    manifest_ids: HashSet<String>,
}

impl Default for PolicySnapshot {
    /// Every slot `Deny("not_computed")`. Safe, inert, and obviously not a
    /// working policy — the reason string says so.
    fn default() -> Self {
        Self {
            global: [SnapshotEntry::default(); NUM_CAPABILITIES],
            per_extension: HashMap::new(),
            manifest_ids: HashSet::new(),
        }
    }
}

impl PolicySnapshot {
    /// A snapshot that resolves everything to `Allow("mode_permissive")`.
    ///
    /// This is the report-only posture: the host consults the table, so
    /// every decision is observable, but nothing is refused. It exists
    /// because the 69 upstream example extensions ship no
    /// `manifest.json` and deny-by-default would reject all of them before
    /// a measured baseline exists. Once `deny_caps` is populated this is
    /// the snapshot that must *not* be used.
    pub fn permissive() -> Self {
        Self::compile(&ExtensionPolicy::default(), &HashMap::new())
    }

    /// Freeze `policy` against the manifests of the loaded extensions.
    ///
    /// An extension absent from `manifests` still gets a row: it resolves
    /// through the global layers and the mode, which is how the migration
    /// path works for the 69 upstream examples that ship no manifest.
    pub fn compile(
        policy: &ExtensionPolicy,
        manifests: &HashMap<String, ValidatedManifest>,
    ) -> Self {
        let mut global = [SnapshotEntry::default(); NUM_CAPABILITIES];
        for cap in Capability::ALL {
            global[cap.index()] = resolve(None, policy, manifests, cap);
        }

        let mut per_extension = HashMap::new();
        // Union, not `manifests.keys()`: an extension that has a
        // `per_extension` override but no manifest still needs a row,
        // otherwise its override is silently dropped and the call falls
        // through to the global row — the one place a policy statement
        // would appear to apply and not.
        for id in manifests.keys().chain(policy.per_extension.keys()) {
            per_extension
                .entry(id.clone())
                .or_insert_with(|| row_for(Some(id), policy, manifests));
        }

        Self {
            global,
            per_extension,
            manifest_ids: manifests.keys().cloned().collect(),
        }
    }

    /// The compiled decision for `cap` as `actor`.
    ///
    /// `actor` is the extension id the host attributed the hostcall to. An
    /// extension with no row — a manifest-less extension, or `None` when the
    /// host could not attribute the call — falls through to the global row.
    pub fn lookup(&self, cap: Capability, actor: Option<&str>) -> SnapshotEntry {
        let index = cap.index();
        if let Some(actor) = actor {
            if let Some(row) = self.per_extension.get(actor) {
                return row[index];
            }
        }
        self.global[index]
    }

    /// The decision alone, for the common allow/deny branch.
    pub fn decision(&self, cap: Capability, actor: Option<&str>) -> PolicyDecision {
        self.lookup(cap, actor).decision()
    }

    /// Whether `id` shipped a `manifest.json` at compile time.
    pub fn has_manifest(&self, id: &str) -> bool {
        self.manifest_ids.contains(id)
    }

    /// The manifest-governed ids, for handing to
    /// [`crate::policy_rollout::PolicyRollout::set_manifest_ids`].
    pub fn manifest_ids(&self) -> impl Iterator<Item = &str> {
        self.manifest_ids.iter().map(String::as_str)
    }

    /// Extensions this snapshot holds a dedicated row for.
    pub fn extension_count(&self) -> usize {
        self.per_extension.len()
    }
}

/// Build one full row by resolving every capability for a single actor.
fn row_for(
    actor: Option<&str>,
    policy: &ExtensionPolicy,
    manifests: &HashMap<String, ValidatedManifest>,
) -> [SnapshotEntry; NUM_CAPABILITIES] {
    let mut row = [SnapshotEntry::default(); NUM_CAPABILITIES];
    for cap in Capability::ALL {
        row[cap.index()] = resolve(actor, policy, manifests, cap);
    }
    row
}

/// The five layers, in order. The first match wins.
fn resolve(
    actor: Option<&str>,
    policy: &ExtensionPolicy,
    manifests: &HashMap<String, ValidatedManifest>,
    cap: Capability,
) -> SnapshotEntry {
    // 1. per-extension deny
    if let Some(actor) = actor {
        if let Some(over) = policy.per_extension.get(actor) {
            if over.deny.contains(&cap) {
                return SnapshotEntry::deny("per_extension_deny");
            }
        }
    }
    // 2. global deny_caps
    if policy.deny_caps.contains(&cap) {
        return SnapshotEntry::deny("global_deny");
    }
    // 3. the extension's own manifest declares it
    if let Some(actor) = actor {
        if let Some(manifest) = manifests.get(actor) {
            if manifest
                .inner
                .capabilities
                .iter()
                .any(|req| Capability::declared_capabilities(req).contains(&cap))
            {
                return SnapshotEntry::allow("manifest_declared");
            }
        }
    }
    // 4. global default_caps
    if policy.default_caps.contains(&cap) {
        return SnapshotEntry::allow("global_default");
    }
    // 5. mode fallback
    policy.mode_entry()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capability_manifest::{CapabilityManifest, MANIFEST_SCHEMA};
    use std::path::PathBuf;

    fn manifest(json: &str) -> ValidatedManifest {
        ValidatedManifest {
            source: PathBuf::from("/x/manifest.json"),
            inner: serde_json::from_str::<CapabilityManifest>(json).unwrap(),
        }
    }

    fn manifest_declaring(capabilities: &str) -> ValidatedManifest {
        manifest(&format!(
            r#"{{ "schema": "{MANIFEST_SCHEMA}", "capabilities": [{capabilities}] }}"#
        ))
    }

    #[test]
    fn default_entry_denies_so_an_unwritten_slot_is_closed() {
        let entry = SnapshotEntry::default();
        assert_eq!(entry.decision(), PolicyDecision::Deny);
        assert_eq!(entry.reason(), NOT_COMPUTED);
        assert!(!entry.is_computed());
    }

    #[test]
    fn capability_index_is_a_bijection() {
        for (i, cap) in Capability::ALL.iter().enumerate() {
            assert_eq!(cap.index(), i, "{cap:?} is not at its ALL position");
        }
        assert_eq!(NUM_CAPABILITIES, Capability::ALL.len());
    }

    #[test]
    fn default_policy_authorises_everything_and_says_so() {
        let snapshot = PolicySnapshot::compile(&ExtensionPolicy::default(), &HashMap::new());
        for cap in Capability::ALL {
            let entry = snapshot.lookup(cap, None);
            assert_eq!(entry.decision(), PolicyDecision::Allow, "{cap:?}");
            assert_eq!(entry.reason(), "mode_permissive", "{cap:?}");
        }
    }

    #[test]
    fn deny_caps_override_a_manifest_that_declares_the_capability() {
        let policy = ExtensionPolicy::new(PolicyMode::Strict).deny_caps([Capability::Exec]);
        let mut manifests = HashMap::new();
        manifests.insert(
            "a".to_string(),
            manifest_declaring(r#"{ "capability": "exec" }"#),
        );
        let snapshot = PolicySnapshot::compile(&policy, &manifests);

        let entry = snapshot.lookup(Capability::Exec, Some("a"));
        assert_eq!(entry.decision(), PolicyDecision::Deny);
        assert_eq!(entry.reason(), "global_deny");
    }

    #[test]
    fn manifest_declaration_allows_under_strict_mode() {
        let policy = ExtensionPolicy::new(PolicyMode::Strict);
        let mut manifests = HashMap::new();
        manifests.insert(
            "a".to_string(),
            manifest_declaring(r#"{ "capability": "exec", "methods": ["run"] }"#),
        );
        let snapshot = PolicySnapshot::compile(&policy, &manifests);

        assert_eq!(
            snapshot.lookup(Capability::Exec, Some("a")).reason(),
            "manifest_declared"
        );
        // Anything the manifest did not declare still falls to the mode.
        let undeclared = snapshot.lookup(Capability::FsWrite, Some("a"));
        assert_eq!(undeclared.decision(), PolicyDecision::Deny);
        assert_eq!(undeclared.reason(), "mode_strict");
    }

    #[test]
    fn per_extension_deny_beats_the_manifest() {
        let policy = ExtensionPolicy::new(PolicyMode::Permissive).per_extension(
            "a",
            ExtensionOverride {
                deny: vec![Capability::Http],
                allow: Vec::new(),
            },
        );
        let mut manifests = HashMap::new();
        manifests.insert(
            "a".to_string(),
            manifest_declaring(r#"{ "capability": "http" }"#),
        );
        let snapshot = PolicySnapshot::compile(&policy, &manifests);

        let entry = snapshot.lookup(Capability::Http, Some("a"));
        assert_eq!(entry.decision(), PolicyDecision::Deny);
        assert_eq!(entry.reason(), "per_extension_deny");
    }

    #[test]
    fn default_caps_allow_an_extension_without_a_manifest() {
        let policy = ExtensionPolicy::new(PolicyMode::Strict).default_caps([Capability::Log]);
        let snapshot = PolicySnapshot::compile(&policy, &HashMap::new());
        assert_eq!(
            snapshot
                .lookup(Capability::Log, Some("manifest-less"))
                .reason(),
            "global_default"
        );
    }

    #[test]
    fn fs_capability_splits_on_declared_methods() {
        let read_only =
            manifest_declaring(r#"{ "capability": "fs", "methods": ["readFile", "stat"] }"#);
        assert_eq!(
            Capability::declared_capabilities(&read_only.inner.capabilities[0]),
            vec![Capability::FsRead]
        );

        let both = manifest_declaring(r#"{ "capability": "fs", "methods": [] }"#);
        assert_eq!(
            Capability::declared_capabilities(&both.inner.capabilities[0]),
            vec![Capability::FsRead, Capability::FsWrite]
        );

        // A method this build does not gate grants no axis at all, so a
        // manifest written against a newer schema cannot acquire authority
        // it did not spell out.
        let unknown = manifest_declaring(r#"{ "capability": "fs", "methods": ["chmodLater"] }"#);
        assert!(
            Capability::declared_capabilities(&unknown.inner.capabilities[0]).is_empty(),
            "an ungated fs method must not grant an axis"
        );

        // One recognised method alongside an ungated one still grants the
        // recognised axis.
        let mixed =
            manifest_declaring(r#"{ "capability": "fs", "methods": ["readFile", "chmodLater"] }"#);
        assert_eq!(
            Capability::declared_capabilities(&mixed.inner.capabilities[0]),
            vec![Capability::FsRead]
        );
    }

    #[test]
    fn a_manifest_declaring_only_fs_read_leaves_writes_denied() {
        let policy = ExtensionPolicy::new(PolicyMode::Strict);
        let mut manifests = HashMap::new();
        manifests.insert(
            "a".to_string(),
            manifest_declaring(r#"{ "capability": "fs", "methods": ["readFile"] }"#),
        );
        let snapshot = PolicySnapshot::compile(&policy, &manifests);

        assert_eq!(
            snapshot.lookup(Capability::FsRead, Some("a")).reason(),
            "manifest_declared"
        );
        assert_eq!(
            snapshot.lookup(Capability::FsWrite, Some("a")).reason(),
            "mode_strict"
        );
    }

    #[test]
    fn an_extension_without_a_row_falls_through_to_global() {
        let policy = ExtensionPolicy::new(PolicyMode::Strict).deny_caps([Capability::Exec]);
        let snapshot = PolicySnapshot::compile(&policy, &HashMap::new());
        let entry = snapshot.lookup(Capability::Exec, Some("never-loaded"));
        assert_eq!(entry.decision(), PolicyDecision::Deny);
        assert_eq!(entry.reason(), "global_deny");
    }

    #[test]
    fn prompt_mode_survives_into_the_snapshot() {
        // The snapshot is faithful; degrading Prompt to Deny is the call
        // site's job on a synchronous path, not the compiler's.
        let policy = ExtensionPolicy::new(PolicyMode::Prompt);
        let snapshot = PolicySnapshot::compile(&policy, &HashMap::new());
        assert_eq!(
            snapshot.lookup(Capability::Exec, None).decision(),
            PolicyDecision::Prompt
        );
    }

    #[test]
    fn every_slot_of_every_row_is_computed() {
        let policy = ExtensionPolicy::new(PolicyMode::Permissive);
        let mut manifests = HashMap::new();
        manifests.insert(
            "a".to_string(),
            manifest_declaring(r#"{ "capability": "log" }"#),
        );
        let snapshot = PolicySnapshot::compile(&policy, &manifests);

        for cap in Capability::ALL {
            assert!(
                snapshot.lookup(cap, None).is_computed(),
                "global {cap:?} left uncomputed"
            );
            assert!(
                snapshot.lookup(cap, Some("a")).is_computed(),
                "row for `a` left {cap:?} uncomputed"
            );
        }
    }

    /// A per-extension override has to produce a row even when the
    /// extension ships no manifest. Keying the rows off `manifests`
    /// alone made every override on a manifest-less extension a no-op.
    #[test]
    fn an_override_gets_a_row_without_a_manifest() {
        let policy = ExtensionPolicy::new(PolicyMode::Permissive).per_extension(
            "no-manifest",
            ExtensionOverride {
                deny: vec![Capability::FsRead],
                allow: Vec::new(),
            },
        );
        let snapshot = PolicySnapshot::compile(&policy, &HashMap::new());
        assert_eq!(snapshot.extension_count(), 1);
        assert_eq!(
            snapshot.decision(Capability::FsRead, Some("no-manifest")),
            PolicyDecision::Deny
        );
        // A neighbour with no row of its own is unaffected.
        assert_eq!(
            snapshot.decision(Capability::FsRead, Some("other")),
            PolicyDecision::Allow
        );
    }

    /// `as_str` is the manifest spelling and is deliberately lossy; a
    /// denial message has to name the axis, so it uses `label`.
    #[test]
    fn a_denial_label_names_the_axis_that_was_refused() {
        assert_eq!(Capability::FsRead.as_str(), Capability::FsWrite.as_str());
        assert_ne!(Capability::FsRead.label(), Capability::FsWrite.label());
        assert_eq!(Capability::Exec.label(), Capability::Exec.as_str());
    }
}
