// ---------------------------------------------------------------------------
// The `WebAssembly` namespace.
//
// The engine lives in Rust (`src/webassembly.rs`); what is here is the part
// that has to be a live JS value: the namespace, the three error classes,
// the `Module` / `Instance` / `Global` constructors, their prototypes and
// `Symbol.toStringTag`s, and the callable export objects. The same division
// the User Timing globals and `Blob` / `File` draw, for the same reason —
// only JS can hand back object identity, and only Rust should own state.
//
// `tests/fixtures/webassembly_probe.mjs` records node v24.16.0 and
// `tests/webassembly.rs` replays it here, leaf by leaf. Four places where
// node's answer is not the obvious one are load-bearing and are called out
// at their definitions below:
//
//   * `WebAssembly.Function` does not exist. `web-tree-sitter` gates a
//     typed-function path on `typeof WebAssembly.Function === "function"`,
//     so installing it would take a *different* branch than node does.
//   * A missing import *module* is a `TypeError`; a missing or wrong-typed
//     import *member* is a `LinkError`.
//   * An exported function's `name` is its export **index**, not its
//     export name, and its `toString()` is `function 0() { [native code] }`.
//     Emscripten's `getCFunc` machinery pattern-matches that string.
//   * `WebAssembly.Memory` and `WebAssembly.Table` are absent on purpose;
//     see the Rust module docs for why neither can be made correct here.
// ---------------------------------------------------------------------------

(function installWebAssembly() {
  if (typeof globalThis.host_node_call !== "function") return;

  /**
   * The private slot. A `Symbol` rather than a string so it stays out of
   * `Object.keys`, which node reports as `[]` for every handle-bearing
   * object here, and so no extension can reach the host handle by guessing
   * a property name.
   */
  const SLOT = Symbol("pi.wasm");

  /**
   * The caller's real import object, by instance handle.
   *
   * `wasm.instantiate` only ever sees `importShape`, so this is the only
   * place the functions themselves survive. The driver loop reads it when the
   * engine thread asks for a callback.
   */
  const __pi_wasm_imports = new Map();

  /** Which instance a driven call belongs to, by token. */
  const __pi_wasm_call_instance = new Map();

  /**
   * The error an import threw, by token.
   *
   * Node propagates the *original* error out of a wasm call — an import that
   * throws `new Error("x")` surfaces as that `Error`, not as a
   * `WebAssembly.RuntimeError` — and the error object only exists here, on
   * the side that called the import. So the driver keeps it and rethrows it
   * when the host reports the call failed, instead of asking the host to
   * round-trip a class name it has no way to reconstruct.
   */
  const __pi_wasm_call_error = new Map();

  /** Bytes as base64 — the wire shape every codec op in this host uses. */
  function toBase64(bytes) {
    return globalThis.__pi_virtual_modules["node:buffer"].Buffer.from(bytes).toString("base64");
  }

  /**
   * Reduce a `BufferSource` to base64, or throw the way node does.
   *
   * `ArrayBuffer`, every `TypedArray` and a `Buffer` are accepted; a
   * `DataView` is not. That last one is measured, not inferred — node's
   * `WebAssembly.validate(new DataView(buf))` throws `TypeError` even
   * though `DataView` is an `ArrayBufferView`, so a host that accepts
   * everything `ArrayBuffer.isView` returns diverges on a case a consumer
   * can hit by passing a view it sliced out of something.
   */
  function bufferSourceBase64(source) {
    if (source instanceof ArrayBuffer) {
      return toBase64(new Uint8Array(source));
    }
    if (ArrayBuffer.isView(source)) {
      if (Object.prototype.toString.call(source) === "[object DataView]") {
        throw new TypeError("WebAssembly: input is not a BufferSource");
      }
      return toBase64(
        new Uint8Array(source.buffer, source.byteOffset, source.byteLength),
      );
    }
    throw new TypeError("WebAssembly: input is not a BufferSource");
  }

  /**
   * The *shape* of an import object, which is all `wasm.instantiate` needs.
   *
   * The values themselves are JS functions and stay here: the engine thread
   * cannot call them (see the Rust module docs), so what crosses for the
   * *instantiate* step is `{ "env": { "boom": true } }` — enough to tell a
   * missing module from a missing member, which is the distinction node draws
   * and the one a `LinkError` check depends on. The functions are reached
   * later, one call at a time, through the driver loop in `driveCall`.
   * One level deep because a wasm import is exactly two levels deep, and
   * walking further would risk a cycle in somebody's import object.
   */
  function importShape(imports) {
    if (imports === undefined || imports === null) return {};
    const shape = {};
    for (const moduleName of Object.keys(imports)) {
      const value = imports[moduleName];
      if (value === null || (typeof value !== "object" && typeof value !== "function")) {
        shape[moduleName] = {};
        continue;
      }
      // `true` for a member the host can satisfy and `false` for one it
      // cannot, because node draws the line on the *type*: offering
      // `{ env: { boom: 1 } }` for a function import is a `LinkError`, not
      // a success, and a host that only counted keys would instantiate a
      // module that then traps.
      const members = {};
      for (const memberName of Object.keys(value)) {
        members[memberName] = typeof value[memberName] === "function";
      }
      shape[moduleName] = members;
    }
    return shape;
  }

  /**
   * Arguments as the host wants them.
   *
   * A `BigInt` becomes its decimal string and comes back as a `BigInt`;
   * everything else crosses as the JSON value it already is and the host
   * applies the wasm coercion rules (truncate toward zero, `0` for
   * non-numeric, `0` for a missing argument, extras dropped).
   */
  function encodeArgs(args) {
    const out = [];
    for (let index = 0; index < args.length; index++) {
      const value = args[index];
      out.push(typeof value === "bigint" ? value.toString() : value);
    }
    return out;
  }

  /** A host result back into the JS value node would have produced. */
  function decodeResult(value) {
    return typeof value === "string" ? BigInt(value) : value;
  }

  // -- the three error classes -----------------------------------------------

  // The explicit constructor is not ceremony: it is what makes
  // `WebAssembly.CompileError.length` answer 1. A bare
  // `class X extends Error {}` reports 0, and `Function.length` is the
  // arity a consumer reads to decide how to call something.
  class CompileError extends Error {
    constructor(message) {
      super(message);
    }
  }
  class LinkError extends Error {
    constructor(message) {
      super(message);
    }
  }
  class RuntimeError extends Error {
    constructor(message) {
      super(message);
    }
  }

  // `name` is an *own* prototype property on all three, not inherited from
  // `Error.prototype` — a consumer formats `error.name` because the message
  // is engine-specific, so this is the string they actually read.
  CompileError.prototype.name = "CompileError";
  LinkError.prototype.name = "LinkError";
  RuntimeError.prototype.name = "RuntimeError";
  // `message` stays inherited: `Error.prototype.message` is `""` and
  // `new CompileError("x").message` is `"x"`, which is node's shape.

  // The host raises these by name across the op boundary, and they are not
  // globals, so `__pi_node_call` resolves them through this table.
  const constructors = Object.assign(
    Object.create(null),
    globalThis.__pi_error_constructors,
    { CompileError, LinkError, RuntimeError },
  );
  globalThis.__pi_error_constructors = constructors;

  // -- `Module` ---------------------------------------------------------------

  // The chain node reports is `Module → AbstractModuleSource → Object`.
  // `AbstractModuleSource` is the spec's shared base for the two
  // BufferSource-or-Module shapes, and a consumer that walks the chain —
  // a `try { new Module(bytes) } catch { new Module(module) }` polyfill,
  // for instance — reads it.
  class AbstractModuleSource {}
  class Module extends AbstractModuleSource {
    constructor(source) {
      super();
      if (source instanceof Module) {
        this[SLOT] = source[SLOT];
        return;
      }
      this[SLOT] = __pi_node_call("wasm.compile", {
        bytes: bufferSourceBase64(source),
      }).module;
    }

    /** `Module.exports(module)` — in *index* order, not sorted. */
    static exports(module) {
      return __pi_node_call("wasm.module.exports", { module: handleOf(module) });
    }

    /** `Module.imports(module)`. */
    static imports(module) {
      return __pi_node_call("wasm.module.imports", { module: handleOf(module) });
    }

    /**
     * `Module.customSections(module, name)` — an array of
     * `ArrayBuffer`s, or `[]` when the module has no such section.
     */
    static customSections(module, name) {
      const sections = __pi_node_call("wasm.module.customSections", {
        module: handleOf(module),
        name: String(name),
      });
      const buffer = globalThis.__pi_virtual_modules["node:buffer"].Buffer;
      return sections.map((encoded) => new Uint8Array(buffer.from(encoded, "base64")).buffer);
    }
  }

  Object.defineProperty(Module.prototype, Symbol.toStringTag, {
    value: "WebAssembly.Module",
    configurable: true,
  });
  // -- `Instance` -------------------------------------------------------------

  class Instance {
    // One declared parameter, not two: `WebAssembly.Instance.length` is 1
    // in node and a consumer that reads it before calling decides how many
    // arguments to pass. The import object is read from `arguments`, which
    // is how a two-argument call still works.
    constructor(module) {
      const imports = arguments[1];
      if (!(module instanceof Module)) {
        throw new TypeError("WebAssembly.Instance(): first argument must be a WebAssembly.Module");
      }
      this[SLOT] = __pi_node_call("wasm.instantiate", {
        module: handleOf(module),
        imports: importShape(imports),
      }).instance;
      __pi_wasm_imports.set(this[SLOT], imports === undefined ? {} : imports);
    }

    /**
     * The export namespace: a **null-prototype** object, which is node's
     * shape and is load-bearing — `exports.toString` and
     * `exports.hasOwnProperty` are two ways a consumer probes an unknown
     * export, and an `Object.prototype`-backed object answers both when
     * node answers "not a function" and "false".
     */
    get exports() {
      const meta = __pi_node_call("wasm.instance.exports", { instance: this[SLOT] });
      const exports = Object.create(null);
      for (const entry of meta) {
        if (entry.kind === "function") {
          exports[entry.name] = makeExportFunction(this[SLOT], entry);
        } else if (entry.kind === "global") {
          exports[entry.name] = makeExportGlobal(this[SLOT], entry);
        } else {
          // `memory` and `table` exports cannot be represented; node would
          // hand back a live object, and a placeholder that is merely
          // present would make `if (instance.exports.memory)` take the
          // branch that then fails. `undefined` is the honest answer.
          exports[entry.name] = undefined;
        }
      }
      return exports;
    }
  }

  Object.defineProperty(Instance.prototype, Symbol.toStringTag, {
    value: "WebAssembly.Instance",
    configurable: true,
  });

  // -- `Global` ---------------------------------------------------------------

  /**
   * The `WebAssembly.Global.prototype.value` setter, shared by the class
   * accessor and the enumerable re-definition below.
   *
   * Three rules, all measured on node v24.16.0: an immutable global throws
   * `TypeError` in strict mode (which a module body always is) rather than
   * silently ignoring the write; a `BigInt` into an `i32` global is a
   * `TypeError`; and the reverse — a `Number` into an `i64` global — is
   * one too, because the numeric kind is part of the global's identity and
   * a coercion here would hide a module's own type bug.
   */
  function setGlobalValue(global, next) {
    const slot = global[SLOT];
    if (slot.mutable !== true) {
      throw new TypeError(
        "WebAssembly.Global.prototype.value: set is not allowed on an immutable global",
      );
    }
    const type = slot.type;
    if (type === "i64") {
      if (typeof next !== "bigint") {
        throw new TypeError(
          "WebAssembly.Global.prototype.value: expected a BigInt for an i64 global",
        );
      }
    } else if (typeof next === "bigint") {
      throw new TypeError(
        "WebAssembly.Global.prototype.value: expected a Number for an " + type + " global",
      );
    }
    __pi_node_call("wasm.global.set", { global: slot.handle, value: next });
  }

  class Global {
    constructor(descriptor) {
      if (descriptor === null || typeof descriptor !== "object") {
        throw new TypeError("WebAssembly.Global(): Argument 0 must be a descriptor");
      }
      if (!("value" in descriptor)) {
        throw new TypeError("WebAssembly.Global(): Descriptor must have a 'value' property");
      }
      const valueType = descriptor.value;
      if (typeof valueType !== "string") {
        // Measured: node's message is "Descriptor property 'value' must be a
        // WebAssembly type", and it is the message a consumer sees when it
        // passes an initial value by mistake — a very common mistake,
        // because the property is *named* `value`.
        throw new TypeError(
          "WebAssembly.Global(): Descriptor property 'value' must be a WebAssembly type",
        );
      }
      const mutable = descriptor.mutable === true;
      // There is no initial value in the descriptor — `value` *is* the
      // type — so every global starts at its type's zero, which is what
      // the probe records (`initialValueIsZero`).
      //
      // The handle, the mutability and the type share one slot object.
      // Three `SLOT`-derived keys would read better, but `SLOT` is a
      // `Symbol` and `SLOT + ":mutable"` is a `TypeError`, which is what
      // it was before this was a record.
      this[SLOT] = {
        handle: __pi_node_call("wasm.global.new", {
          valueType,
          mutable,
          initial: 0,
        }).global,
        mutable,
        type: valueType,
      };
    }

    get value() {
      return decodeResult(
        __pi_node_call("wasm.global.get", { global: this[SLOT].handle }).value,
      );
    }

    set value(next) {
      setGlobalValue(this, next);
    }
  }

  Object.defineProperty(Global.prototype, Symbol.toStringTag, {
    value: "WebAssembly.Global",
    configurable: true,
  });
  // WebIDL attributes are enumerable and a class accessor is not, so the
  // descriptor is re-created rather than the accessors read back — reading
  // `Global.prototype.value` would *invoke* the getter, which asks the
  // host for global 0's value at install time.
  Object.defineProperty(Global.prototype, "value", {
    get() {
      return decodeResult(
        __pi_node_call("wasm.global.get", { global: this[SLOT].handle }).value,
      );
    },
    set(next) {
      setGlobalValue(this, next);
    },
    configurable: true,
    enumerable: true,
  });

  // -- export callables -------------------------------------------------------

  /**
   * Resolve one import the engine thread asked for, or throw.
   *
   * The lookup mirrors what `importShape` reported: a member was only
   * promised to the host if it was a function, so anything else here is a
   * caller that mutated its import object after instantiating, and node
   * would have failed the call too.
   */
  function callImport(token, step) {
    const imports = __pi_wasm_imports.get(__pi_wasm_call_instance.get(token));
    const module = imports === undefined ? undefined : imports[step.module];
    const fn = module === undefined || module === null ? undefined : module[step.name];
    if (typeof fn !== "function") {
      throw new TypeError(
        "WebAssembly: import " + step.module + "." + step.name + " is not a function",
      );
    }
    // Detached, matching what node's engine does: `this` inside a wasm
    // import is `undefined`, not the import module. Recorded on v24.16.0 —
    // the obvious guess is the opposite, and binding the module would make
    // every `{ env: { offset, bump() { this.offset } } }` import read a
    // number where the engine hands it nothing.
    return fn(...step.args.map(decodeResult));
  }

  /**
   * Run one wasm call to completion, servicing the engine thread's import
   * callbacks from here.
   *
   * The loop is here rather than in Rust because of where each thread can
   * reach what. The engine thread is parked inside `Func::call` for the
   * whole call; the import functions live on this thread, which owns the
   * JS context; and the host op that started the call holds a
   * non-reentrant lock on that context. So the only order that works is
   * "Rust runs, JS waits, JS answers, Rust resumes", with every Rust op
   * non-blocking except the one the driver is already waiting on.
   *
   * `callTheImport` below is a plain JS call with no native frame under it,
   * which is what makes it legal here at all.
   */
  function driveCall(instanceHandle, name, args) {
    const token = __pi_node_call("wasm.call.begin", {
      instance: instanceHandle,
      name,
      args: encodeArgs(args),
    }).token;
    __pi_wasm_call_instance.set(token, instanceHandle);
    try {
      for (;;) {
        const step = __pi_node_call("wasm.call.poll", { token });
        if (step.kind === "done") {
          // Decoded here rather than at each call site: a `BigInt` result
          // has to come back as a `BigInt` whether it is the whole result
          // or one slot of a multi-value one, and there are three callers.
          return Array.isArray(step.result)
            ? step.result.map(decodeResult)
            : decodeResult(step.result);
        }
        if (step.kind === "failed") {
          // Rethrow the import's own error when there is one: node
          // propagates it unchanged, and replacing it with a
          // `RuntimeError` would break every consumer that inspects
          // `error instanceof` for its own error types.
          const thrown = __pi_wasm_call_error.get(token);
          if (thrown !== undefined) throw thrown;
          const Ctor = constructors[step.name] || RuntimeError;
          throw new Ctor(step.message);
        }
        if (step.kind === "pending") continue;

        let ok = true;
        let value;
        try {
          value = callImport(token, step);
        } catch (error) {
          ok = false;
          __pi_wasm_call_error.set(token, error);
        }
        __pi_node_call("wasm.call.reply", {
          token,
          id: step.id,
          ok,
          value: typeof value === "bigint" ? value.toString() : value === undefined ? null : value,
        });
      }
    } finally {
      __pi_wasm_call_instance.delete(token);
      __pi_wasm_call_error.delete(token);
    }
  }

  /**
   * The JS function an exported wasm function becomes.
   *
   * It is a real `Function.prototype` function — the fixture pins that, and
   * a `Proxy` or a bound wrapper answers `false` to
   * `Object.getPrototypeOf(fn) === Function.prototype` — with two
   * properties rewritten to node's values: `name` is the export **index**,
   * and `length` is the wasm arity. Both are configurable, so both can be
   * redefined, and both are load-bearing: Emscripten's `getCFunc` reads
   * `length` off the export and pattern-matches `toString()`.
   */
  function makeExportFunction(instanceHandle, entry) {
    const exported = function (...args) {
      // A multi-value export answers an array, which is node's shape and
      // what a consumer destructuring `const [a, b] = fn()` relies on.
      return driveCall(instanceHandle, entry.name, args);
    };
    Object.defineProperty(exported, "name", { value: String(entry.index), configurable: true });
    Object.defineProperty(exported, "length", { value: entry.arity, configurable: true });
    Object.defineProperty(exported, "toString", {
      value: () => "function " + entry.index + "() { [native code] }",
      configurable: true,
      writable: true,
    });
    return exported;
  }

  /**
   * The JS object an exported *global* becomes: a live view, because reading
   * `.value` has to see whatever the module last wrote.
   */
  function makeExportGlobal(instanceHandle, entry) {
    return {
      get value() {
        return driveCall(instanceHandle, entry.name, []);
      },
    };
  }

  /** The host handle behind a `Module`, or the `TypeError` node throws. */
  function handleOf(module) {
    if (!(module instanceof Module) || typeof module[SLOT] !== "number") {
      throw new TypeError("WebAssembly.Module: Argument 0 is not a WebAssembly.Module");
    }
    return module[SLOT];
  }

  // -- the free functions -----------------------------------------------------

  function validate(source) {
    // `validate` answers `false` for a bad module and *throws* for a
    // non-BufferSource, so the BufferSource check has to happen before the
    // host is asked. Collapsing the two is the classic way to get this
    // wrong: a consumer's `try { validate(x) } catch { fallback() }` then
    // takes the fallback for a *malformed module* too.
    bufferSourceBase64(source);
    return __pi_node_call("wasm.validate", { bytes: bufferSourceBase64(source) }) === true;
  }

  // These three are written as plain functions returning a promise rather
  // than as `async function`, for two recorded reasons: an `async function`
  // hangs off `AsyncFunction.prototype`, so
  // `Object.getPrototypeOf(WebAssembly.compile) === Function.prototype` is
  // `false` where node says `true`; and `async function f(a, b)` reports
  // `length` 2, where every one of these reports 1. Both are properties a
  // consumer reads off the function object itself.
  function compile(source) {
    try {
      return Promise.resolve(new Module(source));
    } catch (error) {
      return Promise.reject(error);
    }
  }

  function compileStreaming(source) {
    return streamBytes(source).then((bytes) => compile(bytes));
  }

  function instantiate(source) {
    const importObject = arguments[1];
    try {
      if (source instanceof Module) {
        return Promise.resolve(new Instance(source, importObject));
      }
      const module = new Module(source);
      return Promise.resolve({ module, instance: new Instance(module, importObject) });
    } catch (error) {
      return Promise.reject(error);
    }
  }

  /**
   * `instantiateStreaming(response, imports)`.
   *
   * Node accepts any `Response`-shaped object with an `arrayBuffer()`
   * method — the probe records a plain `new Response(bytes)` resolving — and
   * throws `TypeError` for anything else, including a raw
   * `ArrayBuffer`. The `content-type` is *not* checked by node, which is
   * worth stating because the spec requires it and an implementation that
   * follows the spec here would reject a `Response` node accepts.
   */
  function instantiateStreaming(source) {
    const importObject = arguments[1];
    return streamBytes(source).then((bytes) => instantiate(bytes, importObject));
  }

  async function streamBytes(source) {
    if (source === null || typeof source !== "object" || typeof source.arrayBuffer !== "function") {
      throw new TypeError("WebAssembly.instantiateStreaming(): Argument 1 must be a Response or a Promise");
    }
    return new Uint8Array(await source.arrayBuffer());
  }

  // -- the namespace ----------------------------------------------------------

  const namespace = {
    Module,
    Instance,
    Global,
    CompileError,
    LinkError,
    RuntimeError,
    compile,
    compileStreaming,
    instantiate,
    instantiateStreaming,
    validate,
  };
  // `Memory`, `Table` and `Function` are absent on purpose — see the header
  // comment and the Rust module docs. `WebAssembly.tag` is absent because
  // node has not shipped exception handling.
  Object.defineProperty(namespace, Symbol.toStringTag, {
    value: "WebAssembly",
    configurable: true,
  });

  Object.defineProperty(globalThis, "WebAssembly", {
    value: namespace,
    writable: true,
    enumerable: false,
    configurable: true,
  });
})();
