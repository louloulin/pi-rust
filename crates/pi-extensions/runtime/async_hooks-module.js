// ---------------------------------------------------------------------------
// `node:async_hooks` is here for `AsyncLocalStorage`, which is the only symbol
// real extensions import from it.
//
// Node's version is backed by V8's async-hooks callbacks, and those callbacks
// are the only thing that keeps a store bound to a promise continuation after
// the synchronous call which created it has returned. This sandbox has no
// equivalent hook, and the usual pure-JS stand-in — patching
// `Promise.prototype.then` — cannot substitute: `await` does not look `then` up
// on the prototype. The spec performs the continuation through the intrinsic
// `%Promise.prototype%`, so a patched `then` never observes an `await`.
//
// What survives is a stack discipline. `run(store, fn)` pushes, calls `fn`,
// pops. That is faithful for every read in the synchronous prefix of `fn` and of
// anything `fn` calls before it suspends, which is the shape real code relies
// on. `@quintinshaw/pi-dynamic-workflows` depends on precisely that and says so
// in its own source: it reads the fan-out cancellation batch "synchronously,
// while the ALS context of the caller is still active — i.e. before suspending
// on the limiter below." A read after an `await` sees `undefined`, so code
// written that way gets a *missing* store rather than a *wrong* one — a null
// check misses, instead of one sibling context reading another's store.
class AsyncLocalStorage {
  constructor() {
    this._stack = [];
  }

  getStore() {
    return this._stack.length === 0 ? undefined : this._stack[this._stack.length - 1];
  }

  run(store, callback, ...args) {
    this._stack.push(store);
    try {
      return callback(...args);
    } finally {
      this._stack.pop();
    }
  }

  // Node leaves the store set for the remainder of the current synchronous
  // execution. There is no "remainder" to speak of here beyond the stack
  // discipline `run` already implements, so this is the same operation with a
  // name that does not promise a scope this host cannot delimit.
  enterWith(store) {
    this._stack.push(store);
  }

  // Node disables *all* stores, exiting every enclosing `run` and restoring
  // `getStore()` to undefined. Popping to empty is exact here, and is the
  // honest reading: the stores this host models are only ever entered through
  // this class.
  disable() {
    this._stack.length = 0;
  }
}

/**
 * `AsyncResource` — the pairing of a callback with an async "owner".
 *
 * A resource here is a plain handle: `asyncId()` and `triggerAsyncId()`
 * answer stable numbers, `runInAsyncScope(fn, thisArg, ...args)` runs the
 * callback and returns its value, `bind()` closes over the resource, and
 * `emitDestroy()` has nothing to notify because this host has no hook
 * registry to notify — which is the *truthful* reading, not a stub: with no
 * `createHook`, no observer can tell a destroyed resource from a live one.
 *
 * The class is not decoration. An extension uses it to keep a callback
 * associated with the request that scheduled it, and the observable half of
 * that — the identity, the run-in-scope call, the bound function — is what
 * this provides.
 */
let __pi_async_resource_next_id = 1;

class AsyncResource {
  constructor(type, options) {
    if (arguments.length === 0) {
      const error = new TypeError(
        'The "type" argument must be specified',
      );
      error.code = "ERR_MISSING_ARGS";
      throw error;
    }
    this._type = String(type);
    this._asyncId = __pi_async_resource_next_id++;
    this._triggerAsyncId =
      options !== null && options !== undefined && typeof options.triggerAsyncId === "number"
        ? options.triggerAsyncId
        : 0;
  }

  type() {
    return this._type;
  }

  asyncId() {
    return this._asyncId;
  }

  triggerAsyncId() {
    return this._triggerAsyncId;
  }

  emitDestroy() {
    // Nothing is registered to hear it — see the class docs.
    return this;
  }

  runInAsyncScope(fn, thisArg, ...args) {
    if (typeof fn !== "function") {
      const error = new TypeError(
        'The "fn" argument must be of type function. Received ' + typeof fn,
      );
      error.code = "ERR_INVALID_ARG_TYPE";
      throw error;
    }
    return fn.apply(thisArg, args);
  }

  bind(fn, thisArg) {
    const resource = this;
    const bound = function (...args) {
      return resource.runInAsyncScope(fn, thisArg === undefined ? this : thisArg, ...args);
    };
    return bound;
  }

  static bind(fn, type, thisArg) {
    if (typeof fn !== "function") {
      const error = new TypeError(
        'The "fn" argument must be of type function. Received ' + typeof fn,
      );
      error.code = "ERR_INVALID_ARG_TYPE";
      throw error;
    }
    // The static form takes the type as a string instead of an instance,
    // which is why it cannot just be `resource.bind`.
    return new AsyncResource(type || fn.name || "bound-anonymous-fn").bind(fn, thisArg);
  }
}

// `createHook` and `executionAsyncId` stay **absent**, and the reason is the
// one this file always gave: a hook that silently never fires is worse than
// an absent one, because a tracing extension would report that it observed
// nothing rather than that it observed nothing because nothing observed.
// `AsyncResource` is different — its observable surface is the resource
// identity and the scoped call, and both are real here.
const __pi_async_hooks_module = {
  AsyncLocalStorage,
  AsyncResource,
};
__pi_async_hooks_module.default = __pi_async_hooks_module;
// ---------------------------------------------------------------------------

globalThis.__pi_virtual_modules["node:async_hooks"] = __pi_async_hooks_module;
globalThis.__pi_virtual_modules["async_hooks"] = __pi_async_hooks_module;
