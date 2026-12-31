// Differential probe for `node:assert`. Runs verbatim here and under Node.
//
// The deep comparators are the point of this module: `deepStrictEqual` is
// where Node's semantics are most particular (prototypes, boxed primitives,
// `NaN`, `-0`, symbol keys, sparse arrays, typed-array views, `Error`
// subclasses) and where a plausible reimplementation is most likely to be
// wrong in a way no smoke test notices. Everything here is a *value pair*,
// recorded as the error the comparison raises, because a boolean is the one
// answer that hides which rule decided it.
import assert, { strict as strictAssert } from "node:assert";

// Capture `{name, code, message, actual, expected, operator, generated}`
// rather than the error object, so the recording is JSON and the comparison
// does not depend on stack frames.
function cap(fn) {
  try {
    return { ok: true, value: fn() };
  } catch (error) {
    return {
      ok: false,
      name: error && error.name,
      code: error && error.code,
      message: error && error.message,
      actual: render(error && error.actual),
      expected: render(error && error.expected),
      operator: error && error.operator,
      generated: error && error.generatedMessage,
    };
  }
}

// The async twin of `cap`. `assert.rejects(42)` rejects the returned promise
// rather than throwing synchronously, so a sync try/catch cannot see it and
// the process would die on an unhandled rejection before the recording is
// printed. The shape it returns is deliberately identical to `cap`'s, so the
// comparison does not need to know which helper produced a case.
async function capAsync(fn) {
  try {
    return { ok: true, value: await fn() };
  } catch (error) {
    return {
      ok: false,
      name: error && error.name,
      code: error && error.code,
      message: error && error.message,
      actual: render(error && error.actual),
      expected: render(error && error.expected),
      operator: error && error.operator,
      generated: error && error.generatedMessage,
    };
  }
}

// An error's `actual` / `expected` can be anything, including something whose
// inspection would itself throw, so the rendering is guarded.
function render(value) {
  if (value === undefined) return "<undefined>";
  try {
    return { tag: Object.prototype.toString.call(value), type: typeof value };
  } catch (error) {
    return "<unrenderable>";
  }
}

const out = {};

out.shape = {
  type: typeof assert,
  keys: Object.keys(assert),
  strictKeys: Object.keys(strictAssert),
  hasAssertionError: typeof assert.AssertionError,
  assertionErrorName: assert.AssertionError.name,
  strictEqualIdentity: strictAssert.equal === strictAssert.strictEqual,
  strictDeepIdentity: strictAssert.deepEqual === strictAssert.deepStrictEqual,
  strictNotDeepIdentity: strictAssert.notDeepEqual === strictAssert.notDeepStrictEqual,
  strictNotEqualIdentity: strictAssert.notEqual === strictAssert.notStrictEqual,
  defaultSelf: assert.default === assert,
  strictDefaultSelf: strictAssert.default === strictAssert,
  legacyStrictIsStrict: assert.strict === strictAssert,
  callTracker: typeof assert.CallTracker,
  assertConstructor: typeof assert.Assert,
};

class Widget {
  constructor(id) {
    this.id = id;
  }
}
class Other {
  constructor(id) {
    this.id = id;
  }
}
const nullProto = Object.assign(Object.create(null), { id: 1 });

// -- deepStrictEqual --------------------------------------------------------
// Each row is one rule. The comment is the rule, not the case.
const strictPairs = {
  primitives: [
    [1, 1],
    [1, "1"],
    [0, -0],
    [NaN, NaN],
    [Infinity, Infinity],
    [10n, 10n],
    [10n, 10],
    [Symbol.for("x"), Symbol.for("x")],
    [Symbol("x"), Symbol("x")],
    [true, 1],
    [null, undefined],
    [null, 0],
    ["", false],
  ],
  objects: [
    [{}, {}],
    [{ a: 1 }, { a: 1 }],
    [{ a: 1 }, { a: 2 }],
    [{ a: 1 }, { b: 1 }],
    [{ a: 1, b: 2 }, { b: 2, a: 1 }],
    [{ a: undefined }, {}],
    [nullProto, { id: 1 }],
    [{ id: 1 }, nullProto],
    [new Widget(1), new Widget(1)],
    [new Widget(1), new Other(1)],
    [new Widget(1), { id: 1 }],
  ],
  arrays: [
    [[], []],
    [[1, 2], [1, 2]],
    [[1, 2], [2, 1]],
    [[1, 2, 3], [1, 2]],
    [new Array(3), [undefined, undefined, undefined]],
    [new Array(3), [, , ,]],
    [[1, , 3], [1, undefined, 3]],
    [[1, , 3], [1, , 3]],
  ],
  symbolKeys: [
    [{ [Symbol("k")]: 1 }, { [Symbol("k")]: 1 }],
    [{ [Symbol.for("k")]: 1 }, { [Symbol.for("k")]: 1 }],
    [{ [Symbol("k")]: 1 }, {}],
    [{ a: 1, [Symbol("k")]: 2 }, { a: 1, [Symbol("k")]: 2 }],
  ],
  builtins: [
    [new Date(0), new Date(0)],
    [new Date(0), new Date(1)],
    [new Date(0), new Date("invalid")],
    [new Date(0), {}],
    [/a/g, /a/g],
    [/a/g, /a/i],
    [/a/g, /b/g],
    [new Error("x"), new Error("x")],
    [new Error("x"), new TypeError("x")],
    [new Error("x"), { name: "Error", message: "x" }],
    [new Map([["a", 1]]), new Map([["a", 1]])],
    [new Map([["a", 1]]), new Map([["a", 2]])],
    [new Set([1, 2]), new Set([2, 1])],
    [new Uint8Array([1, 2]), new Uint8Array([1, 2])],
    [new Uint8Array([1, 2]), new Uint8Array([1, 3])],
    [new Uint8Array([1, 2]), new Int8Array([1, 2])],
    [new ArrayBuffer(2), new ArrayBuffer(2)],
    [Object(1), Object(1)],
    [Object(true), Object(true)],
    [Object(true), true],
    [new String("s"), new String("s")],
    [new String("s"), "s"],
  ],
  circular: (() => {
    const left = { name: "l" };
    left.self = left;
    const right = { name: "l" };
    right.self = right;
    const shallow = { name: "l" };
    return [[left, right], [left, shallow]];
  })(),
  accessors: (() => {
    const withGetter = { get value() { return 1; } };
    const withValue = { value: 1 };
    return [[withGetter, withValue], [withGetter, { get value() { return 1; } }]];
  })(),
  depth: [
    [{ a: { b: { c: 1 } } }, { a: { b: { c: 1 } } }],
    [{ a: [1, [2, [3, [4]]]] }, { a: [1, [2, [3, [4]]]] }],
  ],
  functions: [
    [() => {}, () => {}],
    [function a() {}, function a() {}],
    [function a() {}, function b() {}],
    [Math.max, Math.max],
  ],
};
out.deepStrictEqual = {};
for (const [group, pairs] of Object.entries(strictPairs)) {
  out.deepStrictEqual[group] = pairs.map(([actual, expected]) => ({
    equal: cap(() => assert.deepStrictEqual(actual, expected) === undefined),
    message: cap(() => {
      try {
        assert.deepStrictEqual(actual, expected);
        return "no throw";
      } catch (error) {
        return error.message;
      }
    }),
  }));
}

// -- deepEqual (loose) ------------------------------------------------------
const loosePairs = {
  primitives: [
    [1, "1"],
    [0, -0],
    [0, false],
    [0, ""],
    [1, true],
    [null, undefined],
    [NaN, NaN],
    [10n, 10],
  ],
  objects: [
    [{ a: 1 }, { a: "1" }],
    [new Widget(1), new Other(1)],
    [new Widget(1), { id: 1 }],
    [nullProto, { id: 1 }],
    [{ a: [1, 2] }, { a: [1, "2"] }],
    [new Date(0), new Date(0)],
    [new Date(0), {}],
    [new Uint8Array([1]), new Uint8Array([1])],
    [new Uint8Array([1]), new Int8Array([1])],
    [Object(1), 1],
  ],
};
out.deepEqual = {};
for (const [group, pairs] of Object.entries(loosePairs)) {
  out.deepEqual[group] = pairs.map(([actual, expected]) => ({
    equal: cap(() => assert.deepEqual(actual, expected) === undefined),
    message: cap(() => {
      try {
        assert.deepEqual(actual, expected);
        return "no throw";
      } catch (error) {
        return error.message;
      }
    }),
  }));
}

// -- partialDeepStrictEqual -------------------------------------------------
// Node 22 added it: an object *pattern*, where a leaf that is an object is
// itself a pattern but an array must match by length.
const patterns = {
  scalars: [
    [{ a: 1 }, { a: 1 }],
    [{ a: 1 }, { a: 2 }],
    [{ a: 1, b: 2 }, { a: 1 }],
    [{ a: 1 }, { a: 1, b: 2 }],
    [{ a: { b: 1, c: 2 } }, { a: { b: 1 } }],
    [{ a: [1, 2, 3] }, { a: [1, 2] }],
    [{ a: [1, 2, 3] }, { a: [1, 2, 3] }],
    [{ a: [1, 2, 3] }, { a: [] }],
    [{ a: new Date(0) }, { a: new Date(0) }],
    [{ a: new Date(0) }, { a: new Date(1) }],
  ],
};
out.partialDeepStrictEqual = {};
if (typeof assert.partialDeepStrictEqual === "function") {
  for (const [group, pairs] of Object.entries(patterns)) {
    out.partialDeepStrictEqual[group] = pairs.map(([actual, expected]) => ({
      equal: cap(() => assert.partialDeepStrictEqual(actual, expected) === undefined),
      message: cap(() => {
        try {
          assert.partialDeepStrictEqual(actual, expected);
          return "no throw";
        } catch (error) {
          return error.message;
        }
      }),
    }));
  }
} else {
  out.partialDeepStrictEqual.missing = true;
}

// -- the shallow comparators ------------------------------------------------
out.shallow = {
  ok: [cap(() => assert.ok(true)), cap(() => assert.ok(false)), cap(() => assert.ok(0, "custom"))],
  equal: [
    cap(() => assert.equal(1, "1")),
    cap(() => assert.equal(1, 2)),
    cap(() => assert.equal({ a: 1 }, { a: 1 })),
  ],
  strictEqual: [
    cap(() => assert.strictEqual(1, "1")),
    cap(() => assert.strictEqual(NaN, NaN)),
    cap(() => assert.strictEqual(0, -0)),
  ],
  notEqual: [cap(() => assert.notEqual(1, 2)), cap(() => assert.notEqual(1, "1"))],
  notStrictEqual: [cap(() => assert.notStrictEqual(1, 1)), cap(() => assert.notStrictEqual(1, "1"))],
  notDeepStrictEqual: [
    cap(() => assert.notDeepStrictEqual({ a: 1 }, { a: 1 })),
    cap(() => assert.notDeepStrictEqual({ a: 1 }, { a: 2 })),
  ],
  fail: [cap(() => assert.fail()), cap(() => assert.fail("why"))],
  ifError: [
    cap(() => assert.ifError(null)),
    cap(() => assert.ifError(new Error("boom"))),
    cap(() => assert.ifError("string")),
  ],
  match: [
    cap(() => assert.match("hello", /ell/)),
    cap(() => assert.match("hello", /zzz/)),
    cap(() => assert.match(42, /\d/)),
  ],
  doesNotMatch: [
    cap(() => assert.doesNotMatch("hello", /zzz/)),
    cap(() => assert.doesNotMatch("hello", /ell/)),
  ],
};

// -- throws / rejects -------------------------------------------------------
out.throws = {
  basic: [
    cap(() => assert.throws(() => { throw new Error("boom"); })),
    cap(() => assert.throws(() => {})),
  ],
  byConstructor: [
    cap(() => assert.throws(() => { throw new TypeError("boom"); }, TypeError)),
    cap(() => assert.throws(() => { throw new Error("boom"); }, TypeError)),
  ],
  byRegExp: [
    cap(() => assert.throws(() => { throw new Error("boom"); }, /boom/)),
    cap(() => assert.throws(() => { throw new Error("boom"); }, /nope/)),
  ],
  byObject: [
    cap(() => assert.throws(() => { throw Object.assign(new Error("boom"), { code: "E" }); }, { code: "E" })),
    cap(() => assert.throws(() => { throw new Error("boom"); }, { code: "F" })),
  ],
  byValidator: [
    cap(() => assert.throws(() => { throw new Error("boom"); }, (error) => error.message === "boom")),
    cap(() => assert.throws(() => { throw new Error("boom"); }, (error) => false)),
  ],
  message: cap(() => assert.throws(() => {}, "custom message")),
  names: cap(() => {
    const error = new assert.AssertionError({ message: "m" });
    return { name: error.name, code: error.code, generated: error.generatedMessage, isError: error instanceof Error };
  }),
};
// Every case here has to be `capAsync`. `cap` wraps `fn()` in a sync
// try/catch, so an async `fn` hands back a *pending* promise that `cap`
// records as `{ ok: true, value: <promise> }`; the outer `await` in
// `__pi_assert_differential` awaits that wrapper object, never the promise
// inside it, and the rejection becomes unhandled. That kills the process
// before the recording is printed, which is exactly how this file's first
// version failed to record at all.
out.rejects = {
  resolved: [capAsync(async () => { await assert.rejects(Promise.resolve(1)); })],
  rejected: [
    capAsync(async () => { await assert.rejects(Promise.reject(new Error("boom"))); }),
    capAsync(async () => { await assert.rejects(Promise.reject(new Error("boom")), /boom/); }),
  ],
  doesNotReject: [capAsync(async () => { await assert.doesNotReject(Promise.resolve(1)); })],
  doesNotRejectThrows: [capAsync(async () => { await assert.doesNotReject(Promise.reject(new Error("boom"))); })],
};
out.doesNotThrow = [
  cap(() => assert.doesNotThrow(() => {})),
  cap(() => assert.doesNotThrow(() => { throw new Error("boom"); })),
];

// -- argument validation ---------------------------------------------------
// The messages name the argument *and* the received value, which is the
// contract a library author reads when their call is wrong.
out.argErrors = {
  messageNotString: cap(() => assert.ok(true, 42)),
  fnNotFunction: cap(() => assert.throws(42)),
  errorNotValid: cap(() => assert.throws(() => {}, 42)),
  matchNotString: cap(() => assert.match(1, /x/)),
  doesNotMatchNotString: cap(() => assert.doesNotMatch(1, /x/)),
  equalsMessage: cap(() => assert.equal(1, 2, 42)),
  strictMessage: cap(() => assert.strictEqual(1, 2, 42)),
  deepMessage: cap(() => assert.deepStrictEqual(1, 2, 42)),
  throwsMessage: cap(() => assert.throws(() => {}, undefined, 42)),
  ifErrorNoArg: cap(() => assert.ifError()),
  rejectsNotPromise: capAsync(async () => { await assert.rejects(42); }),
};

// Deep-resolve every promise in the tree, not just the top level.
//
// The async cases are *nested* — `out.argErrors.rejectsNotPromise` and each
// entry of `out.rejects` are promises inside plain objects. A top-level
// `await` leaves them pending, and `JSON.stringify` renders a pending promise
// as `{}`, which silently records an empty object instead of the error. So
// the walk has to recurse, and it has to be sequential to keep key order
// stable between the two runs (the recording is compared verbatim).
async function deepResolve(value) {
  if (value && typeof value.then === "function") return deepResolve(await value);
  if (Array.isArray(value)) {
    const items = [];
    for (const item of value) items.push(await deepResolve(item));
    return items;
  }
  if (value && typeof value === "object") {
    const resolved = {};
    for (const [key, item] of Object.entries(value)) {
      resolved[key] = await deepResolve(item);
    }
    return resolved;
  }
  return value;
}

export async function __pi_assert_differential() {
  return deepResolve(out);
}

__pi_assert_differential().then(
  (recording) => console.log(JSON.stringify(recording, null, 1)),
  (error) => console.error(error),
);
