//! Integration coverage for the repair system: all three conflict
//! kinds, candidate selection, and conflict-free resolution.

use pi_extensions::repair::{
    detect_conflict, resolve_conflicts, select_best_candidate, ConflictKind, PatchOp,
    PatchProposal, RepairRisk,
};

fn replace(start: usize, end: usize, text: &str) -> PatchOp {
    PatchOp::Replace {
        start,
        end,
        text: text.to_string(),
    }
}

fn insert(start: usize, text: &str) -> PatchOp {
    PatchOp::Insert {
        start,
        text: text.to_string(),
    }
}

fn proposal(id: &str, ops: Vec<PatchOp>, risk: RepairRisk, score: i32) -> PatchProposal {
    PatchProposal::new(id, ops, risk).with_score(score)
}

#[test]
fn overlapping_spans_conflict() {
    // A replaces [0,10), B replaces [5,15) — they overlap.
    let a = proposal("a", vec![replace(0, 10, "A")], RepairRisk::Cosmetic, 0);
    let b = proposal("b", vec![replace(5, 15, "B")], RepairRisk::Cosmetic, 0);
    assert_eq!(detect_conflict(&a, &b), Some(ConflictKind::Overlap));
}

#[test]
fn disjoint_spans_do_not_overlap() {
    let a = proposal("a", vec![replace(0, 10, "A")], RepairRisk::Cosmetic, 0);
    let b = proposal("b", vec![replace(10, 20, "B")], RepairRisk::Cosmetic, 0);
    // Adjacent, not overlapping.
    assert_ne!(detect_conflict(&a, &b), Some(ConflictKind::Overlap));
}

#[test]
fn conflicting_inserts_at_same_offset_conflict_on_order() {
    // Same offset, different text — an ordering conflict.
    let a = proposal("a", vec![insert(50, "import a;")], RepairRisk::Cosmetic, 0);
    let b = proposal("b", vec![insert(50, "import b;")], RepairRisk::Cosmetic, 0);
    assert_eq!(detect_conflict(&a, &b), Some(ConflictKind::Order));
}

#[test]
fn identical_inserts_at_same_offset_are_not_order_conflicts() {
    // Same offset AND same text — applying both is idempotent.
    let a = proposal("a", vec![insert(50, "import x;")], RepairRisk::Cosmetic, 0);
    let b = proposal("b", vec![insert(50, "import x;")], RepairRisk::Cosmetic, 0);
    assert_ne!(detect_conflict(&a, &b), Some(ConflictKind::Order));
}

#[test]
fn same_span_different_text_is_semantic_conflict() {
    // Identical span, different replacement text — the correct fix
    // depends on surrounding code, so neither is automatically right.
    let a = proposal("a", vec![replace(0, 5, "null")], RepairRisk::Cosmetic, 0);
    let b = proposal("b", vec![replace(0, 5, "\"\"")], RepairRisk::Cosmetic, 0);
    assert_eq!(detect_conflict(&a, &b), Some(ConflictKind::Semantic));
}

#[test]
fn same_span_same_text_is_not_a_conflict() {
    // Two proposals making the identical edit are idempotent.
    let a = proposal("a", vec![replace(0, 5, "null")], RepairRisk::Cosmetic, 0);
    let b = proposal("b", vec![replace(0, 5, "null")], RepairRisk::Cosmetic, 0);
    assert_eq!(detect_conflict(&a, &b), None);
}

#[test]
fn partial_overlap_is_overlap_not_semantic() {
    // Overlapping but not identical spans — arbitration is mechanical.
    let a = proposal("a", vec![replace(0, 10, "A")], RepairRisk::Cosmetic, 0);
    let b = proposal("b", vec![replace(5, 15, "B")], RepairRisk::Cosmetic, 0);
    assert_eq!(detect_conflict(&a, &b), Some(ConflictKind::Overlap));
}

#[test]
fn select_best_candidate_prefers_highest_score() {
    let proposals = vec![
        proposal("low", vec![replace(0, 5, "x")], RepairRisk::Cosmetic, 1),
        proposal(
            "high",
            vec![replace(100, 105, "y")],
            RepairRisk::Cosmetic,
            10,
        ),
        proposal("mid", vec![replace(200, 205, "z")], RepairRisk::Cosmetic, 5),
    ];
    let best = select_best_candidate(&proposals).expect("non-empty");
    assert_eq!(best.id, "high");
}

#[test]
fn select_best_candidate_breaks_ties_on_lower_risk() {
    // Same score, different risk — lower risk wins.
    let proposals = vec![
        proposal("risky", vec![replace(0, 5, "x")], RepairRisk::Risky, 5),
        proposal("safe", vec![replace(10, 15, "y")], RepairRisk::Cosmetic, 5),
    ];
    let best = select_best_candidate(&proposals).expect("non-empty");
    assert_eq!(best.id, "safe");
}

#[test]
fn select_best_candidate_on_empty_returns_none() {
    assert!(select_best_candidate(&[]).is_none());
}

#[test]
fn resolve_conflicts_keeps_highest_score_and_drops_overlap() {
    let proposals = vec![
        proposal("low", vec![replace(0, 10, "A")], RepairRisk::Cosmetic, 1),
        proposal("high", vec![replace(5, 15, "B")], RepairRisk::Cosmetic, 10),
    ];
    let resolved = resolve_conflicts(&proposals);
    assert_eq!(resolved.len(), 1);
    assert_eq!(resolved[0].id, "high");
}

#[test]
fn resolve_conflicts_keeps_all_disjoint_proposals() {
    let proposals = vec![
        proposal("a", vec![replace(0, 10, "A")], RepairRisk::Cosmetic, 1),
        proposal("b", vec![replace(10, 20, "B")], RepairRisk::Cosmetic, 5),
        proposal("c", vec![replace(20, 30, "C")], RepairRisk::Cosmetic, 3),
    ];
    let resolved = resolve_conflicts(&proposals);
    assert_eq!(resolved.len(), 3);
}

#[test]
fn empty_proposal_is_accepted_without_ops() {
    let proposals = vec![
        proposal("empty", vec![], RepairRisk::Cosmetic, 0),
        proposal("real", vec![replace(0, 5, "x")], RepairRisk::Cosmetic, 1),
    ];
    let resolved = resolve_conflicts(&proposals);
    // Both are kept — an empty proposal has no spans, so it never
    // conflicts with anything.
    assert_eq!(resolved.len(), 2);
}
