// ---------------------------------------------------------------------------
// `performance` and `navigator`
//
// The behaviour is Rust — the clock, the User Timing buffer, mark/measure
// resolution and the navigator facts all live in `src/web_platform.rs` and
// arrive through `host_node_call`. What is here is only the part that has
// to be a live JS value: the classes, their prototypes, and the
// memoising accessors that `performance` and `navigator` are defined with.
//
// The division is the same one the Web event globals use, and the reason is
// the same: an entry's identity is observable. `performance.mark("x")`
// returns an object, and reading that same entry twice out of
// `getEntries()` has to give back the *same* object. Rust can own the
// ordering rules and the numbers; only JS can hand back object identity.
//
// Two details are node's implementation rather than the WHATWG text, both
// measured on v24.16.0 by `tests/fixtures/web_platform_probe.mjs`:
//
//   * `mark()` with no name throws `ERR_MISSING_ARGS` instead of
//     auto-naming, even though the spec defines an auto-named form.
//   * `measure(name, unknownMark, ...)` throws a `DOMException` whose `name`
//     is `"SyntaxError"` and whose `code` is 12, and `mark()` with no name
//     throws a plain `TypeError` — so "the op named a constructor" and
//     "the op raises a DOMException" are two different questions, and only
//     a numeric `domCode` in the envelope answers the second one.
//
// and one is the opposite of what the spec implies:
//
//   * `timeOrigin` is wall-clock milliseconds while `now()` counts from it,
//     so the two are three orders of magnitude apart. Deriving one from
//     the other looks right and is wrong.
// ---------------------------------------------------------------------------

(function installPerformanceAndNavigator() {
  if (typeof globalThis.host_node_call !== "function") return;
  if (typeof globalThis.__pi_performance_now !== "function") return;

  // -------------------------------------------------------------------------
  // `performance`
  //
  // QuickJS-ng already installs a `performance` object — `now()` and
  // `timeOrigin`, nothing else — so this *extends* the engine's object
  // rather than replacing it, for the same reason the Web event globals
  // check `typeof globalThis.Event === "undefined"` first. The engine's
  // `now()` is already monotonic and sub-millisecond against the context's
  // own origin, which is the part that matters, so there is no reason to
  // throw it away and rebuild it.
  //
  // Two things *are* replaced, each for a measured reason:
  //
  //   * `now()` is routed through the host, so its origin is the host's
  //     runtime rather than this context's. That is what makes
  //     `performance.now()` and `process.uptime()` agree about when the
  //     extension started — and `Event.prototype.timeStamp` reads
  //     `performance.now()`, so it moves with it.
  //   * `timeOrigin` is replaced with a wall-clock value. The engine's is
  //     a reading of the same monotonic clock as `now()`, so it is small;
  //     node's `timeOrigin` is `Date.now()`-based and large, three orders
  //     of magnitude away. An extension that computes
  //     `new Date(performance.timeOrigin + performance.now())` gets a
  //     correct wall-clock instant under node and a 1970 instant here, so
  //     the host's wall clock is the compatible answer even though it
  //     looks like the engine's is the more "consistent" one.
  // -------------------------------------------------------------------------

  /**
   * `PerformanceEntry.prototype` — the four observable fields, plus the
   * brand check.
   *
   * The four are accessors over a private slot rather than own data
   * properties, which is what makes an entry survive as an opaque object:
   * `JSON.stringify(entry)` is `{}` on node, and `Object.assign({}, entry)`
   * copies nothing, because the values are not own properties.
   */
  class PerformanceEntry {
    constructor() {
      throw new TypeError("Illegal constructor");
    }
  }

  const ENTRY_DETAIL = Symbol("entryDetail");
  const ENTRY_BRAND = Symbol("entryBrand");

  function defineEntryFields(proto, kind) {
    for (const field of ["entryType", "name", "startTime", "duration"]) {
      Object.defineProperty(proto, field, {
        configurable: true,
        enumerable: true,
        get() {
          if (this[ENTRY_BRAND] !== proto) {
            throw new TypeError(`Value of "this" is not a ${kind} object`);
          }
          return this[ENTRY_DETAIL][field];
        },
      });
    }
  }

  defineEntryFields(PerformanceEntry.prototype, "PerformanceEntry");
  Object.defineProperty(PerformanceEntry.prototype, Symbol.toStringTag, {
    configurable: true,
    value: "PerformanceEntry",
  });

  /** A `performance.mark(name)` result. */
  class PerformanceMark extends PerformanceEntry {
    constructor() {
      super();
      throw new TypeError("Illegal constructor");
    }
  }
  defineEntryFields(PerformanceMark.prototype, "PerformanceMark");
  Object.defineProperty(PerformanceMark.prototype, Symbol.toStringTag, {
    configurable: true,
    value: "PerformanceMark",
  });

  /** A `performance.measure(name, …)` result. */
  class PerformanceMeasure extends PerformanceEntry {
    constructor() {
      super();
      throw new TypeError("Illegal constructor");
    }
  }
  defineEntryFields(PerformanceMeasure.prototype, "PerformanceMeasure");
  Object.defineProperty(PerformanceMeasure.prototype, Symbol.toStringTag, {
    configurable: true,
    value: "PerformanceMeasure",
  });

  const ENTRY_CLASSES = {
    mark: PerformanceMark,
    measure: PerformanceMeasure,
  };

  /** Rebuild the host's four fields as the right class instance. */
  function reviveEntry(detail) {
    const Ctor = ENTRY_CLASSES[detail.entryType] || PerformanceEntry;
    const entry = Object.create(Ctor.prototype);
    entry[ENTRY_BRAND] = Ctor.prototype;
    entry[ENTRY_DETAIL] = detail;
    return entry;
  }

  function reviveEntries(list) {
    return Array.isArray(list) ? list.map(reviveEntry) : [];
  }

  /**
   * Split one `measure` bound into the shape the host reads.
   *
   * A string names a mark; a number is already a timestamp. Sending them
   * under different keys means the host never has to ask "is this a mark
   * name that happens to look like a number", which is the ambiguity that
   * would otherwise decide whether an unknown mark is a `SyntaxError` or a
   * silent zero.
   *
   * `which` is `"start"` or `"end"` and the key it produces is prefixed
   * with it, so both bounds can be sent in one object. A single shared
   * `{ startMark }` shape would work for the one-bound call and silently
   * overwrite itself for the two-bound one — the end mark would land on
   * the start key, and `measure("m", "missing", "present")` would resolve
   * against the mark that exists and answer with a measure instead of the
   * `SyntaxError` node throws.
   */
  function measureBound(which, value) {
    if (typeof value === "string") return { [which + "Mark"]: value };
    if (typeof value === "number") return { [which + "Time"]: value };
    return {};
  }

  /** `performance` itself: the methods, installed on one prototype. */
  const performanceMethods = {
    now() {
      return globalThis.__pi_performance_now();
    },
    mark(name) {
      return reviveEntry(
        __pi_perf_call("performance.mark", name === undefined ? {} : { name }),
      );
    },
    measure(name, startMark, endMark) {
      const args = Object.assign(
        measureBound("start", startMark),
        measureBound("end", endMark),
      );
      if (name !== undefined) args.name = name;
      return reviveEntry(__pi_perf_call("performance.measure", args));
    },
    getEntries() {
      return reviveEntries(__pi_perf_call("performance.getEntries", {}));
    },
    getEntriesByName(name, entryType) {
      const args = entryType === undefined ? { name } : { name, entryType };
      return reviveEntries(__pi_perf_call("performance.getEntriesByName", args));
    },
    getEntriesByType(entryType) {
      return reviveEntries(
        __pi_perf_call("performance.getEntriesByType", { entryType }),
      );
    },
    clearMarks(name) {
      __pi_perf_call("performance.clearMarks", name === undefined ? {} : { name });
    },
    clearMeasures(name) {
      __pi_perf_call(
        "performance.clearMeasures",
        name === undefined ? {} : { name },
      );
    },
    toJSON() {
      // node also reports `eventLoopUtilization` and `nodeTiming`, both of
      // which are libuv facts about an event loop. This host has neither,
      // and inventing zeros would be worse than omitting them: an
      // extension would read `nodeTiming.duration === 0` as a real
      // measurement of a real loop. `tests/web_platform.rs` records the
      // key set as an accepted divergence rather than leaving it to
      // chance.
      return { timeOrigin: globalThis.__pi_performance_time_origin };
    },
  };

  /**
   * `__pi_perf_call` — the mark / measure surface over `host_node_call`.
   *
   * It reuses the same envelope every other op answers with rather than a
   * second bridge, so these calls are capability-checked, risk-scored and
   * audited by the code that gates `fs.readFile`. `performance.now()` is
   * the deliberate exception and goes through a direct import, because it
   * is the most-called host function in the system and a JSON round trip on
   * it would cost three allocations to return one `f64`.
   */
  function __pi_perf_call(op, args) {
    return __pi_node_call(op, args);
  }

  const Performance = function Performance() {
    throw new TypeError("Illegal constructor");
  };
  Object.assign(Performance.prototype, performanceMethods);
  Object.defineProperty(Performance.prototype, Symbol.toStringTag, {
    configurable: true,
    value: "Performance",
  });
  // `timeOrigin` is the host's wall clock, as a getter so the two readings
  // cannot drift apart if the host is asked again.
  Object.defineProperty(Performance.prototype, "timeOrigin", {
    configurable: true,
    enumerable: true,
    get: () => globalThis.__pi_performance_time_origin,
  });

  // The engine's own `performance` object is *replaced* rather than
  // extended, and the reason is the `timeOrigin` measurement above: the
  // engine defines that property non-configurable and non-writable, so
  // there is no way to correct it in place. The global binding itself is
  // configurable, so a fresh object takes its place.
  //
  // Nothing is lost by replacing it. The engine's object held exactly two
  // things — `now()`, which `performanceMethods` re-implements against the
  // host clock so its origin matches `process.uptime()`, and the
  // `timeOrigin` this fixes. The fresh object adopts `Performance.prototype`
  // so `performance instanceof Performance` and
  // `Object.prototype.toString.call(performance)` answer the way they do on
  // node.
  const performanceInstance = Object.create(Performance.prototype);

  // -------------------------------------------------------------------------
  // `navigator`
  //
  // Five ungated client-identity fields plus one gated machine fact, and
  // `Navigator.prototype` carries exactly those six — node v24.16.0's own
  // keys are `constructor` plus `hardwareConcurrency`, `language`,
  // `languages`, `locks`, `platform` and `userAgent`. `locks` is node's
  // Web Locks extension with no analogue here, and it is deliberately
  // absent rather than faked as a frozen empty object.
  //
  // `navigator` has no `Symbol.toStringTag` on node: it tags as
  // `[object Object]`, which `fixtures/web_platform_probe.mjs` records.
  // -------------------------------------------------------------------------
  const Navigator = function Navigator() {
    throw new TypeError("Illegal constructor");
  };

  // Published as a JSON *string* at register time, not a function: the
  // table is a compile-time constant, so it is parsed once here rather
  // than re-serialised on every read.
  const facts = JSON.parse(globalThis.__pi_navigator_facts);
  for (const key of Object.keys(facts)) {
    Object.defineProperty(Navigator.prototype, key, {
      configurable: true,
      enumerable: true,
      value: key === "languages" ? Object.freeze(facts[key]) : facts[key],
    });
  }

  // `hardwareConcurrency` is defined on the prototype like every other
  // navigator field, but its *value* comes from a gated host call: the
  // getter is what makes `navigator.hardwareConcurrency` an ordinary
  // property read to an extension, and the gate is what keeps a manifest
  // that never declared `env` from reading the machine's core count. 37 of
  // the 48 `navigator` property reads in the installed corpus are
  // `userAgent` and exactly 1 is `hardwareConcurrency`, so failing the 37
  // to withhold the 1 would be the wrong trade.
  Object.defineProperty(Navigator.prototype, "hardwareConcurrency", {
    configurable: true,
    enumerable: true,
    get() {
      return __pi_node_call("navigator.hardwareConcurrency", {});
    },
  });

  const navigatorInstance = Object.create(Navigator.prototype);

  function publish(name, value) {
    if (typeof globalThis[name] !== "undefined") return;
    Object.defineProperty(globalThis, name, {
      configurable: true,
      enumerable: true,
      get: () => value,
      // node's `navigator` setter is a no-op outside strict mode and
      // throws inside it. Silently ignoring is the observable half, and it
      // is the half an extension that assigns `globalThis.navigator = x`
      // actually hits.
      set() {},
    });
  }

  publish("Performance", Performance);
  publish("PerformanceEntry", PerformanceEntry);
  publish("PerformanceMark", PerformanceMark);
  publish("PerformanceMeasure", PerformanceMeasure);
  publish("Navigator", Navigator);
  publish("navigator", navigatorInstance);
  // Not through `publish`: the engine's own `performance` binding is the one
  // thing here that has to be taken over, and `publish` skips a name that
  // already exists.
  /**
   * `PerformanceObserver` — the global Node installs alongside `performance`.
   *
   * The same class `node:perf_hooks` publishes, and inert for the same
   * reason: this host keeps no performance-entry buffer, so `observe`
   * collects nothing and `disconnect` has nothing to release. It is here
   * because a bundle feature-detects the *global* before it decides whether
   * to instrument at all, and an absent global reads as "this runtime cannot
   * do it" — which is the wrong conclusion, and the one that made a caller
   * skip its own timing.
   */
  class PerformanceObserver {
    constructor(callback) {
      if (typeof callback !== "function") {
        throw new TypeError(
          'The "callback" argument must be of type function. Received ' +
            (callback === null ? "null" : typeof callback),
        );
      }
      this._callback = callback;
    }

    observe() {
      // The entry buffer this would read is not kept — see the class docs.
    }

    disconnect() {}

    takeRecords() {
      return [];
    }
  }
  Object.defineProperty(PerformanceObserver.prototype, Symbol.toStringTag, {
    value: "PerformanceObserver",
    configurable: true,
  });
  publish("PerformanceObserver", PerformanceObserver);
  publish("PerformanceObserverEntryList", class PerformanceObserverEntryList {});

  Object.defineProperty(globalThis, "performance", {
    configurable: true,
    enumerable: true,
    get: () => performanceInstance,
    set() {},
  });
})();
