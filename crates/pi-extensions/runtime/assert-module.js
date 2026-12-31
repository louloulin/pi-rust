  // -------------------------------------------------------------------------
  // node:assert — comparators and the error surface, with the message
  // pipeline in Rust (`src/runtime/builtins/assert.rs`).
  //
  // Why this file is JavaScript, in one paragraph: `isDeepStrictEqual` has to
  // ask the engine *what a value is*. Node's `internal/util/comparisons` is
  // 1,046 lines built on `Object.getOwnPropertyDescriptor` (to tell an
  // enumerable own key from an accessor from a hole), `Reflect.ownKeys`,
  // `Date.prototype.getTime`, `RegExp.prototype.source`, the `Map` / `Set`
  // iterator protocol and `ArrayBuffer.isView`. `rquickjs-core` 0.14 still
  // exposes none of those as typed values — there is no
  // `get_own_property_descriptor`,
  // no `as_map`, no `as_set`, no `as_date`, no `as_regexp` — so a Rust port
  // would spend five to eight engine round-trips *per node* to re-derive what
  // the engine already knows natively, and would end up coupled to a dozen
  // JavaScript builtins by name. That is the opposite of the cohesion the
  // migration is for, so the comparators stay here, where a value never
  // crosses a bridge.
  //
  // What *is* Rust: everything from "two inspected strings" to the exact text
  // of the `AssertionError` — Myers' shortest-edit-script search, the
  // unified-diff renderer with its five-line collapse rule, the inline-vs-
  // block decision, the caret indicator, the `kReadableOperator` sentences and
  // the `... Skipped lines` suffix. That is pure string work with no live
  // values in it, which is exactly the shape the op bridge carries, and it is
  // `diff::error_diff` in `assert.rs`. One op, one string in, one string out.
  //
  // So the pipeline is:
  //
  //   JS   actual / expected          live values, never cross a bridge
  //   JS   inspectValue()             -> two strings
  //   op   assert.errDiff             -> one string   <- Rust
  //   JS   new AssertionError({ message })
  //
  // `util.inspect` is reached through the Rust-owned `node:util` module, and
  // that is safe over the bridge for a reason worth recording: `util.diff`
  // stays in JavaScript because it returns UTF-16 code units and therefore
  // lone surrogates, which `JS_ToCStringLen` would flatten to U+FFFD.
  // `util.inspect` has no such problem — Node renders a lone surrogate as
  // the escape text `\ud800`, so the string the op receives is clean. Same
  // module, two halves, two different fates, and the difference is measured
  // rather than assumed.
  //
  // Everything below is Node v24.16.0's own `assert.js`,
  // `internal/assert/{assertion_error,calltracker,utils}.js` and
  // `internal/util/comparisons.js`, with the primordials destructure replaced
  // by the globals they alias and the five `require()`s replaced by the
  // modules this host actually has. The differential gate
  // (`tests/assert_module.rs` against `tests/fixtures/assert_node.json`,
  // 1,130 leaves in nine groups) is what keeps the port honest.
  // -------------------------------------------------------------------------

  const call = (op, args) => globalThis.__pi_node_call(op, args);
  const utilModule = globalThis.__pi_virtual_modules["node:util"];
  const inspect = utilModule.inspect;
  const types = utilModule.types;
  // `node:buffer` is Rust-owned and installs before this module (see
  // `builtins/mod.rs`'s registry order), so its constructor is reached
  // through the registry rather than as a prelude-local binding.
  const BufferCtor = globalThis.__pi_virtual_modules["node:buffer"].Buffer;
  const inspectCustom = Symbol.for("nodejs.util.inspect.custom");
  const objectToString = Object.prototype.toString;
  const hasOwn = (target, key) => Object.prototype.hasOwnProperty.call(target, key);
  const hasEnumerable = (target, key) => Object.prototype.propertyIsEnumerable.call(target, key);
  const kOptions = Symbol("options");

  // `node-errors.js` (spliced in by `assert.rs`) already defines
  // `inspectValue` for the `Received …` half of a validation message. Node's
  // `assertion_error.js` has a *different* function of the same name that
  // renders a value for a diff, so it is renamed here rather than shadowed:
  // two different renderings, and only one of them is a diff.

  /// Node's `assertion_error.js` `inspectValue`: the options are pinned
  /// because `util.inspect`'s defaults are configurable and an assertion
  /// message must not change when a caller changes them.
  function inspectAssertionValue(value) {
    return inspect(value, {
      compact: false,
      customInspect: false,
      depth: 1000,
      maxArrayLength: Infinity,
      // Assert compares only enumerable properties, with a few exceptions.
      showHidden: false,
      // Assert does not detect proxies currently.
      showProxy: false,
      sorted: true,
      // Inspect getters as we also check them when comparing entries.
      getters: true,
    });
  }

  /// The one fact the Rust side cannot see, as one tag per side: four of
  /// Node's diff rules ask about the *value* rather than its rendering, and
  /// `diff::ValueKind` in `assert.rs` is the other half of this contract.
  /// `Zero` is the primitive (`-0` included), which is the only one of the
  /// four that is not a `typeof`, and the only reason `0 !== 0` is the single
  /// inline diff Node suppresses.
  function valueKind(value) {
    if (value !== null && typeof value === "object") return "object";
    if (typeof value === "string") return "string";
    if (typeof value === "function") return "function";
    if (value === 0) return "zero";
    return "other";
  }

  /// Node's `createErrDiff`, as one op.
  ///
  /// The eight arguments are the whole of what the message depends on beyond
  /// the two renderings: which operator, what each side *is*, a custom
  /// message, which diff style, and whether colours are on. Colours are a
  /// constant rather than a lookup because extension output goes to the TUI
  /// log and never to a terminal a diff could paint; the recorded baseline
  /// was produced with Node's stdout on a file, so `false` is also what Node
  /// reported there — the two agree for the same reason, not by luck.
  function createErrDiff(actual, expected, operator, customMessage, diffType) {
    return call("assert.errDiff", {
      operator: operator,
      actual: inspectAssertionValue(actual),
      expected: inspectAssertionValue(expected),
      actualKind: valueKind(actual),
      expectedKind: valueKind(expected),
      // Node's `getErrorMessage` is `message || kReadableOperator[operator]`,
      // and a *falsy* message therefore falls back to the sentence. `0`, `""`
      // and `NaN` are all "no message" to Node, and a non-string truthy one
      // is stringified: the probe records `assert.strictEqual(1, 2, 42)`
      // printing `42`, so a `typeof === "string"` test here loses a real case.
      customMessage: customMessage ? String(customMessage) : null,
      diffType: diffType === undefined ? "simple" : diffType,
      hasColors: false,
    });
  }

  // -------------------------------------------------------------------------
  // Validators — the subset of `internal/validators.js` this module calls.
  //
  // They live here for the same reason `crypto`'s do: the prose names the
  // received *value* (`Received type string ('5')`), and by the time a value
  // reaches a Rust op it is already JSON, where `"5"` and `5` are one thing.
  // -------------------------------------------------------------------------

  const ERR_MISSING_ARGS = "ERR_MISSING_ARGS";
  const ERR_CONSTRUCT_CALL_REQUIRED = "ERR_CONSTRUCT_CALL_REQUIRED";
  const ERR_INVALID_RETURN_VALUE = "ERR_INVALID_RETURN_VALUE";
  const ERR_AMBIGUOUS_ARGUMENT = "ERR_AMBIGUOUS_ARGUMENT";
  const ERR_UNAVAILABLE_DURING_EXIT = "ERR_UNAVAILABLE_DURING_EXIT";

  function missingArgs(name) {
    return errorWith(
      TypeError,
      'The "' + name + '" and "expected" arguments must be specified',
      ERR_MISSING_ARGS,
    );
  }

  function constructCallRequired(name) {
    return errorWith(
      TypeError,
      "Class constructor " + name + " cannot be invoked without `new`",
      ERR_CONSTRUCT_CALL_REQUIRED,
    );
  }

  function invalidReturnValue(expected, name, value) {
    return errorWith(
      TypeError,
      'Expected ' + expected + ' to be returned from the "' + name + '" function but got ' +
        describe(value) + ".",
      ERR_INVALID_RETURN_VALUE,
    );
  }

  function ambiguousArgument(name, message) {
    return errorWith(
      TypeError,
      'The "' + name + '" argument is ambiguous. ' + message,
      ERR_AMBIGUOUS_ARGUMENT,
    );
  }

  function unavailableDuringExit() {
    return errorWith(
      Error,
      "Cannot use a promise or a callback after the Node.js event loop has exited",
      ERR_UNAVAILABLE_DURING_EXIT,
    );
  }

  /// Node's `expected()` rendering for a `validateFunction` type list.
  ///
  /// The rule the recording pins: the `Function` entry becomes "of type
  /// function", every other entry is named as an instance, and `Object` is
  /// listed last however the caller ordered it. All three recorded shapes
  /// fall out of that one rule —
  ///
  ///   ['Function']                        -> "must be of type function"
  ///   ['Function', 'RegExp']              -> "must be of type function or an
  ///                                         instance of RegExp"
  ///   ['Object','Error','Function','RegExp']
  ///                                       -> "must be of type function or an
  ///                                         instance of Error, RegExp, or Object"
  function expectedTypesText(name, typeList) {
    let primitive = null;
    let sawObject = false;
    const classes = [];
    for (const type of typeList) {
      if (type === "Function") primitive = "function";
      else if (type === "Object") sawObject = true;
      else classes.push(type);
    }
    // `Object` is listed last however the caller ordered it, which is what
    // makes `['Object','Error','Function','RegExp']` print "an instance of
    // Error, RegExp, or Object" rather than in the caller's order.
    if (sawObject) classes.push("Object");
    // `" an instance of X"` when the argument is class-only, `" or an instance
    // of X"` when a primitive type precedes it. A one-class list otherwise
    // reads `must be or an instance of RegExp`, which is not a sentence Node
    // has. No call site passes a single class today, so this is the branch
    // that keeps a future one from printing a broken validator message.
    const instancePart =
      classes.length === 0
        ? ""
        : (primitive !== null ? " or an instance of " : " an instance of ") + joinOr(classes);
    if (primitive !== null) {
      return 'The "' + name + '" argument must be of type ' + primitive + instancePart + ".";
    }
    return 'The "' + name + '" argument must be' + (instancePart || " of type object") + ".";
  }

  /// `a`, `a or b`, `a, b, or c` — Node's list punctuation, Oxford comma
  /// included, because that is what `['simple','full']` and the three-entry
  /// type lists both print.
  function joinOr(items) {
    if (items.length === 1) return items[0];
    if (items.length === 2) return items[0] + " or " + items[1];
    return items.slice(0, -1).join(", ") + ", or " + items[items.length - 1];
  }

  function validateFunction(value, name, typeList) {
    if (typeof value !== "function") {
      if (typeList === undefined) {
        throw invalidArgType(
          'The "' + name + '" argument must be of type function. Received ' + describe(value),
        );
      }
      throw invalidArgType(expectedTypesText(name, typeList) + " Received " + describe(value));
    }
  }

  function validateString(value, name) {
    if (typeof value !== "string") {
      throw invalidArgType(
        'The "' + name + '" argument must be of type string. Received ' + describe(value),
      );
    }
  }

  function validateObject(value, name) {
    if (value === null || typeof value !== "object") {
      throw invalidArgType(
        'The "' + name + '" argument must be of type object. Received ' + describe(value),
      );
    }
  }

  function validateOneOf(value, name, values) {
    const rendered = values.map((entry) => inspectValue(entry)).join(", ");
    if (values.indexOf(value) === -1) {
      throw invalidArgValue(name, value, "must be one of: " + rendered);
    }
  }

  function validateUint32(value, name, min) {
    if (typeof value !== "number" || value < (min || 0) || value > 0xffffffff || value % 1 !== 0) {
      throw outOfRange(
        'The value of "' + name + '" is out of range. It must be >= ' + (min || 0) +
          " && <= 4294967295. Received " + numberText(value),
      );
    }
  }

  // -------------------------------------------------------------------------
  // internal/util/comparisons.js — ported.
  //
  // The mode constants are Node's: loose (`deepEqual`), partial
  // (`partialDeepStrictEqual`), strict (`deepStrictEqual`) and strict without
  // prototypes (`deepStrictEqual` on an `Assert` with `skipPrototype`).
  // -------------------------------------------------------------------------

  const kStrict = 2;
  const kStrictWithoutPrototypes = 3;
  const kLoose = 0;
  const kPartial = 1;

  const kNoIterator = 0;
  const kIsArray = 1;
  const kIsSet = 2;
  const kIsMap = 3;

  const ONLY_ENUMERABLE = 2;
  const SKIP_SYMBOLS = 1;

  const wellKnownConstructors = new Set([
    Array,
    ArrayBuffer,
    BigInt,
    BigInt64Array,
    BigUint64Array,
    Boolean,
    BufferCtor,
    DataView,
    Date,
    Error,
    Float32Array,
    Float64Array,
    Function,
    Int16Array,
    Int32Array,
    Int8Array,
    Map,
    Number,
    Object,
    Promise,
    RegExp,
    Set,
    String,
    Symbol,
    Uint16Array,
    Uint32Array,
    Uint8Array,
    Uint8ClampedArray,
    WeakMap,
    WeakSet,
  ]);
  if (typeof Float16Array !== "undefined") wellKnownConstructors.add(Float16Array);

  const {
    isAnyArrayBuffer,
    isArrayBufferView,
    isDate,
    isMap,
    isRegExp,
    isSet,
    isNativeError,
    isBoxedPrimitive,
    isNumberObject,
    isStringObject,
    isBooleanObject,
    isBigIntObject,
    isSymbolObject,
    isFloat16Array,
    isFloat32Array,
    isFloat64Array,
    isKeyObject,
    isCryptoKey,
    isPromise,
    isWeakMap,
    isWeakSet,
  } = types;

  /// `internal/util`'s `isError`. Node's is a native type check; the tag
  /// predicate plus `instanceof` is the same answer for every error this
  /// host can produce, including one from another realm.
  function isError(value) {
    return isNativeError(value) || value instanceof Error;
  }

  /// `internal/url`'s `isURL`.
  function isURL(value) {
    return typeof URL === "function" && value instanceof URL;
  }

  /// `internalBinding('util')`'s `getOwnNonIndexProperties`: own keys that
  /// are *not* array indices. `comparisons.js` uses it for the "named
  /// properties on an Array" half of the key count, because the indexed half
  /// is walked separately.
  function getOwnNonIndexProperties(value, filter) {
    const keys = [];
    for (const key of Reflect.ownKeys(value)) {
      if (typeof key === "symbol" && (filter & SKIP_SYMBOLS) !== 0) continue;
      if (isArrayIndex(key)) continue;
      const descriptor = Object.getOwnPropertyDescriptor(value, key);
      if (descriptor && descriptor.enumerable) keys.push(key);
    }
    return keys;
  }

  function isArrayIndex(key) {
    if (typeof key !== "string" || key === "") return false;
    const index = Number(key);
    return Number.isInteger(index) && index >= 0 && index < 0xffffffff - 1 && String(index) === key;
  }

  /// `internalBinding('buffer')`'s `compare`, reached through the
  /// Rust-owned `Buffer.compare`. It is wrapped in `Uint8Array` views
  /// because that binding accepts any typed array and `Buffer.compare` only
  /// accepts bytes — same comparison, because the comparison *is* bytes.
  function compareBytes(one, other) {
    return BufferCtor.compare(
      new Uint8Array(one.buffer, one.byteOffset, one.byteLength),
      new Uint8Array(other.buffer, other.byteOffset, other.byteLength),
    );
  }

  // Check if they have the same source and flags
  function areSimilarRegExps(a, b) {
    return a.source === b.source && a.flags === b.flags && a.lastIndex === b.lastIndex;
  }

  function isPartialUint8Array(a, b) {
    const lenA = a.byteLength;
    const lenB = b.byteLength;
    if (lenA < lenB) {
      return false;
    }
    let offsetA = 0;
    for (let offsetB = 0; offsetB < lenB; offsetB++) {
      while (a[offsetA] !== b[offsetB]) {
        offsetA++;
        if (offsetA > lenA - lenB + offsetB) {
          return false;
        }
      }
      offsetA++;
    }
    return true;
  }

  function isPartialArrayBufferView(a, b) {
    if (a.byteLength < b.byteLength) {
      return false;
    }
    return isPartialUint8Array(
      new Uint8Array(a.buffer, a.byteOffset, a.byteLength),
      new Uint8Array(b.buffer, b.byteOffset, b.byteLength),
    );
  }

  function areSimilarFloatArrays(a, b) {
    const len = a.byteLength;
    if (len !== b.byteLength) {
      return false;
    }
    for (let offset = 0; offset < len; offset++) {
      if (a[offset] !== b[offset]) {
        return false;
      }
    }
    return true;
  }

  function areSimilarTypedArrays(a, b) {
    return a.byteLength === b.byteLength && compareBytes(a, b) === 0;
  }

  function areEqualArrayBuffers(buf1, buf2) {
    return (
      buf1.byteLength === buf2.byteLength &&
      compareBytes(new Uint8Array(buf1), new Uint8Array(buf2)) === 0
    );
  }

  function isEqualBoxedPrimitive(val1, val2) {
    if (isNumberObject(val1)) {
      return isNumberObject(val2) && Object.is(Number.prototype.valueOf.call(val1), Number.prototype.valueOf.call(val2));
    }
    if (isStringObject(val1)) {
      return isStringObject(val2) && String.prototype.valueOf.call(val1) === String.prototype.valueOf.call(val2);
    }
    if (isBooleanObject(val1)) {
      return isBooleanObject(val2) && Boolean.prototype.valueOf.call(val1) === Boolean.prototype.valueOf.call(val2);
    }
    if (isBigIntObject(val1)) {
      return isBigIntObject(val2) && BigInt.prototype.valueOf.call(val1) === BigInt.prototype.valueOf.call(val2);
    }
    if (isSymbolObject(val1)) {
      return isSymbolObject(val2) && Symbol.prototype.valueOf.call(val1) === Symbol.prototype.valueOf.call(val2);
    }
    throw new Error("Unknown boxed type " + String(val1));
  }

  function isEnumerableOrIdentical(val1, val2, prop, mode, memos) {
    return (
      hasEnumerable(val2, prop) || // This is handled by Object.keys()
      (mode === kPartial && (val2[prop] === undefined || (prop === "message" && val2[prop] === ""))) ||
      innerDeepEqual(val1[prop], val2[prop], mode, memos)
    );
  }

  function innerDeepEqual(val1, val2, mode, memos) {
    // All identical values are equivalent, as determined by ===.
    if (val1 === val2) {
      return val1 !== 0 || Object.is(val1, val2) || mode === kLoose;
    }

    // Check more closely if val1 and val2 are equal.
    if (mode !== kLoose) {
      if (typeof val1 === "number") {
        // Check for NaN
        return val1 !== val1 && val2 !== val2;
      }
      if (typeof val2 !== "object" || typeof val1 !== "object" || val1 === null || val2 === null) {
        return false;
      }
    } else {
      if (val1 === null || typeof val1 !== "object") {
        return (
          (val2 === null || typeof val2 !== "object") &&
          // Check for NaN
          (val1 == val2 || (val1 !== val1 && val2 !== val2))
        );
      }
      if (val2 === null || typeof val2 !== "object") {
        return false;
      }
    }
    return objectComparisonStart(val1, val2, mode, memos);
  }

  function hasUnequalTag(val1, val2) {
    return val1[Symbol.toStringTag] !== val2[Symbol.toStringTag];
  }

  function slowHasUnequalTag(val1Tag, val1, val2) {
    if (val1[Symbol.toStringTag] !== undefined && val2[Symbol.toStringTag] !== undefined) {
      return val1[Symbol.toStringTag] !== val2[Symbol.toStringTag];
    }
    return val1Tag !== objectToString.call(val2);
  }

  function objectComparisonStart(val1, val2, mode, memos) {
    if (mode === kStrict) {
      if (
        wellKnownConstructors.has(val1.constructor) ||
        (val1.constructor !== undefined && !hasOwn(val1, "constructor"))
      ) {
        if (val1.constructor !== val2.constructor) {
          return false;
        }
      } else if (Object.getPrototypeOf(val1) !== Object.getPrototypeOf(val2)) {
        return false;
      }
    }

    if (Array.isArray(val1)) {
      if (
        !Array.isArray(val2) ||
        (val1.length !== val2.length && (mode !== kPartial || val1.length < val2.length)) ||
        hasUnequalTag(val1, val2)
      ) {
        return false;
      }

      const filter = mode !== kLoose ? ONLY_ENUMERABLE : ONLY_ENUMERABLE | SKIP_SYMBOLS;
      const keys2 = getOwnNonIndexProperties(val2, filter);
      if (
        mode !== kPartial &&
        keys2.length !== getOwnNonIndexProperties(val1, filter).length
      ) {
        return false;
      }
      return keyCheck(val1, val2, mode, memos, kIsArray, keys2);
    }

    let val1Tag;
    if (val1[Symbol.toStringTag] === undefined && (val1Tag = objectToString.call(val1)) === "[object Object]") {
      if (slowHasUnequalTag(val1Tag, val1, val2)) {
        return false;
      }
      return keyCheck(val1, val2, mode, memos, kNoIterator);
    } else if (isSet(val1)) {
      if (
        !isSet(val2) ||
        (val1.size !== val2.size && (mode !== kPartial || val1.size < val2.size)) ||
        hasUnequalTag(val1, val2)
      ) {
        return false;
      }
      return keyCheck(val1, val2, mode, memos, kIsSet);
    } else if (isMap(val1)) {
      if (
        !isMap(val2) ||
        (val1.size !== val2.size && (mode !== kPartial || val1.size < val2.size)) ||
        hasUnequalTag(val1, val2)
      ) {
        return false;
      }
      return keyCheck(val1, val2, mode, memos, kIsMap);
    } else if (isArrayBufferView(val1)) {
      if (val1[Symbol.toStringTag] !== val2[Symbol.toStringTag]) {
        return false;
      }
      if (mode === kPartial && val1.byteLength !== val2.byteLength) {
        if (!isPartialArrayBufferView(val1, val2)) {
          return false;
        }
      } else if (
        mode === kLoose &&
        (isFloat32Array(val1) || isFloat64Array(val1) || isFloat16Array(val1))
      ) {
        if (!areSimilarFloatArrays(val1, val2)) {
          return false;
        }
      } else if (!areSimilarTypedArrays(val1, val2)) {
        return false;
      }
      // `Buffer.compare` returning 0 means `val1.length === val2.length`. If
      // they both only contain numeric keys, we don't need to examine
      // further than checking the symbols.
      const filter = mode !== kLoose ? ONLY_ENUMERABLE : ONLY_ENUMERABLE | SKIP_SYMBOLS;
      const keys2 = getOwnNonIndexProperties(val2, filter);
      if (
        mode !== kPartial &&
        keys2.length !== getOwnNonIndexProperties(val1, filter).length
      ) {
        return false;
      }
      return keyCheck(val1, val2, mode, memos, kNoIterator, keys2);
    } else if (isDate(val1)) {
      if (!isDate(val2) || hasUnequalTag(val1, val2)) {
        return false;
      }
      const time1 = Date.prototype.getTime.call(val1);
      const time2 = Date.prototype.getTime.call(val2);
      if (time1 !== time2 && (time1 === time1 || time2 === time2)) {
        return false;
      }
    } else if (isRegExp(val1)) {
      if (!isRegExp(val2) || !areSimilarRegExps(val1, val2) || hasUnequalTag(val1, val2)) {
        return false;
      }
    } else if (isAnyArrayBuffer(val1)) {
      if (!isAnyArrayBuffer(val2) || hasUnequalTag(val1, val2)) {
        return false;
      }
      if (mode !== kPartial || val1.byteLength === val2.byteLength) {
        if (!areEqualArrayBuffers(val1, val2)) {
          return false;
        }
      } else if (!isPartialUint8Array(new Uint8Array(val1), new Uint8Array(val2))) {
        return false;
      }
    } else if (
      slowHasUnequalTag(val1Tag === undefined ? objectToString.call(val1) : val1Tag, val1, val2) ||
      Array.isArray(val2) ||
      isArrayBufferView(val2) ||
      isSet(val2) ||
      isMap(val2) ||
      isDate(val2) ||
      isRegExp(val2) ||
      isAnyArrayBuffer(val2)
    ) {
      return false;
    } else if (isError(val1)) {
      // Do not compare the stack as it might differ even though the error
      // itself is otherwise identical.
      if (
        !isError(val2) ||
        !isEnumerableOrIdentical(val1, val2, "message", mode, memos) ||
        !isEnumerableOrIdentical(val1, val2, "name", mode, memos) ||
        !isEnumerableOrIdentical(val1, val2, "cause", mode, memos) ||
        !isEnumerableOrIdentical(val1, val2, "errors", mode, memos)
      ) {
        return false;
      }
      const hasOwnVal2Cause = hasOwn(val2, "cause");
      if (hasOwnVal2Cause !== hasOwn(val1, "cause") && (mode !== kPartial || hasOwnVal2Cause)) {
        return false;
      }
    } else if (isBoxedPrimitive(val1)) {
      if (!isEqualBoxedPrimitive(val1, val2)) {
        return false;
      }
    } else if (isURL(val1)) {
      if (!isURL(val2) || val1.href !== val2.href) {
        return false;
      }
    } else if (isKeyObject(val1)) {
      if (!isKeyObject(val2) || !val1.equals(val2)) {
        return false;
      }
    } else if (isCryptoKey(val1)) {
      // This host has no WebCrypto, so `util.types.isCryptoKey` is
      // permanently false and the whole branch is unreachable. Node reaches
      // for three private symbols of its own `KeyObject` here; there is
      // nothing to reach for.
      return false;
    } else if (
      isBoxedPrimitive(val2) ||
      isNativeError(val2) ||
      val2 instanceof Error ||
      isWeakMap(val1) ||
      isWeakSet(val1) ||
      isPromise(val1)
    ) {
      return false;
    }

    return keyCheck(val1, val2, mode, memos, kNoIterator);
  }

  function partialSymbolEquiv(val1, val2, keys2) {
    const symbolKeys = Object.getOwnPropertySymbols(val2);
    if (symbolKeys.length !== 0) {
      for (const key of symbolKeys) {
        if (hasEnumerable(val2, key)) {
          keys2.push(key);
        }
      }
    }
    return true;
  }

  function keyCheck(val1, val2, mode, memos, iterationType, keys2) {
    // For all remaining Object pairs, including Array, objects and Maps,
    // equivalence is determined by having:
    // a) The same number of owned enumerable properties
    // b) The same set of keys/indexes (although not necessarily the same order)
    // c) Equivalent values for every corresponding key/index
    // d) For Sets and Maps, equal contents
    // Note: this accounts for both named and indexed properties on Arrays.
    const isArrayLikeObject = keys2 !== undefined;

    if (keys2 === undefined) {
      keys2 = Object.keys(val2);
    }
    let keys1;

    if (!isArrayLikeObject) {
      // The pair must have the same number of owned properties.
      if (mode === kPartial) {
        if (!partialSymbolEquiv(val1, val2, keys2)) {
          return false;
        }
      } else if (keys2.length !== (keys1 = Object.keys(val1)).length) {
        return false;
      } else if (mode === kStrict || mode === kStrictWithoutPrototypes) {
        for (const key of Object.getOwnPropertySymbols(val1)) {
          if (hasEnumerable(val1, key)) {
            keys1.push(key);
          }
        }
        for (const key of Object.getOwnPropertySymbols(val2)) {
          if (hasEnumerable(val2, key)) {
            keys2.push(key);
          }
        }
        if (keys1.length !== keys2.length) {
          return false;
        }
      }
    }

    if (
      keys2.length === 0 &&
      (iterationType === kNoIterator ||
        (iterationType === kIsArray && val2.length === 0) ||
        val2.size === 0)
    ) {
      return true;
    }

    if (memos === null) {
      return objEquiv(val1, val2, mode, keys1, keys2, memos, iterationType);
    }
    return handleCycles(val1, val2, mode, keys1, keys2, memos, iterationType);
  }

  function handleCycles(val1, val2, mode, keys1, keys2, memos, iterationType) {
    // Use memos to handle cycles.
    if (memos === undefined) {
      memos = { set: undefined, a: val1, b: val2, c: undefined, d: undefined, deep: false };
      return objEquiv(val1, val2, mode, keys1, keys2, memos, iterationType);
    }

    if (memos.set === undefined) {
      if (memos.deep === false) {
        if (memos.a === val1) {
          return memos.b === val2;
        }
        if (memos.b === val2) {
          return false;
        }
        memos.c = val1;
        memos.d = val2;
        memos.deep = true;
        const result = objEquiv(val1, val2, mode, keys1, keys2, memos, iterationType);
        memos.deep = false;
        if (memos.set !== undefined) {
          memos.set.delete(memos.c);
          memos.set.delete(memos.d);
        }
        return result;
      }
      memos.set = new Set();
      memos.set.add(memos.a);
      memos.set.add(memos.b);
      memos.set.add(memos.c);
      memos.set.add(memos.d);
    }

    const { set } = memos;

    const originalSize = set.size;
    set.add(val1);
    set.add(val2);
    if (originalSize !== set.size - 2) {
      return originalSize === set.size;
    }

    const areEq = objEquiv(val1, val2, mode, keys1, keys2, memos, iterationType);

    set.delete(val1);
    set.delete(val2);

    return areEq;
  }

  // See https://developer.mozilla.org/en-US/docs/Web/JavaScript/Equality_comparisons_and_sameness#Loose_equality_using
  // Sadly it is not possible to detect corresponding values properly in case the
  // type is a string, number, bigint or boolean. The reason is that those values
  // can match lots of different string values (e.g., 1n == '+00001').
  function findLooseMatchingPrimitives(prim) {
    switch (typeof prim) {
      case "undefined":
        return null;
      case "object": // Only pass in null as object!
        return undefined;
      case "symbol":
        return false;
      case "string":
        prim = +prim;
      // Loose equal entries exist only if the string is possible to convert to
      // a regular number and not NaN.
      // Fall through
      case "number":
        // Check for NaN
        if (prim !== prim) {
          return false;
        }
    }
    return true;
  }

  function setMightHaveLoosePrim(a, b, prim) {
    const altValue = findLooseMatchingPrimitives(prim);
    if (altValue != null) return altValue;

    return !b.has(altValue) && a.has(altValue);
  }

  function mapMightHaveLoosePrim(a, b, prim, item2, memo) {
    const altValue = findLooseMatchingPrimitives(prim);
    if (altValue != null) {
      return altValue;
    }
    const item1 = a.get(altValue);
    if ((item1 === undefined && !a.has(altValue)) || !innerDeepEqual(item1, item2, kLoose, memo)) {
      return false;
    }
    return !b.has(altValue) && innerDeepEqual(item1, item2, kLoose, memo);
  }

  function partialObjectSetEquiv(array, a, b, mode, memo) {
    let aPos = 0;
    let direction = 1;
    let start = 0;
    let end = array.length - 1;
    for (const val1 of a) {
      aPos++;
      if (!b.has(val1)) {
        let innerStart = start;
        if (direction === 1) {
          if (innerDeepEqual(val1, array[start], mode, memo)) {
            if (start === end) {
              return true;
            }
            start += 1;
            continue;
          }
          if (start === end) {
            // The last element of set b might match a later element in set a.
            continue;
          }
          direction = -1;
          innerStart += 1;
        }
        let matched = true;
        if (!innerDeepEqual(val1, array[end], mode, memo)) {
          direction = 1;
          matched = arrayHasEqualElement(array, val1, mode, memo, innerDeepEqual, innerStart, end);
        }
        if (matched) {
          if (start === end) {
            return true;
          }
          end -= 1;
        }
      }
      if (a.size - aPos <= end - start) {
        return false;
      }
    }
    return false;
  }

  function arrayHasEqualElement(array, val1, mode, memo, comparator, start, end) {
    for (let i = end - 1; i >= start; i--) {
      if (comparator(val1, array[i], mode, memo)) {
        // Move the matching element to make sure we do not check that again.
        array[i] = array[end];
        return true;
      }
    }
    return false;
  }

  function setObjectEquiv(array, a, b, mode, memo) {
    let direction = 1;
    let start = 0;
    let end = array.length - 1;
    const comparator = mode !== kLoose ? objectComparisonStart : innerDeepEqual;
    const extraChecks = mode === kLoose || array.length !== a.size;
    for (const val1 of a) {
      if (extraChecks) {
        if (typeof val1 === "object") {
          if (b.has(val1)) {
            continue;
          }
        } else if (b.has(val1)) {
          continue;
        } else if (mode !== kLoose) {
          return false;
        }
      }

      let innerStart = start;
      if (direction === 1) {
        if (comparator(val1, array[start], mode, memo)) {
          start += 1;
          continue;
        }
        if (start === end) {
          return false;
        }
        direction = -1;
        innerStart += 1;
      }
      if (!comparator(val1, array[end], mode, memo)) {
        direction = 1;
        if (!arrayHasEqualElement(array, val1, mode, memo, comparator, innerStart, end)) {
          return false;
        }
      }
      end -= 1;
    }
    return true;
  }

  function compareSmallSets(a, b, val, iteratorB, mode, memo) {
    const iteratorA = a.values();
    const firstA = iteratorA.next().value;
    const first = innerDeepEqual(firstA, val, mode, memo);
    if (first) {
      if (b.size === 1) {
        // Partial mode && a.size === 1 || b.size === 1
        return true;
      }
      const secondA = iteratorA.next().value;
      return b.has(secondA) || innerDeepEqual(secondA, iteratorB.next().value, mode, memo);
    }
    return (
      a.size !== 1 &&
      innerDeepEqual(iteratorA.next().value, val, mode, memo) &&
      (b.size === 1 || // Partial mode
        b.has(firstA) || // Primitive or reference equal
        innerDeepEqual(firstA, iteratorB.next().value, mode, memo))
    );
  }

  function setEquiv(a, b, mode, memo) {
    // This is a lazily initiated Set of entries which have to be compared
    // pairwise.
    let array;

    const iteratorB = b.values();
    for (const val of iteratorB) {
      if (!a.has(val)) {
        if (
          (typeof val !== "object" || val === null) &&
          (mode !== kLoose || !setMightHaveLoosePrim(a, b, val))
        ) {
          return false;
        }

        if (array === undefined) {
          if (a.size < 3) {
            return compareSmallSets(a, b, val, iteratorB, mode, memo);
          }
          array = [];
        }
        // If the specified value doesn't exist in the second set it's an
        // object (or in loose mode: a non-matching primitive). Find the
        // deep-(mode-)equal element in a set copy to reduce duplicate checks.
        array.push(val);
      }
    }

    if (array === undefined) {
      return true;
    }
    if (mode === kPartial) {
      return partialObjectSetEquiv(array, a, b, mode, memo);
    }
    return setObjectEquiv(array, a, b, mode, memo);
  }

  function partialObjectMapEquiv(array, a, b, mode, memo) {
    let aPos = 0;
    let direction = 1;
    let start = 0;
    let end = array.length - 1;
    for (const { 0: key1, 1: item1 } of a) {
      aPos++;
      if (typeof key1 === "object" && key1 !== null) {
        let innerStart = start;
        if (direction === 1) {
          const key2 = array[start];
          if (
            objectComparisonStart(key1, key2, mode, memo) &&
            innerDeepEqual(item1, b.get(key2), mode, memo)
          ) {
            if (start === end) {
              return true;
            }
            start += 1;
            continue;
          }
          if (start === end) {
            // The last element of map b might match a later element in map a.
            continue;
          }
          direction = -1;
          innerStart += 1;
        }
        let matched = true;
        const key2 = array[end];
        if (
          !objectComparisonStart(key1, key2, mode, memo) ||
          !innerDeepEqual(item1, b.get(key2), mode, memo)
        ) {
          direction = 1;
          matched = arrayHasEqualMapElement(
            array, key1, item1, b, mode, memo, objectComparisonStart, innerStart, end,
          );
        }
        if (matched) {
          if (start === end) {
            return true;
          }
          end -= 1;
        }
      }
      if (a.size - aPos <= end - start) {
        return false;
      }
    }
    return false;
  }

  function arrayHasEqualMapElement(array, key1, item1, b, mode, memo, comparator, start, end) {
    for (let i = end - 1; i >= start; i--) {
      const key2 = array[i];
      if (comparator(key1, key2, mode, memo) && innerDeepEqual(item1, b.get(key2), mode, memo)) {
        // Move the matching element to make sure we do not check that again.
        array[i] = array[end];
        return true;
      }
    }
    return false;
  }

  function mapObjectEquiv(array, a, b, mode, memo) {
    let direction = 1;
    let start = 0;
    let end = array.length - 1;
    const comparator = mode !== kLoose ? objectComparisonStart : innerDeepEqual;
    const extraChecks = mode === kLoose || array.length !== a.size;

    for (const { 0: key1, 1: item1 } of a) {
      if (extraChecks && (typeof key1 !== "object" || key1 === null)) {
        if (b.has(key1)) {
          if (mode !== kLoose || innerDeepEqual(item1, b.get(key1), mode, memo)) {
            continue;
          }
        } else if (mode !== kLoose) {
          return false;
        }
      }

      let innerStart = start;
      if (direction === 1) {
        const key2 = array[start];
        if (comparator(key1, key2, mode, memo) && innerDeepEqual(item1, b.get(key2), mode, memo)) {
          start += 1;
          continue;
        }
        if (start === end) {
          return false;
        }
        direction = -1;
        innerStart += 1;
      }
      const key2 = array[end];
      if (!comparator(key1, key2, mode, memo) || !innerDeepEqual(item1, b.get(key2), mode, memo)) {
        direction = 1;
        if (!arrayHasEqualMapElement(array, key1, item1, b, mode, memo, comparator, innerStart, end)) {
          return false;
        }
      }
      end -= 1;
    }
    return true;
  }

  function mapEquiv(a, b, mode, memo) {
    let array;

    for (const { 0: key2, 1: item2 } of b) {
      if (typeof key2 === "object" && key2 !== null) {
        if (array === undefined) {
          if (a.size === 1) {
            const { 0: key1, 1: item1 } = a.entries().next().value;
            return (
              innerDeepEqual(key1, key2, mode, memo) && innerDeepEqual(item1, item2, mode, memo)
            );
          }
          array = [];
        }
        array.push(key2);
      } else {
        // By directly retrieving the value we prevent another b.has(key2)
        // check in almost all possible cases.
        const item1 = a.get(key2);
        if ((item1 === undefined && !a.has(key2)) || !innerDeepEqual(item1, item2, mode, memo)) {
          if (mode !== kLoose) return false;
          // Fast path to detect missing string, symbol, undefined and null
          // keys.
          if (!mapMightHaveLoosePrim(a, b, key2, item2, memo)) return false;
          if (array === undefined) {
            array = [];
          }
          array.push(key2);
        }
      }
    }

    if (array === undefined) {
      return true;
    }

    if (mode === kPartial) {
      return partialObjectMapEquiv(array, a, b, mode, memo);
    }

    return mapObjectEquiv(array, a, b, mode, memo);
  }

  function partialSparseArrayEquiv(a, b, mode, memos, startA, startB) {
    let aPos = startA;
    const keysA = Object.keys(a);
    const keysB = Object.keys(b);
    const lenA = keysA.length - startA;
    const lenB = keysB.length - startB;
    if (lenA < lenB) {
      return false;
    }
    for (let i = 0; i < lenB; i++) {
      const keyB = keysB[startB + i];
      while (!innerDeepEqual(a[keysA[aPos]], b[keyB], mode, memos)) {
        aPos++;
        if (aPos > keysA.length - lenB + i) {
          return false;
        }
      }
      aPos++;
    }
    return true;
  }

  function partialArrayEquiv(a, b, mode, memos) {
    let aPos = 0;
    for (let i = 0; i < b.length; i++) {
      let isSparse = b[i] === undefined && !hasOwn(b, i);
      if (isSparse) {
        return partialSparseArrayEquiv(a, b, mode, memos, aPos, i);
      }
      while (
        !(isSparse = a[aPos] === undefined && !hasOwn(a, aPos)) &&
        !innerDeepEqual(a[aPos], b[i], mode, memos)
      ) {
        aPos++;
        if (aPos > a.length - b.length + i) {
          return false;
        }
      }
      if (isSparse) {
        return partialSparseArrayEquiv(a, b, mode, memos, aPos, i);
      }
      aPos++;
    }
    return true;
  }

  function sparseArrayEquiv(a, b, mode, memos, i) {
    const keysA = Object.keys(a);
    const keysB = Object.keys(b);
    if (keysA.length !== keysB.length) {
      return false;
    }
    for (; i < keysB.length; i++) {
      const key = keysB[i];
      if ((a[key] === undefined && !hasOwn(a, key)) || !innerDeepEqual(a[key], b[key], mode, memos)) {
        return false;
      }
    }
    return true;
  }

  function objEquiv(a, b, mode, keys1, keys2, memos, iterationType) {
    // The pair must have equivalent values for every corresponding key.
    if (keys2.length > 0) {
      let i = 0;
      // Ordered keys
      if (keys1 !== undefined) {
        for (; i < keys2.length; i++) {
          const key = keys2[i];
          if (keys1[i] !== key) {
            break;
          }
          if (!innerDeepEqual(a[key], b[key], mode, memos)) {
            return false;
          }
        }
      }
      // Unordered keys
      for (; i < keys2.length; i++) {
        const key = keys2[i];
        const descriptor = Object.getOwnPropertyDescriptor(a, key);
        if (descriptor === undefined || descriptor.enumerable !== true) {
          return false;
        }
        const value = descriptor.writable !== undefined ? descriptor.value : a[key];
        if (!innerDeepEqual(value, b[key], mode, memos)) {
          return false;
        }
      }
    }

    if (iterationType === kIsArray) {
      if (mode === kPartial) {
        return partialArrayEquiv(a, b, mode, memos);
      }
      for (let i = 0; i < a.length; i++) {
        if (b[i] === undefined) {
          if (!hasOwn(b, i)) return sparseArrayEquiv(a, b, mode, memos, i);
          if ((a[i] !== undefined || !hasOwn(a, i)) && (mode !== kLoose || a[i] !== null)) return false;
        } else if (
          (a[i] === undefined || !innerDeepEqual(a[i], b[i], mode, memos)) &&
          (mode !== kLoose || b[i] !== null)
        ) {
          return false;
        }
      }
    } else if (iterationType === kIsSet) {
      if (!setEquiv(a, b, mode, memos)) {
        return false;
      }
    } else if (iterationType === kIsMap) {
      if (!mapEquiv(a, b, mode, memos)) {
        return false;
      }
    }

    return true;
  }

  // Only handle cycles when they are detected. The first run passes `null`
  // for `memos`, which is how a cycle turns into a thrown RangeError; the
  // retry then runs with real memoisation.
  let detectCycles = function (val1, val2, mode) {
    try {
      return innerDeepEqual(val1, val2, mode, null);
    } catch {
      detectCycles = innerDeepEqual;
      return innerDeepEqual(val1, val2, mode, undefined);
    }
  };

  function isDeepEqual(val1, val2) {
    return detectCycles(val1, val2, kLoose);
  }

  function isDeepStrictEqual(val1, val2, skipPrototype) {
    return detectCycles(val1, val2, skipPrototype ? kStrictWithoutPrototypes : kStrict);
  }

  function isPartialStrictEqual(val1, val2) {
    return detectCycles(val1, val2, kPartial);
  }

  // -------------------------------------------------------------------------
  // internal/assert/assertion_error.js — the error class.
  //
  // The message is the only part that is not here: `createErrDiff` above
  // hands the whole rendering to Rust, so what remains is the shape of the
  // error Node's callers branch on (`code`, `actual`, `expected`, `operator`,
  // `generatedMessage`) and the two sentences that are *about* the values
  // rather than about the diff.
  // -------------------------------------------------------------------------

  const kMaxLongStringLength = 512;

  const kMethodsWithCustomMessageDiff = new Set([
    "deepStrictEqual",
    "strictEqual",
    "partialDeepStrictEqual",
  ]);

  function copyError(source) {
    const target = Object.assign(Object.create(Object.getPrototypeOf(source)), source);
    Object.defineProperty(target, "message", {
      value: source.message,
    });
    if (hasOwn(source, "cause")) {
      let { cause } = source;

      if (isError(cause)) {
        cause = copyError(cause);
      }

      Object.defineProperty(target, "cause", { value: cause });
    }
    return target;
  }

  function addEllipsis(string) {
    const lines = string.split("\n", 11);
    if (lines.length > 10) {
      lines.length = 10;
      return lines.join("\n") + "\n...";
    } else if (string.length > kMaxLongStringLength) {
      return string.slice(kMaxLongStringLength) + "...";
    }
    return string;
  }

  const KNOWN_OPERATORS = {
    deepStrictEqual: "Expected values to be strictly deep-equal:",
    partialDeepStrictEqual: "Expected values to be partially and strictly deep-equal:",
    strictEqual: "Expected values to be strictly equal:",
    strictEqualObject: 'Expected "actual" to be reference-equal to "expected":',
    deepEqual: "Expected values to be loosely deep-equal:",
    notDeepStrictEqual: 'Expected "actual" not to be strictly deep-equal to:',
    notStrictEqual: 'Expected "actual" to be strictly unequal to:',
    notStrictEqualObject: 'Expected "actual" not to be reference-equal to "expected":',
    notDeepEqual: 'Expected "actual" not to be loosely deep-equal to:',
    notIdentical: "Values have same structure but are not reference-equal:",
    notDeepEqualUnequal: "Expected values not to be loosely deep-equal:",
  };

  class AssertionError extends Error {
    constructor(options) {
      validateObject(options, "options");
      const {
        message,
        operator,
        stackStartFn,
        details,
        // Compatibility with older versions.
        stackStartFunction,
        diff = "simple",
      } = options;
      let { actual, expected } = options;

      if (message != null) {
        if (kMethodsWithCustomMessageDiff.has(operator)) {
          super(createErrDiff(actual, expected, operator, message, diff));
        } else {
          super(String(message));
        }
      } else {
        // Prevent the error stack from being visible by duplicating the error
        // in a very close way to the original in case both sides are actually
        // instances of Error.
        if (
          typeof actual === "object" &&
          actual !== null &&
          typeof expected === "object" &&
          expected !== null &&
          "stack" in actual &&
          actual instanceof Error &&
          "stack" in expected &&
          expected instanceof Error
        ) {
          actual = copyError(actual);
          expected = copyError(expected);
        }

        if (kMethodsWithCustomMessageDiff.has(operator)) {
          super(createErrDiff(actual, expected, operator, message, diff));
        } else if (operator === "notDeepStrictEqual" || operator === "notStrictEqual") {
          // In case the objects are equal but the operator requires unequal,
          // show the first object and say A equals B
          let base = KNOWN_OPERATORS[operator];
          const res = inspectAssertionValue(actual).split("\n");

          // In case "actual" is an object or a function, it should not be
          // reference equal.
          if (
            operator === "notStrictEqual" &&
            ((typeof actual === "object" && actual !== null) ||
              typeof actual === "function")
          ) {
            base = KNOWN_OPERATORS.notStrictEqualObject;
          }

          // Only remove lines in case it makes sense to collapse those.
          if (res.length > 50 && diff !== "full") {
            res[46] = "...";
            while (res.length > 47) {
              res.pop();
            }
          }

          // Only print a single input.
          if (res.length === 1) {
            super(base + (res[0].length > 5 ? "\n\n" : " ") + res[0]);
          } else {
            super(base + "\n\n" + res.join("\n") + "\n");
          }
        } else {
          let res = inspectAssertionValue(actual);
          let other = inspectAssertionValue(expected);
          const knownOperator = KNOWN_OPERATORS[operator];
          if (operator === "notDeepEqual" && res === other) {
            res = knownOperator + "\n\n" + res;
            if (res.length > 1024 && diff !== "full") {
              res = res.slice(0, 1021) + "...";
            }
            super(res);
          } else {
            if (res.length > kMaxLongStringLength && diff !== "full") {
              res = res.slice(0, 509) + "...";
            }
            if (other.length > kMaxLongStringLength && diff !== "full") {
              other = other.slice(0, 509) + "...";
            }
            if (operator === "deepEqual") {
              res = knownOperator + "\n\n" + res + "\n\nshould loosely deep-equal\n\n";
            } else {
              const newOp = KNOWN_OPERATORS[operator + "Unequal"];
              if (newOp) {
                res = newOp + "\n\n" + res + "\n\nshould not loosely deep-equal\n\n";
              } else {
                other = " " + operator + " " + other;
              }
            }
            super(res + other);
          }
        }
      }

      this.generatedMessage = !message;
      Object.defineProperty(this, "name", {
        value: "AssertionError [ERR_ASSERTION]",
        enumerable: false,
        writable: true,
        configurable: true,
      });
      this.code = "ERR_ASSERTION";
      if (details) {
        this.actual = undefined;
        this.expected = undefined;
        this.operator = undefined;
        for (let i = 0; i < details.length; i++) {
          this["message " + i] = details[i].message;
          this["actual " + i] = details[i].actual;
          this["expected " + i] = details[i].expected;
          this["operator " + i] = details[i].operator;
          this["stack trace " + i] = details[i].stack;
        }
      } else {
        this.actual = actual;
        this.expected = expected;
        this.operator = operator;
      }
      // Create error message including the error code in the name.
      void this.stack;
      // Reset the name.
      this.name = "AssertionError";
      this.diff = diff;
      void stackStartFn;
      void stackStartFunction;
    }

    toString() {
      return this.name + " [" + this.code + "]: " + this.message;
    }

    [inspectCustom](recurseTimes, ctx) {
      // Long strings should not be fully inspected.
      const tmpActual = this.actual;
      const tmpExpected = this.expected;

      if (typeof this.actual === "string") {
        this.actual = addEllipsis(this.actual);
      }
      if (typeof this.expected === "string") {
        this.expected = addEllipsis(this.expected);
      }

      // This limits the `actual` and `expected` property default inspection
      // to the minimum depth. Otherwise those values would be too verbose
      // compared to the actual error message which contains a combined view
      // of these two input values.
      const result = inspect(this, Object.assign({}, ctx, { customInspect: false, depth: 0 }));

      // Reset the properties after inspection.
      this.actual = tmpActual;
      this.expected = tmpExpected;

      return result;
    }
  }

  // -------------------------------------------------------------------------
  // internal/assert/utils.js — `innerOk`.
  //
  // Node reaches for V8's call-site information here and prints the caller's
  // source expression ("The expression evaluated to a falsy value:\n\n
  // assert.ok(false)"). QuickJS has no equivalent — the frame carries a file
  // and a line, never the text that was evaluated — so `getErrMessage`
  // returns `undefined` and the message falls back to `actual == expected`.
  // That is the one behaviour in this file that is not Node's, it is an
  // engine boundary rather than a choice, and it is recorded in
  // `crates/pi-extensions/docs/NODE_BUILTINS.md` and as an accepted
  // divergence in the differential gate.
  // -------------------------------------------------------------------------

  function getErrMessage(fn) {
    void fn;
    return undefined;
  }

  function isErrorInstance(value) {
    return value instanceof Error;
  }

  function innerOk(fn, argLen, value, message) {
    if (!value) {
      let generatedMessage = false;

      if (argLen === 0) {
        generatedMessage = true;
        message = "No value argument passed to `assert.ok()`";
      } else if (message == null) {
        generatedMessage = true;
        message = getErrMessage(fn);
      } else if (isErrorInstance(message)) {
        throw message;
      }

      const err = new AssertionError({
        actual: value,
        expected: true,
        message,
        operator: "==",
        stackStartFn: fn,
      });
      err.generatedMessage = generatedMessage;
      throw err;
    }
  }

  // -------------------------------------------------------------------------
  // internal/assert/calltracker.js.
  //
  // Node deprecated this in v16 (DEP0173) but still exports it, and an
  // extension that imports it got a *link-time* `SyntaxError` from the
  // prelude, so it is here for the same reason `Assert` is: an export list is
  // a compatibility surface, not a summary of what is useful.
  //
  // The private fields are module-scoped `WeakMap`s rather than `#name`,
  // which is a deliberate choice: a `#field` is unforgeable in a way a
  // `WeakMap` key is not, and nothing here needs that. `Object.freeze` on
  // the recorded call list *is* observable, so it stays.
  // -------------------------------------------------------------------------

  function noop() {}

  function makeCallTrackerContext(expected, stackTrace, name) {
    return { expected, stackTrace, name, calls: [] };
  }

  function contextTrack(context, thisArg, args) {
    const argsClone = Object.freeze(Array.prototype.slice.call(args));
    context.calls.push(Object.freeze({ thisArg, arguments: argsClone }));
  }

  function contextDelta(context) {
    return context.calls.length - context.expected;
  }

  function contextReport(context) {
    if (contextDelta(context) !== 0) {
      const message =
        "Expected the " +
        context.name +
        " function to be executed " +
        context.expected +
        " time(s) but was executed " +
        context.calls.length +
        " time(s).";
      return {
        message,
        actual: context.calls.length,
        expected: context.expected,
        operator: context.name,
        stack: context.stackTrace,
      };
    }
  }

  class CallTracker {
    constructor() {
      this.callChecks = new Set();
      this.trackedFunctions = new WeakMap();
    }

    getTrackedFunction(tracked) {
      if (!this.trackedFunctions.has(tracked)) {
        throw invalidArgValue("tracked", tracked, "is not a tracked function");
      }
      return this.trackedFunctions.get(tracked);
    }

    reset(tracked) {
      if (tracked === undefined) {
        for (const check of this.callChecks) {
          check.calls = [];
        }
        return;
      }

      this.getTrackedFunction(tracked).calls = [];
    }

    getCalls(tracked) {
      return Object.freeze(Array.prototype.slice.call(this.getTrackedFunction(tracked).calls));
    }

    calls(fn, expected) {
      if (typeof process !== "undefined" && process._exiting) {
        throw unavailableDuringExit();
      }
      if (expected === undefined) {
        expected = 1;
      }
      if (typeof fn === "number") {
        expected = fn;
        fn = noop;
      } else if (fn === undefined) {
        fn = noop;
      }

      validateUint32(expected, "expected", true);

      const context = makeCallTrackerContext(expected, new Error(), fn.name || "calls");
      const tracked = new Proxy(fn, {
        apply(target, thisArg, argList) {
          contextTrack(context, thisArg, argList);
          return Reflect.apply(target, thisArg, argList);
        },
      });
      this.callChecks.add(context);
      this.trackedFunctions.set(tracked, context);
      return tracked;
    }

    report() {
      const errors = [];
      for (const context of this.callChecks) {
        const message = contextReport(context);
        if (message !== undefined) {
          errors.push(message);
        }
      }
      return errors;
    }

    verify() {
      const errors = this.report();
      if (errors.length === 0) {
        return;
      }
      const message =
        errors.length === 1 ? errors[0].message : "Functions were not called the expected number of times";
      throw new AssertionError({
        message,
        details: errors,
      });
    }
  }

  // -------------------------------------------------------------------------
  // assert.js — the twenty-two exports.
  //
  // `Assert.prototype` methods use `this?.[kOptions]` throughout, and that is
  // not defensive style: Node's own comment says a method destructured off an
  // instance (`const { strictEqual } = myAssert`) loses `this` and must fall
  // back to the default behaviour rather than throw. Removing the optional
  // chaining would turn that into a `TypeError` on a documented shape.
  // -------------------------------------------------------------------------

  const NO_EXCEPTION_SENTINEL = {};

  let warned = false;

  function Assert(options) {
    if (!new.target) {
      throw constructCallRequired("Assert");
    }

    options = Object.assign({ strict: true, skipPrototype: false }, options);

    const allowedDiffs = ["simple", "full"];
    if (options.diff !== undefined) {
      validateOneOf(options.diff, "options.diff", allowedDiffs);
    }

    this.AssertionError = AssertionError;
    Object.defineProperty(this, kOptions, {
      value: options,
      enumerable: false,
      configurable: false,
      writable: false,
    });

    if (options.strict) {
      this.equal = this.strictEqual;
      this.deepEqual = this.deepStrictEqual;
      this.notEqual = this.notStrictEqual;
      this.notDeepEqual = this.notDeepStrictEqual;
    }
  }

  function innerFail(obj) {
    if (obj.message instanceof Error) throw obj.message;

    throw new AssertionError(obj);
  }

  Assert.prototype.fail = function fail(actual, expected, message, operator, stackStartFn) {
    const argsLen = arguments.length;

    let internalMessage = false;
    if (actual == null && argsLen <= 1) {
      internalMessage = true;
      message = "Failed";
    } else if (argsLen === 1) {
      message = actual;
      actual = undefined;
    } else {
      if (warned === false) {
        warned = true;
        emitDeprecation(
          "assert.fail() with more than one argument is deprecated. " +
            "Please use assert.strictEqual() instead or only pass a message.",
          "DEP0094",
        );
      }
      if (argsLen === 2) operator = "!=";
    }

    if (message instanceof Error) throw message;

    const errArgs = {
      actual,
      expected,
      operator: operator === undefined ? "fail" : operator,
      stackStartFn: stackStartFn || fail,
      message,
      diff: this?.[kOptions]?.diff,
    };
    const err = new AssertionError(errArgs);
    if (internalMessage) {
      err.generatedMessage = true;
    }
    throw err;
  };

  /// `process.emitWarning` is optional in this host: the extension output path
  /// is the TUI log, and a warning that has nowhere to go should not become an
  /// error. Node's `assert` emits these on the same code paths it always has,
  /// and an extension that listens for `DeprecationWarning` still sees them.
  function emitDeprecation(message, code) {
    if (typeof process !== "undefined" && typeof process.emitWarning === "function") {
      process.emitWarning(message, "DeprecationWarning", code);
    }
  }

  function ok(...args) {
    innerOk(ok, args.length, ...args);
  }

  Assert.prototype.ok = function okMethod(...args) {
    innerOk(okMethod, args.length, ...args);
  };

  // The equality assertion tests shallow, coercive equality with ==.
  Assert.prototype.equal = function equal(actual, expected, message) {
    if (arguments.length < 2) {
      throw missingArgs("actual");
    }
    if (actual != expected && !(Number.isNaN(actual) && Number.isNaN(expected))) {
      innerFail({
        actual,
        expected,
        message,
        operator: "==",
        stackStartFn: equal,
        diff: this?.[kOptions]?.diff,
      });
    }
  };

  Assert.prototype.notEqual = function notEqual(actual, expected, message) {
    if (arguments.length < 2) {
      throw missingArgs("actual");
    }
    if (actual == expected || (Number.isNaN(actual) && Number.isNaN(expected))) {
      innerFail({
        actual,
        expected,
        message,
        operator: "!=",
        stackStartFn: notEqual,
        diff: this?.[kOptions]?.diff,
      });
    }
  };

  Assert.prototype.deepEqual = function deepEqual(actual, expected, message) {
    if (arguments.length < 2) {
      throw missingArgs("actual");
    }
    if (!isDeepEqual(actual, expected)) {
      innerFail({
        actual,
        expected,
        message,
        operator: "deepEqual",
        stackStartFn: deepEqual,
        diff: this?.[kOptions]?.diff,
      });
    }
  };

  Assert.prototype.notDeepEqual = function notDeepEqual(actual, expected, message) {
    if (arguments.length < 2) {
      throw missingArgs("actual");
    }
    if (isDeepEqual(actual, expected)) {
      innerFail({
        actual,
        expected,
        message,
        operator: "notDeepEqual",
        stackStartFn: notDeepEqual,
        diff: this?.[kOptions]?.diff,
      });
    }
  };

  Assert.prototype.deepStrictEqual = function deepStrictEqual(actual, expected, message) {
    if (arguments.length < 2) {
      throw missingArgs("actual");
    }
    if (!isDeepStrictEqual(actual, expected, this?.[kOptions]?.skipPrototype)) {
      innerFail({
        actual,
        expected,
        message,
        operator: "deepStrictEqual",
        stackStartFn: deepStrictEqual,
        diff: this?.[kOptions]?.diff,
      });
    }
  };

  Assert.prototype.notDeepStrictEqual = notDeepStrictEqual;
  function notDeepStrictEqual(actual, expected, message) {
    if (arguments.length < 2) {
      throw missingArgs("actual");
    }
    if (isDeepStrictEqual(actual, expected, this?.[kOptions]?.skipPrototype)) {
      innerFail({
        actual,
        expected,
        message,
        operator: "notDeepStrictEqual",
        stackStartFn: notDeepStrictEqual,
        diff: this?.[kOptions]?.diff,
      });
    }
  }

  Assert.prototype.strictEqual = function strictEqual(actual, expected, message) {
    if (arguments.length < 2) {
      throw missingArgs("actual");
    }
    if (!Object.is(actual, expected)) {
      innerFail({
        actual,
        expected,
        message,
        operator: "strictEqual",
        stackStartFn: strictEqual,
        diff: this?.[kOptions]?.diff,
      });
    }
  };

  Assert.prototype.notStrictEqual = function notStrictEqual(actual, expected, message) {
    if (arguments.length < 2) {
      throw missingArgs("actual");
    }
    if (Object.is(actual, expected)) {
      innerFail({
        actual,
        expected,
        message,
        operator: "notStrictEqual",
        stackStartFn: notStrictEqual,
        diff: this?.[kOptions]?.diff,
      });
    }
  };

  Assert.prototype.partialDeepStrictEqual = function partialDeepStrictEqual(
    actual,
    expected,
    message,
  ) {
    if (arguments.length < 2) {
      throw missingArgs("actual");
    }
    if (!isPartialStrictEqual(actual, expected)) {
      innerFail({
        actual,
        expected,
        message,
        operator: "partialDeepStrictEqual",
        stackStartFn: partialDeepStrictEqual,
        diff: this?.[kOptions]?.diff,
      });
    }
  };

  /// The `Comparison` placeholders that make a mismatch on an *error* object
  /// readable: they carry only the keys the caller asked about, so a failed
  /// `assert.throws(fn, { message: 'x' })` prints four lines instead of the
  /// whole stack. The class *name* is load-bearing — `inspect` prints
  /// `Comparison { … }` and the recording contains that string.
  class Comparison {
    constructor(obj, keys, actual) {
      for (const key of keys) {
        if (key in obj) {
          if (
            actual !== undefined &&
            typeof actual[key] === "string" &&
            isRegExp(obj[key]) &&
            RegExp.prototype.exec.call(obj[key], actual[key]) !== null
          ) {
            this[key] = actual[key];
          } else {
            this[key] = obj[key];
          }
        }
      }
    }
  }

  function compareExceptionKey(actual, expected, key, message, keys, fn) {
    if (!(key in actual) || !isDeepStrictEqual(actual[key], expected[key])) {
      if (!message) {
        // Create placeholder objects to create a nice output.
        const a = new Comparison(actual, keys);
        const b = new Comparison(expected, keys, actual);

        const err = new AssertionError({
          actual: a,
          expected: b,
          operator: "deepStrictEqual",
          stackStartFn: fn,
          diff: this?.[kOptions]?.diff,
        });
        err.actual = actual;
        err.expected = expected;
        err.operator = fn.name;
        throw err;
      }
      innerFail({
        actual,
        expected,
        message,
        operator: fn.name,
        stackStartFn: fn,
        diff: this?.[kOptions]?.diff,
      });
    }
  }

  function expectedException(actual, expected, message, fn) {
    let generatedMessage = false;
    let throwError = false;

    if (typeof expected !== "function") {
      // Handle regular expressions.
      if (isRegExp(expected)) {
        const str = String(actual);
        if (RegExp.prototype.exec.call(expected, str) !== null) return;

        if (!message) {
          generatedMessage = true;
          message =
            "The input did not match the regular expression " +
            inspectAssertionValue(expected) +
            ". Input:\n\n" +
            inspectAssertionValue(str) +
            "\n";
        }
        throwError = true;
        // Handle primitives properly.
      } else if (typeof actual !== "object" || actual === null) {
        const err = new AssertionError({
          actual,
          expected,
          message,
          operator: "deepStrictEqual",
          stackStartFn: fn,
          diff: this?.[kOptions]?.diff,
        });
        err.operator = fn.name;
        throw err;
      } else {
        // Handle validation objects.
        const keys = Object.keys(expected);
        // Special handle errors to make sure the name and the message are
        // compared as well.
        if (expected instanceof Error) {
          keys.push("name", "message");
        } else if (keys.length === 0) {
          throw invalidArgValue("error", expected, "may not be an empty object");
        }
        for (const key of keys) {
          if (
            typeof actual[key] === "string" &&
            isRegExp(expected[key]) &&
            RegExp.prototype.exec.call(expected[key], actual[key]) !== null
          ) {
            continue;
          }
          compareExceptionKey(actual, expected, key, message, keys, fn);
        }
        return;
      }
      // Guard instanceof against arrow functions as they don't have a
      // prototype. Check for matching Error classes.
    } else if (expected.prototype !== undefined && actual instanceof expected) {
      return;
    } else if (Object.prototype.isPrototypeOf.call(Error, expected)) {
      if (!message) {
        generatedMessage = true;
        message =
          'The error is expected to be an instance of "' + expected.name + '". Received ';
        if (isError(actual)) {
          const name = (actual.constructor && actual.constructor.name) || actual.name;
          if (expected.name === name) {
            message += "an error with identical name but a different prototype.";
          } else {
            message += '"' + name + '"';
          }
          if (actual.message) {
            message += "\n\nError message:\n\n" + actual.message;
          }
        } else {
          message += '"' + inspect(actual, { depth: -1 }) + '"';
        }
      }
      throwError = true;
    } else {
      // Check validation functions return value.
      const res = Function.prototype.call.call(expected, {}, actual);
      if (res !== true) {
        if (!message) {
          generatedMessage = true;
          const name = expected.name ? '"' + expected.name + '" ' : "";
          message =
            "The " + name + 'validation function is expected to return "true". Received ' + inspect(res);

          if (isError(actual)) {
            message += "\n\nCaught error:\n\n" + actual;
          }
        }
        throwError = true;
      }
    }

    if (throwError) {
      const err = new AssertionError({
        actual,
        expected,
        message,
        operator: fn.name,
        stackStartFn: fn,
        diff: this?.[kOptions]?.diff,
      });
      err.generatedMessage = generatedMessage;
      throw err;
    }
  }

  function getActual(fn) {
    validateFunction(fn, "fn");
    try {
      fn();
    } catch (e) {
      return e;
    }
    return NO_EXCEPTION_SENTINEL;
  }

  function checkIsPromise(obj) {
    // Accept native ES6 promises and promises that are implemented in a similar
    // way. Do not accept thenables that use a function as `obj` and that have
    // no `catch` handler.
    return (
      isPromise(obj) ||
      (obj !== null && typeof obj === "object" && typeof obj.then === "function" && typeof obj.catch === "function")
    );
  }

  async function waitForActual(promiseFn) {
    let resultPromise;
    if (typeof promiseFn === "function") {
      // Return a rejected promise if `promiseFn` throws synchronously.
      resultPromise = promiseFn();
      // Fail in case no promise is returned.
      if (!checkIsPromise(resultPromise)) {
        throw invalidReturnValue("instance of Promise", "promiseFn", resultPromise);
      }
    } else if (checkIsPromise(promiseFn)) {
      resultPromise = promiseFn;
    } else {
      throw invalidArgType(
        expectedTypesText("promiseFn", ["Function", "Promise"]) + " Received " + describe(promiseFn),
      );
    }

    try {
      await resultPromise;
    } catch (e) {
      return e;
    }
    return NO_EXCEPTION_SENTINEL;
  }

  function expectsError(stackStartFn, actual, error, message) {
    if (typeof error === "string") {
      if (arguments.length === 4) {
        throw invalidArgType(
          expectedTypesText("error", ["Object", "Error", "Function", "RegExp"]) +
            " Received " + describe(error),
        );
      }
      if (typeof actual === "object" && actual !== null) {
        if (actual.message === error) {
          throw ambiguousArgument(
            "error/message",
            'The error message "' + actual.message + '" is identical to the message.',
          );
        }
      } else if (actual === error) {
        throw ambiguousArgument(
          "error/message",
          'The error "' + actual + '" is identical to the message.',
        );
      }
      message = error;
      error = undefined;
    } else if (error != null && typeof error !== "object" && typeof error !== "function") {
      throw invalidArgType(
        expectedTypesText("error", ["Object", "Error", "Function", "RegExp"]) +
          " Received " + describe(error),
      );
    }

    if (actual === NO_EXCEPTION_SENTINEL) {
      let details = "";
      if (error && error.name) {
        details += " (" + error.name + ")";
      }
      details += message ? ": " + message : ".";
      const fnType = stackStartFn === Assert.prototype.rejects ? "rejection" : "exception";
      innerFail({
        actual: undefined,
        expected: error,
        operator: stackStartFn.name,
        message: "Missing expected " + fnType + details,
        stackStartFn,
        diff: this?.[kOptions]?.diff,
      });
    }

    if (!error) return;

    expectedException.call(this, actual, error, message, stackStartFn);
  }

  function hasMatchingError(actual, expected) {
    if (typeof expected !== "function") {
      if (isRegExp(expected)) {
        const str = String(actual);
        return RegExp.prototype.exec.call(expected, str) !== null;
      }
      throw invalidArgType(expectedTypesText("expected", ["Function", "RegExp"]) + " Received " + describe(expected));
    }
    // Guard instanceof against arrow functions as they don't have a prototype.
    if (expected.prototype !== undefined && actual instanceof expected) {
      return true;
    }
    if (Object.prototype.isPrototypeOf.call(Error, expected)) {
      return false;
    }
    return Function.prototype.call.call(expected, {}, actual) === true;
  }

  function expectsNoError(stackStartFn, actual, error, message) {
    if (actual === NO_EXCEPTION_SENTINEL) return;

    if (typeof error === "string") {
      message = error;
      error = undefined;
    }

    if (!error || hasMatchingError(actual, error)) {
      const details = message ? ": " + message : ".";
      const fnType =
        stackStartFn === Assert.prototype.doesNotReject ? "rejection" : "exception";
      innerFail({
        actual,
        expected: error,
        operator: stackStartFn.name,
        message:
          "Got unwanted " + fnType + details + "\n" + 'Actual message: "' + (actual && actual.message) + '"',
        stackStartFn,
        diff: this?.[kOptions]?.diff,
      });
    }
    throw actual;
  }

  // Expects the function `promiseFn` to throw an error.
  Assert.prototype.throws = function throws(promiseFn, ...args) {
    expectsError.call(this, throws, getActual(promiseFn), ...args);
  };

  // Expect `promiseFn` function or its value to reject.
  Assert.prototype.rejects = async function rejects(promiseFn, ...args) {
    expectsError.call(this, rejects, await waitForActual(promiseFn), ...args);
  };

  // Asserts that the function `fn` does not throw an error.
  Assert.prototype.doesNotThrow = function doesNotThrow(fn, ...args) {
    expectsNoError.call(this, doesNotThrow, getActual(fn), ...args);
  };

  // Expects `fn` or its value to not reject.
  Assert.prototype.doesNotReject = async function doesNotReject(fn, ...args) {
    expectsNoError.call(this, doesNotReject, await waitForActual(fn), ...args);
  };

  // Throws `AssertionError` if the value is not `null` or `undefined`.
  Assert.prototype.ifError = function ifError(err) {
    if (err !== null && err !== undefined) {
      let message = "ifError got unwanted exception: ";
      if (typeof err === "object" && typeof err.message === "string") {
        if (err.message.length === 0 && err.constructor) {
          message += err.constructor.name;
        } else {
          message += err.message;
        }
      } else {
        message += inspect(err);
      }

      const newErr = new AssertionError({
        actual: err,
        expected: null,
        operator: "ifError",
        message,
        stackStartFn: ifError,
        diff: this?.[kOptions]?.diff,
      });

      // Make sure we actually have a stack trace!
      const origStack = err.stack;

      if (typeof origStack === "string") {
        // This will remove any duplicated frames from the error frames taken
        // from within `ifError` and add the original error frames to the newly
        // created ones.
        const origStackStart = origStack.indexOf("\n    at");
        if (origStackStart !== -1) {
          const originalFrames = origStack.slice(origStackStart + 1).split("\n");
          // Filter all frames existing in err.stack.
          let newFrames = newErr.stack.split("\n");
          for (const errFrame of originalFrames) {
            // Find the first occurrence of the frame.
            const pos = newFrames.indexOf(errFrame);
            if (pos !== -1) {
              // Only keep new frames.
              newFrames = newFrames.slice(0, pos);
              break;
            }
          }
          newErr.stack = newFrames.join("\n") + "\n" + originalFrames.join("\n");
        }
      }

      throw newErr;
    }
  };

  function internalMatch(string, regexp, message, fn) {
    if (!isRegExp(regexp)) {
      throw invalidArgType(
        'The "regexp" argument must be an instance of RegExp. Received ' + describe(regexp),
      );
    }
    const match = fn === Assert.prototype.match;
    if (typeof string !== "string" || (RegExp.prototype.exec.call(regexp, string) !== null) !== match) {
      if (message instanceof Error) {
        throw message;
      }

      const generatedMessage = !message;

      if (message === undefined || message === null) {
        message =
          typeof string !== "string"
            ? 'The "string" argument must be of type string. Received type ' +
              typeof string +
              " (" +
              inspectAssertionValue(string) +
              ")"
            : (match
                ? "The input did not match the regular expression "
                : "The input was expected to not match the regular expression ") +
              inspectAssertionValue(regexp) +
              ". Input:\n\n" +
              inspectAssertionValue(string) +
              "\n";
      }
      const err = new AssertionError({
        actual: string,
        expected: regexp,
        message,
        operator: fn.name,
        stackStartFn: fn,
        diff: this?.[kOptions]?.diff,
      });
      err.generatedMessage = generatedMessage;
      throw err;
    }
  }

  // Expects the `string` input to match the regular expression.
  Assert.prototype.match = function match(string, regexp, message) {
    internalMatch.call(this, string, regexp, message, match);
  };

  // Expects the `string` input not to match the regular expression.
  Assert.prototype.doesNotMatch = function doesNotMatch(string, regexp, message) {
    internalMatch.call(this, string, regexp, message, doesNotMatch);
  };

  // -------------------------------------------------------------------------
  // Publication.
  //
  // The property order below is load-bearing, not cosmetic. `Object.keys`
  // order is what `tests/fixtures/assert_node.json`'s `shape.keys` and
  // `shape.strictKeys` record, and an extension that does
  // `Object.keys(require("node:assert"))` sees this exact sequence. Node's
  // order comes from the order its own assignments happen in, and the one
  // that looks accidental is not: `assert.strict` is assigned *before*
  // `assert.Assert`, so `strict` lands at index 20 and `Assert` at 21 on the
  // loose module — while on `assert.strict`, whose prototype was copied from
  // `assert` before either existed, `Assert` lands at 20 and `strict` at 21.
  // Reordering these four lines changes a recorded surface.
  // -------------------------------------------------------------------------

  const assertModule = ok;

  assertModule.AssertionError = AssertionError;
  assertModule.CallTracker = CallTracker;

  assertModule.ok = assertModule;

  const PUBLISHED_ONTO_MODULE = [
    "fail",
    "equal",
    "notEqual",
    "deepEqual",
    "notDeepEqual",
    "deepStrictEqual",
    "notDeepStrictEqual",
    "strictEqual",
    "notStrictEqual",
    "partialDeepStrictEqual",
    "match",
    "doesNotMatch",
    "throws",
    "rejects",
    "doesNotThrow",
    "doesNotReject",
    "ifError",
  ];
  for (const name of PUBLISHED_ONTO_MODULE) {
    Object.defineProperty(assertModule, name, {
      value: Assert.prototype[name],
      writable: true,
      enumerable: true,
      configurable: true,
    });
  }

  function strict(...args) {
    innerOk(strict, args.length, ...args);
  }

  assertModule.strict = Object.assign(strict, assertModule, {
    equal: assertModule.strictEqual,
    deepEqual: assertModule.deepStrictEqual,
    notEqual: assertModule.notStrictEqual,
    notDeepEqual: assertModule.notDeepStrictEqual,
  });

  assertModule.strict.Assert = Assert;
  assertModule.strict.strict = assertModule.strict;

  assertModule.Assert = Assert;

  globalThis.__pi_virtual_modules["node:assert"] = assertModule;
  globalThis.__pi_virtual_modules["assert"] = assertModule;
  globalThis.__pi_virtual_modules["node:assert/strict"] = assertModule.strict;
  globalThis.__pi_virtual_modules["assert/strict"] = assertModule.strict;
})();
