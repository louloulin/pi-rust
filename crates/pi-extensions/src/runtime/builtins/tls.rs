//! `node:tls` — the client half.
//!
//! The handshake is Rust (`net_tcp::dial_tls` over `rustls`, the same build
//! `reqwest` uses); this module is the `connect()` shape over it. The
//! fragment's header records what is deliberately absent — `createServer`,
//! `createSecureContext`, and the handshake-detail getters.

use super::VirtualModule;

/// `node:tls` (and the bare alias).
pub(crate) const MODULE: VirtualModule = VirtualModule {
    specifier: "node:tls",
    aliases: &["tls"],
    exports: EXPORTS,
    install_script: INSTALL_SCRIPT,
};

/// Every name `node:tls` publishes, `default` excluded.
///
/// Node's list is longer by the server half, `createSecureContext` and the
/// handshake getters; the fragment's header says why each is absent rather
/// than stubbed.
pub(crate) const EXPORTS: &[&str] = &[
    "connect",
    "TLSSocket",
    "getCiphers",
    "DEFAULT_MIN_VERSION",
    "DEFAULT_MAX_VERSION",
];

const INSTALL_SCRIPT: &str = include_str!("../../../runtime/tls-module.js");
