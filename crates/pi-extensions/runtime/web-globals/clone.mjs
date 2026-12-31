// ---------------------------------------------------------------------------
// `structuredClone`'s constructor table (plan W6)
//
// `src/structured_clone.rs` owns the algorithm: the graph walk, the identity
// memo, the transfer list, the error text, and the byte-level copies. What it
// cannot own is `new Map()`. `rquickjs` 0.14 can build a plain object or an
// array, but it cannot construct an engine builtin — `Constructor`'s function
// field is `pub(crate)` and there is no `new_instance` — so `Map`, `Date`,
// `RegExp`, `Blob`, `DOMException`, `Error` and `WeakMap` are all out of its
// reach. The table below is therefore a list of one-line constructor calls:
// an engine primitive, the same kind of thing as `Object.prototype.toString`.
// No step of the algorithm lives on this side.
//
// Every entry is measured against node v24.16.0, not written from the spec.
// The three that are least obvious:
//
//   * `boxed` rebuilds a fresh wrapper from the primitive. `Object(value)`
//     would answer `value` itself for an object, which is not a clone.
//   * `error` maps only the seven standard names to their constructors and
//     everything else — `AggregateError`, a custom `name` — to `Error`, and
//     redefines `message` / `stack` / `cause` as own non-enumerable data
//     properties, which is the shape node's deserializer produces.
//   * `token` reproduces V8's `Object::NoSideEffectsToMaybeString`, the
//     function behind the `… could not be cloned.` message. It is not
//     `String(value)`: a `Map` answers `#<Map>` (via its constructor name)
//     while an array answers `[object Array]` (via `Array.prototype.toString`
//     shadowing `Object.prototype.toString`), and an error answers
//     `TypeError: x`.
// ---------------------------------------------------------------------------

(function installCloneSupport() {
  if (typeof globalThis.host_node_call !== "function") return;

  /** `Object.prototype.toString` for an explicit receiver. */
  function objectTag(value) {
    return Object.prototype.toString.call(value);
  }

  /**
   * The first own **data** property named `key` on the prototype chain, or
   * `undefined`. Accessors are skipped, which is what V8's `GetDataProperty`
   * does: `Object.prototype.toString` found through a getter does not count.
   */
  function dataProperty(value, key) {
    let current = value;
    while (current !== null && current !== undefined) {
      const descriptor = Object.getOwnPropertyDescriptor(current, key);
      if (descriptor !== undefined) {
        return "value" in descriptor ? descriptor.value : undefined;
      }
      current = Object.getPrototypeOf(current);
    }
    return undefined;
  }

  /** V8's `NoSideEffectsErrorToString`: `name`, `": "`, `message`, with
   *  empty sides dropped. */
  function errorText(value) {
    const name = dataProperty(value, "name");
    const message = dataProperty(value, "message");
    const nameText = typeof name === "string" ? name : "";
    const messageText = typeof message === "string" ? message : "";
    if (nameText.length === 0) return messageText;
    if (messageText.length === 0) return nameText;
    return nameText + ": " + messageText;
  }

  /**
   * The word V8 puts in `… could not be cloned.`
   *
   * The branch order is the point. `toString` resolving to
   * `Error.prototype.toString` (an error, or a proxy over one) wins first;
   * then `toString` resolving to `Object.prototype.toString` asks for the
   * constructor name; everything else falls back to the class tag.
   */
  function token(value) {
    const toStringFn = dataProperty(value, "toString");
    if (value instanceof Error || toStringFn === Error.prototype.toString) {
      return errorText(value);
    }
    if (toStringFn === Object.prototype.toString) {
      const ctor = dataProperty(value, "constructor");
      if (typeof ctor === "function" && ctor.name !== "") {
        return "#<" + ctor.name + ">";
      }
    }
    const tag = dataProperty(value, Symbol.toStringTag);
    if (typeof tag === "string") return "[object " + tag + "]";
    // V8 falls back to the internal class name, and a proxy's class is its
    // target's. `Object.prototype.toString` cannot see through a proxy in
    // this engine, so the classes whose prototype carries its own
    // `toString` are recognised by brand instead.
    if (Array.isArray(value)) return "[object Array]";
    if (value instanceof Date) return "[object Date]";
    if (value instanceof RegExp) return "[object RegExp]";
    for (const ctor of TYPED_ARRAY_CTORS) {
      if (value instanceof ctor) return "[object " + ctor.name + "]";
    }
    return objectTag(value);
  }

  /** Every typed-array constructor, for the proxy fallback above. */
  const TYPED_ARRAY_CTORS = [
    Int8Array,
    Uint8Array,
    Uint8ClampedArray,
    Int16Array,
    Uint16Array,
    Int32Array,
    Uint32Array,
    Float32Array,
    Float64Array,
    BigInt64Array,
    BigUint64Array,
  ];

  /** The seven standard error constructors; everything else is `Error`. */
  const ERROR_CTORS = {
    Error,
    EvalError,
    RangeError,
    ReferenceError,
    SyntaxError,
    TypeError,
    URIError,
  };

  /** A `TypeError` with node's `code`, which is an own enumerable property. */
  function typeError(message, code) {
    const error = new TypeError(message);
    if (code !== undefined) {
      Object.defineProperty(error, "code", {
        value: code,
        writable: true,
        enumerable: true,
        configurable: true,
      });
    }
    return error;
  }

  /** An own non-enumerable data property, node's shape for these fields. */
  function defineHidden(target, key, value) {
    Object.defineProperty(target, key, {
      value,
      writable: true,
      enumerable: false,
      configurable: true,
    });
  }

  const support = {
    weakMap: () => new WeakMap(),
    map: () => new Map(),
    set: () => new Set(),
    date: (millis) => new Date(millis),
    regexp: (source, flags) => new RegExp(source, flags),

    /**
     * A fresh primitive wrapper. `Object(value)` is not a clone — for an
     * object it answers the argument itself.
     */
    boxed(value) {
      switch (objectTag(value)) {
        case "[object Number]":
          return new Number(Number.prototype.valueOf.call(value));
        case "[object String]":
          return new String(String.prototype.valueOf.call(value));
        case "[object Boolean]":
          return new Boolean(Boolean.prototype.valueOf.call(value));
        case "[object BigInt]":
          return Object(BigInt.prototype.valueOf.call(value));
        default:
          return Object(value);
      }
    },

    error(name, message, stack, hasCause, cause) {
      const ctor =
        Object.prototype.hasOwnProperty.call(ERROR_CTORS, name)
          ? ERROR_CTORS[name]
          : Error;
      const error = message === undefined ? new ctor() : new ctor(message);
      // Drop the constructor's own `message` so the insertion order below is
      // the whole story: node's clone reports own keys as `["stack",
      // "message"]`, and redefining an existing own property keeps its
      // original position.
      const existing = Object.getOwnPropertyDescriptor(error, "message");
      if (existing !== undefined && existing.configurable) delete error.message;
      if (stack !== undefined) defineHidden(error, "stack", stack);
      // Only when the source had one: `structuredClone(new Error())` has no
      // own `message` at all, while `structuredClone(new Error("m"))` does.
      if (message !== undefined) defineHidden(error, "message", message);
      if (hasCause) defineHidden(error, "cause", cause);
      return error;
    },

    arrayBuffer(bytes) {
      // `TypedArray::new_copy` hands over a buffer sized exactly to the
      // bytes, but `slice()` makes that a property of this line rather than
      // of the caller.
      return bytes.slice().buffer;
    },

    sharedArrayBuffer(bytes) {
      // node shares the backing store; this host copies the bytes. The
      // difference is registered in §5.33.6 of the plan, and copying is what
      // keeps the clone safe to hand back to an extension.
      const sab = new SharedArrayBuffer(bytes.byteLength);
      new Uint8Array(sab).set(bytes);
      return sab;
    },

    view(name, buffer, offset, length) {
      return new globalThis[name](buffer, offset, length);
    },

    dataView(buffer, offset, length) {
      return new DataView(buffer, offset, length);
    },

    detached(buffer) {
      return buffer.detached === true;
    },

    /** `Object.prototype.hasOwnProperty`, for the fields node copies only
     *  when the source had them at all. */
    own(value, key) {
      return Object.prototype.hasOwnProperty.call(value, key);
    },

    binary(value) {
      return __pi_binary_support.read(value);
    },

    makeBinary(kind, bytes, mime, name, lastModified) {
      return __pi_binary_support.write(kind, bytes, mime, name, lastModified);
    },

    domException(message, name) {
      return new DOMException(message, name);
    },

    typeError,

    rangeError(message) {
      return new RangeError(message);
    },

    /**
     * Whether `transfer` can be converted to a sequence. WebIDL asks for an
     * object with a callable `Symbol.iterator`; a string is iterable and
     * still refused because it is a primitive, and a `Map` passes.
     */
    iterable(value) {
      if (value === null) return false;
      if (typeof value !== "object" && typeof value !== "function") {
        return false;
      }
      return typeof value[Symbol.iterator] === "function";
    },

    toArray(value) {
      return Array.from(value);
    },

    token,
  };

  Object.freeze(support);
  globalThis.__pi_clone_support = support;
})();
