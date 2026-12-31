//! npm-style version and range handling for `npm:pkg@<version-or-range>`.
//!
//! Upstream uses the `semver` npm package (`valid`, `validRange`,
//! `satisfies`, `gt`, `maxSatisfying`). The `semver` crate speaks Cargo's
//! requirement syntax, which differs from npm's in three ways that matter
//! here: comparators are separated by whitespace (not commas), alternatives
//! use `||`, and a bare `1.2.3` means exactly `1.2.3` (Cargo reads it as
//! `^1.2.3`). [`NpmRange`] converts npm ranges into Cargo requirements.

use semver::{Version, VersionReq};

/// `semver.valid(version)`: a full `x.y.z[-pre][+build]` version, with an
/// optional leading `v` or `=`.
pub fn valid_version(version: &str) -> Option<Version> {
    let trimmed = version.trim();
    let trimmed = trimmed.strip_prefix('=').unwrap_or(trimmed).trim_start();
    let trimmed = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed);
    Version::parse(trimmed).ok()
}

/// Whether `version` pins one exact release (so `update` leaves it alone).
pub fn is_exact_version(version: &str) -> bool {
    valid_version(version).is_some()
}

/// A parsed npm range: a union (`||`) of comparator sets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NpmRange {
    alternatives: Vec<VersionReq>,
}

impl NpmRange {
    /// `semver.validRange(range)`; `None` when the range does not parse
    /// (a dist-tag such as `latest` or `beta` is not a range).
    pub fn parse(range: &str) -> Option<Self> {
        let mut alternatives = Vec::new();
        for alternative in range.split("||") {
            alternatives.push(parse_alternative(alternative)?);
        }
        if alternatives.is_empty() {
            return None;
        }
        Some(Self { alternatives })
    }

    /// `semver.satisfies(version, range)`.
    pub fn matches(&self, version: &Version) -> bool {
        self.alternatives.iter().any(|req| req.matches(version))
    }
}

/// `semver.satisfies(version, range)` on strings. A version or range that
/// does not parse never satisfies.
pub fn satisfies(version: &str, range: &str) -> bool {
    match (valid_version(version), NpmRange::parse(range)) {
        (Some(version), Some(range)) => range.matches(&version),
        _ => false,
    }
}

/// `semver.gt(a, b)`; `false` when either side does not parse.
pub fn greater_than(a: &str, b: &str) -> bool {
    match (valid_version(a), valid_version(b)) {
        (Some(a), Some(b)) => a > b,
        _ => false,
    }
}

/// `semver.maxSatisfying(versions, range)`, or the highest version when no
/// range is given.
pub fn max_satisfying(versions: &[String], range: Option<&str>) -> Option<String> {
    let range = range.and_then(NpmRange::parse);
    versions
        .iter()
        .filter_map(|text| valid_version(text).map(|version| (version, text)))
        .filter(|(version, _)| range.as_ref().is_none_or(|range| range.matches(version)))
        .max_by(|a, b| a.0.cmp(&b.0))
        .map(|(_, text)| text.clone())
}

fn parse_alternative(alternative: &str) -> Option<VersionReq> {
    let trimmed = alternative.trim();
    if trimmed.is_empty() || trimmed == "*" || trimmed == "x" || trimmed == "X" {
        return Some(VersionReq::STAR);
    }

    // Hyphen range: `1.2.3 - 2.3.4` is `>=1.2.3 <=2.3.4`.
    if let Some((low, high)) = trimmed.split_once(" - ") {
        let converted = format!(">={}, <={}", low.trim(), high.trim());
        return VersionReq::parse(&converted).ok();
    }

    // `>= 1.0.0` (operator separated from its version) is one comparator.
    let mut comparators: Vec<String> = Vec::new();
    let mut pending_operator: Option<String> = None;
    for token in trimmed.split_whitespace() {
        if token
            .chars()
            .all(|c| matches!(c, '<' | '>' | '=' | '^' | '~'))
        {
            pending_operator = Some(token.to_string());
            continue;
        }
        let token = match pending_operator.take() {
            Some(operator) => format!("{operator}{token}"),
            None => token.to_string(),
        };
        comparators.push(convert_comparator(&token)?);
    }
    if comparators.is_empty() {
        return None;
    }
    VersionReq::parse(&comparators.join(", ")).ok()
}

/// One npm comparator in Cargo spelling. A bare version is an exact match in
/// npm, so it gets an explicit `=`; wildcards (`1.x`, `1.2.*`) stay bare.
fn convert_comparator(token: &str) -> Option<String> {
    let token = token.trim();
    if token.is_empty() {
        return None;
    }
    let versionish = token.trim_start_matches(['<', '>', '=', '^', '~']);
    let versionish = versionish
        .strip_prefix('v')
        .or_else(|| versionish.strip_prefix('V'))
        .unwrap_or(versionish);
    let operator =
        &token[..token.len() - token.trim_start_matches(['<', '>', '=', '^', '~']).len()];
    let has_wildcard = versionish.contains(['x', 'X', '*']);
    let starts_with_digit = versionish
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_digit());
    if operator.is_empty() && starts_with_digit && !has_wildcard {
        return Some(format!("={versionish}"));
    }
    Some(format!("{operator}{versionish}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_versions_are_detected() {
        assert!(is_exact_version("1.2.3"));
        assert!(is_exact_version("v1.2.3-beta.1"));
        assert!(!is_exact_version("^1.2.3"));
        assert!(!is_exact_version("1.2"));
        assert!(!is_exact_version("latest"));
    }

    #[test]
    fn ranges_follow_npm_semantics() {
        assert!(satisfies("1.4.0", "^1.2.0"));
        assert!(!satisfies("2.0.0", "^1.2.0"));
        assert!(satisfies("1.2.9", "~1.2.3"));
        assert!(!satisfies("1.3.0", "~1.2.3"));
        assert!(satisfies("1.2.3", "1.2.3"));
        assert!(!satisfies("1.2.4", "1.2.3"));
        assert!(satisfies("1.9.0", "1.x"));
        assert!(satisfies("3.0.0", ">=1.0.0 <2.0.0 || >=3.0.0"));
        assert!(!satisfies("2.5.0", ">=1.0.0 <2.0.0 || >=3.0.0"));
        assert!(satisfies("1.5.0", "1.2.3 - 1.9.0"));
        assert!(satisfies("1.5.0", ">= 1.0.0"));
        assert!(NpmRange::parse("latest").is_none());
    }

    #[test]
    fn max_satisfying_picks_the_highest_match() {
        let versions = vec![
            "1.0.0".to_string(),
            "1.4.2".to_string(),
            "2.0.0".to_string(),
        ];
        assert_eq!(
            max_satisfying(&versions, Some("^1.0.0")).as_deref(),
            Some("1.4.2")
        );
        assert_eq!(max_satisfying(&versions, None).as_deref(), Some("2.0.0"));
    }
}
