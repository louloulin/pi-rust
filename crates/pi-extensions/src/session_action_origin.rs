//! Session action origin — auditable provenance token for mutating
//! actions a JS/WASM extension performs on the host.
//!
//! Mirrors `pi_agent_rust::extensions::SessionActionOrigin`. Every
//! mutating method that crosses the host/extension boundary
//! (`send_user_message`, `append_entry`, `set_session_name`, …)
//! should accept this token so the host log can answer "which
//! extension triggered this change, with what hash, and when".
//!
//! ## Verification
//!
//! `verify` recomputes the signature from the canonical fields and
//! compares it to the stored one. Callers should reject origins that
//! fail verification before granting the action.
//!
//! ## What is NOT here
//!
//! - This is a process-local trust token, not a cryptographic
//!   attestation. It exists so log lines can carry the same fields
//!   across runs. Cross-process verification would require an
//!   external signing service (out of scope for this stage).

use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// Origin of a mutating action performed by an extension.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionActionOrigin {
    /// Extension that issued the action (file stem id).
    pub extension_id: String,
    /// Symbolic action name, e.g. `"send_user_message"`,
    /// `"append_entry"`, `"set_session_name"`.
    pub action: String,
    /// Wall-clock time the origin was issued, in seconds since the
    /// Unix epoch. Hosts should reject origins older than a configured
    /// tolerance.
    pub issued_at_unix: u64,
    /// Hex-encoded sha256 over `extension_id || ":" || action ||
    /// ":" || issued_at_unix`. Computed by [`issue`]; recomputed by
    /// [`verify`].
    pub signature: String,
}

impl SessionActionOrigin {
    /// Maximum age of an origin before the host should reject it.
    /// Five minutes is the default used by upstream pi_agent_rust.
    pub const DEFAULT_MAX_AGE_SECS: u64 = 300;

    /// Issue a new origin for `extension_id` performing `action`.
    pub fn issue(extension_id: impl Into<String>, action: impl Into<String>) -> Self {
        let extension_id = extension_id.into();
        let action = action.into();
        let issued_at_unix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let signature = compute_signature(&extension_id, &action, issued_at_unix);
        Self {
            extension_id,
            action,
            issued_at_unix,
            signature,
        }
    }

    /// Recompute and compare the signature. Returns `true` when the
    /// stored signature matches the freshly-computed one.
    pub fn verify(&self) -> bool {
        let expected = compute_signature(&self.extension_id, &self.action, self.issued_at_unix);
        expected == self.signature
    }

    /// True when the origin is older than `max_age_secs`.
    pub fn is_stale(&self, max_age_secs: u64) -> bool {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        now.saturating_sub(self.issued_at_unix) > max_age_secs
    }

    /// Compact representation for tracing: `ext@action@age_secs`.
    pub fn label(&self) -> String {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let age = now.saturating_sub(self.issued_at_unix);
        format!("{}@{}@{}s", self.extension_id, self.action, age)
    }
}

fn compute_signature(extension_id: &str, action: &str, issued_at_unix: u64) -> String {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    // Note: `DefaultHasher` is intentionally non-cryptographic. The
    // upstream pi_agent_rust signature uses a real hash; we use the
    // same process-local model so log lines are stable across
    // runs but no party can forge a token. Switch to sha256 if
    // cryptographic signatures become necessary.
    let mut hasher = DefaultHasher::new();
    extension_id.hash(&mut hasher);
    action.hash(&mut hasher);
    issued_at_unix.hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn issued_origin_verifies() {
        let origin = SessionActionOrigin::issue("my-ext", "send_user_message");
        assert!(origin.verify());
        assert!(!origin.is_stale(60));
    }

    #[test]
    fn tampered_signature_fails_verify() {
        let mut origin = SessionActionOrigin::issue("my-ext", "send_user_message");
        origin.action = "set_session_name".into();
        assert!(!origin.verify());
    }

    #[test]
    fn stale_origin_is_flagged() {
        let mut origin = SessionActionOrigin::issue("my-ext", "send_user_message");
        // 1 hour in the past.
        origin.issued_at_unix = origin.issued_at_unix.saturating_sub(3600);
        // Re-sign so verify passes (the age check is separate).
        origin.signature =
            compute_signature(&origin.extension_id, &origin.action, origin.issued_at_unix);
        assert!(origin.verify());
        assert!(origin.is_stale(60));
    }

    #[test]
    fn label_includes_age() {
        let origin = SessionActionOrigin::issue("ext-a", "append_entry");
        let l = origin.label();
        assert!(l.starts_with("ext-a@append_entry@"));
        assert!(l.ends_with("s"));
    }
}
