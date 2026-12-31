//! `node:v8` — `serialize` / `deserialize` for real (JSON over UTF-8, the
//! reference implementation's form), `getHeapStatistics` answered from the
//! host's live `process.memoryUsage`, and `writeHeapSnapshot` refused with the
//! reason.
//!
//! `writeHeapSnapshot` is the one a bundled extension reaches for (`pi-lens`
//! imports it), and it refuses rather than answering: writing a V8 heap
//! snapshot means reading the engine's heap format, which this host does not
//! expose, and returning a path it never wrote would be a lie. `pi-lens`
//! wraps the call in `try`/`catch` and degrades to "no snapshot", so the
//! refusal lands on its existing fallback path.
//!
//! The export list ([`EXPORTS`]) is checked name-for-name against the fragment
//! ([`INSTALL_SCRIPT`]) at boot.

use super::VirtualModule;

/// `node:v8` (and the bare `v8` alias).
pub(crate) const MODULE: VirtualModule = VirtualModule {
    specifier: "node:v8",
    aliases: &["v8"],
    exports: EXPORTS,
    install_script: INSTALL_SCRIPT,
};

/// The reference module's surface (`serialize`, `deserialize`) plus
/// `writeHeapSnapshot` — which the reference does not export, but a dependent
/// imports it by name and this host checks imported names against the list, so
/// omitting it fails the load outright — plus a real `getHeapStatistics`.
pub(crate) const EXPORTS: &[&str] = &[
    "serialize",
    "deserialize",
    "writeHeapSnapshot",
    "getHeapStatistics",
];

/// The module object and its alias.
const INSTALL_SCRIPT: &str = concat!(
    "(() => {\n",
    include_str!("../../../runtime/v8-module.js"),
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
        for specifier in ["node:v8", "v8"] {
            assert!(
                INSTALL_SCRIPT.contains(&format!(
                    "globalThis.__pi_virtual_modules[\"{specifier}\"] ="
                )),
                "the fragment does not register `{specifier}`"
            );
        }
    }

    /// The two real entry points must be real, not refusals — the whole point
    /// of shipping this module is that they answer.
    #[test]
    fn serialize_and_deserialize_are_real() {
        assert!(
            INSTALL_SCRIPT.contains("JSON.stringify(value)"),
            "serialize must produce data, not throw"
        );
        assert!(
            INSTALL_SCRIPT.contains("JSON.parse(__fromBuffer(value))"),
            "deserialize must round-trip it"
        );
    }

    /// The heap statistics must come from the host's real numbers, not zeros.
    #[test]
    fn heap_statistics_are_live() {
        assert!(
            INSTALL_SCRIPT.contains("process.memoryUsage()"),
            "getHeapStatistics must read the host's real memory usage"
        );
        assert!(
            INSTALL_SCRIPT.contains("total_heap_size: usage.heapTotal"),
            "V8's field names must map onto the host's fields"
        );
    }

    /// The one refusal must name itself and point at what the host does have.
    #[test]
    fn write_heap_snapshot_refuses_with_a_reason() {
        assert!(
            INSTALL_SCRIPT.contains("writeHeapSnapshot is not available"),
            "the refusal must be a named error, not a fabricated path"
        );
        assert!(
            INSTALL_SCRIPT.contains("process.memoryUsage()"),
            "the refusal must point at the statistics the host does have"
        );
    }
}
