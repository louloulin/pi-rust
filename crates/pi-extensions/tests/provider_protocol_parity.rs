//! The JS shim and the Rust host must agree on the provider-bridge
//! protocol header (plan gap #10).
//!
//! The shim is a data file (`runtime/prelude.mjs`), not a compiled
//! dependency, so nothing in the type system ties its header to
//! `pi_extensions::provider_protocol`. This test reads the shim's
//! constants out of the file and compares them to the host's — editing
//! one side without the other fails here instead of at a user's model
//! turn.

use pi_extensions::provider_protocol::ProviderProtocol;

const SHIM: &str = include_str!("../runtime/prelude.mjs");

/// Pull `version: <n>` / `fingerprint: "<hex>"` out of the shim's
/// `__pi_sdk_provider_protocol` literal.
fn shim_header() -> (u32, String) {
    let marker = "__pi_sdk_provider_protocol";
    let start = SHIM
        .find(marker)
        .unwrap_or_else(|| panic!("shim no longer defines `{marker}`"));
    let body = &SHIM[start..];
    let end = body.find("};").expect("protocol literal is not closed");

    let literal = &body[..end];
    let version = literal
        .split("version:")
        .nth(1)
        .and_then(|rest| rest.trim().split(|c: char| !c.is_ascii_digit()).next())
        .and_then(|digits| digits.parse::<u32>().ok())
        .expect("shim protocol literal has no `version:`");
    let fingerprint = literal
        .split("fingerprint:")
        .nth(1)
        .and_then(|rest| rest.trim().strip_prefix('"'))
        .and_then(|rest| rest.split('"').next())
        .map(str::to_string)
        .expect("shim protocol literal has no `fingerprint:`");

    (version, fingerprint)
}

#[test]
fn shim_agrees_with_the_host_on_the_protocol_header() {
    let (version, fingerprint) = shim_header();
    let host = ProviderProtocol::current();
    assert_eq!(
        version, host.version,
        "shim protocol version {version} != host {}",
        host.version
    );
    assert_eq!(
        fingerprint,
        host.fingerprint,
        "shim fingerprint {fingerprint} != host {} — bump both when the bridged api or field list changes",
        host.fingerprint
    );
}

#[test]
fn the_shim_sends_the_header_on_every_stream_start() {
    // The header is useless if the shim does not send it. The single
    // `host_pi_ai_stream_start` call site must include it.
    assert!(
        SHIM.contains("protocol: __pi_sdk_provider_protocol"),
        "the stream-start request must carry the protocol header"
    );
}

#[test]
fn the_host_rejects_a_bad_header() {
    // The check has to be real: a wrong version must be reported, not
    // ignored. This drives the same function `PiAiStreamBridge::start`
    // calls.
    let mut peer = ProviderProtocol::current();
    peer.version = 999;
    assert!(
        ProviderProtocol::current().check(&peer).is_some(),
        "a wrong version must be rejected"
    );
}
