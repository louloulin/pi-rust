//! The three-stage rollout that turns the policy table from "theoretical"
//! into "enforced" without breaking the extensions that already exist.
//!
//! # Why a rollout at all
//!
//! The 69 upstream example extensions ship **zero** `manifest.json`
//! files, and [`crate::policy_snapshot::SnapshotEntry`]'s default is
//! `Deny("not_computed")`. Flipping the table to deny-by-default today
//! refuses every one of them. Flipping it to allow-everything today
//! leaves the hole open. Both are single switches, and a switch has no
//! middle: there is no way to *learn* what the existing extensions
//! actually use before deciding what to refuse.
//!
//! So enforcement is three stages, not one flag:
//!
//! Each row below describes what the **baseline** does. It does not
//! describe what the snapshot does: a `Deny` from
//! [`crate::policy_snapshot::PolicySnapshot`] is enforced in every
//! stage. The stage is a migration control for the capability
//! baseline, not a master switch over the policy table — treating
//! report-only as "the gates are off" would silently un-do the
//! `host_node_call` / `host_exec` / `host_fetch` gates that are the
//! whole reason the table exists.
//!
//! | stage | the snapshot permits `c`, but `c` is outside the baseline | purpose |
//! |---|---|---|
//! | [`RolloutStage::ReportOnly`] | allowed, and `c` is recorded | measure real usage |
//! | [`RolloutStage::Baseline`] | allowed; `c` is flagged in the audit | freeze the baseline, make new calls visible |
//! | [`RolloutStage::Enforce`] | **refused** | close the hole |
//!
//! The rows that matter are the third column, because the *snapshot*
//! is permissive by default: with the 69 unmeasured examples the
//! interesting refusal is not "the table says no" but "nothing was
//! ever measured for this extension".
//!
//! The stage is a *migration* control, not a permanent one. Once every
//! extension ships a manifest, [`RolloutStage::Enforce`] and the
//! baseline both become irrelevant — the snapshot is authoritative and
//! the manifest-less branch is dead weight.
//!
//! # The baseline is reviewed, not learned
//!
//! [`PolicyRollout::observed`] can be dumped to JSON and committed. It is
//! deliberately **not** auto-accepted: a baseline produced by running
//! the suite once would record whatever the extensions did on that day,
//! and auto-accepting it freezes "whatever happened" into "what is
//! allowed" — which is the same hole wearing a baseline's clothes. A
//! human reads the diff and decides which of the observed capabilities
//! are legitimate.
//!
//! # What is deliberately not here
//!
//! Per pi_agent_rust's own design, the default is the permissive end of
//! the ladder ([`PolicyRollout::report_only`]) for the same reason
//! `ExecMediationPolicy::Disabled` and the pass-through fs connector are:
//! **an extension that has never been measured should not be refused on
//! the strength of a guess.** Every stage is reachable from
//! [`crate::HostOptions`], so an operator moves the ladder deliberately.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

use crate::policy_snapshot::{Capability, PolicyDecision, SnapshotEntry};

/// Where in the migration this deployment is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RolloutStage {
    /// Record every decision, refuse nothing.
    #[default]
    ReportOnly,
    /// Record, and flag capabilities outside the committed baseline.
    Baseline,
    /// Refuse a manifest-less extension's capability when it is outside
    /// the committed baseline.
    Enforce,
}

impl RolloutStage {
    /// The stage's name, for a log line or a settings error.
    pub fn name(self) -> &'static str {
        match self {
            Self::ReportOnly => "report_only",
            Self::Baseline => "baseline",
            Self::Enforce => "enforce",
        }
    }
}

/// The capabilities each extension has been recorded using.
///
/// Keyed by extension id, valued by the capability set observed for it.
/// `BTreeMap`/`BTreeSet` rather than `HashMap` because this type is
/// serialized into a file a human reads and diffs — a stable ordering
/// is the whole point of committing it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct CapabilityBaseline {
    grants: BTreeMap<String, BTreeSet<String>>,
}

/// Why a `BTreeSet<String>` and not `BTreeSet<Capability>`: the file is
/// the interface, and the operator who reviews it has to be able to read
/// it without a decoder. The names are [`Capability::label`] — the
/// per-axis spelling, not the manifest one, because `"fs"` cannot say
/// whether a baseline meant reads or writes. An unknown name is an
/// error, not a silent skip: a baseline that quietly drops half its
/// entries is worse than one that refuses to load.
impl CapabilityBaseline {
    /// A baseline that has measured nothing.
    pub fn empty() -> Self {
        Self::default()
    }

    /// Record that `id` used `cap`.
    pub fn observe(&mut self, id: &str, cap: Capability) {
        self.grants
            .entry(id.to_string())
            .or_default()
            .insert(cap.label().to_string());
    }

    /// The capabilities recorded for `id`, or `None` when the extension
    /// has never been seen **or** its row names a capability this build
    /// does not know.
    ///
    /// A corrupt row resolves to `None` rather than to a partial set,
    /// and `None` reads as "not granted" at every call site — so a
    /// baseline that does not match the binary fails toward refusing,
    /// not toward allowing. [`Self::from_json`] rejects such a file up
    /// front, so reaching this path means the file bypassed the loader.
    /// The capabilities recorded for `id`, if its row resolves.
    pub fn grants(&self, id: &str) -> Option<BTreeSet<Capability>> {
        let names = self.grants.get(id)?;
        names
            .iter()
            .map(|name| Capability::from_label(name))
            .collect::<Option<BTreeSet<Capability>>>()
    }

    /// Every capability name in the file, so a loader can reject an
    /// unknown one instead of dropping it.
    fn validate(&self) -> Result<(), String> {
        for (id, names) in &self.grants {
            for name in names {
                if Capability::from_label(name).is_none() {
                    return Err(format!(
                        "baseline for extension {id:?} names capability {name:?}, which this build does not know"
                    ));
                }
            }
        }
        Ok(())
    }

    /// Whether nothing has been measured yet.
    pub fn is_empty(&self) -> bool {
        self.grants.is_empty()
    }

    /// Extension ids present, for a log line or an error message.
    /// Every extension id in the file.
    pub fn ids(&self) -> impl Iterator<Item = &str> {
        self.grants.keys().map(String::as_str)
    }

    /// The file shape: a pretty object, because a human reviews the diff.
    pub fn to_json_pretty(&self) -> String {
        // `serde_json` is already a dependency of the crate and a pretty
        // object is the only shape that produces a readable diff.
        serde_json::to_string_pretty(self).unwrap_or_else(|_| "{}".to_string())
    }

    /// Parse a baseline, rejecting a name this build does not know.
    pub fn from_json(text: &str) -> Result<Self, String> {
        let parsed: Self = serde_json::from_str(text).map_err(|e| e.to_string())?;
        // Validate every name now, so a typo fails at load rather than at
        // the first enforce.
        parsed.validate()?;
        Ok(parsed)
    }

    /// Read a baseline from `path`.
    pub fn load_file(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        Self::from_json(&text)
    }

    /// Write the baseline to `path`, creating parent directories.
    pub fn save_file(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
        }
        std::fs::write(path, format!("{}\n", self.to_json_pretty()))
            .map_err(|e| format!("{}: {e}", path.display()))
    }
}

/// One policy consultation, as the operator sees it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyCheck {
    /// The extension the host attributed the call to.
    pub extension_id: Option<String>,
    /// The capability being consulted.
    pub capability: Capability,
    /// What the compiled snapshot said.
    pub decision: PolicyDecision,
    /// The interned reason from the snapshot.
    pub reason: &'static str,
    /// Whether the decision was actually applied.
    ///
    /// `false` means the host recorded a decision and let the call
    /// through anyway — the whole point of the first two stages. Without
    /// this field a report-only log is indistinguishable from an
    /// enforcing one that happened to allow everything.
    pub enforced: bool,
    /// Refused by the rollout rather than by the policy table: the
    /// capability is not in the baseline and the stage is `Enforce`.
    ///
    /// The operator-facing distinction. `enforced && !refused_by_baseline`
    /// is a policy denial and belongs in the policy config; a
    /// `refused_by_baseline` is a migration artefact that disappears
    /// when the extension ships a manifest.
    pub refused_by_baseline: bool,
    /// The capability was not in the committed baseline for this
    /// extension. Only meaningful once a baseline exists; this is what
    /// makes a *new* call visible before it is refused.
    /// The capability is not in the committed baseline for this
    /// extension.
    pub outside_baseline: bool,
}

/// Cap on the in-memory audit ring.
///
/// The observed-capability sets are small and unbounded-safe (12
/// capabilities times the extension count). The per-call audit is not —
/// a long session can make millions of hostcalls — so it is a ring, and
/// the number of dropped entries is reported rather than hidden. A
/// silently truncated audit reads like a short session.
const AUDIT_CAPACITY: usize = 4096;

/// The rollout state for one host: which stage, the committed baseline,
/// and what this run has observed.
/// The two `Mutex` slots are `Arc` so a `Clone` shares them rather than
/// forking a second observation log. The host clones this into the three
/// `'static` gate closures; a copy that kept its own audit ring would make
/// `audit()` report only the tail of the requests, and the rollout's whole
/// job is telling the operator what extensions actually reach for.
#[derive(Debug, Default, Clone)]
pub struct PolicyRollout {
    stage: RolloutStage,
    /// Extension ids that shipped a `manifest.json`. An id in this set
    /// is governed by the snapshot; anything else is a manifest-less
    /// extension and is subject to the stage.
    manifest_ids: HashSet<String>,
    baseline: CapabilityBaseline,
    observed: Arc<Mutex<CapabilityBaseline>>,
    audit: Arc<Mutex<AuditRing>>,
}

#[derive(Debug, Default)]
struct AuditRing {
    entries: Vec<PolicyCheck>,
    dropped: u64,
}

impl PolicyRollout {
    /// The first stage: measure, refuse nothing.
    pub fn report_only() -> Self {
        Self::new(RolloutStage::ReportOnly, CapabilityBaseline::empty())
    }

    /// A rollout at `stage` with a committed `baseline`.
    pub fn new(stage: RolloutStage, baseline: CapabilityBaseline) -> Self {
        Self {
            stage,
            manifest_ids: HashSet::new(),
            baseline,
            observed: Arc::new(Mutex::new(CapabilityBaseline::empty())),
            audit: Arc::new(Mutex::new(AuditRing::default())),
        }
    }

    /// Record which extensions shipped a manifest. Called once, from the
    /// same manifest set the snapshot was compiled from — the two must
    /// agree, or an extension could be governed by the baseline while
    /// the snapshot thinks it declared its capabilities.
    /// Record which extensions shipped a manifest.
    pub fn set_manifest_ids(&mut self, ids: impl IntoIterator<Item = String>) {
        self.manifest_ids = ids.into_iter().collect();
    }

    /// Where in the migration this deployment is.
    pub fn stage(&self) -> RolloutStage {
        self.stage
    }

    /// What this run has observed so far — the input to a reviewed
    /// baseline, not the baseline itself.
    pub fn observed(&self) -> CapabilityBaseline {
        self.observed.lock().expect("observed lock").clone()
    }

    /// The recent policy consultations, oldest first.
    pub fn audit(&self) -> Vec<PolicyCheck> {
        self.audit.lock().expect("audit lock").entries.clone()
    }

    /// How many audit entries were dropped because the ring filled.
    /// How many audit entries the ring dropped.
    pub fn dropped_audit_entries(&self) -> u64 {
        self.audit.lock().expect("audit lock").dropped
    }

    fn push_audit(&self, check: PolicyCheck) {
        let mut ring = self.audit.lock().expect("audit lock");
        if ring.entries.len() == AUDIT_CAPACITY {
            ring.entries.remove(0);
            ring.dropped += 1;
        }
        ring.entries.push(check);
    }

    /// Resolve one hostcall against the stage.
    ///
    /// Returns `Some(reason)` only when the call must actually be
    /// refused. Every path records first, so a refused call still
    /// appears in the observed baseline — otherwise the baseline would
    /// only describe what was allowed, which is the one thing a baseline
    /// must not be.
    /// Resolve one hostcall against the stage.
    pub fn admit(
        &self,
        cap: Capability,
        actor: Option<&str>,
        entry: SnapshotEntry,
    ) -> Option<String> {
        let decision = entry.decision();
        let granted = actor
            .and_then(|id| self.baseline.grants(id))
            .is_some_and(|caps| caps.contains(&cap));
        let manifest_governed = actor.is_some_and(|id| self.manifest_ids.contains(id));
        // Only a manifest-less extension is subject to the stage. An
        // extension that declared its capabilities is governed by the
        // snapshot in every stage — otherwise the rollout would quietly
        // *widen* authority for the extensions that did the work.
        let staged = !manifest_governed;
        let outside_baseline = staged && !granted && !self.baseline.is_empty();

        // Two independent grounds for refusing, deliberately kept apart.
        //
        // `snapshot_enforced` is the policy table doing its job, and it
        // applies in every stage. `baseline_enforced` is the rollout
        // closing the un-measured-extension hole, and it is the only
        // thing the stage controls. Collapsing them — refusing only
        // when `enforced && decision != Allow`, say — reads fine and
        // breaks in two ways at once: it puts the policy table behind
        // a flag, and it makes `Enforce` unable to refuse anything
        // that the permissive fallback allows, which is all 69 of the
        // extensions this rollout is for.
        let snapshot_enforced = decision != PolicyDecision::Allow;
        // Nothing to compare against means nothing to enforce. An empty
        // baseline in `Enforce` would refuse every manifest-less
        // extension on every capability, which is the deny-by-default
        // outcome this rollout exists to postpone.
        let baseline_enforced = self.stage == RolloutStage::Enforce && outside_baseline;
        let enforced = snapshot_enforced || baseline_enforced;

        if let Some(id) = actor {
            self.observed
                .lock()
                .expect("observed lock")
                .observe(id, cap);
        }
        self.push_audit(PolicyCheck {
            extension_id: actor.map(str::to_string),
            capability: cap,
            decision,
            reason: entry.reason(),
            enforced,
            refused_by_baseline: baseline_enforced,
            outside_baseline,
        });

        if !enforced {
            return None;
        }
        let detail = if baseline_enforced {
            format!(
                "manifest-less extension '{}' used capability '{}' ({}) which is outside its recorded baseline",
                actor.unwrap_or("<unknown>"),
                cap.label(),
                entry.reason(),
            )
        } else {
            format!(
                "Capability '{}' denied by policy ({})",
                cap.label(),
                entry.reason()
            )
        };
        Some(detail)
    }
}
