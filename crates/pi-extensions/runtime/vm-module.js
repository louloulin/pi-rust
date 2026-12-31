// ---------------------------------------------------------------------------
// `node:vm` — disabled, in the reference implementation's form: the module
// exists so imports link, every entry point that would run code throws with
// the reason, and the one harmless call (`createContext`) answers.
//
// The extension host already runs inside one sandbox; a nested `vm` context
// would either break out of it or be a second host nobody asked for, so
// neither is offered. What real dependents need at load time is the *names*
// — a bundler that sees `import vm from "node:vm"` fails the whole bundle
// when the specifier is missing, for a dependency the extension may never
// exercise at runtime (`@quintinshaw/pi-dynamic-workflows` ships this
// import in a vendored dependency).
// ---------------------------------------------------------------------------

function unsupported(name) {
  throw new Error(
    "node:vm." + name + " is not available in this pi extension host: the runtime does not run nested script contexts.",
  );
}

function runInContext() {
  unsupported("runInContext");
}

function runInNewContext() {
  unsupported("runInNewContext");
}

function runInThisContext() {
  unsupported("runInThisContext");
}

// Returning the sandbox is the reference behaviour and is genuinely inert:
// the caller gets its own object back, with no context wrapped around it.
function createContext(sandbox) {
  return sandbox || {};
}

class Script {
  constructor() {
    unsupported("Script");
  }
}

const vm = {
  runInContext: runInContext,
  runInNewContext: runInNewContext,
  runInThisContext: runInThisContext,
  createContext: createContext,
  Script: Script,
};
vm.default = vm;

globalThis.__pi_virtual_modules["node:vm"] = vm;
globalThis.__pi_virtual_modules["vm"] = vm;
