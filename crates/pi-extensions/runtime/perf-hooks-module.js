// ---------------------------------------------------------------------------
// `node:perf_hooks` — the performance clock, plus the telemetry surface a
// bundle imports at load time.
//
// `performance` is the host's real clock instance (`globalThis.performance`),
// so `performance.now()` here is the same number as the bare global and the
// same number `process.hrtime` is measured against. The two telemetry
// entry points are deliberately different in kind:
//
//   * `PerformanceObserver` is an inert observer — constructing one and
//     calling `observe` collects nothing, `disconnect` is a no-op. That is
//     harmless: a caller that never receives an entry sees the same thing it
//     sees on Node when nothing matched.
//
//   * `monitorEventLoopDelay` throws. It hands back a live histogram of
//     event-loop occupancy, and the only honest answer this host has is that
//     it does not sample the loop. Returning a frozen zero would be a silent
//     lie in a metrics path. Dependents that can live without it — `pi-lens`
//     wraps the call in try/catch and logs "telemetry disabled" — degrade on
//     their own; the rest are told exactly what is missing.
// ---------------------------------------------------------------------------

function unsupported(name) {
  throw new Error(
    "node:perf_hooks." +
      name +
      " is not available in this pi extension host: the runtime does not sample event-loop delay. Use performance.now() for wall-clock timing instead.",
  );
}

// The host installs the real clock as a global; reuse that exact instance so
// there is one clock, not two. The fallback only runs if the host has none.
const perf =
  globalThis.performance && typeof globalThis.performance.now === "function"
    ? globalThis.performance
    : {
        now: () => Date.now(),
        mark: () => {},
        measure: () => {},
        clearMarks: () => {},
        clearMeasures: () => {},
        getEntries: () => [],
        getEntriesByType: () => [],
        getEntriesByName: () => [],
      };

function monitorEventLoopDelay() {
  unsupported("monitorEventLoopDelay");
}

// The observer is the *global* one when the web-globals fragment installed
// it, so the two names cannot drift into two classes — an extension that
// compares `new PerformanceObserver()` against `globalThis.PerformanceObserver`
// on node gets the same constructor, and it does here too.
//
// Inert either way: the names must link (a bundle imports them at load), but
// the runtime keeps no performance-entry buffer for a callback to read, so
// `observe` collects nothing and `disconnect` has nothing to release.
const PerformanceObserver =
  typeof globalThis.PerformanceObserver === "function"
    ? globalThis.PerformanceObserver
    : class PerformanceObserver {
        constructor(callback) {
          this._callback = callback;
        }
        observe() {}
        disconnect() {}
        takeRecords() {
          return [];
        }
      };

const perfHooks = {
  performance: perf,
  constants: {},
  PerformanceObserver: PerformanceObserver,
  monitorEventLoopDelay: monitorEventLoopDelay,
};
perfHooks.default = perfHooks;

globalThis.__pi_virtual_modules["node:perf_hooks"] = perfHooks;
globalThis.__pi_virtual_modules["perf_hooks"] = perfHooks;
