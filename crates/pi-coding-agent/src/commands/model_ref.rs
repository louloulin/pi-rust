//! `/model <ref>` — exact model reference matching.
//!
//! Upstream `handleModelCommand` (`interactive-mode.ts:5212`) switches
//! straight to the model when `findExactModelReferenceMatch` resolves the
//! argument (non-fuzzy: `provider/id` or a bare id), and otherwise opens the
//! selector pre-filtered with the argument.

use pi_protocol::{Model, ProviderId};

/// The model `reference` names exactly, if any.
///
/// `provider/id` matches provider and id (case-insensitive); a bare id matches
/// when exactly one provider offers it — an id two providers share is
/// ambiguous and left to the selector.
pub fn find_exact_model<'a>(
    reference: &str,
    models: &'a [(ProviderId, Model)],
) -> Option<&'a (ProviderId, Model)> {
    let reference = reference.trim();
    if reference.is_empty() {
        return None;
    }
    if let Some((provider, id)) = reference.split_once('/') {
        let qualified = models.iter().find(|(p, m)| {
            p.to_string().eq_ignore_ascii_case(provider) && m.id.eq_ignore_ascii_case(id)
        });
        if qualified.is_some() {
            return qualified;
        }
    }
    let mut matches = models
        .iter()
        .filter(|(_, m)| m.id.eq_ignore_ascii_case(reference));
    let first = matches.next()?;
    matches.next().is_none().then_some(first)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(provider: &str, id: &str) -> (ProviderId, Model) {
        let mut model = crate::model_select::faux_model();
        model.provider = ProviderId::new(provider);
        model.id = id.to_string();
        (ProviderId::new(provider), model)
    }

    #[test]
    fn matches_qualified_and_unique_bare_ids() {
        let models = vec![entry("a", "m1"), entry("b", "m1"), entry("b", "m2")];
        assert_eq!(
            find_exact_model("b/m1", &models).map(|e| e.0.to_string()),
            Some("b".into())
        );
        assert_eq!(
            find_exact_model("M2", &models).map(|e| e.1.id.clone()),
            Some("m2".into())
        );
        assert!(
            find_exact_model("m1", &models).is_none(),
            "ambiguous bare id"
        );
        assert!(find_exact_model("m", &models).is_none(), "no fuzzy match");
    }
}
