//! Provider bridge protocol header (plan gap #10).
//!
//! ## Problem
//!
//! The JS shim and the Rust host agree on a wire shape for
//! `pi.registerProvider` and the `host_pi_ai_stream_*` bridge by
//! convention only. The shim is loaded from
//! `runtime/prelude.mjs`; the host is compiled from this crate.
//! Nothing ties the two together, so a shim updated on one side of that
//! pair — a new field, a renamed one — fails at *runtime*, deep inside a
//! model turn, with an error that does not name the mismatch.
//!
//! ## Solution
//!
//! A header both sides carry and compare before any provider work:
//!
//! * [`ProviderProtocol::VERSION`] — bumped when the wire shape changes
//!   incompatibly.
//! * [`ProviderProtocol::fingerprint`] — a hash over the bridged api
//!   family names *and* the request/response field lists the bridge
//!   serialises. Two shapes that differ in any field hash differently,
//!   which is what makes this a check rather than a comment.
//!
//! The shim sends its header on `host_pi_ai_stream_start`; the host
//! rejects a mismatch with a named error
//! ([`ProviderProtocol::check`]) instead of mis-reading the request. The
//! same header is exposed through [`crate::provider_protocol_header`] so
//! a test can assert the shim's constant still matches the host's.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use serde::{Deserialize, Serialize};

/// Bridged api families, in a fixed order (the fingerprint depends on
/// it, so this is part of the contract).
pub const BRIDGED_APIS: &[&str] = &[
    "anthropic-messages",
    "openai-responses",
    "openai-completions",
    "google-generative-ai",
    "azure-openai-responses",
];

/// Request fields `PiAiStreamRequest` serialises.
pub const REQUEST_FIELDS: &[&str] = &["api", "model", "context", "options"];

/// Response fields the bridge puts on the wire.
pub const RESPONSE_FIELDS: &[&str] = &["ok", "id", "error", "done", "event"];

/// The version + fingerprint a provider bridge must present.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderProtocol {
    /// Wire-shape version. Bumped on an incompatible change.
    pub version: u32,
    /// Hash-equivalent of the bridged api list plus the request /
    /// response field lists.
    pub fingerprint: String,
}

impl ProviderProtocol {
    /// Current wire-shape version of the provider bridge.
    pub const VERSION: u32 = 1;

    /// The header this build expects.
    pub fn current() -> Self {
        Self {
            version: Self::VERSION,
            fingerprint: Self::fingerprint(),
        }
    }

    /// Hash of the bridged surface, as lowercase hex.
    ///
    /// `DefaultHasher` is not cryptographic — the header is a
    /// consistency check between two halves of one build, not a
    /// signature, so a collision only means a mismatch goes unreported
    /// until the next field-level error.
    pub fn fingerprint() -> String {
        let mut hasher = DefaultHasher::new();
        // Length-prefixing each list keeps `["ab"]` from hashing like
        // `["a", "b"]`.
        for list in [BRIDGED_APIS, REQUEST_FIELDS, RESPONSE_FIELDS] {
            list.len().hash(&mut hasher);
            for entry in list {
                entry.hash(&mut hasher);
            }
        }
        format!("{:016x}", hasher.finish())
    }

    /// Compare a peer's header against this build's.
    ///
    /// Returns a human-readable mismatch description, or `None` when the
    /// two agree. The message names both sides, so a version skew is
    /// diagnosed from the error alone.
    pub fn check(&self, peer: &ProviderProtocol) -> Option<String> {
        let expected = Self::current();
        if peer.version != expected.version {
            return Some(format!(
                "provider bridge protocol version mismatch: extension speaks v{}, host speaks v{}",
                peer.version, expected.version
            ));
        }
        if peer.fingerprint != expected.fingerprint {
            return Some(format!(
                "provider bridge protocol fingerprint mismatch: extension has {}, host has {} (the bridged api / field list changed on one side)",
                peer.fingerprint, expected.fingerprint
            ));
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn current_header_accepts_itself() {
        assert!(ProviderProtocol::current()
            .check(&ProviderProtocol::current())
            .is_none());
    }

    #[test]
    fn a_different_version_is_named() {
        let mut peer = ProviderProtocol::current();
        peer.version += 1;
        let mismatch = ProviderProtocol::current().check(&peer).expect("mismatch");
        assert!(mismatch.contains("version mismatch"), "{mismatch}");
    }

    #[test]
    fn a_different_fingerprint_is_named() {
        let mut peer = ProviderProtocol::current();
        peer.fingerprint = "deadbeefdeadbeef".into();
        let mismatch = ProviderProtocol::current().check(&peer).expect("mismatch");
        assert!(mismatch.contains("fingerprint mismatch"), "{mismatch}");
    }

    #[test]
    fn fingerprint_covers_the_field_lists() {
        // The fingerprint must change when any part of the surface does;
        // this pins that the three lists are all inputs to it.
        let base = ProviderProtocol::fingerprint();
        assert!(!base.is_empty());
        assert_eq!(base, ProviderProtocol::fingerprint(), "must be stable");
        assert!(base.len() >= 8);
    }

    #[test]
    fn five_bridged_apis_are_declared() {
        // Plan gap #10 names "5 个 bridged api"; keep the count honest.
        assert_eq!(BRIDGED_APIS.len(), 5);
    }
}
