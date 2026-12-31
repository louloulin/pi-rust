// `node:module` — the CommonJS module facade, scoped to the virtual
// module map.
//
// The consumers are real and their shapes differ: `doom-overlay/doom-engine.ts:6`
// and `core/extensions/loader.ts:76` read `createRequire(import.meta.url)`,
// `chord/src/node/bundle-loader.ts:177` passes a *path* and then gates package
// names on `isBuiltin(specifier)` (:180, :206), `tui/src/native-module-path.ts:5`
// calls `require.resolve("@earendil-works/pi-tui")` inside a `try`/`catch`, and
// `tui/test/native-platform.test.ts:59,85` mocks a native addon through
// `new Module(path)` + `require.cache[path]`. So `createRequire` resolves
// *bridged* modules — the builtins and the SDK virtual modules — and nothing
// else; `require.cache` is the real `Module._cache`; and an unresolvable
// specifier throws so the `try`/`catch` above behaves like it does on Node.
// That last part is the deliberate sandbox line: widening it to arbitrary files
// off disk is a separate decision, not a side effect of adding a module (see
// `docs/NODE_BUILTINS.md`, "Not bridged"). `registerHooks`
// (`ai/test/lazy-module-load.test.ts:19`, `experimental/source-resolver.ts:2`)
// stays a documented gap.
//
// `builtinModules` / `isBuiltin` are derived from the virtual module map
// rather than from Node's full builtin list, so they answer "what can this
// host actually resolve?": `isBuiltin("node:stream")` is `false` here where
// Node says `true`. `Module` is present for the one upstream shape that mocks
// a native addon (`packages/tui/test/native-platform.test.ts:85` constructs
// `new Module(path)` and writes `require.cache[path]`), so `require.cache` is
// a real store consulted by `require()` — not a decorative object.
// ---------------------------------------------------------------------------

const __pi_module_module = (() => {
  const hasOwn = (target, key) => Object.prototype.hasOwnProperty.call(target, key);

  function invalidArgType(name, value) {
    const received = value === null ? "null" : typeof value;
    const error = new TypeError(
      'The "' + name + '" argument must be of type string. Received type ' + received,
    );
    error.code = "ERR_INVALID_ARG_TYPE";
    return error;
  }

  function moduleNotFound(specifier, requester) {
    let message = "Cannot find module '" + specifier + "'";
    if (specifier.indexOf("node:") === 0) {
      message +=
        " (`" +
        specifier +
        "` is a Node builtin the pi extension host does not bridge; docs/NODE_BUILTINS.md lists what it does)";
    }
    if (requester) message += "\nRequire stack:\n- " + requester;
    const error = new Error(message);
    error.code = "MODULE_NOT_FOUND";
    if (requester) error.requireStack = [requester];
    return error;
  }

  function makeRequire(requester) {
    function requireFromModule(specifier) {
      const key = String(specifier);
      const virtual = globalThis.__pi_virtual_modules[key];
      if (virtual) return virtual;
      const cached = Module._cache[key];
      if (cached && cached.exports !== undefined) return cached.exports;
      throw moduleNotFound(key, requester);
    }

    requireFromModule.resolve = function resolve(specifier) {
      const key = String(specifier);
      if (globalThis.__pi_virtual_modules[key]) return key;
      if (Module._cache[key]) return key;
      throw moduleNotFound(key, requester);
    };
    // Node's `require.cache` *is* `Module._cache`; keeping one store means a
    // mocked module is visible from either handle.
    requireFromModule.cache = Module._cache;
    requireFromModule.main = undefined;
    return requireFromModule;
  }

  /** `module.createRequire(from)` / `Module.createRequire(from)`. */
  function createRequire(from) {
    let requester = "";
    if (typeof from === "string") requester = from;
    else if (from && typeof from === "object" && typeof from.href === "string") {
      requester = from.href;
    } else {
      throw invalidArgType("filename", from);
    }
    return makeRequire(requester);
  }

  function isBuiltin(specifier) {
    if (typeof specifier !== "string") throw invalidArgType("specifier", specifier);
    const key = specifier.indexOf("node:") === 0 ? specifier : "node:" + specifier;
    return hasOwn(globalThis.__pi_virtual_modules, key);
  }

  let builtinCache = null;
  function builtinModules() {
    if (builtinCache) return builtinCache;
    const names = [];
    for (const key of Object.keys(globalThis.__pi_virtual_modules)) {
      if (key.indexOf("node:") === 0) names.push(key.slice("node:".length));
    }
    builtinCache = Object.freeze(names.sort());
    return builtinCache;
  }

  class Module {
    constructor(id, parent) {
      this.id = id === undefined ? "" : String(id);
      this.path = this.id;
      this.filename = this.id;
      this.exports = {};
      this.loaded = false;
      this.children = [];
      this.paths = [];
      if (parent) this.parent = parent;
    }

    require(specifier) {
      return makeRequire(this.filename || this.id)(specifier);
    }
  }
  Module._cache = Object.create(null);
  Module.createRequire = createRequire;
  Module.isBuiltin = isBuiltin;
  Object.defineProperty(Module, "builtinModules", {
    get: builtinModules,
    enumerable: true,
  });

  /**
   * `module.enableCompileCache([dir])` — node's V8 code cache.
   *
   * This host has its own: the QuickJS bytecode cache in
   * `crate::module_cache::bytecode`, keyed on each module's own bytes and
   * written by the loader. So the honest answer is `disabled` with the
   * reason, which is one of the four statuses node defines — a caller
   * branches on `status`, and `"enabled"` here would be a claim about a
   * cache this host would not be populating on the caller's behalf.
   *
   * The shape matches node's: `{status, message}`, and `directory` only
   * when a cache is actually in use.
   */
  function enableCompileCache() {
    return {
      status: "disabled",
      message:
        "the pi extension host caches compiled modules itself; module.enableCompileCache has nothing to enable",
    };
  }

  /**
   * `module._nodeModulePaths(from)` — the `node_modules` directories node
   * would search from a directory.
   *
   * An underscore-prefixed internal, and published anyway: a bundled
   * dependency reaches for it to decide where to look, and a missing
   * function is a crash where a correct answer costs a path walk. The walk
   * is node's own — from `from` upward, appending `node_modules`, stopping
   * at the filesystem root — and the directories are returned whether or not
   * they exist, which is what node does and what a caller checking
   * `existsSync` expects.
   */
  function nodeModulePaths(from) {
    const pathModule = globalThis.__pi_virtual_modules["node:path"];
    let current = pathModule.resolve(String(from));
    const paths = [];
    for (;;) {
      // A path whose last segment is already `node_modules` is not searched
      // twice — node skips the duplicate.
      if (pathModule.basename(current) !== "node_modules") {
        paths.push(pathModule.join(current, "node_modules"));
      }
      const parent = pathModule.dirname(current);
      if (parent === current) break;
      current = parent;
    }
    return paths;
  }

  /**
   * `module.registerHooks({resolve, load})` — install synchronous ESM hooks.
   *
   * The hooks live on `globalThis.__pi_module_hooks` and are called by the
   * Rust loader through the `Ctx` rquickjs hands it: `Loader::load` and
   * `Resolver::resolve` both receive the engine's context precisely so a
   * loader can evaluate JavaScript, so the call is not a re-entry — it is
   * the documented API.
   *
   * The bridge flattens the handshake to strings: the Rust side passes
   * `(specifier, contextJson)` and reads a JSON string back, and this
   * wrapper converts both ways, so a hook written against node's shape —
   * `(specifier, contextObject, nextResolve)` returning `{url}` — works
   * without knowing the crossing exists. The chain's `nextResolve` is the
   * one part that cannot cross as a plain value; see its own note below.
   *
   * Only synchronous hooks are accepted. Node's `register` runs its hooks on
   * a dedicated loader thread and awaits them; this loader's callback is
   * synchronous, so an async hook would return a promise into code that
   * cannot await it. That is why `module.register` stays absent.
   */
  function registerHooks(hooks) {
    if (hooks === null || typeof hooks !== "object") {
      throw new TypeError(
        'The "hooks" argument must be of type object. Received ' +
          (hooks === null ? "null" : typeof hooks),
      );
    }
    for (const which of ["resolve", "load"]) {
      const hook = hooks[which];
      if (
        hook !== undefined &&
        hook !== null &&
        typeof hook === "function" &&
        hook.constructor !== undefined &&
        hook.constructor.name === "AsyncFunction"
      ) {
        throw new TypeError(
          "An async function cannot be used with synchronous registerHooks",
        );
      }
    }
    const bridge = {
      resolve: typeof hooks.resolve === "function"
        ? function (specifierJson, contextJson) {
            const request = JSON.parse(specifierJson);
            const answer = hooks.resolve(
              request.specifier,
              JSON.parse(contextJson === undefined || contextJson === null ? "{}" : contextJson),
              nextResolve,
            );
            return answer === undefined || answer === null ? null : JSON.stringify(answer);
          }
        : null,
      load: typeof hooks.load === "function"
        ? function (urlJson, contextJson) {
            const request = JSON.parse(urlJson);
            const answer = hooks.load(
              request.url,
              JSON.parse(contextJson === undefined || contextJson === null ? "{}" : contextJson),
              nextLoad,
            );
            return answer === undefined || answer === null ? null : JSON.stringify(answer);
          }
        : null,
    };
    globalThis.__pi_module_hooks = bridge;
    return undefined;
  }

  /**
   * `nextResolve` / `nextLoad` — the chain's third argument.
   *
   * node's chained hooks call `nextResolve(specifier, context)` to hand the
   * request on to the next link, which is how a hook says "not mine,
   * continue". Below the hooks there is exactly one more link — this host's
   * own resolution — and it is Rust, which is the caller of this whole
   * handshake. So the call cannot resolve inline: it returns a **marker**
   * naming what to resolve, and the loader performs the default resolution
   * when it reads the answer.
   *
   * That covers the shape every real hook uses — `return nextResolve(…)`,
   * with the result handed straight back — and it is the documented edge of
   * this bridge: a hook that *inspects* the returned value before returning
   * it sees the marker object, not a `{ url }`. The corpus does not: both
   * of its hooks return the call's result unchanged.
   */
  function nextResolve(specifier, context) {
    if (typeof specifier !== "string" || specifier === "") {
      throw new TypeError('The "specifier" argument must be a nonempty string');
    }
    return { __pi_chain: "resolve", specifier: specifier, context: context ?? {} };
  }

  function nextLoad(url, context) {
    if (typeof url !== "string" || url === "") {
      throw new TypeError('The "url" argument must be a nonempty string');
    }
    return { __pi_chain: "load", url: url, context: context ?? {} };
  }

  const mod = {
    createRequire: createRequire,
    isBuiltin: isBuiltin,
    Module: Module,
    enableCompileCache: enableCompileCache,
    _nodeModulePaths: nodeModulePaths,
    registerHooks: registerHooks,
  };
  Object.defineProperty(mod, "builtinModules", {
    get: builtinModules,
    enumerable: true,
  });
  mod.default = mod;
  // Deliberately not frozen — see the note above `globalThis.__pi_virtual_modules`.
  return mod;
})();

globalThis.__pi_virtual_modules["node:module"] = __pi_module_module;
globalThis.__pi_virtual_modules["module"] = __pi_module_module;
