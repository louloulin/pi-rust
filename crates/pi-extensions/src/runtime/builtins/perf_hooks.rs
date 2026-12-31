//! `node:perf_hooks` — the performance clock, plus the telemetry surface a
//! bundled extension imports at load time.
//!
//! `performance` is the host's own clock instance, so there is exactly one
//! clock. `PerformanceObserver` is inert (the names link, nothing is
//! collected — harmless), while `monitorEventLoopDelay` refuses with the
//! reason: the host does not sample event-loop delay, and returning a frozen
//! zero would be a silent lie in a metrics path. `pi-lens` wraps that call in
//! `try`/`catch` and degrades to "telemetry disabled", which is the shape the
//! refusal is designed for.
//!
//! The export list ([`EXPORTS`]) is checked name-for-name against the fragment
//! ([`INSTALL_SCRIPT`]) at boot.

use super::VirtualModule;

/// `node:perf_hooks` (and the bare `perf_hooks` alias).
pub(crate) const MODULE: VirtualModule = VirtualModule {
    specifier: "node:perf_hooks",
    aliases: &["perf_hooks"],
    exports: EXPORTS,
    install_script: INSTALL_SCRIPT,
};

/// The reference module's surface, plus `monitorEventLoopDelay` — which the
/// reference does not export, but a dependent imports it by name and this
/// host checks imported names against the list, so omitting it fails the load
/// rather than the call.
pub(crate) const EXPORTS: &[&str] = &[
    "performance",
    "constants",
    "PerformanceObserver",
    "monitorEventLoopDelay",
];

/// The module object and its alias.
const INSTALL_SCRIPT: &str = concat!(
    "(() => {\n",
    include_str!("../../../runtime/perf-hooks-module.js"),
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
        for specifier in ["node:perf_hooks", "perf_hooks"] {
            assert!(
                INSTALL_SCRIPT.contains(&format!(
                    "globalThis.__pi_virtual_modules[\"{specifier}\"] ="
                )),
                "the fragment does not register `{specifier}`"
            );
        }
    }

    /// `performance` must be the host's own clock, not a second one.
    #[test]
    fn performance_reuses_the_host_clock() {
        assert!(
            INSTALL_SCRIPT.contains("globalThis.performance"),
            "the fragment must reach the host clock rather than build a new one"
        );
    }

    /// The refusal has to name itself and say what to use instead.
    #[test]
    fn monitor_event_loop_delay_refuses_with_a_reason() {
        assert!(
            INSTALL_SCRIPT.contains("\" is not available in this pi extension host"),
            "the refusal must be a named error, not a fake histogram"
        );
        assert!(
            INSTALL_SCRIPT.contains("performance.now()"),
            "the refusal must point at the clock the host does have"
        );
    }

    /// The observer is inert, not a refusal: nothing matches an entry, which
    /// is what a caller sees on Node anyway.
    #[test]
    fn the_observer_is_inert_rather_than_throwing() {
        assert!(
            INSTALL_SCRIPT.contains("observe() {}"),
            "observe must collect nothing rather than throw"
        );
        assert!(
            INSTALL_SCRIPT.contains("takeRecords()"),
            "takeRecords must answer an empty list, not undefined"
        );
    }
}
