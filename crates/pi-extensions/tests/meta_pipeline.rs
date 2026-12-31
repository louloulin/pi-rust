//! End-to-end metadata pipeline: directory scan → index → preflight →
//! validation → inclusion → scoring.
//!
//! The point of this file is to prove the meta-capability modules
//! compose — that the types flow between them without a caller
//! re-deriving anything by hand, which is the failure mode when each
//! module is tested only in isolation.

use std::collections::HashMap;
use std::path::PathBuf;

use pi_extensions::capability_manifest::{load_manifest, ValidatedManifest};
use pi_extensions::extension_inclusion::{decide_inclusion, InclusionDecision};
use pi_extensions::extension_index::{build_extension_index, ExtensionKind};
use pi_extensions::extension_license::{classify_from_license_file, LicenseClass};
use pi_extensions::extension_popularity::{PopularitySignal, PopularityTracker};
use pi_extensions::extension_preflight::{preflight, PreflightOptions, PreflightVerdict};
use pi_extensions::extension_scoring::{
    score_extensions, score_extensions_with_weights, sort_by_total, ScoringWeights,
};
use pi_extensions::extension_validation::validate_descriptor;
use pi_extensions::native_runtime::NativeRustExtensionDescriptor;
use pi_extensions::permission_drift::ExtensionPermissionProvenanceStatus;

/// Build a temp directory with one JS extension, one native
/// extension, and a LICENSE file. Returns the directory path.
///
/// The name is `pid + a process-wide counter`, and the counter is the
/// point. Six tests in this binary run in parallel, and the directory used
/// to be named `pid + SystemTime::now().as_nanos()` — which is only
/// microsecond-resolution on the platforms this runs on, so two tests that
/// started in the same tick got *the same directory*. One of them then hit
/// its `remove_dir_all` at the end while the other was still reading, and
/// the survivor failed on `fs::metadata` (index length 0) or on the LICENSE
/// read (`Unknown` instead of `Mit`). It reproduced 3 times in 40 runs of
/// this binary; a counter cannot collide.
fn fixture_dir() -> PathBuf {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let mut dir = std::env::temp_dir();
    dir.push(format!(
        "pi-meta-pipeline-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).expect("mkdir");

    std::fs::write(
        dir.join("greeter.ts"),
        "export default function (pi) { pi.register({}); }",
    )
    .unwrap();
    std::fs::write(dir.join("helper.ts"), "export const x = 1;").unwrap();
    std::fs::write(
        dir.join("native.json"),
        r#"{
            "id": "native-helper",
            "name": "Native Helper",
            "version": "0.2.0",
            "apiVersion": "1",
            "tools": [{ "name": "echo", "description": "Echo text" }],
            "slashCommands": [{ "name": "hello" }]
        }"#,
    )
    .unwrap();
    std::fs::write(
        dir.join("LICENSE"),
        "MIT License\n\nPermission is hereby granted, free of charge...",
    )
    .unwrap();
    dir
}

#[test]
fn full_pipeline_from_directory_to_scores() {
    let dir = fixture_dir();

    // 1. Index — the scan step.
    let paths: Vec<PathBuf> = vec![
        dir.join("greeter.ts"),
        dir.join("helper.ts"),
        dir.join("native.json"),
    ];
    let index = build_extension_index(&paths);
    assert_eq!(index.len(), 3, "all three files should index");

    // 2. Preflight — the load-time gate.
    let opts = PreflightOptions::default();
    let reports: Vec<_> = index
        .iter()
        .map(|e| preflight(&e.source, e.kind, &opts))
        .collect();
    // greeter.ts registers; helper.ts does not (warn, not fail);
    // native.json is a valid descriptor.
    assert_eq!(reports[0].verdict, PreflightVerdict::Pass);
    assert_eq!(reports[1].verdict, PreflightVerdict::Warn);
    assert_eq!(reports[2].verdict, PreflightVerdict::Pass);
    assert!(reports.iter().all(|r| r.ok()), "nothing should hard-fail");

    // 3. Validation — the native descriptor invariants.
    let descriptor: NativeRustExtensionDescriptor =
        serde_json::from_str(&std::fs::read_to_string(dir.join("native.json")).unwrap())
            .expect("descriptor parses");
    validate_descriptor(&descriptor).expect("descriptor is valid");
    assert_eq!(descriptor.tools.len(), 1);
    assert_eq!(descriptor.slash_commands.len(), 1);

    // 4. Inclusion — the environment gate. No manifest.json in this
    //    fixture, so build a manifest that would be denied.
    let manifest_raw = r#"{
        "schema": "pi-extension/v1",
        "capabilities": [{ "capability": "http", "methods": ["get"] }]
    }"#;
    let inner: pi_extensions::capability_manifest::CapabilityManifest =
        serde_json::from_str(manifest_raw).unwrap();
    let validated = ValidatedManifest {
        source: dir.join("manifest.json"),
        inner,
    };
    let mut env = HashMap::new();
    assert_eq!(
        decide_inclusion(&validated, &env),
        InclusionDecision::Include
    );
    env.insert("PI_NO_NETWORK".into(), "1".into());
    assert!(matches!(
        decide_inclusion(&validated, &env),
        InclusionDecision::Deny(_)
    ));

    // 5. Scoring — the final ranking.
    let mut popularity = HashMap::new();
    popularity.insert("greeter".to_string(), 0.9);
    popularity.insert("helper".to_string(), 0.1);
    let mut provenance = HashMap::new();
    provenance.insert(
        "greeter".to_string(),
        ExtensionPermissionProvenanceStatus::PublisherVerified,
    );
    provenance.insert(
        "native-helper".to_string(),
        ExtensionPermissionProvenanceStatus::Unsigned,
    );

    let mut scores = score_extensions(&index, &popularity, &provenance);
    sort_by_total(&mut scores);
    assert_eq!(scores[0].extension_id, "greeter", "verified + popular wins");

    // 6. Popularity feedback — the loop that feeds step 5.
    let mut tracker = PopularityTracker::default();
    tracker.record("greeter", PopularitySignal::Load);
    tracker.record("greeter", PopularitySignal::Invoke);
    let snapshot = tracker.snapshot();
    assert!(snapshot["greeter"] > 0.0);

    // 7. License — the classification side channel.
    assert_eq!(classify_from_license_file(&dir), LicenseClass::Mit);

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn index_kinds_and_ids_survive_the_pipeline() {
    let dir = fixture_dir();
    let paths: Vec<PathBuf> = vec![dir.join("greeter.ts"), dir.join("native.json")];
    let index = build_extension_index(&paths);

    let js = index
        .iter()
        .find(|e| e.kind == ExtensionKind::Js)
        .expect("one js entry");
    assert_eq!(js.id, "greeter");

    let native = index
        .iter()
        .find(|e| e.kind == ExtensionKind::Native)
        .expect("one native entry");
    assert_eq!(native.id, "native");

    // Entries with no manifest are marked as such and score lower on
    // freshness, which is the signal the scoring layer consumes.
    assert!(!js.has_manifest);
    assert!(js.manifest_schema.is_none());

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn preflight_rejects_a_broken_native_descriptor() {
    let mut dir = std::env::temp_dir();
    dir.push(format!("pi-meta-broken-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    // Empty id — fails validation.
    std::fs::write(
        dir.join("bad.json"),
        r#"{"id":"","name":"x","version":"1","apiVersion":"1"}"#,
    )
    .unwrap();

    let opts = PreflightOptions::default();
    let report = preflight(&dir.join("bad.json"), ExtensionKind::Native, &opts);
    assert_eq!(report.verdict, PreflightVerdict::Fail);
    assert!(!report.ok());

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn manifest_loader_feeds_inclusion_directly() {
    let mut dir = std::env::temp_dir();
    dir.push(format!("pi-meta-manifest-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("manifest.json"),
        r#"{
            "schema": "pi-extension/v1",
            "capabilities": [{ "capability": "exec", "methods": ["run"], "risk_tier": "high" }]
        }"#,
    )
    .unwrap();

    let loaded = load_manifest(&dir).expect("load should succeed");
    let validated = loaded.expect("manifest present");
    assert_eq!(validated.inner.capabilities.len(), 1);

    // A risk ceiling below the declared tier denies inclusion.
    let mut env = HashMap::new();
    env.insert("PI_RISK_TIER_MAX".into(), "medium".into());
    assert!(matches!(
        decide_inclusion(&validated, &env),
        InclusionDecision::Deny(_)
    ));

    // Raising the ceiling admits it.
    let mut permissive = HashMap::new();
    permissive.insert("PI_RISK_TIER_MAX".into(), "high".into());
    assert_eq!(
        decide_inclusion(&validated, &permissive),
        InclusionDecision::Include
    );

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn scoring_weights_change_the_ranking() {
    let mut dir = std::env::temp_dir();
    dir.push(format!("pi-meta-weights-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("a.ts"), "export default function(pi){}").unwrap();
    std::fs::write(dir.join("b.ts"), "export default function(pi){}").unwrap();

    let paths = vec![dir.join("a.ts"), dir.join("b.ts")];
    let index = build_extension_index(&paths);

    let mut popularity = HashMap::new();
    popularity.insert("a".to_string(), 1.0);
    let mut provenance = HashMap::new();
    provenance.insert(
        "b".to_string(),
        ExtensionPermissionProvenanceStatus::PublisherVerified,
    );

    // Trust-heavy weights favour the verified extension.
    let trust_heavy = ScoringWeights {
        popularity: 0.0,
        freshness: 0.0,
        trust: 1.0,
    };
    let mut trust_first =
        score_extensions_with_weights(&index, &popularity, &provenance, &trust_heavy);
    sort_by_total(&mut trust_first);
    assert_eq!(trust_first[0].extension_id, "b");

    // Popularity-heavy weights favour the popular one.
    let pop_heavy = ScoringWeights {
        popularity: 1.0,
        freshness: 0.0,
        trust: 0.0,
    };
    let mut pop_first = score_extensions_with_weights(&index, &popularity, &provenance, &pop_heavy);
    sort_by_total(&mut pop_first);
    assert_eq!(pop_first[0].extension_id, "a");

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn invalid_descriptor_is_rejected_by_the_validation_gate() {
    let raw = r#"{
        "id": "dup",
        "name": "Dup",
        "version": "1.0.0",
        "apiVersion": "1",
        "tools": [
            { "name": "same", "description": "one" },
            { "name": "same", "description": "two" }
        ]
    }"#;
    let d: NativeRustExtensionDescriptor = serde_json::from_str(raw).unwrap();
    let err = validate_descriptor(&d).expect_err("duplicate tool name must fail");
    assert_eq!(err.label(), "duplicate_tool_name");
}
