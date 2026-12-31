//! Extension scoring.
//!
//! Mirrors `pi_agent_rust::extension_scoring`.
//!
//! ## Inputs
//!
//! - **Popularity** — derived from install/load counts over a recent
//!   window. Computed upstream by [`crate::extension_popularity`];
//!   here we accept the value as `f64`.
//! - **Freshness** — derived from the extension's `version` string
//!   and release date (when known). Bumped when the version
//!   increases between indexes.
//! - **Trust** — derived from provenance verification status and
//!   publisher reputation.
//!
//! ## Output
//!
//! One [`ExtensionScore`] per extension. `total` is the loader-facing
//! sort key.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::extension_index::ExtensionIndexEntry;
use crate::permission_drift::ExtensionPermissionProvenanceStatus;

/// Per-extension score breakdown. All inputs are normalised into
/// `[0.0, 1.0]`; the totals are weighted by [`ScoringWeights`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ExtensionScore {
    /// Extension this score belongs to.
    pub extension_id: String,
    /// Normalised popularity score in `[0.0, 1.0]`.
    pub popularity: f64,
    /// Normalised freshness score in `[0.0, 1.0]`.
    pub freshness: f64,
    /// Normalised trust score in `[0.0, 1.0]`.
    pub trust: f64,
    /// Weighted sum of the three normalised components.
    pub total: f64,
}

impl ExtensionScore {
    /// All-zero score for `id`; every field is filled in later.
    pub fn zero(id: impl Into<String>) -> Self {
        Self {
            extension_id: id.into(),
            ..Default::default()
        }
    }
}

/// Tunable weights. Default emphasises trust (security) > freshness >
/// popularity.
#[derive(Debug, Clone)]
pub struct ScoringWeights {
    /// Weight applied to the popularity component.
    pub popularity: f64,
    /// Weight applied to the freshness component.
    pub freshness: f64,
    /// Weight applied to the trust component.
    pub trust: f64,
}

impl Default for ScoringWeights {
    fn default() -> Self {
        Self {
            popularity: 0.2,
            freshness: 0.3,
            trust: 0.5,
        }
    }
}

/// Map provenance status to a trust score in `[0.0, 1.0]`.
pub fn trust_from_provenance(provenance: ExtensionPermissionProvenanceStatus) -> f64 {
    match provenance {
        ExtensionPermissionProvenanceStatus::TofuVerified => 0.85,
        ExtensionPermissionProvenanceStatus::PublisherVerified => 0.95,
        ExtensionPermissionProvenanceStatus::SelfSigned => 0.4,
        ExtensionPermissionProvenanceStatus::Unsigned => 0.1,
    }
}

/// Compute scores for a slice of entries, given optional popularity +
/// provenance maps. Missing entries are scored at zero (no penalty,
/// but they sort lower than scored ones).
pub fn score_extensions(
    entries: &[ExtensionIndexEntry],
    popularity: &HashMap<String, f64>,
    provenance: &HashMap<String, ExtensionPermissionProvenanceStatus>,
) -> Vec<ExtensionScore> {
    score_extensions_with_weights(entries, popularity, provenance, &ScoringWeights::default())
}

/// Score `entries` under explicit `weights` instead of the defaults.
pub fn score_extensions_with_weights(
    entries: &[ExtensionIndexEntry],
    popularity: &HashMap<String, f64>,
    provenance: &HashMap<String, ExtensionPermissionProvenanceStatus>,
    weights: &ScoringWeights,
) -> Vec<ExtensionScore> {
    entries
        .iter()
        .map(|e| {
            let popularity_score = popularity
                .get(&e.id)
                .copied()
                .unwrap_or(0.0)
                .clamp(0.0, 1.0);
            let freshness_score = freshness_from_entry(e);
            let trust_score = provenance
                .get(&e.id)
                .copied()
                .map(trust_from_provenance)
                .unwrap_or(0.0);
            let total = weights.popularity * popularity_score
                + weights.freshness * freshness_score
                + weights.trust * trust_score;
            ExtensionScore {
                extension_id: e.id.clone(),
                popularity: popularity_score,
                freshness: freshness_score,
                trust: trust_score,
                total,
            }
        })
        .collect()
}

/// Sort scores in descending order by `total`. Stable for equal
/// totals (preserves input order).
pub fn sort_by_total(scores: &mut [ExtensionScore]) {
    scores.sort_by(|a, b| {
        b.total
            .partial_cmp(&a.total)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
}

fn freshness_from_entry(entry: &ExtensionIndexEntry) -> f64 {
    // Without a real release date, fall back to a hash-based signal:
    // extensions with a manifest are assumed to have been touched
    // recently (0.6); extensions without are at the bottom (0.2).
    // This is a coarse proxy — the real implementation would parse
    // the version + release date out of the descriptor.
    if entry.has_manifest {
        0.6
    } else {
        0.2
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extension_index::ExtensionKind;
    use std::path::PathBuf;

    fn entry(id: &str, has_manifest: bool) -> ExtensionIndexEntry {
        ExtensionIndexEntry {
            id: id.into(),
            source: PathBuf::from(format!("/x/{id}.ts")),
            kind: ExtensionKind::Js,
            size_bytes: 100,
            has_manifest,
            manifest_schema: if has_manifest {
                Some("pi-extension/v1".into())
            } else {
                None
            },
        }
    }

    #[test]
    fn trust_from_provenance_full_range() {
        assert!(trust_from_provenance(ExtensionPermissionProvenanceStatus::Unsigned) < 0.5);
        assert!(
            trust_from_provenance(ExtensionPermissionProvenanceStatus::PublisherVerified) > 0.9
        );
    }

    #[test]
    fn score_extensions_combines_three_inputs() {
        let entries = vec![entry("a", true), entry("b", false)];
        let mut popularity = HashMap::new();
        popularity.insert("a".into(), 1.0);
        let mut provenance = HashMap::new();
        provenance.insert(
            "a".into(),
            ExtensionPermissionProvenanceStatus::PublisherVerified,
        );
        let scores = score_extensions(&entries, &popularity, &provenance);
        assert!(scores[0].total > scores[1].total, "{:?}", scores);
    }

    #[test]
    fn sort_by_total_descending() {
        let mut scores = vec![
            ExtensionScore {
                extension_id: "low".into(),
                total: 0.1,
                ..Default::default()
            },
            ExtensionScore {
                extension_id: "high".into(),
                total: 0.9,
                ..Default::default()
            },
        ];
        sort_by_total(&mut scores);
        assert_eq!(scores[0].extension_id, "high");
    }
}
