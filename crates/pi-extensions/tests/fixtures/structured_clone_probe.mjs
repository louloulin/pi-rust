// Probe for the `structuredClone` differential gate (plan W6).
//
// Every value below was measured on node v24.16.0 rather than read off the
// HTML spec, and most of the interesting ones contradict it:
//
//   1. `structuredClone()` with no argument is a `TypeError` whose message
//      nests the sentence twice; `structuredClone(undefined)` is legal and
//      answers `undefined`. The two are different calls.
//   2. `options` may be `null` but `options.transfer` may not: only an
//      `undefined` transfer list means "none".
//   3. `transfer` accepts a `Map` or a `Set` (an iterable object) and
//      refuses a string, a number, `{}` and `null`.
//   4. A class instance clones as a plain object — the prototype is lost,
//      `instanceof` turns false, and a getter on the prototype is never
//      read while an own accessor is read and becomes a data property.
//   5. A proxy is never cloneable, and the word in the message is V8's
//      `Object::NoSideEffectsToMaybeString`, which is neither `String(v)`
//      nor `Object.prototype.toString.call(v)`.
//   6. A typed array is cloned by cloning its whole backing buffer and
//      rebuilding the view, so two views of one buffer stay two views of
//      one clone.
//   7. `transfer` detaches the original even when the buffer is not in the
//      cloned graph, and the transfer list is validated before the graph is
//      walked.
//   8. Depth is capped: node's serializer dies with a `RangeError` around
//      2,000 levels, and this host caps at 2,000 deliberately.
//
// The probe is construct-time pure: no network, no host callbacks, nothing
// that a static module evaluation could not do, because the host loads it
// as a real ES module.

/** Run `body` and report the refusal, or `null` when it did not throw. */
function refusal(body) {
  try {
    body();
    return null;
  } catch (error) {
    return {
      name: error.name,
      ctor: error.constructor.name,
      message: error.message,
      code: typeof error.code === "undefined" ? null : error.code,
      tag: Object.prototype.toString.call(error),
    };
  }
}

/** A JSON-safe number: JSON has no `NaN` / `Infinity` / `-0`. */
function num(value) {
  if (Number.isNaN(value)) return "NaN";
  if (value === Infinity) return "Infinity";
  if (value === -Infinity) return "-Infinity";
  if (Object.is(value, -0)) return "-0";
  return value;
}

/** The own-property shape of a value, which is what a clone has to match. */
function shape(value) {
  return {
    ownKeys: Object.getOwnPropertyNames(value),
    ownSymbols: Object.getOwnPropertySymbols(value).map(String),
    enumerableKeys: Object.keys(value),
  };
}

/**
 * The observable part of one own-property descriptor: whether it is there,
 * whether it is enumerable and whether it is configurable. `writable` and
 * accessor-vs-data are omitted because V8 and QuickJS store `Error.stack`
 * differently (an accessor there, a data property here) while reading it
 * gives the same string on both.
 */
function flags(value, key) {
  const descriptor = Object.getOwnPropertyDescriptor(value, key);
  if (descriptor === undefined) return null;
  return {
    present: true,
    enumerable: descriptor.enumerable,
    configurable: descriptor.configurable,
  };
}

export async function probe() {
  const out = {};

  // -- the global itself -----------------------------------------------------

  const descriptor = Object.getOwnPropertyDescriptor(globalThis, "structuredClone");
  out.types = { structuredClone: typeof globalThis.structuredClone };
  out.shape = {
    name: globalThis.structuredClone.name,
    length: globalThis.structuredClone.length,
    tag: Object.prototype.toString.call(globalThis.structuredClone),
  };
  out.descriptor = {
    present: descriptor !== undefined,
    writable: descriptor !== undefined && descriptor.writable,
    enumerable: descriptor !== undefined && descriptor.enumerable,
    configurable: descriptor !== undefined && descriptor.configurable,
  };

  // -- argument handling -----------------------------------------------------

  out.arguments = {
    // The doubled sentence is node's, not a typo here.
    missing: refusal(() => structuredClone()),
    missingCode: (() => {
      try {
        structuredClone();
        return null;
      } catch (error) {
        return { code: error.code, keys: Object.keys(error), isTypeError: error instanceof TypeError };
      }
    })(),
    explicitUndefined: structuredClone(undefined) === undefined,
  };

  out.options = {
    null: refusal(() => {
      structuredClone(1, null);
      return null;
    }),
    undefined: refusal(() => {
      structuredClone(1, undefined);
      return null;
    }),
    number: refusal(() => structuredClone(1, 5)),
    extraMember: structuredClone({ a: 1 }, { bogus: true }),
    // A transfer list of `undefined` is absent; `null` is a bad sequence.
    transferUndefined: (() => {
      const buffer = new ArrayBuffer(4);
      const clone = structuredClone(buffer, { transfer: undefined });
      return clone.byteLength;
    })(),
    transferNull: refusal(() => structuredClone(1, { transfer: null })),
    transferString: refusal(() => structuredClone(1, { transfer: "abc" })),
    transferNumber: refusal(() => structuredClone(1, { transfer: 5 })),
    transferPlainObject: refusal(() => structuredClone(1, { transfer: {} })),
    transferMap: refusal(() => {
      structuredClone(1, { transfer: new Map() });
      return null;
    }),
    transferSet: refusal(() => {
      structuredClone(1, { transfer: new Set() });
      return null;
    }),
    transferEmpty: refusal(() => {
      structuredClone(1, { transfer: [] });
      return null;
    }),
    transferElementUndefined: refusal(() =>
      structuredClone(1, { transfer: [undefined] }),
    ),
    transferElementShared: refusal(() =>
      structuredClone(1, { transfer: [new SharedArrayBuffer(4)] }),
    ),
  };

  // -- identity and primitives ----------------------------------------------

  const cycle = {};
  cycle.self = cycle;
  const clonedCycle = structuredClone(cycle);
  const shared = { marker: 1 };
  const clonedShared = structuredClone({ a: shared, b: shared });

  out.identity = {
    cycle: clonedCycle.self === clonedCycle,
    sharedRef: clonedShared.a === clonedShared.b,
  };

  out.primitives = {
    number: structuredClone(7),
    string: structuredClone("s"),
    boolean: structuredClone(true),
    null: structuredClone(null),
    undefined: structuredClone(undefined) === undefined,
    nan: num(structuredClone(NaN)),
    infinity: num(structuredClone(Infinity)),
    negativeZero: num(structuredClone(-0)),
    bigint: String(structuredClone(10n)),
  };

  // -- values that are never cloneable --------------------------------------

  out.symbols = {
    plain: refusal(() => structuredClone(Symbol())),
    described: refusal(() => structuredClone(Symbol("s"))),
    registered: refusal(() => structuredClone(Symbol.for("x"))),
    wellKnown: refusal(() => structuredClone(Symbol.iterator)),
    boxed: refusal(() => structuredClone(Object(Symbol("q")))),
  };

  out.functions = {
    arrow: refusal(() => structuredClone(() => {})),
    named: refusal(() => structuredClone(function named(a, b) { return a; })),
    classLiteral: refusal(() => structuredClone(class {})),
    asyncArrow: refusal(() => structuredClone(async () => {})),
    generator: refusal(() => structuredClone(function* g() {})),
  };

  // The word in each proxy message is V8's `NoSideEffectsToMaybeString`, so
  // it is a constructor name for a `Map` and a class tag for an array.
  out.proxies = {
    object: refusal(() => structuredClone(new Proxy({}, {}))),
    array: refusal(() => structuredClone(new Proxy([], {}))),
    map: refusal(() => structuredClone(new Proxy(new Map(), {}))),
    set: refusal(() => structuredClone(new Proxy(new Set(), {}))),
    date: refusal(() => structuredClone(new Proxy(new Date(), {}))),
    regexp: refusal(() => structuredClone(new Proxy(/a/, {}))),
    promise: refusal(() => structuredClone(new Proxy(Promise.resolve(), {}))),
    weakMap: refusal(() => structuredClone(new Proxy(new WeakMap(), {}))),
    weakSet: refusal(() => structuredClone(new Proxy(new WeakSet(), {}))),
    nullPrototype: refusal(() =>
      structuredClone(new Proxy(Object.create(null), {})),
    ),
    toStringTag: refusal(() => {
      const tagged = {};
      tagged[Symbol.toStringTag] = "Custom";
      return structuredClone(new Proxy(tagged, {}));
    }),
  };

  out.uncloneable = {
    weakMap: refusal(() => structuredClone(new WeakMap())),
    weakSet: refusal(() => structuredClone(new WeakSet())),
    promise: refusal(() => structuredClone(Promise.resolve())),
  };

  out.unsupported = {
    url: refusal(() => structuredClone(new URL("https://example.com/"))),
    urlSearchParams: refusal(() => structuredClone(new URLSearchParams("a=1"))),
    headers: refusal(() => structuredClone(new Headers({ a: "1" }))),
    request: refusal(() => structuredClone(new Request("https://example.com/"))),
    response: refusal(() => structuredClone(new Response("x"))),
    formData: refusal(() => structuredClone(new FormData())),
  };

  // -- objects ---------------------------------------------------------------

  class Point {
    constructor() {
      this.x = 1;
    }
    get computed() {
      throw new Error("a prototype getter must never be read");
    }
    method() {
      return 2;
    }
  }

  const classClone = structuredClone(new Point());
  const ownGetter = Object.defineProperty({}, "a", {
    enumerable: true,
    configurable: true,
    get() {
      return 5;
    },
  });
  const hidden = Object.defineProperty({ visible: 1 }, "hidden", {
    value: 2,
    enumerable: false,
  });
  const withSymbolKey = { visible: 1 };
  withSymbolKey[Symbol("k")] = 2;
  const ownGetterThrows = Object.defineProperty({}, "a", {
    enumerable: true,
    get() {
      throw new TypeError("boom");
    },
  });

  out.objects = {
    classInstance: {
      isInstance: classClone instanceof Point,
      prototypeIsObject: Object.getPrototypeOf(classClone) === Object.prototype,
      x: classClone.x,
      shape: shape(classClone),
    },
    ownAccessorBecomesData: (() => {
      const clone = structuredClone(ownGetter);
      return {
        value: clone.a,
        flags: flags(clone, "a"),
      };
    })(),
    ownAccessorThrow: refusal(() => structuredClone(ownGetterThrows)),
    nonEnumerableDropped: shape(structuredClone(hidden)),
    symbolKeysDropped: shape(structuredClone(withSymbolKey)),
  };

  // -- arrays ----------------------------------------------------------------

  const sparse = [1, , 3];
  const withProperty = [1];
  withProperty.x = 2;

  out.arrays = {
    sparse: (() => {
      const clone = structuredClone(sparse);
      return { length: clone.length, holePresent: 1 in clone, shape: shape(clone) };
    })(),
    nonIndexProperty: (() => {
      const clone = structuredClone(withProperty);
      return { x: clone.x, shape: shape(clone) };
    })(),
  };

  // -- built-ins -------------------------------------------------------------

  const regexp = /ab/gi;
  regexp.lastIndex = 7;
  const clonedRegexp = structuredClone(regexp);

  out.builtins = {
    regexp: {
      source: clonedRegexp.source,
      flags: clonedRegexp.flags,
      lastIndex: clonedRegexp.lastIndex,
    },
    invalidDate: (() => {
      const clone = structuredClone(new Date(NaN));
      return { tag: Object.prototype.toString.call(clone), time: num(clone.getTime()) };
    })(),
    mapOrder: (() => {
      const map = new Map();
      map.set("b", 1);
      map.set("a", 2);
      return [...structuredClone(map).keys()];
    })(),
    setValues: [...structuredClone(new Set([1, 2, 3]))],
    boxedNumber: (() => {
      const source = new Number(7);
      source.x = 1;
      const clone = structuredClone(source);
      return {
        tag: Object.prototype.toString.call(clone),
        value: clone.valueOf(),
        shape: shape(clone),
      };
    })(),
    boxedString: (() => {
      const clone = structuredClone(new String("ab"));
      return { value: clone.valueOf(), shape: shape(clone) };
    })(),
    boxedBoolean: structuredClone(new Boolean(true)).valueOf(),
    boxedBigInt: String(structuredClone(Object(5n)).valueOf()),
  };

  // -- buffers ---------------------------------------------------------------

  out.buffers = {
    arrayBuffer: (() => {
      const source = new ArrayBuffer(4);
      new Uint8Array(source).set([1, 2, 3, 4]);
      const clone = structuredClone(source);
      return {
        length: clone.byteLength,
        bytes: [...new Uint8Array(clone)],
        isSame: clone === source,
      };
    })(),
    detachedClone: refusal(() => {
      const source = new ArrayBuffer(4);
      structuredClone(source, { transfer: [source] });
      return structuredClone(source);
    }),
    typedArray: (() => {
      const buffer = new ArrayBuffer(8);
      const source = new Uint8Array(buffer, 2, 3);
      source[0] = 9;
      const clone = structuredClone(source);
      return {
        length: clone.length,
        byteOffset: clone.byteOffset,
        firstByte: clone[0],
        bufferLength: clone.buffer.byteLength,
      };
    })(),
    sharedBackingBuffer: (() => {
      const buffer = new ArrayBuffer(8);
      const first = new Uint8Array(buffer, 0, 4);
      const second = new Uint8Array(buffer, 4, 4);
      const clone = structuredClone({ first, second });
      return {
        sharesBuffer: clone.first.buffer === clone.second.buffer,
        bufferLength: clone.first.buffer.byteLength,
      };
    })(),
    dataView: (() => {
      const clone = structuredClone(new DataView(new ArrayBuffer(8), 1, 4));
      return {
        byteLength: clone.byteLength,
        byteOffset: clone.byteOffset,
        bufferLength: clone.buffer.byteLength,
      };
    })(),
    sharedArrayBuffer: (() => {
      const source = new SharedArrayBuffer(4);
      new Uint8Array(source)[0] = 7;
      const clone = structuredClone(source);
      return {
        tag: Object.prototype.toString.call(clone),
        byteLength: clone.byteLength,
        firstByte: new Uint8Array(clone)[0],
        isSame: clone === source,
        // node hands back a *second* `SharedArrayBuffer` over the same
        // memory; this host copies the bytes. Writing through the clone is
        // the one observation that tells the two apart, so it is recorded
        // rather than hidden.
        aliasesSource: (() => {
          const copy = structuredClone(source);
          new Uint8Array(copy)[1] = 9;
          return new Uint8Array(source)[1] === 9;
        })(),
      };
    })(),
  };

  // -- transfer --------------------------------------------------------------

  out.transfer = {
    detachesSource: (() => {
      const source = new ArrayBuffer(4);
      new Uint8Array(source).set([1, 2, 3, 4]);
      const view = new Uint8Array(source);
      const clone = structuredClone(source, { transfer: [source] });
      return {
        sourceLength: source.byteLength,
        viewLength: view.length,
        cloneLength: clone.byteLength,
        cloneFirstByte: new Uint8Array(clone)[0],
      };
    })(),
    detachesOutsideGraph: (() => {
      const source = new ArrayBuffer(4);
      structuredClone(1, { transfer: [source] });
      return source.byteLength;
    })(),
    duplicate: refusal(() => {
      const source = new ArrayBuffer(4);
      return structuredClone(source, { transfer: [source, source] });
    }),
    validatedBeforeClone: refusal(() => {
      const graph = {};
      graph.self = graph;
      return structuredClone(graph, { transfer: [{}] });
    }),
  };

  // -- errors ----------------------------------------------------------------

  class CustomError extends Error {}
  class NamedError extends Error {
    constructor(message) {
      super(message);
      this.name = "Custom";
    }
  }

  const withExtra = new Error("m");
  withExtra.extra = 1;
  const stackSource = new Error("m");
  const stackClone = structuredClone(stackSource);
  const causeClone = structuredClone(new Error("m", { cause: 42 }));
  const undefinedCauseClone = structuredClone(new Error("m", { cause: undefined }));

  out.errors = {
    plain: (() => {
      const clone = structuredClone(new TypeError("t"));
      return {
        ctor: clone.constructor.name,
        isTypeError: clone instanceof TypeError,
        message: clone.message,
        messageFlags: flags(clone, "message"),
        stackFlags: flags(clone, "stack"),
        stackIsString: typeof clone.stack === "string",
        shape: shape(clone),
      };
    })(),
    subclass: (() => {
      const clone = structuredClone(new CustomError("e"));
      return { ctor: clone.constructor.name, isCustom: clone instanceof CustomError };
    })(),
    customName: (() => {
      const clone = structuredClone(new NamedError("n"));
      return { ctor: clone.constructor.name, name: clone.name };
    })(),
    evalError: structuredClone(new EvalError("y")).constructor.name,
    aggregate: (() => {
      const clone = structuredClone(new AggregateError([1, 2], "a"));
      return { ctor: clone.constructor.name, hasErrors: "errors" in clone };
    })(),
    stackCopied: {
      isString: typeof stackClone.stack === "string",
      equal: stackClone.stack === stackSource.stack,
      isOwn: Object.prototype.hasOwnProperty.call(stackClone, "stack"),
    },
    cause: {
      value: causeClone.cause,
      isOwn: Object.prototype.hasOwnProperty.call(causeClone, "cause"),
      undefinedKept:
        Object.prototype.hasOwnProperty.call(undefinedCauseClone, "cause") &&
        undefinedCauseClone.cause === undefined,
    },
    extraDropped: shape(structuredClone(withExtra)),
    emptyMessage: (() => {
      const clone = structuredClone(new Error());
      return { message: clone.message, isOwn: Object.prototype.hasOwnProperty.call(clone, "message") };
    })(),
    domException: (() => {
      const source = new DOMException("m", "AbortError");
      source.extra = 1;
      const clone = structuredClone(source);
      return {
        name: clone.name,
        message: clone.message,
        code: clone.code,
        tag: Object.prototype.toString.call(clone),
        shape: shape(clone),
      };
    })(),
  };

  // -- binary ----------------------------------------------------------------

  out.binary = {
    blob: (() => {
      const clone = structuredClone(new Blob([1, 2, 3], { type: "text/plain" }));
      return { size: clone.size, type: clone.type, tag: Object.prototype.toString.call(clone) };
    })(),
    file: (() => {
      const clone = structuredClone(
        new File([1], "a.txt", { type: "text/x", lastModified: 5 }),
      );
      return {
        size: clone.size,
        type: clone.type,
        name: clone.name,
        lastModified: clone.lastModified,
        tag: Object.prototype.toString.call(clone),
      };
    })(),
  };

  // -- depth -----------------------------------------------------------------
  //
  // node dies with a `RangeError` somewhere between 2,000 and 2,500 levels;
  // this host caps at 2,000 and reports the same engine words. Only the
  // name and the message are compared, because the number itself is a
  // property of the engine and not of the algorithm.

  out.depth = (() => {
    let deep = {};
    const root = deep;
    for (let index = 0; index < 3000; index += 1) {
      deep.next = {};
      deep = deep.next;
    }
    const result = refusal(() => structuredClone(root));
    return { name: result.name, message: result.message };
  })();

  return out;
}

// `node tests/fixtures/structured_clone_probe.mjs` prints the recording; the
// host run ignores this branch because `process` is absent there.
if (
  typeof process !== "undefined" &&
  process.argv &&
  process.argv[1] &&
  process.argv[1].endsWith("structured_clone_probe.mjs")
) {
  probe().then((value) => process.stdout.write(JSON.stringify(value, null, 2) + "\n"));
}
