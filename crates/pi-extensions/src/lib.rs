//! `pi-extensions` — JS extension host crate.
//!
//! The crate owns everything above the JavaScript engine: the ESM loader
//! that turns a file on disk into a QuickJS module, the virtual module
//! table (`node:*`, `typebox`, `@earendil-works/*`), the host imports an
//! extension calls, and the extension lifecycle. Existing pi extensions
//! (written against the TypeScript `ExtensionAPI`) run unmodified.
//!
//! ## Architecture
//!
//! ```text
//!  ┌──────────────────────┐     JSON strings     ┌────────────────────┐
//!  │  pi-extensions host  │ ◄──────────────────► │  QuickJS runtime   │
//!  │  host.rs + runtime/  │     host imports      │  + prelude.mjs     │
//!  │                      │                       │  + web-globals/    │
//!  └─────────┬────────────┘                      └────────┬───────────┘
//!            │ events / tool calls / UI requests           │
//!            ▼                                             ▼
//!  ┌──────────────────────┐                      ┌────────────────────┐
//!  │  pi-coding-agent     │                      │  user extension file│
//!  │  extensions/loader   │                      │  via runtime::loader│
//!  └──────────────────────┘                      └────────────────────┘
//! ```
//!
//! Extension source never passes through a JavaScript rewriter: the loader
//! ([`runtime`]) declares it with `Module::declare` and lets QuickJS link
//! it. The only JavaScript the host evaluates wholesale is
//! [`runtime::PRELUDE_SOURCE`] — the skeleton that still has to exist as JS
//! values (the virtual module tables and the `ctx.ui` wrapper chain) before
//! any extension runs — followed by the Rust-assembled Web-platform
//! globals in [`runtime::web_globals`] (`Blob`/`File`, `WebSocket`, `fetch`,
//! `Intl`, `structuredClone`, `WebAssembly`, the stream pair, `Performance`)
//! and then [`runtime::builtins`]'s virtual modules.
//!
//! The host exposes [`JsExtensionHost`]; the bridge layer implements
//! [`ExtensionBridge`](api::ExtensionBridge) for the agent.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod api;
pub mod auto_repair;
pub mod autocomplete;
pub mod bridge;
pub mod capability_manifest;
/// AES block-cipher modes for `node:crypto`'s `Cipheriv` / `Decipheriv`.
/// Private on purpose: the shapes are `bytes -> bytes` behind an op, and the
/// only thing `host.rs` needs is that entry point.
mod child_stdin;
mod cipher;
pub mod cli_flags;
pub mod discovery;
pub mod compatibility_scanner;
mod deflate;
mod digest;
mod error;
mod events;
pub mod exec_mediation;
pub mod extension_inclusion;
pub mod extension_index;
pub mod extension_isolation;
pub mod extension_license;
pub mod extension_popularity;
pub mod extension_preflight;
pub mod extension_replay;
pub mod extension_resolution;
pub mod extension_scoring;
pub mod extension_validation;
pub mod fs_connector;
mod fs_cp;
mod fs_descriptors;
mod fs_dir;
/// `node:fs`'s `Stats` field derivation. Private on purpose: the field set
/// is an implementation detail of the op channel, and the only thing the
/// rest of the crate needs is "give me a `Metadata`, get node's fourteen
/// fields back".
pub(crate) mod fs_paths;
pub(crate) mod fs_stats;
mod fs_watch;
mod hook;
mod host;
pub mod hostcall_reactor;
mod http2_client;
pub(crate) mod http_server;
mod intl;
mod kdf;
mod loader;
pub mod model_registry;
pub mod module_cache;
pub mod native_runtime;
pub(crate) mod net_tcp;
pub mod package_exports;
pub mod package_resolver;
pub mod permission_drift;
mod pi_ai;
pub mod policy_rollout;
pub mod policy_snapshot;
pub mod provider_protocol;
mod registry;
pub mod repair;
pub mod runtime;
pub mod runtime_risk;
pub mod sdk_agent;
pub mod sdk_toolkit;
pub mod secret_broker;
pub mod session_action_origin;
pub mod session_state;
/// RSA PKCS#1 v1.5 signing for `node:crypto`'s `Sign` / `Verify` /
/// `createSign` / `createVerify`. Private for the same reason as `cipher`:
/// `host.rs` is the only caller.
mod signing;
mod sqlite;
mod structured_clone;
pub mod ts_transpiler;
pub mod tui;
pub mod ui_leases;
pub mod wasm_extension;
mod web_binary;
mod web_platform;
mod web_socket;
mod web_streams;
mod webassembly;
mod x509;
pub(crate) mod zlib_stream;

pub use api::*;
pub use auto_repair::*;
pub use autocomplete::*;
pub use bridge::*;
pub use capability_manifest::*;
pub use compatibility_scanner::*;
pub use error::*;
pub use events::*;
pub use exec_mediation::*;
pub use extension_inclusion::*;
pub use extension_index::*;
pub use extension_isolation::*;
pub use extension_license::*;
pub use extension_popularity::*;
pub use extension_preflight::*;
pub use extension_replay::*;
pub use extension_resolution::*;
pub use extension_scoring::*;
pub use extension_validation::*;
pub use fs_connector::*;
pub use hook::*;
pub use host::*;
pub use hostcall_reactor::*;
pub use loader::*;
pub use module_cache::*;
pub use native_runtime::*;
pub use permission_drift::*;
pub use pi_ai::*;
pub use provider_protocol::*;
pub use registry::*;
pub use repair::*;
pub use runtime::*;
pub use runtime_risk::*;
pub use secret_broker::*;
pub use session_action_origin::*;
pub use ts_transpiler::*;
pub use ui_leases::*;
pub use wasm_extension::*;

/// Return the canonical WIT schema text embedded at build time.
///
/// The WIT lives at `docs/wit/extension.wit`; this function returns
/// the same string for embedding in error messages and for the
/// `wit_schema_present` test below.
pub fn wit_schema() -> &'static str {
    api::WIT_SCHEMA
}

/// World name declared in [`wit_schema`].
pub fn wit_world_name() -> &'static str {
    api::WIT_WORLD_NAME
}

/// The provider-bridge protocol header this build expects, as JSON.
///
/// The JS shim carries the same two constants (`PROVIDER_PROTOCOL_VERSION`
/// / `PROVIDER_PROTOCOL_FINGERPRINT`); a test asserts they match, so a
/// shim edited without bumping the header fails in `cargo test` rather
/// than on a user's model turn. See [`provider_protocol`].
pub fn provider_protocol_header() -> serde_json::Value {
    serde_json::to_value(provider_protocol::ProviderProtocol::current())
        .expect("ProviderProtocol is a plain struct")
}

/// Package name declared in [`wit_schema`].
pub fn wit_package_name() -> &'static str {
    api::WIT_PACKAGE_NAME
}

#[cfg(test)]
mod wit_schema_tests {
    use super::*;

    #[test]
    fn wit_schema_present() {
        let schema = wit_schema();
        assert!(!schema.is_empty(), "WIT schema must not be empty");
        assert!(
            schema.contains(wit_world_name()),
            "WIT schema must declare world `{}`",
            wit_world_name()
        );
        assert!(
            schema.contains("interface host"),
            "WIT schema must declare `host` interface"
        );
        assert!(
            schema.contains("interface extension"),
            "WIT schema must declare `extension` interface"
        );
        assert!(
            schema.contains(wit_package_name()),
            "WIT schema must declare package `{}`",
            wit_package_name()
        );
    }

    #[test]
    fn wit_binds_match_host_imports() {
        let schema = wit_schema();
        for required in [
            "init",
            "handle-tool",
            "handle-slash",
            "handle-event",
            "shutdown",
        ] {
            assert!(
                schema.contains(required),
                "WIT schema must bind `{required}` from the extension interface"
            );
        }
    }
}
