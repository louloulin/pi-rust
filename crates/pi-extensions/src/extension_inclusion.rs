//! Extension inclusion decision.
//!
//! Mirrors `pi_agent_rust::extension_inclusion`. Given a manifest and
//! an environment snapshot, decide whether to include the extension
//! in the load set, deny it, or include with a warning.
//!
//! Inputs:
//!
//! - the validated capability manifest,
//! - environment variables that gate features (e.g. `PI_NO_NETWORK`,
//!   `PI_RISK_TIER_MAX`),
//! - the host's runtime risk configuration.
//!
//! Output:
//!
//! - [`InclusionDecision::Include`] — load normally
//! - [`InclusionDecision::Warn`]   — load, but log the reason
//! - [`InclusionDecision::Deny`]   — refuse to load, return the reason

use std::collections::HashMap;

use crate::capability_manifest::ValidatedManifest;

/// Result of an inclusion check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InclusionDecision {
    /// Allowed with no reservations.
    Include,
    /// Allowed, but flagged with the rule that flagged it.
    Warn(String),
    /// Refused, with the rule that refused it.
    Deny(String),
}

impl InclusionDecision {
    /// Whether the extension may be loaded; `Warn` still loads.
    pub fn is_allowed(&self) -> bool {
        !matches!(self, InclusionDecision::Deny(_))
    }

    /// `include` / `warn` / `deny`, for logs and metrics.
    pub fn label(&self) -> &'static str {
        match self {
            InclusionDecision::Include => "include",
            InclusionDecision::Warn(_) => "warn",
            InclusionDecision::Deny(_) => "deny",
        }
    }
}

/// Decide whether the extension should be included. Reasons are
/// returned for warn / deny verdicts so the loader can trace why.
pub fn decide_inclusion(
    manifest: &ValidatedManifest,
    env: &HashMap<String, String>,
) -> InclusionDecision {
    // 1. Network-isolated host: extensions that declared `http` /
    //    `exec` (the two paths that can reach the network) are
    //    denied. Pure UI / session extensions stay allowed.
    if let Some(v) = env.get("PI_NO_NETWORK") {
        if v == "1" || v.eq_ignore_ascii_case("true") {
            let has_network_cap = manifest
                .inner
                .capabilities
                .iter()
                .any(|c| matches!(c.capability.as_str(), "http" | "exec"));
            if has_network_cap {
                return InclusionDecision::Deny(
                    "PI_NO_NETWORK=1 but manifest declares a network-capable capability"
                        .to_string(),
                );
            }
        }
    }

    // 2. Risk ceiling: extensions declaring a `risk_tier` above the
    //    host's ceiling are denied.
    if let Some(max) = env.get("PI_RISK_TIER_MAX") {
        let max_risk = max.to_ascii_lowercase();
        for cap in &manifest.inner.capabilities {
            if let Some(tier) = cap.risk_tier.as_deref() {
                if risk_tier_exceeds(tier, &max_risk) {
                    return InclusionDecision::Deny(format!(
                        "capability `{}` declares risk_tier `{}` above host ceiling `{}`",
                        cap.capability, tier, max_risk
                    ));
                }
            }
        }
    }

    // 3. Capability floor: an extension that declares zero
    //    capabilities is suspicious. Warn (don't deny — the host
    //    permissive policy accepts no-op extensions).
    if manifest.inner.capabilities.is_empty() {
        return InclusionDecision::Warn("manifest declares no capabilities".to_string());
    }

    InclusionDecision::Include
}

fn risk_tier_exceeds(declared: &str, max: &str) -> bool {
    let order = |t: &str| match t.to_ascii_lowercase().as_str() {
        "low" => 0,
        "medium" => 1,
        "high" => 2,
        "critical" => 3,
        _ => 1,
    };
    order(declared) > order(max)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn validated(raw: &str) -> ValidatedManifest {
        let inner: crate::capability_manifest::CapabilityManifest =
            serde_json::from_str(raw).expect("parse");
        ValidatedManifest {
            source: PathBuf::from("/x/manifest.json"),
            inner,
        }
    }

    #[test]
    fn includes_when_clean() {
        let m = validated(
            r#"{
                "schema": "pi-extension/v1",
                "capabilities": [
                    { "capability": "exec", "methods": ["run"] }
                ]
            }"#,
        );
        let env = HashMap::new();
        assert_eq!(decide_inclusion(&m, &env), InclusionDecision::Include);
    }

    #[test]
    fn deny_http_capability_when_network_disabled() {
        let m = validated(
            r#"{
                "schema": "pi-extension/v1",
                "capabilities": [
                    { "capability": "http", "methods": ["get"] }
                ]
            }"#,
        );
        let mut env = HashMap::new();
        env.insert("PI_NO_NETWORK".into(), "1".into());
        let d = decide_inclusion(&m, &env);
        assert!(matches!(d, InclusionDecision::Deny(_)));
        assert!(d.label() == "deny");
    }

    #[test]
    fn deny_high_risk_above_ceiling() {
        let m = validated(
            r#"{
                "schema": "pi-extension/v1",
                "capabilities": [
                    { "capability": "exec", "methods": ["run"], "risk_tier": "high" }
                ]
            }"#,
        );
        let mut env = HashMap::new();
        env.insert("PI_RISK_TIER_MAX".into(), "medium".into());
        let d = decide_inclusion(&m, &env);
        assert!(matches!(d, InclusionDecision::Deny(_)));
    }

    #[test]
    fn warn_when_no_capabilities() {
        let m = validated(
            r#"{
                "schema": "pi-extension/v1",
                "capabilities": []
            }"#,
        );
        let env = HashMap::new();
        let d = decide_inclusion(&m, &env);
        assert!(matches!(d, InclusionDecision::Warn(_)));
    }
}
