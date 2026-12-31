//! Structured permission drift report.
//!
//! Mirrors the [`ExtensionPermissionDriftReport`] enum family from
//! the `pi_agent_rust` reference implementation. Builds on the
//! coarse-grained [`crate::capability_manifest::DriftReport`] by
//! classifying each drift class, attaching a risk level and a
//! provenance status, and emitting a verdict that loaders can act on.
//!
//! ## Drift classes
//!
//! | Class           | Meaning                                                     |
//! |-----------------|-------------------------------------------------------------|
//! | `Excess`        | Extension called a `(capability, method)` not in manifest   |
//! | `Missing`       | Extension declared but never called                        |
//! | `TypeMismatch`  | Method kind disagrees with declared capability kind         |
//! | `ProvenanceGap` | v2 manifest missing or unsigned provenance                  |
//!
//! ## Verdict
//!
//! - `Accept` — no drift detected.
//! - `Warn`   — drift exists but risk is low/medium; loader proceeds
//!   with a tracing event.
//! - `Reject` — drift implies privilege escalation (Excess + high/critical
//!   risk) or provenance is unsigned in a strict host.

use std::collections::HashMap;

use crate::capability_manifest::{
    is_v2, CapabilityManifest, CapabilityPublisherAttestation, ValidatedManifest,
    MANIFEST_SCHEMA_V2,
};
use crate::compatibility_scanner::CompatLedger;

/// Classification of a single drift finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
/// The four ways a manifest can disagree with behaviour.
pub enum ExtensionPermissionDriftClass {
    /// Extension called a `(capability, method)` not in the manifest.
    /// The extension called something the manifest never declared.
    Excess,
    /// Extension declared a `(capability, method)` it never called.
    /// The manifest declared something the extension never called.
    Missing,
    /// Method kind disagrees with declared capability kind.
    /// Declared, but with a different type than what was observed.
    TypeMismatch,
    /// v2 manifest missing or unsigned provenance.
    /// Declared, but without the v2 provenance needed to trust it.
    ProvenanceGap,
}

impl ExtensionPermissionDriftClass {}

/// Severity classification. The four values mirror
/// `pi_agent_rust::ExtensionPermissionRiskLevel`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
/// How much an unchecked excess call is worth.
pub enum ExtensionPermissionRiskLevel {
    /// Read-only capability.
    Low,
    /// Local mutation.
    Medium,
    /// Network or process execution.
    High,
    /// Credential access or arbitrary code execution.
    Critical,
}

impl ExtensionPermissionRiskLevel {
    fn from_str(s: &str) -> Self {
        match s.to_ascii_lowercase().as_str() {
            "low" => ExtensionPermissionRiskLevel::Low,
            "high" => ExtensionPermissionRiskLevel::High,
            "critical" => ExtensionPermissionRiskLevel::Critical,
            _ => ExtensionPermissionRiskLevel::Medium,
        }
    }

    fn label(&self) -> &'static str {
        match self {
            ExtensionPermissionRiskLevel::Low => "low",
            ExtensionPermissionRiskLevel::Medium => "medium",
            ExtensionPermissionRiskLevel::High => "high",
            ExtensionPermissionRiskLevel::Critical => "critical",
        }
    }
}

/// Source-of-trust classification. Mirrors
/// `pi_agent_rust::ExtensionPermissionProvenanceStatus`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
/// How far the manifest's signature chain goes.
pub enum ExtensionPermissionProvenanceStatus {
    /// No `provenance` block in a v2 manifest.
    /// No attestation at all.
    Unsigned,
    /// `provenance.publisher.verification` starts with `"self-"`.
    /// Signed by a key the extension supplied itself.
    SelfSigned,
    /// `provenance.publisher.verification` matches a known host-trusted label.
    /// The publisher's key is known to the host.
    PublisherVerified,
    /// `provenance.publisher.verification` is `"tofu"` and a hash is on file.
    /// Pinned on first use (trust-on-first-use).
    TofuVerified,
}

impl ExtensionPermissionProvenanceStatus {
    fn label(&self) -> &'static str {
        match self {
            ExtensionPermissionProvenanceStatus::Unsigned => "unsigned",
            ExtensionPermissionProvenanceStatus::SelfSigned => "self_signed",
            ExtensionPermissionProvenanceStatus::PublisherVerified => "publisher_verified",
            ExtensionPermissionProvenanceStatus::TofuVerified => "tofu_verified",
        }
    }
}

/// What the loader should do given the drift report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// What the host should do about a report.
pub enum ExtensionPermissionDriftVerdict {
    /// Load it.
    Accept,
    /// Load it, but say so.
    Warn,
    /// Refuse the load.
    Reject,
}

impl ExtensionPermissionDriftVerdict {
    fn label(&self) -> &'static str {
        match self {
            ExtensionPermissionDriftVerdict::Accept => "accept",
            ExtensionPermissionDriftVerdict::Warn => "warn",
            ExtensionPermissionDriftVerdict::Reject => "reject",
        }
    }
}

/// One drift finding: a class plus a `(capability, method)` tuple.
#[derive(Debug, Clone, PartialEq, Eq)]
/// One concrete disagreement, with enough context to act on.
pub struct DriftFinding {
    /// Which drift class this finding belongs to.
    pub class: ExtensionPermissionDriftClass,
    /// Capability the extension used.
    pub capability: String,
    /// Method within that capability.
    pub method: String,
}

impl DriftFinding {
    fn excess(cap: String, method: String) -> Self {
        Self {
            class: ExtensionPermissionDriftClass::Excess,
            capability: cap,
            method,
        }
    }

    fn missing(cap: String, method: String) -> Self {
        Self {
            class: ExtensionPermissionDriftClass::Missing,
            capability: cap,
            method,
        }
    }

    fn provenance_gap(cap: String, method: String) -> Self {
        Self {
            class: ExtensionPermissionDriftClass::ProvenanceGap,
            capability: cap,
            method,
        }
    }
}

/// Full drift report: findings + derived risk + verdict.
#[derive(Debug, Clone, PartialEq, Eq)]
/// The full verdict on one extension's manifest.
pub struct ExtensionPermissionDriftReport {
    /// Every finding the scan produced.
    pub findings: Vec<DriftFinding>,
    /// Aggregate risk level across `findings`.
    pub risk: ExtensionPermissionRiskLevel,
    /// Where the declared permissions came from.
    pub provenance: ExtensionPermissionProvenanceStatus,
    /// The decision the host reached about this extension.
    pub verdict: ExtensionPermissionDriftVerdict,
}

impl ExtensionPermissionDriftReport {
    /// Whether the manifest and the observed calls agree.
    pub fn is_empty(&self) -> bool {
        self.findings.is_empty()
    }

    /// Findings whose class equals `class`, in scan order.
    pub fn findings_by_class(
        &self,
        class: ExtensionPermissionDriftClass,
    ) -> impl Iterator<Item = &DriftFinding> {
        self.findings.iter().filter(move |f| f.class == class)
    }

    /// Compact one-line summary for tracing.
    pub fn summary(&self) -> String {
        format!(
            "verdict={} risk={} provenance={} findings={}",
            self.verdict.label(),
            self.risk.label(),
            self.provenance.label(),
            self.findings.len()
        )
    }
}

/// Configuration knobs for the drift computation. Mirrors
/// `pi_agent_rust::ExtensionPolicy`.
#[derive(Debug, Clone)]
pub struct DriftPolicy {
    /// When true, an unsigned v2 manifest is `Reject`; otherwise `Warn`.
    pub manifest_strict: bool,
    /// When true, an `Excess` finding forces `Reject` regardless of risk.
    pub excess_is_reject: bool,
}

impl Default for DriftPolicy {
    fn default() -> Self {
        // Default matches upstream pi_agent_rust: excess calls are
        // always a hard `Reject`, but unsigned v2 manifests downgrade
        // to `Warn`. Opt into stricter unsigned handling via
        // [`DriftPolicy::strict`].
        Self {
            manifest_strict: false,
            excess_is_reject: true,
        }
    }
}

impl DriftPolicy {
    /// Strict policy: unsigned v2 + excess calls both `Reject`.
    pub fn strict() -> Self {
        Self {
            manifest_strict: true,
            excess_is_reject: true,
        }
    }

    /// Permissive policy: drift produces `Warn` only; never `Reject`.
    pub fn permissive() -> Self {
        Self {
            manifest_strict: false,
            excess_is_reject: false,
        }
    }
}

/// Compute a structured drift report from a validated manifest and the
/// observed `(capability, method)` tuples.
/// Compare a manifest against observed calls under the default policy.
pub fn compute_drift_report(
    manifest: &ValidatedManifest,
    observed: &[(String, String)],
) -> ExtensionPermissionDriftReport {
    compute_drift_report_with_policy(
        manifest,
        observed,
        &DriftPolicy::default(),
        &HashMap::new(),
        None,
    )
}

/// Same as [`compute_drift_report`], but with a custom policy and an
/// optional compat-ledger cross-check.
/// Same, with the policy stated explicitly.
pub fn compute_drift_report_with_policy(
    manifest: &ValidatedManifest,
    observed: &[(String, String)],
    policy: &DriftPolicy,
    tofu_hashes: &HashMap<String, String>,
    ledger: Option<&CompatLedger>,
) -> ExtensionPermissionDriftReport {
    let mut findings = Vec::new();

    // ---- declared vs observed ----
    let declared: std::collections::HashSet<(String, String)> = manifest
        .inner
        .capabilities
        .iter()
        .flat_map(|c| {
            let cap = c.capability.clone();
            if c.methods.is_empty() {
                observed
                    .iter()
                    .filter(|(cap_used, _)| cap_used == &cap)
                    .cloned()
                    .collect::<Vec<_>>()
            } else {
                c.methods.iter().map(|m| (cap.clone(), m.clone())).collect()
            }
        })
        .collect();

    let used_set: std::collections::HashSet<(String, String)> = observed.iter().cloned().collect();

    for (cap, method) in used_set.difference(&declared) {
        findings.push(DriftFinding::excess(cap.clone(), method.clone()));
    }
    for (cap, method) in declared.difference(&used_set) {
        findings.push(DriftFinding::missing(cap.clone(), method.clone()));
    }

    // ---- compat-ledger cross-check ----
    if let Some(ledger) = ledger {
        let declared_caps: std::collections::HashSet<&str> = manifest
            .inner
            .capabilities
            .iter()
            .map(|c| c.capability.as_str())
            .collect();
        if ledger.has_dangerous()
            && !declared_caps.contains("exec")
            && !declared_caps.contains("fs")
        {
            findings.push(DriftFinding::provenance_gap(
                "compat".into(),
                "dangerous_ledger_undeclared".into(),
            ));
        }
    }

    // ---- risk ----
    let risk = max_declared_risk(&manifest.inner);

    // ---- provenance ----
    let provenance = classify_provenance(&manifest.inner, tofu_hashes);

    // ---- provenance gap findings ----
    if matches!(provenance, ExtensionPermissionProvenanceStatus::Unsigned) && is_v2(&manifest.inner)
    {
        findings.push(DriftFinding::provenance_gap(
            "manifest".into(),
            "v2_unsigned".into(),
        ));
    }

    // ---- verdict ----
    let verdict = decide_verdict(&findings, risk, provenance, policy);

    ExtensionPermissionDriftReport {
        findings,
        risk,
        provenance,
        verdict,
    }
}

fn max_declared_risk(manifest: &CapabilityManifest) -> ExtensionPermissionRiskLevel {
    manifest
        .capabilities
        .iter()
        .map(|c| {
            c.risk_tier
                .as_deref()
                .map(ExtensionPermissionRiskLevel::from_str)
                .unwrap_or(ExtensionPermissionRiskLevel::Medium)
        })
        .max()
        .unwrap_or(ExtensionPermissionRiskLevel::Low)
}

fn classify_provenance(
    manifest: &CapabilityManifest,
    tof_hashes: &HashMap<String, String>,
) -> ExtensionPermissionProvenanceStatus {
    let Some(prov) = &manifest.provenance else {
        return ExtensionPermissionProvenanceStatus::Unsigned;
    };
    let Some(publisher) = &prov.publisher else {
        return ExtensionPermissionProvenanceStatus::Unsigned;
    };
    classify_publisher(publisher, prov.integrity.as_ref(), manifest, tof_hashes)
}

fn classify_publisher(
    publisher: &CapabilityPublisherAttestation,
    integrity: Option<&crate::capability_manifest::CapabilityIntegrityAttestation>,
    manifest: &CapabilityManifest,
    tof_hashes: &HashMap<String, String>,
) -> ExtensionPermissionProvenanceStatus {
    match publisher.verification.as_str() {
        v if v.starts_with("self-") => ExtensionPermissionProvenanceStatus::SelfSigned,
        "tofu" => match (integrity, tof_hashes.get(&publisher.id)) {
            (Some(attest), Some(stored)) if attest.sha256 == *stored => {
                ExtensionPermissionProvenanceStatus::TofuVerified
            }
            _ => ExtensionPermissionProvenanceStatus::SelfSigned,
        },
        "github-attestation" | "npm-attestation" | "publisher-verified" => {
            ExtensionPermissionProvenanceStatus::PublisherVerified
        }
        _ if !manifest.schema.is_empty() && manifest.schema != MANIFEST_SCHEMA_V2 => {
            // v1 manifests can't carry provenance semantically.
            ExtensionPermissionProvenanceStatus::Unsigned
        }
        _ => ExtensionPermissionProvenanceStatus::SelfSigned,
    }
}

fn decide_verdict(
    findings: &[DriftFinding],
    risk: ExtensionPermissionRiskLevel,
    provenance: ExtensionPermissionProvenanceStatus,
    policy: &DriftPolicy,
) -> ExtensionPermissionDriftVerdict {
    let has_excess = findings
        .iter()
        .any(|f| f.class == ExtensionPermissionDriftClass::Excess);
    let has_provenance_gap = findings
        .iter()
        .any(|f| f.class == ExtensionPermissionDriftClass::ProvenanceGap);

    if policy.excess_is_reject && has_excess {
        return ExtensionPermissionDriftVerdict::Reject;
    }
    if policy.manifest_strict && has_provenance_gap {
        return ExtensionPermissionDriftVerdict::Reject;
    }
    // The implicit "excess + high/critical risk" rejection is
    // suppressed under the permissive policy: that policy exists
    // exactly so a host that has audited the extension may opt out
    // of the default-deny behaviour.
    let excess_risk_rejects = has_excess
        && matches!(
            risk,
            ExtensionPermissionRiskLevel::High | ExtensionPermissionRiskLevel::Critical
        );
    if excess_risk_rejects && !policy_is_permissive(policy) {
        return ExtensionPermissionDriftVerdict::Reject;
    }
    if matches!(provenance, ExtensionPermissionProvenanceStatus::Unsigned)
        && is_strict_observed(findings)
        && policy.manifest_strict
    {
        return ExtensionPermissionDriftVerdict::Reject;
    }

    if findings.is_empty() {
        ExtensionPermissionDriftVerdict::Accept
    } else {
        ExtensionPermissionDriftVerdict::Warn
    }
}

fn policy_is_permissive(policy: &DriftPolicy) -> bool {
    !policy.manifest_strict && !policy.excess_is_reject
}

fn is_strict_observed(findings: &[DriftFinding]) -> bool {
    findings.iter().any(|f| {
        matches!(
            f.class,
            ExtensionPermissionDriftClass::Excess | ExtensionPermissionDriftClass::TypeMismatch
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn validated(raw: &str) -> ValidatedManifest {
        let inner: CapabilityManifest = serde_json::from_str(raw).expect("parse");
        ValidatedManifest {
            source: PathBuf::from("/x/manifest.json"),
            inner,
        }
    }

    #[test]
    fn accepts_clean_manifest() {
        let m = validated(
            r#"{
                "schema": "pi-extension/v1",
                "capabilities": [
                    { "capability": "exec", "methods": ["run"], "risk_tier": "low" }
                ]
            }"#,
        );
        let report = compute_drift_report(&m, &[("exec".into(), "run".into())]);
        assert_eq!(report.verdict, ExtensionPermissionDriftVerdict::Accept);
        assert!(report.findings.is_empty());
        assert_eq!(report.risk, ExtensionPermissionRiskLevel::Low);
    }

    #[test]
    fn detects_excess_class() {
        let m = validated(
            r#"{
                "schema": "pi-extension/v1",
                "capabilities": [{ "capability": "exec", "methods": ["run"] }]
            }"#,
        );
        let report = compute_drift_report(
            &m,
            &[
                ("exec".into(), "run".into()),
                ("exec".into(), "shell".into()),
            ],
        );
        let excess: Vec<_> = report
            .findings_by_class(ExtensionPermissionDriftClass::Excess)
            .collect();
        assert_eq!(excess.len(), 1);
        assert_eq!(excess[0].method, "shell");
        // Default policy: excess → Reject (any undeclared method).
        assert_eq!(report.verdict, ExtensionPermissionDriftVerdict::Reject);
    }

    #[test]
    fn detects_missing_class() {
        let m = validated(
            r#"{
                "schema": "pi-extension/v1",
                "capabilities": [
                    { "capability": "exec", "methods": ["run", "shell"] }
                ]
            }"#,
        );
        let report = compute_drift_report(&m, &[("exec".into(), "run".into())]);
        let missing: Vec<_> = report
            .findings_by_class(ExtensionPermissionDriftClass::Missing)
            .collect();
        assert_eq!(missing.len(), 1);
        assert_eq!(missing[0].method, "shell");
    }

    #[test]
    fn detects_provenance_gap_for_unsigned_v2() {
        let m = validated(
            r#"{
                "schema": "pi-extension/v2",
                "capabilities": [{ "capability": "exec", "methods": ["run"] }]
            }"#,
        );
        let report = compute_drift_report(&m, &[("exec".into(), "run".into())]);
        let gaps: Vec<_> = report
            .findings_by_class(ExtensionPermissionDriftClass::ProvenanceGap)
            .collect();
        assert_eq!(gaps.len(), 1, "v2 unsigned must yield provenance gap");
        assert_eq!(
            report.provenance,
            ExtensionPermissionProvenanceStatus::Unsigned
        );
    }

    #[test]
    fn strict_policy_rejects_unsigned_v2() {
        let m = validated(
            r#"{
                "schema": "pi-extension/v2",
                "capabilities": [{ "capability": "exec", "methods": ["run"] }]
            }"#,
        );
        let policy = DriftPolicy::strict();
        let report = compute_drift_report_with_policy(
            &m,
            &[("exec".into(), "run".into())],
            &policy,
            &HashMap::new(),
            None,
        );
        assert_eq!(report.verdict, ExtensionPermissionDriftVerdict::Reject);
    }

    #[test]
    fn publisher_verified_classification() {
        let m = validated(
            r#"{
                "schema": "pi-extension/v2",
                "capabilities": [{ "capability": "exec" }],
                "provenance": {
                    "source": "x",
                    "publisher": { "id": "github:me", "verification": "github-attestation" }
                }
            }"#,
        );
        let report = compute_drift_report(&m, &[]);
        assert_eq!(
            report.provenance,
            ExtensionPermissionProvenanceStatus::PublisherVerified
        );
    }

    #[test]
    fn tof_verified_when_hash_matches() {
        let m = validated(
            r#"{
                "schema": "pi-extension/v2",
                "capabilities": [{ "capability": "exec" }],
                "provenance": {
                    "source": "x",
                    "integrity": { "sha256": "deadbeef" },
                    "publisher": { "id": "github:me", "verification": "tofu" }
                }
            }"#,
        );
        let mut tof = HashMap::new();
        tof.insert("github:me".to_string(), "deadbeef".to_string());
        let report = compute_drift_report_with_policy(&m, &[], &DriftPolicy::default(), &tof, None);
        assert_eq!(
            report.provenance,
            ExtensionPermissionProvenanceStatus::TofuVerified
        );
    }

    #[test]
    fn excess_with_high_risk_is_reject() {
        let m = validated(
            r#"{
                "schema": "pi-extension/v1",
                "capabilities": [
                    { "capability": "exec", "methods": ["run"], "risk_tier": "high" }
                ]
            }"#,
        );
        let report = compute_drift_report(
            &m,
            &[
                ("exec".into(), "run".into()),
                ("exec".into(), "shell".into()),
            ],
        );
        assert_eq!(report.verdict, ExtensionPermissionDriftVerdict::Reject);
    }

    #[test]
    fn summary_format_is_stable() {
        let m = validated(
            r#"{
                "schema": "pi-extension/v1",
                "capabilities": [{ "capability": "exec" }]
            }"#,
        );
        let report = compute_drift_report(&m, &[]);
        let s = report.summary();
        assert!(s.starts_with("verdict="));
        assert!(s.contains("provenance=unsigned"));
    }
}
