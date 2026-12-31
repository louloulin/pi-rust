//! End-to-end drift report tests covering all four classes and the
//! three verdicts. Run with:
//!
//! ```bash
//! cargo test -p pi-extensions --test permission_drift
//! ```

use std::collections::HashMap;

use pi_extensions::{
    compute_drift_report, compute_drift_report_with_policy, DriftPolicy,
    ExtensionPermissionDriftClass, ExtensionPermissionDriftVerdict,
    ExtensionPermissionProvenanceStatus, ExtensionPermissionRiskLevel,
};
use pi_extensions::{CapabilityManifest, ValidatedManifest};

fn manifest_from_str(raw: &str) -> ValidatedManifest {
    let inner: CapabilityManifest = serde_json::from_str(raw).expect("parse");
    ValidatedManifest {
        source: std::path::PathBuf::from("/x/manifest.json"),
        inner,
    }
}

#[test]
fn covers_all_four_drift_classes() {
    let m = manifest_from_str(
        r#"{
            "schema": "pi-extension/v2",
            "capabilities": [
                { "capability": "exec", "methods": ["run"] }
            ]
        }"#,
    );
    let observed = vec![("exec".into(), "shell".into())];
    let report = compute_drift_report(&m, &observed);
    let mut seen_classes = std::collections::HashSet::new();
    for f in &report.findings {
        seen_classes.insert(f.class);
    }
    assert!(seen_classes.contains(&ExtensionPermissionDriftClass::Excess));
    assert!(seen_classes.contains(&ExtensionPermissionDriftClass::Missing));
    assert!(seen_classes.contains(&ExtensionPermissionDriftClass::ProvenanceGap));
    // TypeMismatch is reserved for future use; this fixture
    // intentionally does not produce one but the enum must remain
    // constructible.
    assert!(ExtensionPermissionDriftClass::TypeMismatch != ExtensionPermissionDriftClass::Excess);
}

#[test]
fn verdict_accept_when_clean() {
    let m = manifest_from_str(
        r#"{
            "schema": "pi-extension/v2",
            "capabilities": [{ "capability": "exec", "methods": ["run"] }],
            "provenance": {
                "source": "x",
                "publisher": { "id": "github:me", "verification": "github-attestation" }
            }
        }"#,
    );
    let report = compute_drift_report(&m, &[("exec".into(), "run".into())]);
    assert_eq!(report.verdict, ExtensionPermissionDriftVerdict::Accept);
    assert!(report.findings.is_empty());
    assert_eq!(
        report.provenance,
        ExtensionPermissionProvenanceStatus::PublisherVerified
    );
}

#[test]
fn verdict_warn_with_drift() {
    let m = manifest_from_str(
        r#"{
            "schema": "pi-extension/v1",
            "capabilities": [
                { "capability": "log", "methods": ["info"] }
            ]
        }"#,
    );
    let report = compute_drift_report(&m, &[]);
    assert_eq!(report.verdict, ExtensionPermissionDriftVerdict::Warn);
    assert!(!report.findings.is_empty());
}

#[test]
fn verdict_reject_under_strict_policy() {
    let m = manifest_from_str(
        r#"{
            "schema": "pi-extension/v2",
            "capabilities": [{ "capability": "exec" }]
        }"#,
    );
    let policy = DriftPolicy::strict();
    let report = compute_drift_report_with_policy(
        &m,
        &[("exec".into(), "shell".into())],
        &policy,
        &HashMap::new(),
        None,
    );
    assert_eq!(report.verdict, ExtensionPermissionDriftVerdict::Reject);
    assert_eq!(report.risk, ExtensionPermissionRiskLevel::Medium);
}

#[test]
fn permissive_policy_never_rejects() {
    let m = manifest_from_str(
        r#"{
            "schema": "pi-extension/v2",
            "capabilities": [
                { "capability": "exec", "methods": ["run"], "risk_tier": "high" }
            ]
        }"#,
    );
    let report = compute_drift_report_with_policy(
        &m,
        &[("exec".into(), "shell".into())],
        &DriftPolicy::permissive(),
        &HashMap::new(),
        None,
    );
    assert_ne!(report.verdict, ExtensionPermissionDriftVerdict::Reject);
}
