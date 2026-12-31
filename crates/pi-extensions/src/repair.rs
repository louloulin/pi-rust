//! AST/source patch repair system.
//!
//! Mirrors `pi_agent_rust::extension_repair` (PatchProposal /
//! ConflictKind / select_best_candidate / resolve_conflicts) but
//! operates on plain `(start_offset, end_offset)` byte ranges rather
//! than full AST nodes. This keeps the dependency footprint small
//! while still supporting the conflict resolution API the loader
//! hooks need.
//!
//! ## Why not ast-grep here?
//!
//! The upstream reference implementation uses `ast-grep-core` for
//! full semantic matching. That dependency is heavyweight and only
//! matters when extensions ship unparsed `Eval`-tagged source. The
//! common case — repairing a known-undefined identifier import or
//! a method signature mismatch — is fully covered by byte-range
//! patches. If a future stage needs full AST matching, add
//! `ast-grep-core` then and reuse the same `PatchProposal` data
//! model.

use serde::{Deserialize, Serialize};

/// One atomic edit. `start` and `end` are byte offsets into the
/// extension's source file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PatchOp {
    /// Replace `[start, end)` with `text`.
    Replace {
        /// First byte offset replaced.
        start: usize,
        /// One past the last byte offset replaced.
        end: usize,
        /// Replacement source text.
        text: String,
    },
    /// Insert `text` at `start` (does not delete anything).
    /// Insert `text` at `start`, deleting nothing.
    Insert {
        /// Byte offset to insert at.
        start: usize,
        /// Text to insert.
        text: String,
    },
    /// Delete `[start, end)`.
    Delete {
        /// First byte offset deleted.
        start: usize,
        /// One past the last byte offset deleted.
        end: usize,
    },
}

impl PatchOp {
    /// Bytes affected by this op, in `[start, end)` form.
    /// The byte range this op touches.
    pub fn span(&self) -> (usize, usize) {
        match self {
            PatchOp::Replace { start, end, .. } => (*start, *end),
            PatchOp::Insert { start, .. } => (*start, *start),
            PatchOp::Delete { start, end } => (*start, *end),
        }
    }

    /// Human-readable label for tracing.
    /// Short name for tracing.
    pub fn kind(&self) -> &'static str {
        match self {
            PatchOp::Replace { .. } => "replace",
            PatchOp::Insert { .. } => "insert",
            PatchOp::Delete { .. } => "delete",
        }
    }
}

/// Risk classification. Mirrors `pi_agent_rust::RepairRisk`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RepairRisk {
    /// Cosmetic — does not change behaviour.
    /// Does not change behaviour.
    Cosmetic,
    /// Behaviour tweak but no semantic shift.
    /// Tweaks behaviour without a semantic shift.
    Behavioural,
    /// Possible runtime regression if misapplied.
    /// Could regress at runtime if misapplied.
    Risky,
}

/// One repair proposal: a list of patch ops + a risk tag + a numeric
/// score for `select_best_candidate`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatchProposal {
    /// Identifier the loader uses to refer to this proposal.
    pub id: String,
    /// Ordered edits to apply to the source.
    pub ops: Vec<PatchOp>,
    /// How dangerous the host judges this proposal to be.
    pub risk: RepairRisk,
    /// Higher = better. Loaders pick the highest-scoring proposal when
    /// two proposals both fix the same drift.
    pub score: i32,
}

impl PatchProposal {
    /// A proposal with no score yet.
    pub fn new(id: impl Into<String>, ops: Vec<PatchOp>, risk: RepairRisk) -> Self {
        Self {
            id: id.into(),
            ops,
            risk,
            score: 0,
        }
    }

    /// Set the numeric priority and return self.
    pub fn with_score(mut self, score: i32) -> Self {
        self.score = score;
        self
    }

    /// Whether the proposal would change nothing.
    pub fn is_empty(&self) -> bool {
        self.ops.is_empty()
    }
}

/// Classification of two proposals that disagree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ConflictKind {
    /// Two ops touch overlapping byte ranges.
    Overlap,
    /// Two ops insert at the same offset with conflicting content.
    /// Two inserts at one offset with different text.
    Order,
    /// Both proposals target the same intent but with incompatible
    /// payloads (e.g. one replaces with `null`, the other with `""`).
    /// Same span, different replacement — only one can be right.
    Semantic,
}

impl ConflictKind {
    /// Stable name for logs and test assertions.
    pub fn label(&self) -> &'static str {
        match self {
            ConflictKind::Overlap => "overlap",
            ConflictKind::Order => "order",
            ConflictKind::Semantic => "semantic",
        }
    }
}

/// Detect whether two proposals conflict. Returns `None` when they
/// can both be applied safely.
pub fn detect_conflict(a: &PatchProposal, b: &PatchProposal) -> Option<ConflictKind> {
    // Order matters: `Semantic` is the most specific diagnosis and is
    // a strict subset of the byte-overlap case (same span, different
    // text), so it must be tested first or `Overlap` would shadow it.
    if proposals_conflict_semantically(a, b) {
        return Some(ConflictKind::Semantic);
    }
    if proposals_overlap(a, b) {
        return Some(ConflictKind::Overlap);
    }
    if proposals_collide_on_insert(a, b) {
        return Some(ConflictKind::Order);
    }
    None
}

/// Apply proposals in score-descending order, dropping any that
/// conflict with an already-accepted proposal. Returns the proposals
/// that survived, in application order.
pub fn resolve_conflicts(proposals: &[PatchProposal]) -> Vec<&PatchProposal> {
    let mut accepted: Vec<&PatchProposal> = Vec::new();
    let mut accepted_spans: Vec<(usize, usize)> = Vec::new();
    let mut sorted: Vec<&PatchProposal> = proposals.iter().collect();
    sorted.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then_with(|| a.risk.cmp(&b.risk))
            .then_with(|| a.id.cmp(&b.id))
    });
    for p in sorted {
        if p.ops.iter().any(|op| {
            let (s, e) = op.span();
            accepted_spans
                .iter()
                .any(|(as_, ae)| ranges_overlap((s, e), (*as_, *ae)))
        }) {
            continue;
        }
        for op in &p.ops {
            let (s, e) = op.span();
            accepted_spans.push((s, e));
        }
        accepted.push(p);
    }
    accepted
}

/// Pick the highest-scoring proposal (ties broken by lower risk, then
/// by id). Returns `None` when the input is empty.
pub fn select_best_candidate(proposals: &[PatchProposal]) -> Option<&PatchProposal> {
    proposals.iter().max_by(|a, b| {
        a.score
            .cmp(&b.score)
            .then_with(|| b.risk.cmp(&a.risk))
            .then_with(|| b.id.cmp(&b.id))
    })
}

fn proposals_overlap(a: &PatchProposal, b: &PatchProposal) -> bool {
    for (sa, ea) in a.ops.iter().map(PatchOp::span) {
        for op_b in &b.ops {
            let (sb, eb) = op_b.span();
            if !ranges_overlap((sa, ea), (sb, eb)) {
                continue;
            }
            // Identical edits at the same span are idempotent: applying
            // both produces exactly one copy of the change.
            if ops_are_identical_replace(a.ops.iter().find(|o| o.span() == (sa, ea)), Some(op_b)) {
                continue;
            }
            return true;
        }
    }
    false
}

fn ops_are_identical_replace(a: Option<&PatchOp>, b: Option<&PatchOp>) -> bool {
    match (a, b) {
        (
            Some(PatchOp::Replace {
                start: s1,
                end: e1,
                text: t1,
            }),
            Some(PatchOp::Replace {
                start: s2,
                end: e2,
                text: t2,
            }),
        ) => s1 == s2 && e1 == e2 && t1 == t2,
        _ => false,
    }
}

fn proposals_collide_on_insert(a: &PatchProposal, b: &PatchProposal) -> bool {
    // Two inserts at the same offset with *different* text are an
    // ordering conflict: whichever is applied first, the second lands
    // in the wrong place. Identical text at the same offset is
    // idempotent and safe.
    for op_a in a.ops.iter() {
        let PatchOp::Insert {
            start: sa,
            text: ta,
        } = op_a
        else {
            continue;
        };
        for op_b in b.ops.iter() {
            if let PatchOp::Insert {
                start: sb,
                text: tb,
            } = op_b
            {
                if sa == sb && ta != tb {
                    return true;
                }
            }
        }
    }
    false
}

fn proposals_conflict_semantically(a: &PatchProposal, b: &PatchProposal) -> bool {
    // A semantic conflict is two Replace ops that target the *same*
    // span with *different* replacement text. They cannot both be
    // right, but they do not collide in the byte-overlap sense either
    // way the caller can arbitrate — the correct fix depends on what
    // the surrounding code means, which is a caller's decision, not a
    // span computation.
    //
    // This is deliberately narrower than "different ops on the same
    // span": an Insert + Replace pair is resolved by ordering, and
    // Delete + Replace is a behavioural choice the loader already
    // makes via `select_best_candidate`.
    for op_a in &a.ops {
        let PatchOp::Replace {
            start: sa,
            end: ea,
            text: ta,
        } = op_a
        else {
            continue;
        };
        for op_b in &b.ops {
            if let PatchOp::Replace {
                start: sb,
                end: eb,
                text: tb,
            } = op_b
            {
                if sa == sb && ea == eb && ta != tb {
                    return true;
                }
            }
        }
    }
    false
}

fn ranges_overlap(a: (usize, usize), b: (usize, usize)) -> bool {
    let (sa, ea) = a;
    let (sb, eb) = b;
    sa < eb && sb < ea
}

/// A named repair that can propose a patch for a broken source file.
///
/// Rules are declarative so the loader can enumerate, test, and log
/// them without running the whole repair ladder. Each rule reports
/// whether it applies to a given source, and produces at most one
/// [`PatchProposal`] when it does.
pub trait RepairRule: Send + Sync {
    /// Stable identifier, used in logs and as the proposal `id`.
    fn id(&self) -> &'static str;

    /// How risky applying this rule is.
    fn risk(&self) -> RepairRisk {
        RepairRisk::Behavioural
    }

    /// Numeric priority; higher wins in [`select_best_candidate`].
    fn score(&self) -> i32 {
        0
    }

    /// Inspect `source` and return a proposal, or `None` when the
    /// rule does not apply.
    fn propose(&self, source: &str) -> Option<PatchProposal>;
}

/// Replaces an unparseable JSON extension source with an empty
/// default-export stub.
///
/// This is the JSON branch of the [`crate::auto_repair`] ladder,
/// expressed as a declarative rule so it can be enumerated and
/// tested on its own. The rewrite is a full-span `Replace`, which
/// makes it maximally compatible with any other proposal touching
/// the same file — [`detect_conflict`] will report
/// [`ConflictKind::Semantic`] against any competing rewrite.
#[derive(Debug, Clone, Copy, Default)]
/// Replaces an unparseable JSON extension with a default-export stub.
pub struct JsonStubRepairRule;

impl RepairRule for JsonStubRepairRule {
    fn id(&self) -> &'static str {
        "json-stub"
    }

    fn risk(&self) -> RepairRisk {
        // The original source was unparseable, so replacing it
        // discards nothing usable.
        RepairRisk::Cosmetic
    }

    fn score(&self) -> i32 {
        100
    }

    fn propose(&self, source: &str) -> Option<PatchProposal> {
        // Only fires when the source is not valid JSON. A parseable
        // JSON file is handled by the primary pipeline, not a repair.
        if serde_json::from_str::<serde_json::Value>(source).is_ok() {
            return None;
        }
        Some(
            PatchProposal::new(
                self.id(),
                vec![PatchOp::Replace {
                    start: 0,
                    end: source.len(),
                    text: "export default {};\n".to_string(),
                }],
                self.risk(),
            )
            .with_score(self.score()),
        )
    }
}

/// Apply one proposal's ops to `source`, newest-offset-first so
/// earlier offsets stay valid. Returns `None` if any op is out of
/// bounds or does not sit on a UTF-8 boundary.
/// Apply a proposal's ops newest-offset-first.
/// ///
/// /// Returns `None` if any op falls outside `source` or lands mid-character,
/// /// rather than producing a line-broken string.
pub fn apply_proposal(source: &str, proposal: &PatchProposal) -> Option<String> {
    let mut ops: Vec<&PatchOp> = proposal.ops.iter().collect();
    ops.sort_by_key(|op| std::cmp::Reverse(op.span().0));

    let mut out = source.to_string();
    for op in ops {
        let (start, end) = op.span();
        if start > end
            || end > out.len()
            || !out.is_char_boundary(start)
            || !out.is_char_boundary(end)
        {
            return None;
        }
        match op {
            PatchOp::Replace { start, end, text } => out.replace_range(*start..*end, text),
            PatchOp::Insert { start, text } => out.insert_str(*start, text),
            PatchOp::Delete { start, end } => {
                out.replace_range(*start..*end, "");
            }
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn replace(start: usize, end: usize, text: &str) -> PatchOp {
        PatchOp::Replace {
            start,
            end,
            text: text.into(),
        }
    }

    fn insert(start: usize, text: &str) -> PatchOp {
        PatchOp::Insert {
            start,
            text: text.into(),
        }
    }

    #[test]
    fn detect_overlap_conflict() {
        let a = PatchProposal::new("a", vec![replace(10, 20, "x")], RepairRisk::Behavioural);
        let b = PatchProposal::new("b", vec![replace(15, 25, "y")], RepairRisk::Behavioural);
        assert_eq!(detect_conflict(&a, &b), Some(ConflictKind::Overlap));
    }

    #[test]
    fn detect_order_conflict_on_insert() {
        let a = PatchProposal::new("a", vec![insert(5, "foo")], RepairRisk::Cosmetic);
        let b = PatchProposal::new("b", vec![insert(5, "bar")], RepairRisk::Cosmetic);
        assert_eq!(detect_conflict(&a, &b), Some(ConflictKind::Order));
    }

    #[test]
    fn no_conflict_on_disjoint_spans() {
        let a = PatchProposal::new("a", vec![replace(10, 20, "x")], RepairRisk::Cosmetic);
        let b = PatchProposal::new("b", vec![replace(30, 40, "y")], RepairRisk::Cosmetic);
        assert!(detect_conflict(&a, &b).is_none());
    }

    #[test]
    fn resolve_conflicts_drops_overlapping() {
        let a = PatchProposal::new("low", vec![replace(10, 20, "x")], RepairRisk::Behavioural)
            .with_score(1);
        let b = PatchProposal::new("high", vec![replace(15, 25, "y")], RepairRisk::Cosmetic)
            .with_score(10);
        let proposals = vec![a, b];
        let accepted = resolve_conflicts(&proposals);
        assert_eq!(accepted.len(), 1);
        assert_eq!(accepted[0].id, "high");
    }

    #[test]
    fn select_best_picks_highest_score() {
        let a = PatchProposal::new("a", vec![], RepairRisk::Cosmetic).with_score(1);
        let b = PatchProposal::new("b", vec![], RepairRisk::Cosmetic).with_score(2);
        let proposals = vec![a, b];
        let best = select_best_candidate(&proposals).unwrap();
        assert_eq!(best.id, "b");
    }

    #[test]
    fn select_best_ties_break_by_lower_risk() {
        let a = PatchProposal::new("a", vec![], RepairRisk::Risky).with_score(5);
        let b = PatchProposal::new("b", vec![], RepairRisk::Cosmetic).with_score(5);
        let proposals = vec![a, b];
        let best = select_best_candidate(&proposals).unwrap();
        assert_eq!(best.id, "b");
    }

    #[test]
    fn empty_proposal_list_yields_none() {
        let empty: Vec<PatchProposal> = vec![];
        assert!(select_best_candidate(&empty).is_none());
    }

    #[test]
    fn json_stub_rule_skips_valid_json() {
        assert!(JsonStubRepairRule.propose(r#"{"a": 1}"#).is_none());
    }

    #[test]
    fn json_stub_rule_fires_on_broken_json() {
        let p = JsonStubRepairRule
            .propose(r#"{ "a":, }"#)
            .expect("broken json should propose a stub");
        assert_eq!(p.id, "json-stub");
        assert_eq!(p.risk, RepairRisk::Cosmetic);
    }

    #[test]
    fn apply_proposal_replaces_full_span() {
        let src = "{ broken";
        let p = JsonStubRepairRule.propose(src).unwrap();
        let out = apply_proposal(src, &p).expect("apply");
        assert_eq!(out, "export default {};\n");
    }

    #[test]
    fn apply_proposal_handles_multiple_ops_in_any_order() {
        // Two inserts at ascending offsets; applied newest-first so
        // the earlier offset stays valid.
        let p = PatchProposal::new(
            "multi",
            vec![
                PatchOp::Insert {
                    start: 0,
                    text: "// head\n".into(),
                },
                PatchOp::Insert {
                    start: 5,
                    text: "!".into(),
                },
            ],
            RepairRisk::Behavioural,
        );
        let out = apply_proposal("hello", &p).expect("apply");
        assert_eq!(out, "// head\nhello!");
    }

    #[test]
    fn apply_proposal_rejects_out_of_bounds() {
        let p = PatchProposal::new(
            "bad",
            vec![PatchOp::Replace {
                start: 0,
                end: 999,
                text: "x".into(),
            }],
            RepairRisk::Risky,
        );
        assert!(apply_proposal("short", &p).is_none());
    }

    #[test]
    fn apply_proposal_rejects_non_char_boundary() {
        // Byte 1 is inside the multi-byte `é`.
        let src = "é";
        let p = PatchProposal::new(
            "bad-utf8",
            vec![PatchOp::Replace {
                start: 0,
                end: 1,
                text: "x".into(),
            }],
            RepairRisk::Risky,
        );
        assert!(apply_proposal(src, &p).is_none());
    }
}
