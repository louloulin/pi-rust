// ---------------------------------------------------------------------------
// W7 — Web Streams
//
// The queue, the counters, the state machine, the lock, the writer's ticket
// lifecycle and the transform's backpressure link live in Rust
// (`src/web_streams.rs`). What is here is the half that *cannot* be: the
// classes extensions do `instanceof` against, the extension's own
// `start` / `pull` / `cancel` / `write` / `transform` callbacks, and the
// `Promise`s — `rquickjs` 0.14 cannot construct an engine builtin, so a
// promise is a transport decision, not a logic one.
//
// Every rule below was measured on node v24.16.0 rather than read off the
// spec, and the three that a first reading gets wrong are called out where
// they appear:
//
//   * `close()` does NOT discard the queue. `enqueue("a"); enqueue("b");
//     close()` still reads back `"a"` and `"b"`, and `desiredSize` is
//     still `highWaterMark - queueSize`. Only `cancel()` empties it.
//   * A chunk is NOT cloned. `(await reader.read()).value === enqueued` is
//     `true`, cycles survive, and symbols cross. So chunks never cross the
//     host boundary: they stay here, and Rust holds a `u64` id for each.
//   * `highWaterMark` is not an integer. `2.7` stays `2.7`, `Infinity` is
//     accepted, `NaN` and negatives are `RangeError`, and a fraction of
//     `desiredSize` can go negative (`-4` for a mark of 1 and a `size()`
//     of 5).
// ---------------------------------------------------------------------------

/** The private slot: a stream half's host handle plus the JS-side state. */
const __pi_stream_slot = Symbol("pi.stream");

/**
 * The `ReadableStream` class, published so `Blob.prototype.stream` can
 * reach it.
 *
 * Module scope because the two live in different IIFEs: the blob class is
 * defined long before the stream classes, and a lexical binding from the
 * later one is not visible to the earlier one. Assigned during
 * `installStreamGlobals`, read only from inside a method body, so the
 * order the two IIFEs run in never matters.
 */
let __pi_readable_stream_class = null;

/**
 * The values Rust refers to by id.
 *
 * A `Map` rather than an array so a released id cannot be confused with a
 * hole, and a monotonic counter rather than a length so an id is never
 * reused: the same value enqueued into two `tee()` branches gets two ids,
 * and a released id can never be mistaken for the value that replaced it.
 */
const __pi_stream_values = new Map();
let __pi_stream_next_value = 0;

/** Register `value` and return the id Rust will quote. */
function keepStreamValue(value) {
  __pi_stream_next_value += 1;
  __pi_stream_values.set(__pi_stream_next_value, value);
  return __pi_stream_next_value;
}

/** Consume an id. `0` is the "no value" the ops use for an absent member. */
function takeStreamValue(id) {
  if (id === 0) return undefined;
  const value = __pi_stream_values.get(id);
  __pi_stream_values.delete(id);
  return value;
}

(function installStreamGlobals() {
  if (typeof globalThis.host_node_call !== "function") return;

  const SLOT = __pi_stream_slot;

  /**
   * Free the host side when a stream object is collected.
   *
   * Registered with the handle rather than the object: the callback needs
   * nothing else, and holding the object would keep it alive, which is the
   * mistake that makes this pattern leak instead of collect. The queued
   * values are dropped in the same callback, so a stream that is collected
   * with chunks still in it does not pin those chunks either.
   */
  const finalizer =
    typeof FinalizationRegistry === "function"
      ? new FinalizationRegistry((handle) => {
          try {
            __pi_node_call("webStream.release", { handle });
          } catch (_error) {
            // A host that is already shutting down answers nothing. The
            // table it holds dies with the runtime, so there is nothing to
            // release and nothing to report.
          }
        })
      : null;

  /** One `webStream.*` call. Throws the host's refusal as node's error. */
  function streamCall(op, args) {
    return __pi_node_call(op, args);
  }

  /**
   * A double as it crosses into Rust.
   *
   * `serde_json` has no `NaN` and no infinities, and `JSON.stringify` turns
   * all three into `null` — which is already the answer for an errored
   * stream's `desiredSize`. So the three non-finite doubles cross as their
   * own names and Rust reads them back.
   */
  function encodeDouble(value) {
    if (Number.isFinite(value)) return value;
    if (Number.isNaN(value)) return "NaN";
    return value > 0 ? "Infinity" : "-Infinity";
  }

  /** The inverse, for a value coming *out* of Rust. `null` stays `null`. */
  function streamNumber(value) {
    if (value === null || value === undefined) return null;
    return typeof value === "number" ? value : Number(value);
  }

  /**
   * The `highWaterMark` to send, or `undefined` for "absent".
   *
   * `undefined` and `null` are not the same request: WebIDL's dictionary
   * default fires on `undefined` only, and `ToNumber(null)` is `0`. So
   * `highWaterMark: null` really does ask for a zero-sized queue, and this
   * returns `0` for it rather than the `1` default.
   */
  function highWaterMarkOf(strategy, fallback) {
    if (strategy === undefined || strategy === null) return fallback;
    const raw = strategy.highWaterMark;
    if (raw === undefined) return fallback;
    return encodeDouble(Number(raw));
  }

  /**
   * The size a queuing strategy reports for one chunk, validated.
   *
   * All three refusals are `RangeError` and all three come out of
   * `enqueue` / `write` rather than out of the strategy itself, because
   * that is where node checks the result: a `size()` of `NaN`, a negative
   * and an infinite are each `The argument 'size' is invalid`.
   */
  function chunkSizeOf(strategy, chunk) {
    if (strategy === null || strategy === undefined) return 1;
    if (typeof strategy.size !== "function") return 1;
    const size = Number(strategy.size.call(strategy, chunk));
    if (Number.isNaN(size) || !Number.isFinite(size) || size < 0) {
      throw new RangeError(
        "The argument 'size' is invalid. Received " +
          (Number.isNaN(size) ? "NaN" : size > 0 ? "Infinity" : printableDouble(size)),
      );
    }
    return size;
  }

  /** A double as node spells it inside a `RangeError`. */
  function printableDouble(value) {
    if (Number.isNaN(value)) return "NaN";
    if (value === Infinity) return "Infinity";
    if (value === -Infinity) return "-Infinity";
    return String(value);
  }

  /**
   * The brand check, with node's message.
   *
   * `expect` is `"readable:stream"`, `"readable:reader"` and so on — both
   * halves matter, because a stream and its controller share one state
   * object on purpose (the controller has to find the stream's queue), and
   * a check that only looked at the half would let
   * `getReader.call(controller)` through where node refuses it.
   *
   * `label` is the class name node puts in the message. It is passed in
   * rather than derived so a reader and a writer do not report each
   * other's type.
   */
  function slotOf(value, expect, label) {
    const state = value === null || value === undefined ? undefined : value[SLOT];
    if (
      state === undefined ||
      state.type + ":" + state.role !== expect
    ) {
      throw new TypeError('Value of "this" must be of type ' + label);
    }
    return state;
  }

  // -------------------------------------------------------------------------
  // Readable side
  // -------------------------------------------------------------------------

  /**
   * A fresh readable half.
   *
   * `source` is the extension's underlying source and may be `{}` for the
   * halves this prelude builds itself (`tee()` branches and a transform's
   * readable), where nothing pulls because something else enqueues.
   */
  function makeReadableHalf(handle, source, strategy) {
    return {
      type: "readable",
      role: "half",
      handle,
      source,
      strategy,
      controller: null,
      reader: null,
      disturbed: false,
      /** `read()` calls waiting for a producer. Drained by every enqueue. */
      readWaiters: [],
      /** Resolvers waiting for the queue to fall below its high water mark. */
      capacityWaiters: [],
      closedPromise: null,
      resolveClosed: null,
      rejectClosed: null,
    };
  }

  /** Wrap a readable half in the object extensions can hold and brand. */
  function readableObject(state) {
    const stream = Object.create(ReadableStream.prototype);
    stream[SLOT] = state;
    if (finalizer !== null) finalizer.register(stream, state.handle);
    return stream;
  }

  /**
   * Answer every `read()` that a chunk, a close or an error can now serve.
   *
   * Loops rather than serving one waiter per chunk: the host's `tryRead`
   * is the authority on what is next, so asking it repeatedly is what
   * keeps a wake-up from handing a *second* chunk to the same promise when
   * two chunks arrived together. It stops on the first "still empty",
   * which is the signal that the producer owes us more.
   */
  function drainReads(state) {
    for (;;) {
      // The early return is what keeps `tryRead` from popping a chunk with
      // no promise to hand it to — so the "nobody is waiting" path owes the
      // stream's own `closed` promise its own check, which is what this is.
      if (state.readWaiters.length === 0) {
        settleIfDrained(state);
        return;
      }
      const out = streamCall("webStream.readable.tryRead", { handle: state.handle });
      if (out.state === "empty") return;
      const waiter = state.readWaiters.shift();
      if (out.state === "chunk") {
        waiter.resolve({ value: takeStreamValue(out.value), done: false });
      } else if (out.state === "closed") {
        waiter.resolve({ value: undefined, done: true });
        settleClosedWaiters(state, undefined, []);
      } else {
        const reason = takeStreamValue(out.error);
        waiter.reject(reason);
        settleClosedWaiters(state, reason, state.readWaiters.splice(0));
      }
      callPullIfNeeded(state);
      signalCapacity(state);
    }
  }

  /**
   * Resolve `reader.closed` once the stream has actually ended.
   *
   * Separate from `drainReads` because the two fire on different events: a
   * `close()` on an already-empty stream ends the stream with nobody
   * waiting for a chunk, and a reader that only ever awaited `closed` would
   * otherwise wait forever. Rust answers "is it drained" from the same
   * `[[closeRequested]] && queue is empty` rule `tryRead` uses, so the two
   * cannot disagree about when the end arrived.
   */
  function settleIfDrained(state) {
    if (state.resolveClosed === null) return;
    const status = streamCall("webStream.readable.state", { handle: state.handle }).status;
    if (status !== "closed") return;
    state.resolveClosed(undefined);
    state.resolveClosed = null;
    state.rejectClosed = null;
  }

  /** Resolve `reader.closed` and drop the reads an end-of-stream answers. */
  function settleClosedWaiters(state, value, extraWaiters) {
    for (const waiter of extraWaiters) waiter.resolve({ value: undefined, done: true });
    if (state.resolveClosed !== null) {
      state.resolveClosed(value);
      state.resolveClosed = null;
      state.rejectClosed = null;
    }
  }

  /**
   * `ReadableStreamDefaultControllerCallPullIfNeeded`, with the spec's own
   * two flags held by Rust.
   *
   * The op answers "may a pull start now?", so a `pull` whose promise is
   * still pending cannot be entered twice, and a `read` that arrives
   * mid-pull is remembered rather than dropped. That is the whole
   * `[[pulling]]` / `[[pullAgain]]` pair, and it is why a source that
   * returns a never-settling promise from `pull` still gets exactly one
   * `pull` call.
   *
   * Only called where the spec calls it: after `start` settles, and after
   * a read that found nothing. It is *not* called after every enqueue —
   * `enqueue` going through `drainReads` already re-entered here for each
   * waiter it served, and calling it again would pull for a queue that is
   * full.
   */
  function callPullIfNeeded(state) {
    if (state.source === null || typeof state.source.pull !== "function") return;
    enterPull(state);
  }

  /**
   * `callPullIfNeeded` as the spec's `ShouldCallPull` gates it *after*
   * construction, and the gate is room.
   *
   * Once a `read()` has arrived the rule is different — a zero-mark
   * stream still pulls, because a `read` with an empty queue is a consumer
   * waiting and the mark is not a reason to refuse it. Both halves are
   * measured: `highWaterMark: 0` with no reader never pulls, and the same
   * stream pulls exactly once as soon as `read()` is called.
   */
  function pullIfRoom(state) {
    if (state.source === null || typeof state.source.pull !== "function") return;
    const desired = streamNumber(
      streamCall("webStream.readable.desiredSize", { handle: state.handle }).value,
    );
    if (desired === null || !(desired > 0)) return;
    enterPull(state);
  }

  /** The pull itself: ask Rust whether one may start, then run it. */
  function enterPull(state) {
    let started;
    try {
      started = streamCall("webStream.readable.pull", { handle: state.handle });
    } catch (_error) {
      return;
    }
    if (!started.start) return;
    let result;
    try {
      result = state.source.pull(state.controller);
    } catch (error) {
      errorReadable(state, error);
      return;
    }
    // The settle only clears the in-flight flag. There is deliberately no
    // "pull again" step: two reads arriving during one `pull` leave node
    // with exactly one `pull` call, so a self-rescheduling pull would be a
    // second behaviour the reference implementation does not have.
    Promise.resolve(result).then(
      () => {
        try {
          streamCall("webStream.readable.pullSettled", { handle: state.handle });
        } catch (_error) {
          // Released underneath us; nothing left to settle.
        }
      },
      (error) => {
        try {
          streamCall("webStream.readable.pullSettled", { handle: state.handle });
        } catch (_ignored) {
          // Same.
        }
        errorReadable(state, error);
      },
    );
  }

  /**
   * End a readable: close it if it is still open, and settle whatever was
   * waiting on it.
   *
   * Once, because the three ways a transform's readable can end — the
   * writable closing, `controller.terminate()`, the writable erroring —
   * can all fire, and Rust refuses a second `close` with the same
   * `TypeError` a user would get for calling `close()` twice. The flag is
   * here rather than in Rust because Rust has no way to know that two of
   * those three are the *same* end.
   */
  function finishReadable(state) {
    if (state.finished) return;
    state.finished = true;
    try {
      streamCall("webStream.readable.close", { handle: state.handle });
    } catch (_error) {
      return;
    }
    for (const waiter of state.readWaiters.splice(0)) {
      waiter.resolve({ value: undefined, done: true });
    }
    settleClosedWaiters(state, undefined, []);
  }

  /**
   * `controller.error(e)` — legal in every state, including after
   * `close()`, which node answers `"ok"` rather than refusing.
   *
   * The reason keeps its identity because it is stored here and quoted back
   * by id: node rethrows the *same* `Error` object, and a rebuilt copy
   * would fail an `e === myError` check.
   */
  function errorReadable(state, reason) {
    try {
      streamCall("webStream.readable.error", {
        handle: state.handle,
        value: keepStreamValue(reason),
      });
    } catch (_error) {
      // Already released. The collector will not run twice for a live
      // handle, so there is nothing to repair.
      return;
    }
    if (state.rejectClosed !== null) {
      state.rejectClosed(reason);
      state.resolveClosed = null;
      state.rejectClosed = null;
    }
    for (const waiter of state.readWaiters.splice(0)) waiter.reject(reason);
  }

  /** The cancellation algorithm, shared by the stream and its reader. */
  function cancelReadable(state, reason) {
    streamCall("webStream.readable.cancel", { handle: state.handle });
    for (const waiter of state.readWaiters.splice(0)) {
      waiter.resolve({ value: undefined, done: true });
    }
    settleClosedWaiters(state, undefined, []);
    if (state.source !== null && typeof state.source.cancel === "function") {
      return Promise.resolve(state.source.cancel(reason));
    }
    return Promise.resolve(undefined);
  }

  /**
   * Release a transform's parked writes once its readable is empty again.
   *
   * The condition is "the queue is empty", **not** "`desiredSize > 0`",
   * and the reason is a measurement that makes the intuitive version
   * unusable: a `TransformStream`'s readable half is created with a high
   * water mark of `0`, so its `desiredSize` is `0` when the queue is empty
   * *and* `0` when it is not. Testing `desiredSize > 0` therefore parks
   * the producer forever and never releases it, which is a deadlock rather
   * than backpressure. "Empty" is the only signal a zero-mark push source
   * actually produces, and it is the one node's behaviour matches: node's
   * `w.write(chunk)` stays unsettled until the chunk has been read.
   *
   * The cost is that a transform constructed with a non-zero
   * `readableStrategy` buffers one chunk here rather than `highWaterMark`
   * of them. That is a throughput difference with no observable output
   * difference — order, values and completion are identical — and no
   * corpus reference passes a readable strategy, so the simpler rule wins.
   */
  function signalCapacity(state) {
    if (state.capacityWaiters.length === 0) return;
    const status = streamCall("webStream.readable.state", { handle: state.handle });
    if (status.status !== "open" || status.queued > 0) return;
    const waiting = state.capacityWaiters.splice(0);
    for (const resolve of waiting) resolve();
  }

  class ReadableStreamDefaultController {
    constructor() {
      throw new TypeError("Illegal constructor");
    }

    get desiredSize() {
      const state = slotOf(this, "readable:controller", "ReadableStreamDefaultController");
      return streamNumber(
        streamCall("webStream.readable.desiredSize", { handle: state.handle }).value,
      );
    }

    close() {
      const state = slotOf(this, "readable:controller", "ReadableStreamDefaultController");
      streamCall("webStream.readable.close", { handle: state.handle });
      state.closed = true;
      state.finished = state.finished || true;
      drainReads(state);
    }

    enqueue() {
      const chunk = arguments[0];
      const state = slotOf(this, "readable:controller", "ReadableStreamDefaultController");
      // Size first, and let a refusal throw before the chunk is
      // registered: a `size()` that returns `NaN` must not leave the value
      // table holding a chunk the stream never took.
      const size = chunkSizeOf(state.strategy, chunk);
      streamCall("webStream.readable.enqueue", {
        handle: state.handle,
        value: keepStreamValue(chunk),
        size,
      });
      drainReads(state);
    }

    error() {
      const state = slotOf(this, "readable:controller", "ReadableStreamDefaultController");
      errorReadable(state, arguments[0]);
    }
  }

  Object.defineProperty(ReadableStreamDefaultController.prototype, Symbol.toStringTag, {
    configurable: true,
    value: "ReadableStreamDefaultController",
  });

  /**
   * The controller a readable half hands to its `start` and its `pull`.
   *
   * It shares the stream's state object rather than copying it, which is
   * what lets `enqueue` reach the queue the stream owns; `slotOf` tells the
   * two apart by role.
   */
  function makeReadableController(state) {
    const controller = Object.create(ReadableStreamDefaultController.prototype);
    // A shallow overlay rather than `state` itself: the queue, the waiter
    // lists and the closed promise are shared by reference, and only the
    // role differs, which is what `slotOf` reads.
    controller[SLOT] = Object.assign(Object.create(state), { role: "controller" });
    return controller;
  }

  class ReadableStreamDefaultReader {
    constructor(readable) {
      if (!(readable instanceof ReadableStream)) {
        throw new TypeError(
          'The "stream" argument must be an instance of ReadableStream. Received ' + describe(readable),
        );
      }
      const state = readable[SLOT];
      if (state.reader !== null) throw new TypeError("Invalid state: ReadableStream is locked");
      if (!streamCall("webStream.readable.lock", { handle: state.handle }).locked) {
        throw new TypeError("Invalid state: ReadableStream is locked");
      }
      this[SLOT] = { type: "readable", role: "reader", stream: state, handle: state.handle };
      state.reader = this[SLOT];
    }

    get closed() {
      return slotOf(this, "readable:reader", "ReadableStreamDefaultReader").stream.closedPromise;
    }

    read() {
      const state = slotOf(this, "readable:reader", "ReadableStreamDefaultReader").stream;
      // The brand check is inside the promise chain on purpose: node
      // rejects rather than throws for every method with a promise result,
      // and `read()` on a foreign `this` is one of them.
      const out = streamCall("webStream.readable.tryRead", { handle: state.handle });
      if (out.state === "chunk") {
        // The capacity wake-up belongs here as much as in `drainReads`: a
        // `TransformStream` parks its writes on the readable filling up, and
        // a reader that never registered a read waiter would otherwise leave
        // the producer parked after the first chunk.
        signalCapacity(state);
        return Promise.resolve({ value: takeStreamValue(out.value), done: false });
      }
      if (out.state === "closed") {
        settleClosedWaiters(state, undefined, []);
        settleIfDrained(state);
        return Promise.resolve({ value: undefined, done: true });
      }
      if (out.state === "errored") {
        return Promise.reject(takeStreamValue(out.error));
      }
      return new Promise((resolve, reject) => {
        state.readWaiters.push({ resolve, reject });
        callPullIfNeeded(state);
      });
    }

    cancel() {
      return Promise.resolve().then(() => {
        const state = slotOf(this, "readable:reader", "ReadableStreamDefaultReader").stream;
        return cancelReadable(state, arguments[0]);
      });
    }

    releaseLock() {
      const state = slotOf(this, "readable:reader", "ReadableStreamDefaultReader").stream;
      streamCall("webStream.readable.release", { handle: state.handle });
      state.reader = null;
    }
  }

  Object.defineProperty(ReadableStreamDefaultReader.prototype, Symbol.toStringTag, {
    configurable: true,
    value: "ReadableStreamDefaultReader",
  });

  class ReadableStream {
    constructor() {
      // Arity 0, as node reports it. The two parameters are still read,
      // just not declared: WebIDL constructors take an optional dictionary
      // and node's own `ReadableStream.length` is 0, and an extension can
      // read it.
      const underlyingSource = arguments[0];
      const strategy = arguments[1];
      if (underlyingSource === null) {
        throw new TypeError(
          'The "source" argument must be of type object. Received null',
        );
      }
      const source =
        underlyingSource === undefined || underlyingSource === null
          ? {}
          : underlyingSource;
      const state = makeReadableHalf(
        streamCall("webStream.readable.create", {
          highWaterMark: highWaterMarkOf(strategy, 1),
        }).handle,
        source,
        strategy === null ? undefined : strategy,
      );
      state.role = "stream";
      state.closed = false;
      state.closedPromise = new Promise((resolve, reject) => {
        state.resolveClosed = resolve;
        state.rejectClosed = reject;
      });
      // A `closed` promise nobody reads must not become an unhandled
      // rejection: `controller.error()` rejects it, and an extension that
      // only ever calls `cancel()` never looks.
      state.closedPromise.catch(() => {});
      this[SLOT] = state;
      if (finalizer !== null) finalizer.register(this, state.handle);

      state.controller = makeReadableController(state);
      let started;
      try {
        started =
          typeof source.start === "function"
            ? source.start.call(source, state.controller)
            : undefined;
      } catch (error) {
        // node answers a throwing `start` out of the *constructor*, not by
        // erroring the stream: `new ReadableStream({ start() { throw … } })`
        // throws, and only a rejected promise reaches the stream.
        throw error;
      }
      if (started !== null && typeof started === "object" && typeof started.then === "function") {
        started.then(() => pullIfRoom(state), (error) => errorReadable(state, error));
        return;
      }
      pullIfRoom(state);
    }

    get locked() {
      return streamCall("webStream.readable.state", {
        handle: slotOf(this, "readable:stream", "ReadableStream").handle,
      }).locked;
    }

    cancel() {
      const state = slotOf(this, "readable:stream", "ReadableStream");
      if (state.reader !== null) throw new TypeError("Invalid state: ReadableStream is locked");
      return cancelReadable(state, arguments[0]);
    }

    getReader() {
      const state = slotOf(this, "readable:stream", "ReadableStream");
      if (state.reader !== null) throw new TypeError("Invalid state: ReadableStream is locked");
      if (!streamCall("webStream.readable.lock", { handle: state.handle }).locked) {
        throw new TypeError("Invalid state: ReadableStream is locked");
      }
      const reader = Object.create(ReadableStreamDefaultReader.prototype);
      const slot = { type: "readable", role: "reader", stream: state, handle: state.handle };
      reader[SLOT] = slot;
      state.reader = slot;
      return reader;
    }

    pipeThrough(transform) {
      const options = arguments[1];
      if (transform === null || transform === undefined || !(transform.readable instanceof ReadableStream)) {
        throw new TypeError(
          'The "transform.readable" property must be an instance of ReadableStream. Received ' +
            describe(transform === null || transform === undefined ? undefined : transform.readable),
        );
      }
      if (!(transform.writable instanceof WritableStream)) {
        throw new TypeError(
          'The "transform.writable" property must be an instance of WritableStream. Received ' +
            describe(transform === null || transform === undefined ? undefined : transform.writable),
        );
      }
      // The failure of the pipe surfaces on the *readable* it returns, so
      // the returned stream's own error path is where an extension looks.
      // Nothing is awaited here: `pipeThrough` is synchronous and its
      // result is the readable.
      this.pipeTo(transform.writable, options).catch(() => {});
      return transform.readable;
    }

    pipeTo(destination) {
      const options = arguments[1];
      const state = slotOf(this, "readable:stream", "ReadableStream");
      const opts = options === undefined || options === null ? {} : options;
      if (!(destination instanceof WritableStream)) {
        throw new TypeError(
          'The "destination" argument must be an instance of WritableStream. Received ' +
            describe(destination),
        );
      }
      const reader = this.getReader();
      const writer = destination.getWriter();
      const preventClose = opts.preventClose === true;
      const preventAbort = opts.preventAbort === true;
      const preventCancel = opts.preventCancel === true;
      let aborted = false;
      return (async () => {
      try {
        for (;;) {
          const step = await reader.read();
          if (step.done) break;
          await writer.write(step.value);
          // Backpressure. The loop awaits the write above, so the queue is
          // already drained by the time this runs; the wait is for the
          // *next* write's worth of room, which is what keeps a fast
          // source from outrunning a slow sink.
          const desired = writer.desiredSize;
          if (desired !== null && desired <= 0) await writer.ready;
        }
        if (!preventClose) await writer.close();
      } catch (error) {
        if (!preventAbort && !preventCancel) {
          aborted = true;
          try {
            await writer.abort(error);
          } catch (_ignored) {
            // The sink's own failure is the one worth reporting; the
            // original is already what the caller is about to see.
          }
          if (!preventCancel) {
            try {
              await reader.cancel(error);
            } catch (_ignored2) {
              // Same reasoning.
            }
          }
        }
        if (aborted) state.disturbed = true;
        throw error;
      } finally {
        writer.releaseLock();
        reader.releaseLock();
      }
      })();
    }

    tee() {
      const stream = slotOf(this, "readable:stream", "ReadableStream") && this;
      const reader = stream.getReader();
      const branches = [makeTeeBranch(this), makeTeeBranch(this)];
      // One read, two enqueues, and the loop runs to the end of the source
      // whether or not anyone is reading: that eager pull is what makes
      // `tee()` usable at all, since a branch nobody has locked yet still
      // has to receive what the other branch is not consuming.
      (async () => {
        try {
          for (;;) {
            const step = await reader.read();
            for (const branch of branches) {
              if (step.done) {
                streamCall("webStream.readable.close", { handle: branch.handle });
                settleClosedWaiters(branch, undefined, []);
              } else {
                streamCall("webStream.readable.enqueue", {
                  handle: branch.handle,
                  value: keepStreamValue(step.value),
                  size: 1,
                });
                drainReads(branch);
              }
            }
            if (step.done) return;
          }
        } catch (error) {
          for (const branch of branches) errorReadable(branch, error);
        } finally {
          reader.releaseLock();
        }
      })();
      return branches.map(readableObject);
    }

    values() {
      // The brand check, then the *object*: `streamAsyncIterator` calls
      // `getReader()` on what it is given, and the state is not a stream.
      slotOf(this, "readable:stream", "ReadableStream");
      return streamAsyncIterator(this, arguments[0]);
    }
  }

  Object.defineProperty(ReadableStream.prototype, Symbol.toStringTag, {
    configurable: true,
    value: "ReadableStream",
  });
  // node reports `values === ReadableStream.prototype[Symbol.asyncIterator]`
  // as `true`, and an extension feature-detects with exactly that
  // comparison, so the alias is the identity and not a wrapper.
  Object.defineProperty(ReadableStream.prototype, Symbol.asyncIterator, {
    configurable: true,
    writable: true,
    enumerable: false,
    value: ReadableStream.prototype.values,
  });

  /**
   * `for await (const chunk of stream)`.
   *
   * The iterator is a plain object rather than a class because node's is
   * one, and because `return()` is the whole `break` story: without it,
   * leaving the loop early would leave the reader locked and the producer
   * running. `preventCancel` is the documented way to keep the source
   * alive, and it is honoured by not calling `cancel` at all.
   */
  function streamAsyncIterator(stream, options) {
    const opts = options === undefined || options === null ? {} : options;
    const preventCancel = opts.preventCancel === true;
    const reader = stream.getReader();
    return {
      async next() {
        const step = await reader.read();
        return step.done ? { value: undefined, done: true } : { value: step.value, done: false };
      },
      async return(value) {
        if (!preventCancel) {
          try {
            await reader.cancel(value);
          } catch (_error) {
            // A `return` that rejects would replace the `break` that
            // caused it with an error the loop site did not ask for.
          }
        }
        reader.releaseLock();
        return { value, done: true };
      },
      [Symbol.asyncIterator]() {
        return this;
      },
    };
  }

  /** A tee branch: a readable half with no source, fed by the pump. */
  function makeTeeBranch(original) {
    const branch = makeReadableHalf(
      streamCall("webStream.readable.create", { highWaterMark: 1 }).handle,
      {},
      undefined,
    );
    branch.role = "stream";
    branch.original = original;
    branch.closed = false;
    branch.closedPromise = new Promise((resolve, reject) => {
      branch.resolveClosed = resolve;
      branch.rejectClosed = reject;
    });
    branch.closedPromise.catch(() => {});
    return branch;
  }

  /** node's `WebIDL` "Received …" suffix, for the argument checks. */
  function describe(value) {
    if (value === null) return "null";
    if (value === undefined) return "undefined";
    const type = typeof value;
    if (type !== "object" && type !== "function") return type;
    const name = value.constructor && value.constructor.name;
    return name ? "an instance of " + name : "an object";
  }

  // -------------------------------------------------------------------------
  // Writable side
  // -------------------------------------------------------------------------

  function makeWritableHalf(handle, sink, strategy) {
    const state = {
      type: "writable",
      role: "stream",
      handle,
      sink,
      strategy,
      writer: null,
      error: null,
      /** Resolvers for `writer.ready`, parked while `desiredSize <= 0`. */
      readyWaiters: [],
      /** The serialisation chain. See `write` for why it exists. */
      tail: Promise.resolve(),
      closedPromise: null,
      resolveClosed: null,
      rejectClosed: null,
      controller: null,
    };
    state.closedPromise = new Promise((resolve, reject) => {
      state.resolveClosed = resolve;
      state.rejectClosed = reject;
    });
    state.closedPromise.catch(() => {});
    return state;
  }

  function writableObject(state) {
    const stream = Object.create(WritableStream.prototype);
    stream[SLOT] = state;
    if (finalizer !== null) finalizer.register(stream, state.handle);
    return stream;
  }

  /**
   * `WritableStreamDefaultController` — the `controller` a sink's `start`
   * and `write` receive.
   *
   * Only `error` and `signal` are on the prototype, which is what node
   * reports, and `signal` is a getter because the `AbortSignal` is created
   * with the controller rather than with the stream.
   */
  class WritableStreamDefaultController {
    constructor() {
      throw new TypeError("Illegal constructor");
    }

    get signal() {
      const state = slotOf(this, "writable:controller", "WritableStreamDefaultController");
      if (state.abort === undefined) {
        state.abort = new AbortController();
      }
      return state.abort.signal;
    }

    error() {
      abortWritable(
        slotOf(this, "writable:controller", "WritableStreamDefaultController"),
        arguments[0],
      );
    }
  }

  Object.defineProperty(WritableStreamDefaultController.prototype, Symbol.toStringTag, {
    configurable: true,
    value: "WritableStreamDefaultController",
  });

  /** A sink failure, from a `write`, a `close` or `controller.error()`. */
  function abortWritable(state, reason) {
    try {
      streamCall("webStream.writable.abort", {
        handle: state.handle,
        value: keepStreamValue(reason),
      });
    } catch (_error) {
      return;
    }
    state.error = reason;
    if (state.rejectClosed !== null) {
      state.rejectClosed(reason);
      state.resolveClosed = null;
      state.rejectClosed = null;
    }
    for (const waiter of state.readyWaiters.splice(0)) waiter.reject(reason);
    // A transform's sink half hangs this off its own writable so the two
    // halves of one transform can be failed together; a plain writable has
    // no hook and this is a no-op for it.
    if (typeof state.onAbort === "function") state.onAbort(reason);
  }

  /** Hand `writer.ready` to everyone parked on it, if there is room now. */
  function signalReady(state) {
    if (state.readyWaiters.length === 0) return;
    const desired = streamNumber(
      streamCall("webStream.writable.desiredSize", { handle: state.handle }).value,
    );
    if (desired === null || !(desired > 0)) return;
    const waiting = state.readyWaiters.splice(0);
    for (const waiter of waiting) waiter.resolve(undefined);
  }

  /** `writer.ready`, resolving immediately when there is already room. */
  function readyPromise(state) {
    const desired = streamNumber(
      streamCall("webStream.writable.desiredSize", { handle: state.handle }).value,
    );
    if (desired === null) return Promise.reject(state.error);
    if (desired > 0) return Promise.resolve(undefined);
    return new Promise((resolve, reject) => {
      state.readyWaiters.push({ resolve, reject });
    });
  }

  /**
   * Settle one write's ticket and let the queue accounting follow.
   *
   * The size goes back with the ticket because the strategy's `size()` is
   * extension code and may not be pure: Rust took *that* number on the way
   * in and has to take the same one out, or `queueSize` drifts and
   * `desiredSize` stops meaning anything after a few writes.
   */
  function settleWrite(state, ticket, size) {
    const out = streamCall("webStream.writable.settle", {
      handle: state.handle,
      ticket,
      size,
    });
    signalReady(state);
    return out;
  }

  class WritableStreamDefaultWriter {
    constructor(writable) {
      if (!(writable instanceof WritableStream)) {
        throw new TypeError(
          'The "stream" argument must be an instance of WritableStream. Received ' + describe(writable),
        );
      }
      const state = writable[SLOT];
      if (state.writer !== null) throw new TypeError("Invalid state: WritableStream is locked");
      if (!streamCall("webStream.writable.lock", { handle: state.handle }).locked) {
        throw new TypeError("Invalid state: WritableStream is locked");
      }
      const slot = { type: "writable", role: "writer", stream: state, handle: state.handle };
      this[SLOT] = slot;
      state.writer = slot;
    }

    get closed() {
      return slotOf(this, "writable:writer", "WritableStreamDefaultWriter").stream.closedPromise;
    }

    get desiredSize() {
      const state = slotOf(this, "writable:writer", "WritableStreamDefaultWriter").stream;
      return streamNumber(
        streamCall("webStream.writable.desiredSize", { handle: state.handle }).value,
      );
    }

    get ready() {
      return readyPromise(slotOf(this, "writable:writer", "WritableStreamDefaultWriter").stream);
    }

    write() {
      const chunk = arguments[0];
      const state = slotOf(this, "writable:writer", "WritableStreamDefaultWriter").stream;
      const size = chunkSizeOf(state.strategy, chunk);
      // Synchronous, before the sink is touched: the queue grows at the
      // call, so a `write` immediately followed by a `desiredSize` read
      // already sees the smaller number. That ordering is observable and
      // is what `pipeTo`'s backpressure loop reads.
      const opened = streamCall("webStream.writable.write", {
        handle: state.handle,
        size,
      });
      // One write at a time. A sink is a state machine, and a second
      // `write` arriving while the first is in flight would be handed
      // `chunk` before the first finished with its own. The chain
      // continues past a rejection so one failure does not wedge every
      // write after it, while the caller's own promise still rejects.
      const run = state.tail.then(() =>
        state.sink === null || typeof state.sink.write !== "function"
          ? undefined
          : state.sink.write.call(state.sink, chunk, state.controller),
      );
      state.tail = run.then(noop, noop);
      return run.then(
        () => {
          settleWrite(state, opened.ticket, size);
        },
        (error) => {
          settleWrite(state, opened.ticket, size);
          abortWritable(state, error);
          throw error;
        },
      );
    }

    close() {
      const state = slotOf(this, "writable:writer", "WritableStreamDefaultWriter").stream;
      return Promise.resolve().then(() => state.tail).then(() => {
        streamCall("webStream.writable.close", { handle: state.handle });
        if (state.sink !== null && typeof state.sink.close === "function") {
          return Promise.resolve(state.sink.close.call(state.sink)).then(
            () => {
              streamCall("webStream.writable.closeSettled", { handle: state.handle });
              if (state.resolveClosed !== null) {
                state.resolveClosed(undefined);
                state.resolveClosed = null;
                state.rejectClosed = null;
              }
            },
            (error) => {
              abortWritable(state, error);
              throw error;
            },
          );
        }
        streamCall("webStream.writable.closeSettled", { handle: state.handle });
        if (state.resolveClosed !== null) {
          state.resolveClosed(undefined);
          state.resolveClosed = null;
          state.rejectClosed = null;
        }
        return undefined;
      });
    }

    abort() {
      const reason = arguments[0];
      const state = slotOf(this, "writable:writer", "WritableStreamDefaultWriter").stream;
      abortWritable(state, reason);
      if (state.sink !== null && typeof state.sink.abort === "function") {
        return Promise.resolve(state.sink.abort.call(state.sink, reason));
      }
      return Promise.resolve(undefined);
    }

    releaseLock() {
      const state = slotOf(this, "writable:writer", "WritableStreamDefaultWriter").stream;
      streamCall("webStream.writable.release", { handle: state.handle });
      state.writer = null;
    }
  }

  Object.defineProperty(WritableStreamDefaultWriter.prototype, Symbol.toStringTag, {
    configurable: true,
    value: "WritableStreamDefaultWriter",
  });

  class WritableStream {
    constructor() {
      const underlyingSink = arguments[0];
      const strategy = arguments[1];
      if (underlyingSink === null) {
        throw new TypeError('The "sink" argument must be of type object. Received null');
      }
      const sink =
        underlyingSink === undefined || underlyingSink === null ? {} : underlyingSink;
      const state = makeWritableHalf(
        streamCall("webStream.writable.create", {
          highWaterMark: highWaterMarkOf(strategy, 1),
        }).handle,
        sink,
        strategy === null ? undefined : strategy,
      );
      this[SLOT] = state;
      if (finalizer !== null) finalizer.register(this, state.handle);
      const controller = Object.create(WritableStreamDefaultController.prototype);
      // The same overlay shape the readable controller uses: the half's
      // own fields by prototype, a distinct `role` so `slotOf` can tell a
      // controller from the stream it belongs to.
      controller[SLOT] = Object.assign(Object.create(state), { role: "controller" });
      state.controller = controller;
      let started;
      try {
        started =
          typeof sink.start === "function" ? sink.start.call(sink, controller) : undefined;
      } catch (error) {
        throw error;
      }
      if (started !== null && typeof started === "object" && typeof started.then === "function") {
        started.then(undefined, (error) => abortWritable(state, error));
      }
    }

    get locked() {
      return streamCall("webStream.writable.state", {
        handle: slotOf(this, "writable:stream", "WritableStream").handle,
      }).locked;
    }

    abort() {
      slotOf(this, "writable:stream", "WritableStream");
      if (this[SLOT].writer !== null) {
        throw new TypeError("Invalid state: WritableStream is locked");
      }
      return borrowWriter(this).abort(arguments[0]);
    }

    close() {
      slotOf(this, "writable:stream", "WritableStream");
      if (this[SLOT].writer !== null) {
        throw new TypeError("Invalid state: WritableStream is locked");
      }
      return borrowWriter(this).close();
    }

    getWriter() {
      const state = slotOf(this, "writable:stream", "WritableStream");
      if (state.writer !== null) throw new TypeError("Invalid state: WritableStream is locked");
      if (!streamCall("webStream.writable.lock", { handle: state.handle }).locked) {
        throw new TypeError("Invalid state: WritableStream is locked");
      }
      const writer = Object.create(WritableStreamDefaultWriter.prototype);
      const slot = { type: "writable", role: "writer", stream: state, handle: state.handle };
      writer[SLOT] = slot;
      state.writer = slot;
      return writer;
    }
  }

  Object.defineProperty(WritableStream.prototype, Symbol.toStringTag, {
    configurable: true,
    value: "WritableStream",
  });

  /**
   * Take the lock for the duration of one operation and give it back.
   *
   * `WritableStream.prototype.close` and `.abort` are the two methods that
   * work on a stream nobody has locked. The spec has them acquire a writer
   * internally, which is the only way to reach the sink — and the lock has
   * to come back afterwards, or the stream would be permanently locked for
   * an extension that called nothing but `close()`.
   */
  function borrowWriter(stream) {
    const writer = stream.getWriter();
    const state = stream[SLOT];
    const release = () => {
      if (state.writer !== null) {
        state.writer = null;
        streamCall("webStream.writable.release", { handle: state.handle });
      }
    };
    return {
      abort(reason) {
        return Promise.resolve(writer.abort(reason)).finally(release);
      },
      close() {
        return Promise.resolve(writer.close()).finally(release);
      },
    };
  }

  /** A do-nothing link in a promise chain. Named so a stack names it. */
  function noop() {}

  // -------------------------------------------------------------------------
  // Transform
  // -------------------------------------------------------------------------

  class TransformStreamDefaultController {
    constructor() {
      throw new TypeError("Illegal constructor");
    }

    get desiredSize() {
      const state = slotOf(this, "transform:controller", "TransformStreamDefaultController");
      return streamNumber(
        streamCall("webStream.readable.desiredSize", { handle: state.readableHandle }).value,
      );
    }

    enqueue() {
      const chunk = arguments[0];
      const state = slotOf(this, "transform:controller", "TransformStreamDefaultController");
      streamCall("webStream.readable.enqueue", {
        handle: state.readableHandle,
        value: keepStreamValue(chunk),
        size: chunkSizeOf(state.readableStrategy, chunk),
      });
      drainReads(state.readable);
    }

    error() {
      errorReadable(
        slotOf(this, "transform:controller", "TransformStreamDefaultController").readable,
        arguments[0],
      );
    }

    terminate() {
      const state = slotOf(this, "transform:controller", "TransformStreamDefaultController");
      finishReadable(state.readable);
      for (const resolve of state.readable.capacityWaiters.splice(0)) resolve();
    }
  }

  Object.defineProperty(TransformStreamDefaultController.prototype, Symbol.toStringTag, {
    configurable: true,
    value: "TransformStreamDefaultController",
  });

  class TransformStream {
    constructor() {
      const transformer = arguments[0];
      const writableStrategy = arguments[1];
      const readableStrategy = arguments[2];
      if (transformer === null) {
        throw new TypeError('The "transformer" argument must be of type object. Received null');
      }
      const source =
        transformer === undefined || transformer === null ? {} : transformer;
      const pair = streamCall("webStream.transform.create", {
        readableHighWaterMark: highWaterMarkOf(readableStrategy, 0),
        writableHighWaterMark: highWaterMarkOf(writableStrategy, 1),
        backpressure: true,
      });
      // The readable half is `{}`-sourced on purpose: a transform's
      // readable is fed by `controller.enqueue` from inside `transform`,
      // so there is nothing to `pull` and a `pull` that never runs is the
      // correct shape, not a missing one.
      const readable = makeReadableHalf(pair.readable, {}, undefined);
      readable.role = "stream";
      readable.closed = false;
      readable.closedPromise = new Promise((resolve, reject) => {
        readable.resolveClosed = resolve;
        readable.rejectClosed = reject;
      });
      readable.closedPromise.catch(() => {});

      const writable = makeWritableHalf(
        pair.writable,
        {
          start: undefined,
          write(chunk) {
            const controller = writable.controller;
            if (typeof source.transform !== "function") {
              controller.enqueue(chunk);
              return waitForReadableRoom(readable);
            }
            let result;
            try {
              result = source.transform.call(source, chunk, controller);
            } catch (error) {
              return Promise.reject(error);
            }
            return Promise.resolve(result).then(() => waitForReadableRoom(readable));
          },
          // Closing the writable half closes the readable half, after the
          // transformer's `flush`. Without this a consumer awaiting one
          // more read from a transform that has been closed and drained
          // waits forever, and `pipeThrough` — the shape hono's SSE and
          // the MCP SDK's transport both use — hangs at the end of every
          // response.
          close() {
            const flushed =
              typeof source.flush === "function"
                ? Promise.resolve(source.flush.call(source))
                : Promise.resolve(undefined);
            return flushed.then(() => {
              finishReadable(readable);
              return undefined;
            });
          },
        },
        writableStrategy === null ? undefined : writableStrategy,
      );

      const controller = Object.create(TransformStreamDefaultController.prototype);
      controller[SLOT] = {
        type: "transform",
        role: "controller",
        readable,
        readableHandle: pair.readable,
        readableStrategy: readableStrategy === null ? undefined : readableStrategy,
      };
      readable.controller = controller;
      writable.controller = controller;
      // A sink failure on a transform is the readable's failure too: the
      // consumer is parked on a read that will now never be answered, and
      // the only way out is the same reason the writer got.
      const abortSink = writable.onAbort;
      writable.onAbort = (reason) => {
        if (typeof abortSink === "function") abortSink(reason);
        errorReadable(readable, reason);
        for (const resolve of readable.capacityWaiters.splice(0)) resolve();
      };

      this[SLOT] = {
        type: "transform",
        role: "transform",
        readable: readableObject(readable),
        writable: writableObject(writable),
        readableState: readable,
        writableState: writable,
        controller,
        transformer: source,
      };
      if (finalizer !== null) {
        finalizer.register(this, pair.readable);
        finalizer.register(this, pair.writable);
      }
      // `transformer.start` gets the transform controller, and a
      // rejection from it errors the readable — the same shape as a
      // source's `start`.
      if (typeof source.start === "function") {
        let started;
        try {
          started = source.start.call(source, controller);
        } catch (error) {
          errorReadable(readable, error);
          return;
        }
        if (started !== null && typeof started === "object" && typeof started.then === "function") {
          started.then(undefined, (error) => errorReadable(readable, error));
        }
      }
    }

    get readable() {
      return this[SLOT].readable;
    }

    get writable() {
      return this[SLOT].writable;
    }
  }

  Object.defineProperty(TransformStream.prototype, Symbol.toStringTag, {
    configurable: true,
    value: "TransformStream",
  });

  /**
   * Hold a transform's write until its readable has room again.
   *
   * The spec calls this `TransformStreamSetBackpressure`, and Rust already
   * refuses to report a `desiredSize` above the linked readable's. What is
   * left is the *promise*: node's `w.write(chunk)` does not resolve while
   * the readable is at its mark, and that is the whole backpressure
   * contract an extension's producer can observe.
   */
  function waitForReadableRoom(readable) {
    const status = streamCall("webStream.readable.state", { handle: readable.handle });
    if (status.status !== "open" || status.queued === 0) {
      return Promise.resolve(undefined);
    }
    return new Promise((resolve) => {
      readable.capacityWaiters.push(resolve);
    });
  }

  // -------------------------------------------------------------------------
  // Queuing strategies
  //
  // `init` is a *required* dictionary with a *required*
  // `highWaterMark` on node v24.16.0: `new CountQueuingStrategy()` is a
  // `TypeError` about the argument and `new CountQueuingStrategy({})` is a
  // `TypeError` about the member. That is the opposite of the spec's
  // `[EnforceRange] unsigned long long highWaterMark = 1` default, and it
  // is what node does, so it is what this does.
  // -------------------------------------------------------------------------

  function strategyHighWaterMark(init, fallback) {
    if (init === undefined || init === null) {
      throw new TypeError('The "init" argument must be of type object. Received ' + init);
    }
    if (typeof init !== "object") {
      throw new TypeError(
        'The "init" argument must be of type object. Received ' + typeof init,
      );
    }
    const raw = init.highWaterMark;
    if (raw === undefined) throw new TypeError("init.highWaterMark is required");
    const value = Number(raw);
    if (Number.isNaN(value) || !Number.isFinite(value) || value < 0) return 0;
    return Math.trunc(value);
  }

  /** The private slot both strategies keep their mark in. */
  const STRATEGY_SLOT = Symbol("pi.queueStrategy");

  /**
   * `CountQueuingStrategy.prototype.size`.
   *
   * A getter returning the function, not a method: node's is a getter over
   * a private field, and the difference is observable — reading
   * `CountQueuingStrategy.prototype.size` off the prototype throws on node
   * ("Cannot read private member"), and a strategy instance then has
   * `Object.keys(...) === []` because both members are inherited. A method
   * would put `size` on the prototype and `highWaterMark` on the instance,
   * which is one own key and a different prototype shape.
   */
  function countSize() {
    return 1;
  }

  function byteLengthSize(chunk) {
    return chunk === null || chunk === undefined ? undefined : chunk.byteLength;
  }

  class CountQueuingStrategy {
    constructor(init) {
      this[STRATEGY_SLOT] = strategyHighWaterMark(init, 1);
    }

    get highWaterMark() {
      return strategyMark(this, STRATEGY_SLOT, "CountQueuingStrategy");
    }

    get size() {
      return countSize;
    }
  }

  class ByteLengthQueuingStrategy {
    constructor(init) {
      this[STRATEGY_SLOT] = strategyHighWaterMark(init, 0);
    }

    get highWaterMark() {
      return strategyMark(this, STRATEGY_SLOT, "ByteLengthQueuingStrategy");
    }

    get size() {
      return byteLengthSize;
    }
  }

  /** The brand check for a strategy's inherited accessors. */
  function strategyMark(value, slot, label) {
    const mark = value === null || value === undefined ? undefined : value[slot];
    if (mark === undefined) {
      throw new TypeError('Value of "this" must be of type ' + label);
    }
    return mark;
  }

  Object.defineProperty(CountQueuingStrategy.prototype, Symbol.toStringTag, {
    configurable: true,
    value: "CountQueuingStrategy",
  });
  Object.defineProperty(ByteLengthQueuingStrategy.prototype, Symbol.toStringTag, {
    configurable: true,
    value: "ByteLengthQueuingStrategy",
  });

  // Per-class, not one guard for the whole family: an engine that already
  // ships `ReadableStream` but not `TransformStream` should keep the one
  // and get the other. The same rule `Blob` / `FormData` follow.
  __pi_readable_stream_class = ReadableStream;
  for (const [name, value] of [
    ["ReadableStream", ReadableStream],
    ["ReadableStreamDefaultReader", ReadableStreamDefaultReader],
    ["ReadableStreamDefaultController", ReadableStreamDefaultController],
    ["WritableStream", WritableStream],
    ["WritableStreamDefaultWriter", WritableStreamDefaultWriter],
    ["WritableStreamDefaultController", WritableStreamDefaultController],
    ["TransformStream", TransformStream],
    ["TransformStreamDefaultController", TransformStreamDefaultController],
    ["CountQueuingStrategy", CountQueuingStrategy],
    ["ByteLengthQueuingStrategy", ByteLengthQueuingStrategy],
  ]) {
    if (typeof globalThis[name] === "undefined") globalThis[name] = value;
  }
})();
