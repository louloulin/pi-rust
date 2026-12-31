// ---------------------------------------------------------------------------
// `node:timers` is a namespace over the same four functions — extensions
// that import them expect the module, and a bare global is not the same
// thing to `import { setTimeout } from "node:timers"`.
//
// `setImmediate` is a zero-delay timer. Node runs it in the check phase,
// after the current I/O, which a host with one runtime and no event loop
// phases cannot express; a 0ms timer is the nearest true statement, and
// the difference is only observable in code that depends on ordering
// against I/O completion.
const __pi_timers_promises_module = {
  setTimeout(delay, value, options) {
    return __pi_timers_promise(delay, value, options);
  },
  setImmediate(value, options) {
    return __pi_timers_promise(0, value, options);
  },
};
__pi_timers_promises_module.default = __pi_timers_promises_module;

// The prelude's `makeAbortError` is a lexical binding of the prelude script,
// so this fragment builds its own. `DOMException` is an engine global (not a
// prelude binding), so the reason is the same class Node hands back; the
// `Error` branch keeps the `name`/`code` contract on an engine without it.
function abortError() {
  if (typeof globalThis.DOMException === "function") {
    return new globalThis.DOMException("This operation was aborted", "AbortError");
  }
  const error = new Error("This operation was aborted");
  error.name = "AbortError";
  error.code = 20;
  return error;
}

function __pi_timers_promise(delay, value, options) {
  return new Promise((resolve, reject) => {
    const signal = options && options.signal;
    if (signal && signal.aborted) {
      reject(signal.reason === undefined ? abortError() : signal.reason);
      return;
    }
    const timer = globalThis.setTimeout(() => {
      if (signal && typeof signal.removeEventListener === "function") {
        signal.removeEventListener("abort", onAbort);
      }
      resolve(value);
    }, Number(delay) || 0);
    function onAbort() {
      globalThis.clearTimeout(timer);
      reject(signal.reason === undefined ? abortError() : signal.reason);
    }
    if (signal && typeof signal.addEventListener === "function") {
      signal.addEventListener("abort", onAbort, { once: true });
    }
  });
}

const __pi_timers_module = {
  setTimeout: globalThis.setTimeout,
  clearTimeout: globalThis.clearTimeout,
  setInterval: globalThis.setInterval,
  clearInterval: globalThis.clearTimeout,
  setImmediate(callback, ...args) {
    return globalThis.setTimeout(callback, 0, ...args);
  },
  clearImmediate: globalThis.clearTimeout,
  promises: __pi_timers_promises_module,
};
// ---------------------------------------------------------------------------

globalThis.__pi_virtual_modules["node:timers"] = __pi_timers_module;
globalThis.__pi_virtual_modules["timers"] = __pi_timers_module;
globalThis.__pi_virtual_modules["node:timers/promises"] = __pi_timers_promises_module;
globalThis.__pi_virtual_modules["timers/promises"] = __pi_timers_promises_module;
