//! `node:https` — the Node-shaped wrapper over `node:http`'s client, so a
//! bundled extension's `https.get(url, { headers }, cb)` links.
//!
//! What the fragment ([`INSTALL_SCRIPT`]) owns is exactly what every
//! Rust-owned module owns: the module object, the export list
//! ([`EXPORTS`], checked name-for-name against the script at boot), and the
//! `node:https` / `https` identity. There is no behavior beyond that — the
//! request path is `node:http`'s, this host has no raw-socket outbound
//! client, and the server half is refused because the host binds no TLS
//! listener. Both refusals are named errors rather than missing methods, so
//! `import https from "node:https"` succeeds, `typeof https.get` is
//! `"function"`, and an extension that calls it is told what to use instead.

use super::VirtualModule;

/// `node:https` (and the bare `https` alias).
pub(crate) const MODULE: VirtualModule = VirtualModule {
    specifier: "node:https",
    aliases: &["https"],
    exports: EXPORTS,
    install_script: INSTALL_SCRIPT,
};

/// Every name `node:https` publishes, matching the reference module's
/// surface (`request`, `get`, `createServer`, `globalAgent`).
pub(crate) const EXPORTS: &[&str] = &["request", "get", "createServer", "globalAgent"];

/// The module object and its alias.
const INSTALL_SCRIPT: &str = concat!(
    "(() => {\n",
    include_str!("../../../runtime/https-module.js"),
    "\n})();\n"
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_export_list_matches_the_script() {
        for name in EXPORTS {
            assert!(
                INSTALL_SCRIPT.contains(&format!("{name}:")),
                "`{name}` is declared but the fragment does not publish it"
            );
        }
        assert_eq!(EXPORTS.len(), 4);
    }

    #[test]
    fn the_fragment_registers_both_specifiers() {
        for specifier in ["node:https", "https"] {
            assert!(
                INSTALL_SCRIPT.contains(&format!(
                    "globalThis.__pi_virtual_modules[\"{specifier}\"] ="
                )),
                "the fragment does not register `{specifier}`"
            );
        }
    }

    /// The wrapper delegates to `node:http` out of the registry, which is
    /// why it has to install after it; the fragment may not reach anything
    /// else the prelude owns.
    #[test]
    fn the_fragment_reads_node_http_and_nothing_else() {
        assert!(
            INSTALL_SCRIPT.contains("globalThis.__pi_virtual_modules[\"node:http\"]"),
            "the wrapper must delegate to node:http"
        );
        for forbidden in ["__pi_node_call", "require(", "import "] {
            assert!(
                !INSTALL_SCRIPT.contains(forbidden),
                "the fragment reaches `{forbidden}`, which it may not"
            );
        }
    }

    #[test]
    fn both_halves_refuse_with_a_reason() {
        assert!(
            INSTALL_SCRIPT.contains("node:https.createServer is not implemented"),
            "createServer must explain that the host binds no TLS listener"
        );
        assert!(
            INSTALL_SCRIPT.contains("use the global fetch() instead"),
            "the client-side refusal must point at fetch"
        );
    }
}
