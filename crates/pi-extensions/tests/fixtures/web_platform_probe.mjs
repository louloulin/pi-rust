// Ground truth for the W2 ambient globals: `navigator`, `performance`,
// `reportError`, `gc` and the timer trio.
//
// Recorded on node v24.16.0. Every entry is a *shape* observation — the
// thing an extension feature-detects or branches on — not a value, because
// `performance.now()` and `performance.timeOrigin` are wall-clock and would
// never diff equal. Where a value is the point (`hardwareConcurrency` being
// a positive integer, `now()` being monotonic and sub-millisecond) the
// observation records the predicate, not the number.

const out = {};

export async function probe() {


  function typeOf(name) {
    return typeof globalThis[name];
  }

  // `structuredClone`, `WebSocket` and `FormData` are listed in neither
  // block: they are not part of this slice, and their absence is tracked
  // once, under `uncovered` below, so the fact is not recorded twice.
  out.types = {
    navigator: typeOf("navigator"),
    performance: typeOf("performance"),
    reportError: typeOf("reportError"),
    gc: typeOf("gc"),
    setImmediate: typeOf("setImmediate"),
    clearImmediate: typeOf("clearImmediate"),
    queueMicrotask: typeOf("queueMicrotask"),
    Worker: typeOf("Worker"),
  };

  // -- `navigator` ------------------------------------------------------------

  out.navigator = {
    tag: Object.prototype.toString.call(globalThis.navigator),
    protoIsObjectPrototype:
      Object.getPrototypeOf(globalThis.navigator) === Object.prototype,
    ownKeys: Reflect.ownKeys(globalThis.navigator).map(String).sort(),
    // A `Navigator` in node is a lazy getter on the global, so the property
    // descriptor is an accessor, not a data property. Extensions that copy
    // globals (`{...globalThis}`) observe this.
    globalDescriptor: (() => {
      const d = Object.getOwnPropertyDescriptor(globalThis, "navigator");
      return d ? { hasGet: typeof d.get === "function", hasValue: "value" in d } : null;
    })(),
    // `navigator` is a getter whose value is memoised: reading it twice must
    // return the identical object, or `navigator === navigator` is false and
    // WeakMap-keyed caches miss.
    stable: globalThis.navigator === globalThis.navigator,
    // Properties an extension feature-detects. Recorded as "is it there and is
    // it of the expected type", never as the value.
    userAgentIsString: typeof globalThis.navigator.userAgent === "string",
    userAgentMentionsNode: /Node/.test(globalThis.navigator.userAgent),
    platformIsString: typeof globalThis.navigator.platform === "string",
    languageIsString: typeof globalThis.navigator.language === "string",
    languagesIsFrozenArray: Array.isArray(globalThis.navigator.languages),
    languagesIsFrozen: Object.isFrozen(globalThis.navigator.languages),
    hardwareConcurrencyIsPositiveInt: Number.isInteger(
      globalThis.navigator.hardwareConcurrency,
    ),
    maxTouchPointsIsNumber:
      typeof globalThis.navigator.maxTouchPoints === "number",
  };

  // -- `performance` ----------------------------------------------------------

  const t0 = globalThis.performance.now();
  const t1 = globalThis.performance.now();

  out.performance = {
    tag: Object.prototype.toString.call(globalThis.performance),
    protoIsObjectPrototype:
      Object.getPrototypeOf(globalThis.performance) === Object.prototype,
    ownKeys: Reflect.ownKeys(globalThis.performance).map(String).sort(),
    globalDescriptor: (() => {
      const d = Object.getOwnPropertyDescriptor(globalThis, "performance");
      return d ? { hasGet: typeof d.get === "function", hasValue: "value" in d } : null;
    })(),
    // `performance.now()` is monotonic and sub-millisecond. Wall-clock
    // milliseconds (Date.now()) pass the "monotonic" test by accident for a
    // while and then fail it, and pass "sub-millisecond" never.
    nowIsFunction: typeof globalThis.performance.now === "function",
    nowIsMonotonic: t1 >= t0,
    nowIsSubMillisecond: Number.isInteger(t1) === false,
    // The decisive one: `performance.now()` is small (time since the process
    // started), `Date.now()` is ~1.7e12. An extension that stores timestamps
    // and subtracts them is correct under the first and wrong under the second.
    nowIsSmallMagnitude: t1 < 1e9,
    nowArity: globalThis.performance.now.length,
    timeOriginIsNumber: typeof globalThis.performance.timeOrigin === "number",
    timeOriginIsSmallMagnitude: globalThis.performance.timeOrigin < 1e9,
    // The pair that pins the clock's unit and origin: `now()` is measured from
    // `timeOrigin`, so they share a magnitude. An implementation that returns
    // Date.now() from `now()` and a real timeOrigin from `timeOrigin` has two
    // different clocks wearing one interface.
    nowAndOriginShareMagnitude: t1 < 1e9 && globalThis.performance.timeOrigin < 1e9,
    toJSONIsFunction: typeof globalThis.performance.toJSON === "function",
    // The key set, not the values: node reports libuv facts
    // (`nodeTiming`, `eventLoopUtilization`) that have no analogue in a
    // host with no event loop, and the set is the observable difference.
    toJSONKeys: Object.keys(globalThis.performance.toJSON()).sort(),
  };

  // -- mark / measure ---------------------------------------------------------

  const markName = "pi-probe-mark";
  globalThis.performance.mark(markName);
  globalThis.performance.mark("pi-probe-mark-2");
  const marks = globalThis.performance.getEntriesByName(markName, "mark");

  out.marks = {
    markReturnsUndefined: globalThis.performance.mark("pi-probe-3") === undefined,
    entryCountAfterOneMark: marks.length,
    entryKind: marks.length === 1 ? marks[0].entryType : null,
    entryName: marks.length === 1 ? marks[0].name : null,
    entryHasStartTime: marks.length === 1 ? typeof marks[0].startTime === "number" : null,
    // `mark()` with no name auto-names, per spec: "mark-<name>-<startTime>".
    autoNameShape: /^mark-/.test(
      (globalThis.performance.getEntriesByType("mark")[0] || {}).name || "",
    ),
    allEntriesAreMarks: globalThis.performance
      .getEntriesByType("mark")
      .every((e) => e.entryType === "mark"),
    getEntriesWithoutTypeIncludesMarks:
      globalThis.performance.getEntries().some((e) => e.entryType === "mark"),
    clearMarksReturnsUndefined:
      globalThis.performance.clearMarks("pi-probe-mark") === undefined,
    countAfterClearOne:
      globalThis.performance.getEntriesByName(markName, "mark").length,
    countAfterClearAll:
      (globalThis.performance.clearMarks(),
      globalThis.performance.getEntriesByType("mark").length),
  };

  // `measure(name, startMark, endMark)` resolves two marks into one entry.
  globalThis.performance.mark("pi-a");
  globalThis.performance.mark("pi-b");
  const measured = globalThis.performance.measure("pi-m", "pi-a", "pi-b");
  globalThis.performance.measure("pi-back", "pi-b", 0);

  out.measure = {
    returnsUndefined: measured === undefined,
    entryType: (() => {
      const found = globalThis.performance.getEntriesByName("pi-m", "measure");
      return found.length === 1 ? found[0].entryType : null;
    })(),
    entryName: (() => {
      const found = globalThis.performance.getEntriesByName("pi-m", "measure");
      return found.length === 1 ? found[0].name : null;
    })(),
    // A measure built from two marks has a non-negative duration; one built
    // from `now()` at both ends has ~0. Both are "a number", so the
    // discriminating observation is that it is finite and >= 0.
    durationIsNonNegativeFinite: (() => {
      const found = globalThis.performance.getEntriesByName("pi-m", "measure");
      return (
        found.length === 1 &&
        Number.isFinite(found[0].duration) &&
        found[0].duration >= 0
      );
    })(),
    // `mark()` with no name. node refuses it even though the spec has an
    // auto-named form, and the refusal is a plain `TypeError` — *not* a
    // `DOMException` wearing the name `"TypeError"`, which is the trap
    // this records: a host that decides "has a name, so DOMException"
    // gets `instanceof` wrong here while getting every other case right.
    markWithoutName: (() => {
      try {
        globalThis.performance.mark();
        return null;
      } catch (error) {
        return {
          isDOMException: error instanceof DOMException,
          code: error.code ?? null,
          name: error.name,
        };
      }
    })(),
    // node's own text for a missing mark, read rather than assumed. It
    // does not name `measure`, and it says "has not been set" rather than
    // "not found" — both differ from the phrasing the spec suggests.
    unknownMarkMessage: (() => {
      try {
        globalThis.performance.measure("pi-msg", "no-such-mark-msg");
        return null;
      } catch (error) {
        return error.message;
      }
    })(),
    // Which end node names when *both* marks are missing. node reports the
    // end one, so a host that checks the start first produces the other
    // message while still throwing the right error class.
    bothEndsMissingNames: (() => {
      try {
        globalThis.performance.measure("pi-both", "no-such-start", "no-such-end");
        return null;
      } catch (error) {
        return error.message;
      }
    })(),
    // A measure built from a mark and a timestamp before that mark is a
    // negative duration on node, not a refusal and not a clamped zero.
    negativeDurationIsAllowed: (() => {
      const found = globalThis.performance.getEntriesByName("pi-back", "measure");
      return found.length === 1 && found[0].duration < 0;
    })(),
    // An unknown start mark name is a `SyntaxError` in the spec.
    unknownStartMarkThrows: (() => {
      try {
        globalThis.performance.measure("pi-bad", "no-such-mark", "pi-b");
        return false;
      } catch (error) {
        return error instanceof DOMException ? error.name : `not-dom:${error.name}`;
      }
    })(),
    // The same refusal seen from the two other angles an extension reads
    // it from. Both are recorded because both went wrong at once while
    // this was being built: the throw has to be a real `DOMException` and
    // not merely something named `SyntaxError`, and its `code` has to be
    // the number 12 from node's legacy table rather than the host's
    // string error code. `typeof` is reported so a string `code` shows up
    // as itself instead of silently comparing equal to nothing.
    unknownStartMarkFacts: (() => {
      try {
        globalThis.performance.measure("pi-bad-2", "no-such-mark-2", "pi-b");
        return null;
      } catch (error) {
        return {
          isDOMException: error instanceof DOMException,
          codeIsNumber: typeof error.code === "number",
          code: error.code ?? null,
          name: error.name,
        };
      }
    })(),
    clearMeasuresReturnsUndefined:
      globalThis.performance.clearMeasures("pi-m") === undefined,
  };

  // -- timers -----------------------------------------------------------------

  out.timers = {
    setImmediateReturnsHandle: typeof globalThis.setImmediate(() => {}, 0),
    clearImmediateIsFunction: typeof globalThis.clearImmediate === "function",
    setImmediateArity: globalThis.setImmediate.length,
    clearImmediateArity: globalThis.clearImmediate.length,
    // `setImmediate` and `setTimeout(fn, 0)` are the same queue in node, and
    // the callback receives no arguments. Both are observable.
    immediateReceivesNoArgs: await new Promise((resolve) => {
      const handle = globalThis.setImmediate((...args) => {
        globalThis.clearImmediate(handle);
        resolve(args.length);
      });
    }),
    queueMicrotaskReturnsUndefined: globalThis.queueMicrotask(() => {}) === undefined,
    // A microtask queued from a microtask still runs before the next macrotask.
    microtaskOrdering: await new Promise((resolve) => {
      const order = [];
      globalThis.queueMicrotask(() => {
        order.push("micro-1");
        globalThis.queueMicrotask(() => order.push("micro-2"));
      });
      globalThis.setImmediate(() => {
        order.push("immediate");
        resolve(order);
      });
    }),
  };

  // -- the globals W2 does NOT cover ------------------------------------------
  //
  // Recorded as `false` on node too, so each entry here is a *tracked gap*:
  // the test asserts these are still absent, which turns "we know we do not
  // have this" into something that fails loudly when someone adds it, and
  // points at the plan row that then has to be ticked off. Without this the
  // gap lives only in a document, and a document does not fail a build.

  out.uncovered = {
    reportErrorUndefined: typeof globalThis.reportError === "undefined",
    gcUndefinedWithoutExposeGc: typeof globalThis.gc === "undefined",
    structuredCloneUndefined: typeof globalThis.structuredClone === "undefined",
    workerUndefined: typeof globalThis.Worker === "undefined",
    webSocketUndefined: typeof globalThis.WebSocket === "undefined",
    formDataUndefined: typeof globalThis.FormData === "undefined",
    eventSourceUndefined: typeof globalThis.EventSource === "undefined",
    // The one that is present on node and still missing here, so it is not
    // a gap to close but a fact about what node has that this host does not.
    // `locks` is node's Web Locks extension; there is no analogue here and
    // faking it as a frozen empty object would be worse than its absence.
    navigatorLocksUndefined: globalThis.navigator.locks === undefined,
    // `maxTouchPoints` / `clipboard` / `gpu` are real Web properties that
    // node does not implement either, so `undefined` is the compatible
    // answer and this host already gives it.
    navigatorMaxTouchPointsUndefined: globalThis.navigator.maxTouchPoints === undefined,
    navigatorClipboardUndefined: globalThis.navigator.clipboard === undefined,
    navigatorGpuUndefined: globalThis.navigator.gpu === undefined,
  };
  return out;
}

// `node tests/fixtures/web_platform_probe.mjs` prints the recording; the
// host run ignores this branch because `process` is absent there.
if (typeof process !== "undefined" && process.argv && process.argv[1] && process.argv[1].endsWith("web_platform_probe.mjs")) {
  probe().then((value) => process.stdout.write(JSON.stringify(value, null, 2) + "\n"));
}
