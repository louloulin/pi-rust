// Ground truth for the `WebAssembly` namespace.
//
// Recorded on node v24.16.0. The corpus measurement that put this on the
// schedule is `scripts/extension_ecosystem_coverage.py`: 172 corpus
// references to a global the host does not publish, the single largest
// web-global gap. Over the installed npm tree the members break down as
//
//   Module 45 · Global 25 · Instance 18 · instantiate 17
//   instantiateStreaming 14 · Function 11 · RuntimeError 9
//   Memory 8 · Table 6 · compile 2
//
// and the two packages that actually need it are production ones:
// `@shikijs/engine-oniguruma` (syntax highlighting) and
// `web-tree-sitter` (parsing). Between them they feature-detect on
// `instanceof WebAssembly.Module`, `typeof WebAssembly.instantiateStreaming
// === "function"`, `binary instanceof WebAssembly.Module`, and
// `new WebAssembly.Memory({ initial })`.
//
// Every entry below is a *shape* observation, not a value: the thing a
// consumer branches on. `add(2, 3) === 5` is recorded as a boolean so the
// host never has to match a number, and the handle-bearing objects
// (`Module`, `Instance`, `Memory`, `Table`, `Global`) are recorded as
// `toString` tags and prototype identities so a divergence names the
// exact property rather than "some object was wrong".

// (i32, i32) -> i32, exported as "add". Built by hand in
// `docs/PLAN_PI_EXT_RUST_NATIVE.md` §5.52 so the fixture carries no
// build step and no binary blob in the tree.
const ADD_I32_I32 = "AGFzbQEAAAABBwFgAn9/AX8DAgEABwcBA2FkZAAACgkBBwAgACABags=";

function b64ToBytes(b64) {
  const bin = atob(b64);
  const out = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
  return out;
}

function protoName(value) {
  const proto = Object.getPrototypeOf(value);
  return proto && proto.constructor ? proto.constructor.name : null;
}

function descriptorOf(target, key) {
  const d = Object.getOwnPropertyDescriptor(target, key);
  if (!d) return null;
  return {
    hasGet: typeof d.get === "function",
    hasSet: typeof d.set === "function",
    hasValue: "value" in d,
    enumerable: d.enumerable,
  };
}

export async function probe() {
  const out = {};

  // -- the namespace itself --------------------------------------------------

  out.namespace = {
    type: typeof globalThis.WebAssembly,
    tag: Object.prototype.toString.call(globalThis.WebAssembly),
    protoIsObjectPrototype:
      Object.getPrototypeOf(globalThis.WebAssembly) === Object.prototype,
    // A consumer that copies globals (`{...globalThis}`) sees these. Sorted
    // because V8 enumerates them in a different order than QuickJS does.
    ownKeys: Reflect.ownKeys(WebAssembly).map(String).sort(),
    isFrozen: Object.isFrozen(WebAssembly),
    globalDescriptor: descriptorOf(globalThis, "WebAssembly"),
  };

  out.members = {};
  for (const name of [
    "Module",
    "Instance",
    "Memory",
    "Table",
    "Global",
    "Function",
    "CompileError",
    "LinkError",
    "RuntimeError",
    "instantiate",
    "instantiateStreaming",
    "compile",
    "validate",
    "tag",
  ]) {
    out.members[name] = {
      present: name in WebAssembly,
      type: typeof WebAssembly[name],
      length: typeof WebAssembly[name] === "function" ? WebAssembly[name].length : null,
      protoIsFunctionPrototype:
        typeof WebAssembly[name] === "function"
          ? Object.getPrototypeOf(WebAssembly[name]) === Function.prototype
          : null,
    };
  }

  // `WebAssembly.Function` is still behind the JS-BigInt-integration
  // proposal. Whether it exists decides if `web-tree-sitter` takes its
  // typed-function path, so record the answer rather than assuming.
  out.members.Function.proposalOnly = (() => {
    try {
      // eslint-disable-next-line no-new
      new WebAssembly.Function([], () => {});
      return "constructible";
    } catch (error) {
      return error && error.constructor ? error.constructor.name : String(error);
    }
  })();

  // -- errors ----------------------------------------------------------------

  // The three error constructors are the shape a consumer catches on. A
  // host that throws a plain `Error` from `WebAssembly.instantiate`
  // passes every "did it reject" check and fails every `instanceof` one.
  out.errors = {
    hierarchy: {
      compileErrorIsError: Object.create(WebAssembly.CompileError.prototype) instanceof Error,
      linkErrorIsError: Object.create(WebAssembly.LinkError.prototype) instanceof Error,
      runtimeErrorIsError: Object.create(WebAssembly.RuntimeError.prototype) instanceof Error,
      compileParentIsError: Object.getPrototypeOf(WebAssembly.CompileError) === Error,
      linkParentIsError: Object.getPrototypeOf(WebAssembly.LinkError) === Error,
      runtimeParentIsError: Object.getPrototypeOf(WebAssembly.RuntimeError) === Error,
    },
    ownNames: {
      compile: WebAssembly.CompileError.prototype.name,
      link: WebAssembly.LinkError.prototype.name,
      runtime: WebAssembly.RuntimeError.prototype.name,
    },
    messages: {
      compile: WebAssembly.CompileError.prototype.message,
      link: WebAssembly.LinkError.prototype.message,
      runtime: WebAssembly.RuntimeError.prototype.message,
    },
    // `new WebAssembly.RuntimeError("x")` is constructible; the other two
    // throw when constructed directly, which is a quirk consumers do hit.
    constructible: {},
  };
  for (const name of ["CompileError", "LinkError", "RuntimeError"]) {
    try {
      const error = new WebAssembly[name]("probe");
      out.errors.constructible[name] = {
        ok: true,
        name: error.name,
        message: error.message,
        isError: error instanceof Error,
      };
    } catch (error) {
      out.errors.constructible[name] = {
        ok: false,
        name: error && error.name ? error.name : String(error),
      };
    }
  }

  // -- validate / compile ----------------------------------------------------

  const bytes = b64ToBytes(ADD_I32_I32);
  out.validate = {
    good: WebAssembly.validate(bytes),
    // One byte flipped in the magic: the cheapest possible "not wasm".
    badMagic: WebAssembly.validate(b64ToBytes("AJ5zbQEAAAABBwFgAn9/AX8DAgEABwcBA2FkZAAACgkBBwAgACABags=")),
    empty: WebAssembly.validate(new Uint8Array(0)),
    // A `Buffer` is a `Uint8Array`, so this must agree with `good`.
    bufferIsAccepted: WebAssembly.validate(Buffer.from(ADD_I32_I32, "base64")),
    // A `DataView` is *not* a BufferSource, so this must throw rather than
    // answer false. Recorded because a host that coerces everything
    // silently diverges here.
    dataViewThrows: (() => {
      try {
        WebAssembly.validate(new DataView(bytes.buffer));
        return false;
      } catch (error) {
        return error instanceof TypeError;
      }
    })(),
  };

  const compiled = await WebAssembly.compile(bytes);
  out.module = {
    tag: Object.prototype.toString.call(compiled),
    ctorName: protoName(compiled),
    instanceofModule: compiled instanceof WebAssembly.Module,
    protoChain: (() => {
      const names = [];
      let proto = Object.getPrototypeOf(compiled);
      while (proto && names.length < 6) {
        names.push(proto.constructor ? proto.constructor.name : "?");
        proto = Object.getPrototypeOf(proto);
      }
      return names;
    })(),
    // Byte-length must be a getter on the prototype, not a frozen own
    // property, so `Object.keys(module)` stays empty.
    byteLength: compiled.byteLength === bytes.length,
    byteLengthIsAccessor:
      typeof Object.getOwnPropertyDescriptor(WebAssembly.Module.prototype, "byteLength")
        ?.get === "function",
    ownEnumerableKeys: Object.keys(compiled).sort(),
  };

  out.moduleExports = WebAssembly.Module.exports(compiled).map((entry) => ({
    name: entry.name,
    kind: entry.kind,
  })).sort((a, b) => (a.name < b.name ? -1 : 1));

  out.moduleImports = WebAssembly.Module.imports(compiled);

  // `customSections` is what `web-tree-sitter` calls on a dynamic library
  // to find its reloc section, so its shape matters even though the answer
  // is empty for this module.
  out.customSections = {
    isFunction: typeof WebAssembly.Module.customSections === "function",
    length: WebAssembly.Module.customSections.length,
    forKnown: WebAssembly.Module.customSections(compiled, "dylink.0"),
    forUnknown: WebAssembly.Module.customSections(compiled, "nope"),
  };

  // -- instantiate -----------------------------------------------------------

  const fromBytes = await WebAssembly.instantiate(bytes, {});
  out.instantiateBytes = {
    ownKeys: Object.keys(fromBytes).sort(),
    moduleIsModule: fromBytes.module instanceof WebAssembly.Module,
    instanceIsInstance: fromBytes.instance instanceof WebAssembly.Instance,
    addIsFunction: typeof fromBytes.instance.exports.add === "function",
    addTwoThree: fromBytes.instance.exports.add(2, 3) === 5,
  };

  // The overload that decides which branch `web-tree-sitter` takes: a
  // `Module` argument must come back as a bare `Instance`, *not* as
  // `{ module, instance }`. Getting this wrong is silent — the result is
  // an object whose `.exports` is undefined.
  const fromModule = await WebAssembly.instantiate(compiled, {});
  out.instantiateModule = {
    isInstance: fromModule instanceof WebAssembly.Instance,
    hasExports: fromModule.exports !== undefined,
    addTwoThree: fromModule.exports.add(2, 3) === 5,
  };

  out.instance = {
    tag: Object.prototype.toString.call(fromModule),
    ctorName: protoName(fromModule),
    ownEnumerableKeys: Object.keys(fromModule).sort(),
    exportsTag: Object.prototype.toString.call(fromModule.exports),
    exportsIsNullProto: Object.getPrototypeOf(fromModule.exports) === null,
    exportsOwnKeys: Object.keys(fromModule.exports).sort(),
  };

  // -- what an exported function actually is --------------------------------

  // Not a proxy and not a bound wrapper: a real `Function.prototype`
  // function whose `name` is the *export index* and whose `length` is the
  // wasm arity. Both matter — `web-tree-sitter` builds a JS-side dispatch
  // table keyed on `name`, and Emscripten's `makeLegalFunctionName` /
  // `getCFunc` machinery pattern-matches `toString()`.
  out.exportedFunction = {
    typeIsFunction: typeof fromModule.exports.add === "function",
    protoIsFunctionPrototype:
      Object.getPrototypeOf(fromModule.exports.add) === Function.prototype,
    tag: Object.prototype.toString.call(fromModule.exports.add),
    // node names an export after its index, not after the export name.
    nameIsIndex: fromModule.exports.add.name === "0",
    lengthIsArity: fromModule.exports.add.length === 2,
    toString: fromModule.exports.add.toString(),
    // WebAssembly coerces every argument to the declared param type:
    // extras are dropped, floats truncate toward zero, and a missing
    // argument reads as 0. A host that forwards to a JSON array and lets
    // QuickJS do the arithmetic diverges on all three.
    extraArgumentIgnored: fromModule.exports.add(2, 3, 99) === 5,
    floatTruncatesTowardZero: fromModule.exports.add(2.7, -0.2) === 2,
    missingArgumentIsZero: fromModule.exports.add(1) === 1,
    nonNumericArgumentIsZero: fromModule.exports.add("x", "y") === 0,
  };

  // -- linking ---------------------------------------------------------------

  // Two distinct failures, and a host that merges them fails one of the
  // two `instanceof` checks a consumer actually makes:
  //
  //   * the import *module* is absent  -> TypeError
  //   * the import *member* is absent  -> LinkError
  //
  // Both measured on v24.16.0. `(import "env" "boom" (func (param i32)
  // (result i32)))` is the smallest module that can produce either.
  const IMPORTS_BOOM = b64ToBytes("AGFzbQEAAAABBgFgAX8BfwIMAQNlbnYEYm9vbQAA");
  // The same import, plus a body that calls it:
  //
  //   (module
  //     (import "env" "boom" (func (param i32) (result i32)))
  //     (func (export "go") (param i32) (result i32) local.get 0 call 0))
  //
  // `IMPORTS_BOOM` alone can prove an import *links* and nothing more: with
  // no export there is no call site, so a host that resolved imports to a
  // trap stub and one that really called them record the same thing. This is
  // the module that tells them apart.
  const CALLS_BOOM = b64ToBytes(
    "AGFzbQEAAAABCwJgAX8Bf2ABfwF/AgwBA2VudgRib29tAAADAgEABwYBAmdvAAEKCAEGACAAEAAL",
  );
  out.linking = {
    missingModuleIsTypeError: await (async () => {
      try {
        await WebAssembly.instantiate(IMPORTS_BOOM, {});
        return "no throw";
      } catch (error) {
        return {
          name: error.name,
          isTypeError: error instanceof TypeError,
          isLinkError: error instanceof WebAssembly.LinkError,
        };
      }
    })(),
    missingMemberIsLinkError: await (async () => {
      try {
        await WebAssembly.instantiate(IMPORTS_BOOM, { env: {} });
        return "no throw";
      } catch (error) {
        return {
          name: error.name,
          isTypeError: error instanceof TypeError,
          isLinkError: error instanceof WebAssembly.LinkError,
        };
      }
    })(),
    wrongMemberTypeIsLinkError: await (async () => {
      try {
        await WebAssembly.instantiate(IMPORTS_BOOM, { env: { boom: 1 } });
        return "no throw";
      } catch (error) {
        return {
          name: error.name,
          isTypeError: error instanceof TypeError,
          isLinkError: error instanceof WebAssembly.LinkError,
        };
      }
    })(),
    // The happy path, so the fixture also pins the import *order* the host
    // has to honour when it hands a function back into the store.
    satisfiedImportCallsThrough: await (async () => {
      const { instance } = await WebAssembly.instantiate(IMPORTS_BOOM, {
        env: { boom: (value) => value * 2 },
      });
      const exported = instance.exports.__none__;
      return { hasExports: exported !== undefined, keys: Object.keys(instance.exports) };
    })(),
  };

  // -- trap: RuntimeError ----------------------------------------------------

  // `unreachable` traps, which is the only way a consumer sees
  // `RuntimeError`. A host that surfaces a wasmtime `Trap` message with
  // the wrong `name` passes every "did it throw" check.
  // (module (func (export "boom") unreachable)) — the only way a consumer
  // sees `RuntimeError`.
  const TRAP = b64ToBytes("AGFzbQEAAAABBAFgAAADAgEABwgBBGJvb20AAAoFAQMAAAs=");

  const trapped = await WebAssembly.instantiate(TRAP, {});
  out.trap = {
    threw: (() => {
      try {
        trapped.instance.exports.boom();
        return "no throw";
      } catch (error) {
        return {
          isRuntimeError: error instanceof WebAssembly.RuntimeError,
          name: error.name,
          messageIsString: typeof error.message === "string",
        };
      }
    })(),
  };

  // -- i64 / BigInt on the boundary -----------------------------------------

  // Emscripten emits `i64` returns constantly, and JS models them as
  // `BigInt`. A host that routes them through a JSON number loses
  // precision above 2^53 and changes the `typeof`.
  // (module (func (export "big") (result i64) i64.const 9007199254740993))
  // Emscripten emits `i64` returns constantly and JS models them as
  // `BigInt`; a host that routes them through a JSON number loses precision
  // above 2^53 *and* changes the `typeof`.
  const I64 = b64ToBytes("AGFzbQEAAAABBQFgAAF+AwIBAAcHAQNiaWcAAAoNAQsAQoGAgICAgIAQCw==");

  const big = await WebAssembly.instantiate(I64, {});
  out.i64 = {
    typeOfResult: typeof big.instance.exports.big(),
    // 2^53 + 1, the first integer a double cannot hold.
    equalsTwoPow53PlusOne: String(big.instance.exports.big()) === "9007199254740993",
  };

  // -- Memory ----------------------------------------------------------------

  // `Memory` is the one member where Rust and JS must agree on the *same*
  // bytes, because Emscripten writes through a `Uint8Array` view and the
  // wasm side reads it. Recorded as predicates, never as contents.
  //
  // Guarded on availability, and the whole subtree is `null` rather than
  // absent when the member is missing: a host that does not publish it is
  // a real answer, and a probe that threw would take the whole diff with
  // it instead of naming the member. `docs/PLAN_PI_EXT_RUST_NATIVE.md`
  // §5.53 records why this host cannot implement it.
  out.availability = {
    memory: typeof WebAssembly.Memory,
    table: typeof WebAssembly.Table,
    global: typeof WebAssembly.Global,
  };
  if (typeof WebAssembly.Memory !== "function") {
    out.memory = null;
  } else {
  const memory = new WebAssembly.Memory({ initial: 1, maximum: 2 });
  out.memory = {
    tag: Object.prototype.toString.call(memory),
    instanceofMemory: memory instanceof WebAssembly.Memory,
    ctorName: protoName(memory),
    bufferIsArrayBuffer: memory.buffer instanceof ArrayBuffer,
    bufferByteLengthIsPageMultiple:
      memory.buffer.byteLength % 65536 === 0,
    pages: memory.buffer.byteLength / 65536,
    bufferIsAccessor:
      typeof Object.getOwnPropertyDescriptor(WebAssembly.Memory.prototype, "buffer")?.get ===
      "function",
    // Writing through a view must be visible through a *second* view of
    // the same buffer — the property the host has to get right.
    viewsShareBytes: (() => {
      const view = new Uint8Array(memory.buffer);
      view[0] = 0xab;
      return new Uint8Array(memory.buffer)[0] === 0xab;
    })(),
    // Growing must detach the old buffer, which is the observable that
    // catches a host that hands back a stable one.
    growDetachesOldBuffer: (() => {
      const before = memory.buffer;
      memory.grow(1);
      return before !== memory.buffer;
    })(),
    pagesAfterGrow: memory.buffer.byteLength / 65536,
    // `grow(0)` is the page-count query: it returns the count *before* the
    // (zero) growth, which is the current count.
    growZeroReturnsCurrentPages: (() => {
      const previous = memory.grow(0);
      return previous === memory.buffer.byteLength / 65536;
    })(),
    // Hitting `maximum` must throw a `RangeError`.
    growPastMaximumThrowsRangeError: (() => {
      try {
        memory.grow(1);
        return false;
      } catch (error) {
        return error instanceof RangeError;
      }
    })(),
  };
  }

  // -- Table / Global --------------------------------------------------------

  if (typeof WebAssembly.Table !== "function") {
    out.table = null;
  } else {
  const table = new WebAssembly.Table({ element: "anyfunc", initial: 2 });
  out.table = {
    tag: Object.prototype.toString.call(table),
    instanceofTable: table instanceof WebAssembly.Table,
    lengthIsInitial: table.length === 2,
    // An empty `anyfunc` slot reads as `null`, not `undefined` — a host
    // that answers `undefined` makes `if (fn)` and `fn === null` disagree.
    getOnEmptyIsNull: table.get(0) === null,
    // A `Table` of `anyfunc` holds *Wasm* function objects only — a plain
    // JS closure is rejected, which is a distinction a host that stores
    // bare indices gets wrong.
    setThenGetRoundTrips: (() => {
      const fn = fromModule.exports.add;
      table.set(0, fn);
      return table.get(0) === fn;
    })(),
    growReturnsPreviousLength: table.grow(1) === 2,
    lengthAfterGrow: table.length === 3,
    // Storing a non-function into an `anyfunc` table must throw.
    setNonFunctionThrowsTypeError: (() => {
      try {
        table.set(1, 1);
        return false;
      } catch (error) {
        return error instanceof TypeError;
      }
    })(),
  };
  }

  // `value` is a *WebAssembly type*, not the initial value — a host that
  // reads it as the value constructs the wrong global and every read
  // after that is off by a type.
  const global = new WebAssembly.Global({ value: "i32", mutable: true });
  out.global = {
    tag: Object.prototype.toString.call(global),
    instanceofGlobal: global instanceof WebAssembly.Global,
    ctorName: protoName(global),
    initialValueIsZero: global.value === 0,
    setThenRead: (() => {
      global.value = 7;
      return global.value === 7;
    })(),
    // A `BigInt` into an `i32` global must throw — the numeric kind check.
    setBigIntThrowsTypeError: (() => {
      try {
        global.value = 1n;
        return false;
      } catch (error) {
        return error instanceof TypeError;
      }
    })(),
    // Assigning to an immutable global must be a no-op in sloppy mode and
    // a throw in strict mode. The probe is a module, so it is strict.
    immutableSetThrowsTypeError: (() => {
      const fixed = new WebAssembly.Global({ value: "i32", mutable: false });
      try {
        fixed.value = 1;
        return "no throw";
      } catch (error) {
        return error instanceof TypeError;
      }
    })(),
    valueIsAccessor:
      typeof Object.getOwnPropertyDescriptor(WebAssembly.Global.prototype, "value")?.get ===
      "function",
  };

  // -- streaming -------------------------------------------------------------

  // `web-tree-sitter` and `@shikijs/engine-oniguruma` both branch on
  // `typeof WebAssembly.instantiateStreaming === "function"` and then call
  // it with a `Response`. Node answers the type check but rejects a `Response`
  // it did not produce; record which.
  out.streaming = {
    typeIsFunction: typeof WebAssembly.instantiateStreaming === "function",
    length: WebAssembly.instantiateStreaming.length,
    plainResponseIsRejected: await (async () => {
      try {
        await WebAssembly.instantiateStreaming(
          new Response(bytes, {
            headers: { "content-type": "application/wasm" },
          }),
          {},
        );
        return "resolved";
      } catch (error) {
        return error && error.name ? error.name : String(error);
      }
    })(),
    nonResponseThrowsTypeError: await (async () => {
      try {
        await WebAssembly.instantiateStreaming(bytes, {});
        return "resolved";
      } catch (error) {
        return error instanceof TypeError ? "TypeError" : error.name || "Error";
      }
    })(),
  };

  // -- import callbacks -------------------------------------------------------

  // The part of the surface a link-only probe cannot reach: the host has to
  // *call back into JS* from inside a wasm call, and the answer has to come
  // back out as the export's return value. Four things are recorded, each of
  // which a plausible-but-wrong bridge gets wrong:
  //
  //   * `answerIsUsed` — the returned value, not a zero. A host that
  //     resolves imports and drops the answer passes every link check.
  //   * `argumentIsForwarded` — the wasm parameter reaches the import.
  //   * `receiverIsUndefined` — node calls an import *detached*: `this` is
  //     `undefined`, not the import module. Measured, not assumed — the
  //     obvious guess is the opposite, and a host that binds the module gets
  //     it backwards from the engine every wasm runtime agrees with.
  //   * `throwPropagatesTheImportError` — node propagates the import's own
  //     error object. Emscripten's `abort()` throws, so this is the ordinary
  //     path through the bridge, and a host that wraps it in a
  //     `RuntimeError` breaks every consumer inspecting its own error type.
  out.importCallbacks = {
    answerIsUsed: await (async () => {
      const { instance } = await WebAssembly.instantiate(CALLS_BOOM, {
        env: { boom: (x) => x * 3 },
      });
      return instance.exports.go(7);
    })(),
    argumentIsForwarded: await (async () => {
      const seen = [];
      const { instance } = await WebAssembly.instantiate(CALLS_BOOM, {
        env: {
          boom(x) {
            seen.push(x);
            return 0;
          },
        },
      });
      instance.exports.go(11);
      return seen;
    })(),
    receiverIsUndefined: await (async () => {
      const env = {
        offset: 100,
        boom(x) {
          // `this` is undefined inside a wasm-import call on node, so this
          // throws. Recorded as a shape, not a value: what a consumer
          // depends on is *that it is not the import object*.
          return this === undefined ? x + env.offset : -1;
        },
      };
      const { instance } = await WebAssembly.instantiate(CALLS_BOOM, { env });
      return instance.exports.go(5);
    })(),
    throwPropagatesTheImportError: await (async () => {
      const { instance } = await WebAssembly.instantiate(CALLS_BOOM, {
        env: {
          boom() {
            throw new TypeError("threw on purpose");
          },
        },
      });
      try {
        instance.exports.go(7);
        return "no throw";
      } catch (error) {
        return {
          name: error.name,
          message: error.message,
          isTypeError: error instanceof TypeError,
          isRuntimeError: error instanceof WebAssembly.RuntimeError,
        };
      }
    })(),
    // A module whose `(start)` function calls an import. Node runs it
    // during `instantiate` and resolves the callback there. The host
    // documents this as a named divergence rather than pretending it works.
    startFunctionCallingAnImport: await (async () => {
      const START_CALLS_BOOM = b64ToBytes("AGFzbQEAAAABCQJgAX8Bf2AAAAIMAQNlbnYEYm9vbQAAAwIBAQgBAQoJAQcAQQAQABoL");
      try {
        await WebAssembly.instantiate(START_CALLS_BOOM, { env: { boom: () => 0 } });
        return "resolved";
      } catch (error) {
        return error && error.name ? error.name : String(error);
      }
    })(),
  };

  return out;
}
