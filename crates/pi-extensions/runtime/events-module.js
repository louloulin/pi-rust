// ---------------------------------------------------------------------------
// Shared `EventEmitter` — the `child.stdout` / `child.stderr` streams and
// `node:readline`'s `Interface` are both EventEmitters, so the
// implementation lives at module scope instead of inside one module
// factory. It sits ahead of every Rust-owned module because the
// `node:process` script builds an EventEmitter subclass and the
// `node:fs` fragment reads this object out of the registry.
//
// This is the class `node:events` exports, so the surface below is
// Node's rather than a convenient subset: an extension that extends
// `EventEmitter` and calls `prependListener` / `eventNames` /
// `setMaxListeners` must get the same object pi's own Node runtime would
// hand it, whether it got the class from `node:events` or inherited it
// through `child.stdout`.
// ---------------------------------------------------------------------------

let __pi_event_emitter_default_max_listeners = 10;

// Which events have already produced a `MaxListenersExceededWarning`,
// keyed by emitter and **off** the instance.
//
// It used to be a fourth own property, `this._warned`, and that was wrong in
// a way an extension could see: `Object.getOwnPropertyNames(emitter)` on
// node v24.16.0 is exactly `["_events", "_eventsCount", "_maxListeners"]`,
// and every one of those three is a name extensions in the wild read
// (`emitter._events` is the most-poked EventEmitter internal there is).
// A host that spelled the first one `_listeners` and spent the fourth slot
// on a private bookkeeping table was answering `undefined` to
// `emitter._events` — a real compatibility bug, not a cosmetic one — and
// `Object.keys(emitter)` in node's order rather than a private order.
//
// A `WeakMap` rather than a symbol-keyed property because node's own
// `getOwnPropertySymbols` is non-empty too, and matching the string names
// is worth more than matching a count of private ones.
const __pi_max_listeners_warned = new WeakMap();

/** Node's `_eventsCount`: the number of listeners across every event.
 *
 *  Maintained rather than computed on read, because a getter would put a
 *  fourth name on the prototype and node's `EventEmitter.prototype` has no
 *  such accessor. A module function rather than a method for the same
 *  reason: every path that adds or drops a listener goes through here, so
 *  the count cannot drift from `_events`, and nothing new appears in
 *  `Object.getOwnPropertyNames(EventEmitter.prototype)`. */
function __pi_events_count(emitter, delta) {
  emitter._eventsCount += delta;
  return emitter._eventsCount;
}

// Named `EventEmitter`, not `Emitter`, because the name is readable.
// Measured on node v24.16.0, the last link of `net.Socket`'s prototype
// chain is a constructor called `EventEmitter` — so `constructor.name` and
// anything built on it see this string, and a class called `Emitter` would
// be a different answer to the same question. The scope name is internal;
// this one is the class `node:events` exports.
class EventEmitter {
  constructor() {
    // The order is node's, and it is load-bearing three times over because
    // `Object.keys`, `JSON.stringify` and `util.inspect` all preserve
    // insertion order: `_events`, `_eventsCount`, `_maxListeners`.
    this._events = Object.create(null);
    this._eventsCount = 0;
    this._maxListeners = __pi_event_emitter_default_max_listeners;
  }


  on(type, listener) {
    if (typeof listener !== "function") {
      throw new TypeError('The "listener" argument must be of type function');
    }
    const key = String(type);
    // Node fires `newListener` *before* the listener is attached, so a
    // handler that inspects `listenerCount(type)` still sees the old
    // count.
    this.emit("newListener", key, listener);
    (this._events[key] || (this._events[key] = [])).push(listener);
    __pi_events_count(this, 1);
    this.__checkMaxListeners(key);
    return this;
  }

  prependListener(type, listener) {
    if (typeof listener !== "function") {
      throw new TypeError('The "listener" argument must be of type function');
    }
    const key = String(type);
    this.emit("newListener", key, listener);
    const list = this._events[key] || (this._events[key] = []);
    list.unshift(listener);
    __pi_events_count(this, 1);
    this.__checkMaxListeners(key);
    return this;
  }

  once(type, listener) {
    return this.__once(type, listener, false);
  }

  prependOnceListener(type, listener) {
    return this.__once(type, listener, true);
  }

  __once(type, listener, prepend) {
    if (typeof listener !== "function") {
      throw new TypeError('The "listener" argument must be of type function');
    }
    const key = String(type);
    const self = this;
    // Node detaches before invoking, so a listener that re-emits its own
    // event does not recurse.
    function wrapper(...args) {
      self.off(key, wrapper);
      listener.apply(self, args);
    }
    wrapper.listener = listener;
    this.emit("newListener", key, wrapper);
    const list = this._events[key] || (this._events[key] = []);
    if (prepend) list.unshift(wrapper);
    else list.push(wrapper);
    __pi_events_count(this, 1);
    this.__checkMaxListeners(key);
    return this;
  }

  off(type, listener) {
    if (typeof listener !== "function") {
      throw new TypeError(
        'The "listener" argument must be of type function. Received ' + String(listener),
      );
    }
    const key = String(type);
    const list = this._events[key];
    if (!list) return this;
    const kept = [];
    const removed = [];
    for (const item of list) {
      if (item === listener || item.listener === listener) removed.push(item);
      else kept.push(item);
    }
    if (removed.length === 0) return this;
    if (kept.length === 0) delete this._events[key];
    else this._events[key] = kept;
    __pi_events_count(this, -removed.length);
    const warned = __pi_max_listeners_warned.get(this);
    if (warned !== undefined && kept.length === 0) delete warned[key];
    // Node fires `removeListener` once per removed listener, with the
    // original function rather than the `once` wrapper.
    for (const item of removed) {
      this.emit("removeListener", key, item.listener === undefined ? item : item.listener);
    }
    return this;
  }

  addListener(type, listener) {
    return this.on(type, listener);
  }

  removeListener(type, listener) {
    return this.off(type, listener);
  }

  removeAllListeners(type) {
    if (type === undefined) {
      const previous = this._events;
      // The `removeListener` observers are detached by the assignment
      // below, so Node reports through the list it captured first.
      const observers = previous.removeListener ? previous.removeListener.slice() : [];
      this._events = Object.create(null);
      __pi_events_count(this, -this._eventsCount);
      for (const key of Object.keys(previous)) {
        if (key === "removeListener" || key === "newListener") continue;
        for (const item of previous[key]) {
          const original = item.listener === undefined ? item : item.listener;
          for (const observer of observers) observer.call(this, key, original);
        }
      }
      return this;
    }
    const key = String(type);
    const list = this._events[key];
    if (list) {
      delete this._events[key];
      __pi_events_count(this, -list.length);
      for (const item of list) {
        this.emit("removeListener", key, item.listener === undefined ? item : item.listener);
      }
    }
    const warned = __pi_max_listeners_warned.get(this);
    if (warned !== undefined) delete warned[key];
    return this;
  }

  listeners(type) {
    // Node unwraps `once` wrappers here, so `listeners()[0] === fn`.
    return (this._events[String(type)] || []).map((item) =>
      item.listener === undefined ? item : item.listener,
    );
  }

  rawListeners(type) {
    return (this._events[String(type)] || []).slice();
  }

  listenerCount(type, listener) {
    const list = this._events[String(type)] || [];
    if (listener === undefined) return list.length;
    return list.filter(
      (item) => item === listener || item.listener === listener,
    ).length;
  }

  eventNames() {
    return Object.keys(this._events);
  }

  getMaxListeners() {
    return this._maxListeners;
  }

  setMaxListeners(count) {
    // Node validates by type and range, not integrality: `1.5` is
    // accepted and returned verbatim by `getMaxListeners`.
    if (typeof count !== "number") {
      throw new TypeError(
        'The "n" argument must be of type number. Received ' +
          (count === null ? "null" : typeof count),
      );
    }
    if (Number.isNaN(count) || count < 0 || count === Infinity) {
      const error = new RangeError(
        'The value of "n" is out of range. It must be a finite number greater than or equal to 0. Received ' +
          String(count),
      );
      error.code = "ERR_OUT_OF_RANGE";
      throw error;
    }
    this._maxListeners = count;
    return this;
  }

  emit(type, ...args) {
    const key = String(type);
    const list = this._events[key];
    if (!list || list.length === 0) {
      // Node's EventEmitter rethrows an unhandled `error` event, and a
      // non-Error payload is rendered with `util.inspect` rather than
      // stringified — which is why a string keeps its quotes.
      if (key === "error") {
        const error = args[0];
        if (error instanceof Error) throw error;
        // `node:util` is installed by the host after the prelude. The
        // `typeof` guard keeps an unhandled-error path from throwing a
        // ReferenceError instead of the caller's error.
        const rendered =
          typeof globalThis.__pi_virtual_modules["node:util"] === "object" &&
          typeof globalThis.__pi_virtual_modules["node:util"].inspect === "function"
            ? globalThis.__pi_virtual_modules["node:util"].inspect(error)
            : `'${String(error)}'`;
        throw new Error(`Unhandled error. (${rendered})`);
      }
      return false;
    }
    // `errorMonitor` is Node's opt-in observer that sees `error` without
    // consuming it — without this, a listener on `errorMonitor` would
    // suppress the throw the next line performs.
    if (key === "error") {
      const monitors = this._events.errorMonitor;
      if (monitors && monitors.length > 0) {
        for (const monitor of monitors.slice()) monitor.apply(this, args);
      }
    }
    for (const listener of list.slice()) listener.apply(this, args);
    return true;
  }

  /**
   * Node's leak warning: once per event type, and re-armed once the
   * listener count drops back to zero. Reporting it on every add would
   * turn one leak into a flood of log lines.
   */
  __checkMaxListeners(key) {
    const max = this._maxListeners;
    if (max === 0 || max === undefined) return;
    const count = this._events[key].length;
    let warned = __pi_max_listeners_warned.get(this);
    if (warned === undefined) {
      warned = Object.create(null);
      __pi_max_listeners_warned.set(this, warned);
    }
    if (count <= max || warned[key]) return;
    warned[key] = true;
    const message =
      "MaxListenersExceededWarning: Possible EventEmitter memory leak detected. " +
      count +
      " " +
      String(key) +
      " listeners added to an emitter. Use emitter.setMaxListeners() to increase the limit.";
    if (typeof globalThis.host_log === "function") globalThis.host_log("warn", message);
  }
}

// `node:events` — the module wrapper around the class above. Every export
// here is one pi's own Node runtime provides; an extension that imports
// it must not have to reach for a shim-specific spelling instead.
const __pi_events_module = (() => {
  const captureRejections = Symbol.for("nodejs.rejection");

  function checkEmitter(emitter) {
    if (!emitter || typeof emitter.on !== "function" || typeof emitter.emit !== "function") {
      throw new TypeError(
        "ERR_INVALID_ARG_TYPE: The \"emitter\" argument must be an instance of EventEmitter. Received " +
          (emitter === null ? "null" : typeof emitter),
      );
    }
  }

  function checkName(name) {
    if (typeof name !== "string" && typeof name !== "symbol") {
      throw new TypeError(
        "ERR_INVALID_ARG_TYPE: The \"eventName\" argument must be of type string or symbol. Received " +
          typeof name,
      );
    }
    return name;
  }

  /**
   * `events.once(emitter, name)` — resolves with the first emission's
   * arguments, and rejects if `error` fires first. The `error` listener is
   * removed on settle either way, so a long-lived emitter does not
   * accumulate one probe per call.
   */
  function once(emitter, name, options) {
    const signal = options && options.signal;
    // Node validates inside the Promise executor, so a bad emitter is a
    // rejection rather than a synchronous throw. Callers that only wrote
    // `.catch()` depend on that.
    return new Promise((resolve, reject) => {
      checkEmitter(emitter);
      const key = checkName(name);
      if (signal && signal.aborted) return reject(abortError(signal));
      const onError = (error) => {
        cleanup();
        reject(error);
      };
      const onValue = (...args) => {
        cleanup();
        resolve(args);
      };
      const onAbort = () => {
        cleanup();
        reject(abortError(signal));
      };
      function cleanup() {
        if (key !== "error") emitter.off("error", onError);
        emitter.off(key, onValue);
        if (signal) signal.removeEventListener("abort", onAbort);
      }
      // Asking for `error` itself is a normal await, not a failure: the
      // generic error probe would otherwise reject the very emission
      // this call exists to observe.
      if (key !== "error") emitter.once("error", onError);
      emitter.once(key, onValue);
      if (signal) signal.addEventListener("abort", onAbort, { once: true });
    });
  }

  function abortError(signal) {
    const reason = signal && signal.reason;
    return reason === undefined ? new Error("The operation was aborted") : reason;
  }

  /**
   * `events.on(emitter, name)` — Node's async iterator over every
   * emission. Throwing out of it on `error` is the documented contract;
   * that is also what makes it a leak detector for a stream that dies.
   */
  function on(emitter, name, options) {
    checkEmitter(emitter);
    const key = checkName(name);
    const signal = options && options.signal;
    const queue = [];
    const waiters = [];
    let done = false;
    let failure = null;

    function settleError(error) {
      if (done) return;
      done = true;
      failure = error;
      cleanup();
      const waiter = waiters.shift();
      if (waiter) waiter.reject(error);
    }

    const onValue = (...args) => {
      if (done) return;
      const waiter = waiters.shift();
      if (waiter) waiter.resolve({ value: args, done: false });
      else queue.push(args);
    };

    function cleanup() {
      emitter.off(key, onValue);
      if (key !== "error") emitter.off("error", settleError);
      if (signal) signal.removeEventListener("abort", settleError);
    }

    if (key === "error") {
      // Node documents the exception: iterating an `error` event is what
      // makes the emitter throw at you instead of at the caller.
      emitter.on("error", onValue);
    } else {
      emitter.on(key, onValue);
      emitter.on("error", settleError);
    }
    if (signal) {
      if (signal.aborted) settleError(abortError(signal));
      else signal.addEventListener("abort", () => settleError(abortError(signal)), { once: true });
    }

    const iterator = {
      next() {
        if (queue.length > 0) return Promise.resolve({ value: queue.shift(), done: false });
        if (failure) return Promise.reject(failure);
        if (done) return Promise.resolve({ value: undefined, done: true });
        return new Promise((resolve, reject) => {
          waiters.push({ resolve, reject });
        });
      },
      return() {
        done = true;
        cleanup();
        return Promise.resolve({ value: undefined, done: true });
      },
      throw(error) {
        done = true;
        cleanup();
        return Promise.reject(error);
      },
      [Symbol.asyncIterator]() {
        return this;
      },
    };
    return iterator;
  }

  function getEventListeners(emitter, type) {
    checkEmitter(emitter);
    return typeof emitter.listeners === "function" ? emitter.listeners(type) : [];
  }

  /**
   * `events.addAbortListener(signal, listener)` — Node returns a
   * disposable so the listener is not left attached after the work that
   * needed it has finished. Callers here overwhelmingly use the
   * `using` form, so returning an object without `[Symbol.dispose]`
   * would be a silent behaviour change rather than a missing method.
   */
  function addAbortListener(signal, listener) {
    if (!signal || typeof signal.addEventListener !== "function") {
      throw new TypeError(
        'ERR_INVALID_ARG_TYPE: The "signal" argument must be an instance of AbortSignal.',
      );
    }
    const onAbort = () => {
      try {
        listener();
      } catch {
        // Node swallows it here too: an abort listener must not become
        // the thing that breaks teardown.
      }
    };
    if (signal.aborted) queueMicrotask(onAbort);
    else signal.addEventListener("abort", onAbort, { once: true });
    return {
      [Symbol.dispose]() {
        signal.removeEventListener("abort", onAbort);
      },
    };
  }

  const mod = {
    EventEmitter: EventEmitter,
    once,
    on,
    getEventListeners,
    addAbortListener,
    getMaxListeners,
    setMaxListeners,
  };
  // The module-level three. Node's `events.setMaxListeners(n, ...emitters)`
  // is the bulk form of `emitter.setMaxListeners(n)`, and with no emitters it
  // sets the *default* instead — which is what `defaultMaxListeners` reads
  // back.
  Object.defineProperty(mod, "defaultMaxListeners", {
    enumerable: true,
    configurable: true,
    get() {
      return __pi_event_emitter_default_max_listeners;
    },
    set(value) {
      setMaxListeners(value);
    },
  });
  /** `events.getMaxListeners(emitter)` — the emitter's own, or the default. */
  function getMaxListeners(emitter) {
    if (emitter && typeof emitter.getMaxListeners === "function") {
      return emitter.getMaxListeners();
    }
    if (emitter && typeof emitter._maxListeners === "number") {
      return emitter._maxListeners;
    }
    return __pi_event_emitter_default_max_listeners;
  }

  /**
   * `events.setMaxListeners(n, ...emitters)`.
   *
   * The range check is the same one the method makes, and it runs first so
   * a bad `n` reports itself rather than the argument type of the emitters
   * beside it — which is the order node reports them in.
   */
  function setMaxListeners(count, ...emitters) {
    if (typeof count !== "number") {
      throw new TypeError(
        'The "n" argument must be of type number. Received ' +
          (count === null ? "null" : typeof count),
      );
    }
    if (Number.isNaN(count) || count < 0 || count === Infinity) {
      const error = new RangeError(
        'The value of "n" is out of range. It must be a finite number greater than or equal to 0. Received ' +
          String(count),
      );
      error.code = "ERR_OUT_OF_RANGE";
      throw error;
    }
    if (emitters.length === 0) {
      __pi_event_emitter_default_max_listeners = count;
      return;
    }
    for (const emitter of emitters) {
      if (emitter === null || emitter === undefined || typeof emitter.setMaxListeners !== "function") {
        throw new TypeError(
          'The "eventTargets" argument must be an instance of EventEmitter or EventTarget. Received ' +
            (emitter === null ? "null" : typeof emitter),
        );
      }
      emitter.setMaxListeners(count);
    }
  }

  // Node exposes the promise helpers as statics on the class too, and
  // `events.EventEmitter === events.default.EventEmitter`.
  EventEmitter.EventEmitter = EventEmitter;
  EventEmitter.once = once;
  EventEmitter.on = on;
  // `defaultMaxListeners` is a live link, not a snapshot: assigning it has
  // to change what the *next* emitter picks up, which is why both this
  // static and the module's own property are accessors over one variable.
  Object.defineProperty(EventEmitter, "defaultMaxListeners", {
    enumerable: true,
    configurable: true,
    get() {
      return __pi_event_emitter_default_max_listeners;
    },
    set(value) {
      setMaxListeners(value);
    },
  });
  EventEmitter.captureRejections = false;
  EventEmitter.captureRejectionSymbols = new Set([captureRejections]);
  mod.default = mod;
  // Deliberately not frozen — see the note above `globalThis.__pi_virtual_modules`.
  return mod;
})();

globalThis.__pi_virtual_modules["node:events"] = __pi_events_module;
globalThis.__pi_virtual_modules["events"] = __pi_events_module;
