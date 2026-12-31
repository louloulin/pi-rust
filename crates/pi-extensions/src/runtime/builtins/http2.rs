//! `node:http2` — the client half, as a virtual module.
//!
//! The protocol is [`crate::http2_client`] over `h2`; this is the object
//! model. The fragment's header records the three deliberate absences.

use super::VirtualModule;

/// `node:http2` (and the bare alias).
pub(crate) const MODULE: VirtualModule = VirtualModule {
    specifier: "node:http2",
    aliases: &["http2"],
    exports: EXPORTS,
    install_script: INSTALL_SCRIPT,
};

/// Every name `node:http2` publishes, `default` excluded.
pub(crate) const EXPORTS: &[&str] = &[
    "connect",
    "Http2Session",
    "ClientHttp2Session",
    "Http2Stream",
    "ClientHttp2Stream",
    "constants",
];

const INSTALL_SCRIPT: &str = include_str!("../../../runtime/http2-module.js");
