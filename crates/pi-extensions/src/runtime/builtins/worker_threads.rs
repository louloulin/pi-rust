//! `node:worker_threads` — the main-thread surface, so a bundle that
//! imports it links.
//!
//! The runtime is single-threaded, so a `Worker` cannot be provided; what
//! this module owns is the *contract*: the object ([`INSTALL_SCRIPT`]), the
//! export list ([`EXPORTS`], checked name-for-name at boot), and the
//! `node:worker_threads` / `worker_threads` identity.
//!
//! Why the module has to exist at all: `pi-lens` ships one esbuild bundle
//! whose chunks import `threadId` and `Worker` from `node:worker_threads`.
//! A missing specifier is a load-time failure for the whole bundle, so an
//! extension whose real subject is linting could not load at all. The
//! fragment publishes main-thread values and a `Worker` whose constructor
//! throws with the reason — an extension that genuinely spawns gets told the
//! platform cannot, instead of a worker that silently never runs.

use super::VirtualModule;

/// `node:worker_threads` (and the bare `worker_threads` alias).
pub(crate) const MODULE: VirtualModule = VirtualModule {
    specifier: "node:worker_threads",
    aliases: &["worker_threads"],
    exports: EXPORTS,
    install_script: INSTALL_SCRIPT,
};

/// Every name `node:worker_threads` publishes.
pub(crate) const EXPORTS: &[&str] = &[
    "isMainThread",
    "threadId",
    "workerData",
    "parentPort",
    "Worker",
];

/// The module object and its alias.
const INSTALL_SCRIPT: &str = concat!(
    "(() => {\n",
    include_str!("../../../runtime/worker_threads-module.js"),
    "\n})();\n"
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_export_list_matches_the_script() {
        for name in EXPORTS {
            assert!(
                INSTALL_SCRIPT.contains(name),
                "`{name}` is declared but the fragment does not publish it"
            );
        }
    }

    #[test]
    fn the_fragment_registers_both_specifiers() {
        for specifier in ["node:worker_threads", "worker_threads"] {
            assert!(
                INSTALL_SCRIPT.contains(&format!(
                    "globalThis.__pi_virtual_modules[\"{specifier}\"] ="
                )),
                "the fragment does not register `{specifier}`"
            );
        }
    }

    #[test]
    fn the_worker_throws_rather_than_faking_a_worker() {
        assert!(
            INSTALL_SCRIPT.contains("not available in this pi extension host"),
            "constructing a Worker must explain why it cannot work"
        );
    }
}
