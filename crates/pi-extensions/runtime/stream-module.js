// ---------------------------------------------------------------------------
// `node:stream` — the Node stream classes.
//
// This is a real implementation, not a stub, and the reason it exists is a
// concrete mis-resolution rather than an abstract gap. `graceful-fs`
// (reached through `proper-lockfile` by
// `@llmgates_api/pi-llmgates-provider`) opens with
//
//     var Stream = require('stream').Stream
//
// in `legacy-streams.js`. This host had no `stream` virtual module, and
// `__pi_import` only rejects unknown specifiers that carry a `node:` or
// `@earendil-works/` prefix — so the bare name fell through to the npm
// branch and resolved to the transitive dependency `readable-stream`,
// which does not export `Stream`. `util.inherits(ReadStream, undefined)`
// then threw `not a function` four modules away from the actual cause.
// On Node, `require('stream')` is always the builtin and can never be a
// package; that is the invariant this module restores.
//
// `stream` is also on the critical path of the whole npm ecosystem, so a
// correct implementation is worth more here than a narrower one would be.
// ---------------------------------------------------------------------------

const __pi_stream_module = (() => {
  const BufferCtor = globalThis.__pi_virtual_modules["node:buffer"].Buffer;
  const Emitter = globalThis.__pi_virtual_modules["node:events"].EventEmitter;

  /** Node's default watermarks, in objects or bytes. */
  const HIGH_WATER_MARK = 16 * 1024;

  function isObjectMode(stream) {
    return Boolean(stream && stream.readableObjectMode || (stream && stream.writableObjectMode));
  }

  /**
   * The legacy `Stream` base. Node keeps it as a constructor because
   * `util.inherits(X, Stream)` is still how `graceful-fs` builds its
   * legacy stream classes, and because a great deal of published code
   * tests `instanceof Stream` rather than `instanceof Readable`.
   */
  class Stream extends Emitter {
    constructor(options) {
      super();
      const opts = options || {};
      this._readableState = {
        flowing: null,
        objectMode: Boolean(opts.objectMode),
        buffer: [],
        length: 0,
        ended: false,
        endEmitted: false,
        highWaterMark: opts.highWaterMark != null ? opts.highWaterMark : HIGH_WATER_MARK,
        encoding: null,
        errored: null,
        destroyed: false,
        // Node's `autoDestroy`, which is `true` unless the constructor was
        // told otherwise. It is what turns a finished stream into a closed
        // one: node destroys a stream once *both* halves are done, and a
        // `Duplex` whose write half finished while its read half is still
        // waiting for the peer is not done — which is why the flag is read
        // per half rather than applied to `end()` directly.
        autoDestroy: opts.autoDestroy !== false,
      };
      this._writableState = {
        objectMode: Boolean(opts.objectMode),
        length: 0,
        highWaterMark: opts.highWaterMark != null ? opts.highWaterMark : HIGH_WATER_MARK,
        ended: false,
        ending: false,
        finished: false,
        corked: 0,
        buffered: [],
        errored: null,
        destroyed: false,
        autoDestroy: opts.autoDestroy !== false,
      };
    }

    get destroyed() {
      return Boolean(this._readableState.destroyed || this._writableState.destroyed);
    }

    /**
     * Node's `stream.errored`, which `finished` reads to tell a stream that
     * was destroyed *by an error* from one that simply closed. Without it a
     * `finished` attached after the failure would see `destroyed === true`
     * and report success, turning a rejected read into a silent one.
     */
    get errored() {
      return this._readableState.errored || this._writableState.errored || null;
    }

    /**
     * `error` before `close`, which is node's order and the order a teardown
     * handler depends on: a `close` listener that reads `errored` has to
     * find the error already there.
     *
     * `errored` is set before either event for the same reason -- the
     * `error` handler is the first code to run that can ask what went
     * wrong, and node answers that question there rather than at `close`.
     *
     * `__pi_emit_close` is the seam a transport subclass uses to supply its
     * own `close`. A socket does not own the teardown: it asks the host to
     * tear the transport down, and the host's answer arrives later as an
     * event. Emitting `close` from here instead would report the close
     * before the close and then report it a second time when the transport
     * confirmed it.
     */
    destroy(error) {
      if (this.destroyed) return this;
      this._readableState.destroyed = true;
      this._writableState.destroyed = true;
      // The subclass's half, and it runs before either event so that a
      // teardown handler can already see the states it is reacting to.
      if (typeof this.__pi_on_destroy === "function") this.__pi_on_destroy(error);
      if (error) {
        this._readableState.errored = error;
        this._writableState.errored = error;
        this.emit("error", error);
      }
      if (typeof this.__pi_emit_close === "function") this.__pi_emit_close();
      else this.emit("close");
      return this;
    }

    /**
     * Node's `autoDestroy`, as the two places that finish a half call it.
     *
     * A stream is destroyed once *both* halves are done, not once either
     * one is. That distinction is the whole reason a socket survives its
     * own `end()`: the write half finishes immediately, the read half
     * finishes when the peer's `FIN` arrives, and the `close` an
     * application waits for is the second of those, not the first. A
     * `Duplex` with `autoDestroy: false` keeps both halves' `end` and
     * emits `close` only when something asks for it.
     */
    __pi_maybe_destroy() {
      const readable = readableOf(this);
      const writable = this._writableState;
      if (!readable.autoDestroy || !writable.autoDestroy) return;
      if (!readable.endEmitted) return;
      if (writable && !writable.endEmitted && !writable.ending && !writable.finished) return;
      this.destroy();
    }

  }

  function readableOf(stream) {
    return stream._readableState;
  }
  function writableOf(stream) {
    return stream._writableState;
  }

  class Readable extends Stream {
    constructor(options) {
      super(options);
      const opts = options || {};
      readableOf(this).objectMode = Boolean(
        opts.objectMode || opts.readableObjectMode,
      );
      // Node's constructor options, which this module already assumed: the
      // `Readable.from` below passes a `read()` through the options object,
      // and it only worked by accident — the base `_read` is a no-op, so an
      // *ignored* `read` looked identical to a called one.
      if (typeof opts.read === "function") this._read = opts.read;
    }

    get readable() {
      const state = readableOf(this);
      return !state.destroyed && !state.endEmitted;
    }

    get readableEnded() {
      return readableOf(this).endEmitted;
    }

    get readableLength() {
      return readableOf(this).length;
    }

    get readableObjectMode() {
      return readableOf(this).objectMode;
    }

    get readableFlowing() {
      return readableOf(this).flowing;
    }

    get readableHighWaterMark() {
      return readableOf(this).highWaterMark;
    }

    setEncoding(encoding) {
      readableOf(this).encoding = String(encoding).toLowerCase().replace(/-/g, "");
      return this;
    }

    isPaused() {
      return readableOf(this).flowing === false;
    }

    pause() {
      readableOf(this).flowing = false;
      return this;
    }

    resume() {
      const state = readableOf(this);
      state.flowing = true;
      this.__drain();
      return this;
    }

    /**
     * `size` is honoured only for object mode and only as a count, which
     * is the whole of what `readableObjectMode` callers ask for. In byte
     * mode Node returns at most one buffer's worth; so does this.
     */
    read(size) {
      const state = readableOf(this);
      if (state.destroyed) return null;
      if (size != null && state.objectMode) {
        if (state.buffer.length === 0) return null;
        if (size <= 0) return null;
        const out = state.buffer.splice(0, size);
        state.length -= out.length;
        return out.length === 1 ? out[0] : out;
      }
      if (state.buffer.length === 0) {
        this.__pull();
        if (state.buffer.length === 0) return null;
      }
      if (size == null) {
        const all = state.buffer.splice(0, state.buffer.length);
        state.length -= all.length;
        return state.encoding ? this.__decode(all) : BufferCtor.concat(all);
      }
      const needed = Math.ceil(size / (state.encoding ? 1 : 1));
      const take = state.buffer.splice(0, needed);
      state.length -= take.length;
      if (take.length === 0) return null;
      if (state.encoding) return this.__decode(take).slice(0, size);
      return BufferCtor.concat(take).slice(0, size);
    }

    __decode(chunks) {
      const state = readableOf(this);
      if (state.encoding === "utf8" || state.encoding === "utf-8" || state.encoding === null) {
        return BufferCtor.concat(chunks).toString("utf8");
      }
      if (state.encoding === "latin1" || state.encoding === "binary" || state.encoding === "ascii") {
        return BufferCtor.concat(chunks).toString("latin1");
      }
      if (state.encoding === "hex") return BufferCtor.concat(chunks).toString("hex");
      if (state.encoding === "base64") return BufferCtor.concat(chunks).toString("base64");
      return BufferCtor.concat(chunks).toString("utf8");
    }

    /**
     * The `_read` hook. A source that pushes synchronously from inside it
     * must not re-enter `read`, so the call is bracketed by a flag and
     * any chunk it produced is drained afterwards.
     */
    __pull() {
      if (this.__pulling) return;
      this.__pulling = true;
      try {
        this._read(this._readableState.highWaterMark);
      } finally {
        this.__pulling = false;
      }
      if (readableOf(this).flowing === true) this.__drain();
    }

    push(chunk, encoding) {
      const state = readableOf(this);
      if (state.destroyed) return false;
      if (chunk === null) {
        // The end of the readable half. Marking it is all `push` does —
        // the `end` event is emitted by whatever drains next, which is
        // node's arrangement and not an event `push` may emit on its own:
        // a socket is pushed `null` from a transport callback, and a
        // listener attached in the handler that called `write()` has to
        // still be there when the event goes out.
        //
        // `flowing === false` means somebody is reading with `read()` or
        // has asked for `'readable'`, and node holds the `end` back for
        // them rather than emitting it into a stream nobody is flowing.
        state.ended = true;
        if (state.flowing !== false) {
          if (state.buffer.length > 0) this.__drain();
          else if (!state.endEmitted) {
            state.endEmitted = true;
            state.flowing = false;
            this.emit("end");
            this.__pi_maybe_destroy();
          }
        }
        return false;
      }
      if (state.objectMode) {
        if (typeof chunk === "string") chunk = BufferCtor.from(chunk);
        state.buffer.push(chunk);
        state.length += 1;
      } else {
        if (typeof chunk === "string") chunk = BufferCtor.from(chunk, encoding || "utf8");
        else if (!(chunk instanceof Uint8Array)) chunk = BufferCtor.from(chunk);
        state.buffer.push(chunk);
        state.length += chunk.length;
      }
      if (state.flowing === true) this.__drain();
      return state.length < state.highWaterMark;
    }

    unshift(chunk) {
      const state = readableOf(this);
      const value = state.objectMode || typeof chunk === "string" ? chunk : BufferCtor.from(chunk);
      state.buffer.unshift(value);
      state.length += state.objectMode ? 1 : value.length;
      return true;
    }

    __drain() {
      const state = readableOf(this);
      if (state.flowing !== true || state.destroyed) return;
      // With nobody listening, return **without** clearing `flowing`.
      // `flowing` records that the readable was asked to flow, and
      // `isPaused()` reads it: measured on node v24.16.0,
      // `socket.resume(); socket.isPaused()` is `false` even on a socket
      // with no `data` listener, because `resume()` only sets
      // `flowing = !readableListening`. Clearing it here answered `true` for
      // a call that had just been made, which is the one thing
      // `isPaused()` exists to report. Nothing is lost by returning early:
      // the buffer stays buffered, and `on("data")` above sets `flowing`
      // and calls back in.
      if (this.listenerCount("data") === 0) return;
      while (state.buffer.length > 0 && !state.destroyed) {
        const chunk = state.buffer.shift();
        state.length -= state.objectMode ? 1 : chunk.length;
        const value = state.encoding ? this.__decode([chunk]) : chunk;
        this.emit("data", value);
      }
      if (state.buffer.length === 0 && state.ended && !state.endEmitted) {
        state.endEmitted = true;
        state.flowing = false;
        this.emit("end");
        this.__pi_maybe_destroy();
      }
    }


    on(type, listener) {
      super.on(type, listener);
      if (String(type) === "data") {
        readableOf(this).flowing = true;
        this.__pull();
        this.__drain();
      } else if (String(type) === "readable") {
        readableOf(this).flowing = false;
      }
      return this;
    }

    addListener(type, listener) {
      return this.on(type, listener);
    }

    once(type, listener) {
      if (String(type) === "data") {
        const state = readableOf(this);
        state.flowing = true;
        this.__pull();
        this.__drain();
      }
      return super.once(type, listener);
    }

    prependListener(type, listener) {
      if (String(type) === "data") this.on(type, listener);
      return super.prependListener(type, listener);
    }

    /**
     * `pipe` wires the two flow-control edges and nothing else: `data`
     * into `write`, `end` into `end`, `drain` back into `resume`, and
     * `error` on the source onto `unpipe` so a half-written destination
     * is not left dangling.
     */
    pipe(dest, options) {
      const opts = options || {};
      const source = this;
      const state = readableOf(source);

      function ondata(chunk) {
        let ok;
        try {
          ok = dest.write(chunk);
        } catch (error) {
          source.unpipe(dest);
          throw error;
        }
        if (ok === false) source.pause();
      }

      function onend() {
        if (opts.end !== false) dest.end();
      }

      function onerror(error) {
        unpipe();
        if (Emitter.listenerCount(dest, "error") === 0) dest.emit("error", error);
      }

      function ondrain() {
        source.resume();
      }

      /**
       * The destination's half of `unpipe`. It takes the destination's own
       * listeners off as well: `unpipe()` alone only removes the source's,
       * and a `drain` handler left behind would call `resume()` on a source
       * that is no longer piping anywhere.
       */
      function onpipe() {
        if (typeof dest.removeListener === "function") {
          dest.removeListener("unpipe", onpipe);
          dest.removeListener("drain", ondrain);
        }
        unpipe();
      }

      function unpipe() {
        source.removeListener("data", ondata);
        source.removeListener("end", onend);
        source.removeListener("error", onerror);
        if (typeof dest.unpipe === "function") dest.unpipe(source);
      }

      // Order matters, and it is the order node uses. Attaching the `data`
      // listener is what starts the flow, and a source whose `_read` pushes
      // synchronously runs to its own `end` from inside that very call — so
      // `end` and the destination's `drain` handler have to be on *first*.
      // Attaching `data` first lost the `end`: it fired before `onend`
      // existed, the destination was never ended, and the pipeline waited
      // forever on a sink that could not finish.
      source.on("end", onend);
      source.on("error", onerror);
      if (typeof dest.on === "function") {
        dest.on("unpipe", onpipe);
        dest.on("drain", ondrain);
      }
      if (dest.readable === true && typeof dest.resume === "function") {
        // A paused destination stays paused until it says otherwise.
        dest.resume();
      }
      source.on("data", ondata);
      source.resume();
      return dest;
    }

    unpipe(dest) {
      if (dest === undefined) this.emit("unpipe");
      return this;
    }

    _read() {}

    [Symbol.asyncIterator]() {
      const self = this;
      return {
        next() {
          return new Promise(function (resolve) {
            function onread() {
              const chunk = self.read();
              if (chunk !== null) {
                cleanup();
                resolve({ value: chunk, done: false });
              }
            }
            function onend() {
              cleanup();
              resolve({ value: undefined, done: true });
            }
            function onerror(error) {
              cleanup();
              resolve(Promise.reject(error));
            }
            function cleanup() {
              self.removeListener("readable", onread);
              self.removeListener("end", onend);
              self.removeListener("error", onerror);
            }
            self.on("readable", onread);
            self.once("end", onend);
            self.once("error", onerror);
            onread();
          });
        },
        return() {
          return Promise.resolve({ value: undefined, done: true });
        },
      };
    }
  }

  // `Function.prototype[Symbol.hasInstance]`, captured before
  // `Writable[Symbol.hasInstance]` is replaced below, because the
  // replacement has to keep answering the ordinary question too.
  const writableHasInstance = Function.prototype[Symbol.hasInstance];

  class Writable extends Stream {
    constructor(options) {
      super(options);
      const opts = options || {};
      writableOf(this).objectMode = Boolean(
        (opts.objectMode) || (opts.writableObjectMode),
      );
      if (opts.decodeStrings !== false) writableOf(this).decodeStrings = true;
      else writableOf(this).decodeStrings = false;
      // Node's `write` / `final` options. Without them
      // `new Writable({ write(chunk, enc, cb) { sink.push(chunk); cb(); } })`
      // — the most common way to make a sink — fell through to the base
      // `_write`, which accepts and *discards*. That is a silent wrong
      // result rather than a failure: the pipeline finished cleanly and the
      // bytes were gone.
      if (typeof opts.write === "function") this._write = opts.write;
      if (typeof opts.final === "function") this._final = opts.final;
    }

    get writable() {
      const state = writableOf(this);
      return !state.destroyed && !state.finished && !state.ending;
    }

    get writableEnded() {
      return writableOf(this).finished;
    }

    get writableFinished() {
      return writableOf(this).finished;
    }

    get writableLength() {
      return writableOf(this).length;
    }

    get writableObjectMode() {
      return writableOf(this).objectMode;
    }

    get writableHighWaterMark() {
      return writableOf(this).highWaterMark;
    }

    write(chunk, encoding, callback) {
      const state = writableOf(this);
      if (state.destroyed) {
        // Measured on node v24.16.0: `s.destroy(); s.write(chunk)` returns
        // `false` and leaves `s.errored` as `null` — nothing is emitted.
        // Node's `errorOrDestroy` returns early when either half is already
        // destroyed, and the early return matters: an `emit("error")` here
        // reaches an `EventEmitter` with no listener, which *throws*, and a
        // throw from inside a `write` the caller wrote to be a no-op turns a
        // teardown pattern that works on Node into an exception here.
        return false;
      }
      if (state.ending) {
        this.emit("error", new Error("write after end"));
        return false;
      }
      let cb = callback;
      if (typeof encoding === "function") {
        cb = encoding;
        encoding = null;
      }
      let value = chunk;
      if (!state.objectMode && state.decodeStrings !== false && typeof value === "string") {
        value = BufferCtor.from(value, encoding || "utf8");
      }
      if (state.corked > 0) {
        state.buffered.push({ chunk: value, encoding: encoding, callback: cb });
        state.length += state.objectMode ? 1 : value.length;
        return state.length < state.highWaterMark;
      }
      this.__write(value, encoding, cb);
      return state.length < state.highWaterMark;
    }

    __write(chunk, encoding, callback) {
      const self = this;
      const state = writableOf(this);
      let called = false;
      function done(error) {
        if (called) return;
        called = true;
        state.length -= state.objectMode ? 1 : chunkLength(state, chunk);
        if (error) {
          state.errored = error;
          self.emit("error", error);
        }
        if (typeof callback === "function") callback(error);
      }
      try {
        if (typeof this._write === "function") {
          this._write(chunk, encoding, done);
        } else {
          // Node's base `Writable` accepts and discards, which is what a
          // sink with no `_write` does.
          done(null);
        }
      } catch (error) {
        done(error);
      }
    }

    cork() {
      writableOf(this).corked += 1;
    }

    uncork() {
      const state = writableOf(this);
      if (state.corked > 0) state.corked -= 1;
      if (state.corked > 0) return;
      const queued = state.buffered.splice(0, state.buffered.length);
      for (const entry of queued) this.__write(entry.chunk, entry.encoding, entry.callback);
    }

    end(chunk, encoding, callback) {
      const state = writableOf(this);
      if (state.ending) {
        this.emit("error", new Error("write after end"));
        return this;
      }
      if (chunk !== undefined && chunk !== null) this.write(chunk, encoding, callback);
      else if (typeof encoding === "function") encoding();
      else if (typeof callback === "function") callback();
      state.ending = true;
      this.uncork();
      if (typeof this._final === "function") {
        let called = false;
        try {
          this._final(function (error) {
            if (called) return;
            called = true;
            if (error) this.emit("error", error);
            state.finished = true;
            state.ending = false;
            this.emit("finish");
            if (typeof this._finalFlush === "function") this._finalFlush();
            // `close` is the destroy's event and the destroy is
            // `autoDestroy`'s decision, because on a duplex the read half
            // may still be open: a socket that has ended its write side
            // is not closed until the peer answers. Emitting `close` from
            // here instead reported the close before it happened and then
            // reported it again when the transport confirmed it, so a
            // `once("close")` handler ran against a socket that was still
            // open.
            this.__pi_maybe_destroy();
          }.bind(this));
        } catch (error) {
          this.emit("error", error);
          state.finished = true;
          this.emit("finish");
        }
      } else {
        state.finished = true;
        this.emit("finish");
      }
      return this;
    }

    destroy(error) {
      const state = writableOf(this);
      if (state.destroyed) return this;
      state.destroyed = true;
      // `error` before `close`, which is node's order and the order a
      // teardown handler depends on: a `close` listener that reads
      // `socket.errored` has to find the error already there.
      if (error) {
        state.errored = error;
        this.emit("error", error);
      }
      this.emit("close");
      return this;
    }

    _write(chunk, encoding, callback) {
      callback(null);
    }

    _final(callback) {
      callback(null);
    }

    [Symbol.asyncIterator]() {
      const self = this;
      return {
        next() {
          return new Promise(function (resolve, reject) {
            function ondrain() {
              cleanup();
              resolve({ value: undefined, done: true });
            }
            function onfinish() {
              cleanup();
              resolve({ value: undefined, done: true });
            }
            function onerror(error) {
              cleanup();
              reject(error);
            }
            function cleanup() {
              self.removeListener("drain", ondrain);
              self.removeListener("finish", onfinish);
              self.removeListener("error", onerror);
            }
            self.once("finish", onfinish);
            self.once("error", onerror);
            if (self.writableFinished) onfinish();
          });
        },
        return() {
          return Promise.resolve({ value: undefined, done: true });
        },
      };
    }
  }

  function chunkLength(state, chunk) {
    if (state.objectMode) return 1;
    if (typeof chunk === "string") return chunk.length;
    if (chunk && typeof chunk.length === "number") return chunk.length;
    return 0;
  }

  class Duplex extends Readable {
    constructor(options) {
      super(options);
      const opts = options || {};
      writableOf(this).objectMode = Boolean(opts.objectMode || opts.writableObjectMode);
      // The same constructor options `Writable` takes, for the same reason:
      // a `Duplex` built from options with an `_write` that does not exist
      // discards whatever is written to it.
      if (typeof opts.write === "function") this._write = opts.write;
      if (typeof opts.final === "function") this._final = opts.final;
    }

    get writable() {
      const state = writableOf(this);
      return !state.destroyed && !state.finished && !state.ending;
    }

    get writableEnded() {
      return writableOf(this).finished;
    }

    get writableFinished() {
      return writableOf(this).finished;
    }

    get writableLength() {
      return writableOf(this).length;
    }

    get writableObjectMode() {
      return writableOf(this).objectMode;
    }

    get writableHighWaterMark() {
      return writableOf(this).highWaterMark;
    }

    write(chunk, encoding, callback) {
      return Writable.prototype.write.call(this, chunk, encoding, callback);
    }

    end(chunk, encoding, callback) {
      return Writable.prototype.end.call(this, chunk, encoding, callback);
    }

    cork() {
      Writable.prototype.cork.call(this);
    }

    uncork() {
      Writable.prototype.uncork.call(this);
    }
  }

  // The writable half, mixed in the way node mixes it in: `Duplex`
  // extends `Readable`, so `Writable.prototype`'s own members are not
  // anywhere in its chain, and the delegating methods above are not enough
  // on their own. `write()` ends at `this.__write`, which is not a
  // function on a `Duplex` that has not been given one -- so every write
  // to a duplex died with "not a function" before reaching the subclass's
  // own `_write`. Copying the descriptors brings those across rather than
  // reimplementing the machinery.
  //
  // `constructor` is skipped, and so is anything already reachable on
  // `Duplex.prototype` -- directly or through `Readable`. That guard is
  // what keeps `Readable`'s `destroy` and `[Symbol.asyncIterator]` in
  // place: on a duplex the readable half is the one an extension calls,
  // and shadowing it with the writable half's would break the read side
  // to fix the write side.
  for (const name of Object.getOwnPropertyNames(Writable.prototype)) {
    if (name === "constructor" || name in Duplex.prototype) continue;
    const descriptor = Object.getOwnPropertyDescriptor(Writable.prototype, name);
    if (descriptor) Object.defineProperty(Duplex.prototype, name, descriptor);
  }

  // `duplex instanceof Writable` is `true`, and it has to be: measured on
  // node v24.16.0, so is `net.Socket`'s, even though the visible chain of
  // a duplex is `Duplex → Readable → Stream` and does not contain
  // `Writable.prototype` at all. Node answers it with a
  // `Symbol.hasInstance` on `Writable` rather than a second inheritance
  // chain, and so does this -- the ordinary walk is kept for the ordinary
  // case, because a `hasInstance` that forgot it would make
  // `writable instanceof Writable` false.
  Object.defineProperty(Writable, Symbol.hasInstance, {
    value(instance) {
      return writableHasInstance.call(Writable, instance) || instance instanceof Duplex;
    },
  });

  /**
   * `Transform`: the Node shape, and the reason a subclass only has to
   * implement `_transform`.
   *
   * The wiring below is the whole contract, and it is worth stating because
   * getting it wrong is invisible until a subclass exists. A subclass's
   * `_transform(chunk, encoding, callback)` is called with a callback that
   * takes **two** arguments: `callback(error, data)` pushes `data` down the
   * readable side and *then* releases the write side. A subclass that
   * receives the write side's own callback instead sees its output silently
   * dropped, because that callback only accepts an error.
   *
   * So the wrapper lives here, in `_read`, and not in `_transform`: putting
   * it in `_transform` means a subclass that overrides `_transform` — which
   * every `Transform` in the ecosystem does — replaces the wrapper along
   * with the hook. `PassThrough` and `zlib`'s codecs are both that subclass.
   */
  class Transform extends Duplex {
    constructor(options) {
      super(options);
      const opts = options || {};
      this._transformState = { transforming: false, callback: null };
      // Node's `transform` / `flush` options, which are how a codec is
      // written without a subclass. `_flush` is intentionally not defined on
      // the prototype — `_final` feature-detects it — so assigning it here
      // is what turns the trailer on.
      if (typeof opts.transform === "function") this._transform = opts.transform;
      if (typeof opts.flush === "function") this._flush = opts.flush;
    }

    /**
     * The default transform: the identity.
     *
     * Node's base is the identity rather than an error, so `new Transform()`
     * is a stream that passes bytes through. This also removes a recursion
     * that was here before: the base used to call `this._transform`, which
     * for a subclass is the subclass's hook being called with the base's
     * arguments, and for the base itself was infinite.
     */
    _transform(chunk, encoding, callback) {
      callback(null, chunk);
    }

    _read(size) {
      if (this._writechunk == null || this._writecb == null) {
        // No chunk is waiting, so there is nothing to transform. `_read` is
        // a *demand* signal — the readable side wants more bytes — and a
        // `Transform` satisfies that demand by pushing, never by calling
        // `_transform` with a size. Calling it anyway handed a subclass's
        // hook a number where it expected `(chunk, encoding, callback)`, so
        // every `Transform` subclass in this host failed on its first
        // `read` with "callback is not a function".
        return;
      }
      const self = this;
      const chunk = this._writechunk;
      const encoding = this._writeencoding;
      const release = this._writecb;
      this._writechunk = null;
      this._writecb = null;
      this._transformState.transforming = true;
      const done = function (error, data) {
        if (self._transformState.callback !== done) return;
        self._transformState.transforming = false;
        self._transformState.callback = null;
        if (error) {
          release(error);
          return;
        }
        if (data != null) self.push(data);
        release(null);
      };
      this._transformState.callback = done;
      try {
        this._transform(chunk, encoding, done);
      } catch (error) {
        this._transformState.transforming = false;
        this._transformState.callback = null;
        release(error);
      }
    }

    _write(chunk, encoding, callback) {
      this._writechunk = chunk;
      this._writeencoding = encoding;
      this._writecb = callback;
      if (!this._transformState.transforming) this._read(readableOf(this).highWaterMark);
    }

    /**
     * The write half finishing is also the read half finishing.
     *
     * On a duplex the two halves end independently — a socket that has ended
     * its write side is not closed until the peer answers — but every byte a
     * `Transform` will ever produce came from a write, so once `_flush` has
     * run there is nothing more coming and the readable side has to be told
     * so with `push(null)`. Without it the read half stayed open forever and
     * a consumer awaiting `'end'` waited until its timeout: the `'finish'`
     * event arrived and nothing else ever did.
     */
    _final(callback) {
      const self = this;
      if (typeof this._flush !== "function") {
        this.push(null);
        callback(null);
        return;
      }
      let called = false;
      const done = function (error, data) {
        if (called) return;
        called = true;
        if (error) {
          callback(error);
          return;
        }
        // `_flush` reports its last output the same way `_transform` does —
        // `callback(null, data)` — and for a codec that output is the
        // trailer. Dropping it produced a stream that ended cleanly and was
        // missing the bytes that make it a valid gzip: the readable side
        // signalled `'end'`, and everything that read those bytes afterwards
        // reported "unexpected end of file".
        if (data != null) self.push(data);
        self.push(null);
        callback(null);
      };
      try {
        this._flush(done);
      } catch (error) {
        done(error);
      }
    }
  }

  class PassThrough extends Transform {
    _transform(chunk, encoding, callback) {
      callback(null, chunk);
    }
  }

  // Node exposes these as properties on the constructors; code feature-
  // detects with them, so their absence reads as "old Node".
  Readable.from = function (source, options) {
    const out = new Readable(Object.assign({ objectMode: true, read() {} }, options || {}));
    (async function () {
      try {
        for await (const chunk of source) out.push(chunk);
        out.push(null);
      } catch (error) {
        out.destroy(error);
      }
    })();
    return out;
  };
  Writable.from = function (source, options) {
    const out = new Writable(Object.assign({}, options || {}));
    out._write = function (chunk, encoding, callback) {
      Promise.resolve(source.next ? source.next() : undefined).then(
        function (result) {
          if (result && result.done) out.end();
          else callback(null);
        },
        function (error) { callback(error); },
      );
    };
    return out;
  };
  Duplex.from = Writable.from;
  Transform.from = function () {
    throw new Error("Transform.from is not supported in the pi extension host");
  };

  /**
   * `finished(stream[, options][, callback])` — settle when the stream is
   * done.
   *
   * Node reports the end of a stream with `end` (readable half), `finish`
   * (writable half) or `close` (a stream that emits neither), and reports a
   * failure with `error`. This is the primitive `pipeline` is built from,
   * so it is implemented rather than left a thrower: a `pipeline` that
   * could not tell when its tail was done would either resolve before the
   * last byte was written or hang forever, and both are worse than an
   * honest gap.
   *
   * The resolve-on-first-of-`end`/`finish`/`close` rule is a simplification
   * of node's per-half accounting, which tracks both halves of a duplex and
   * waits for both. Every consumer in the npm tree that reaches this
   * function (`hono`, `pi-lens`, `pi-subagents`) awaits a channel that is
   * either a reader or a writer, never both, and for those the first event
   * is the correct one.
   *
   * The return value deviates from node in one visible way: node's callback
   * form returns a cleanup function, and this always returns the promise.
   * Code that discards the return value — every caller found — is
   * unaffected.
   */
  function finished(stream, options, callback) {
    if (typeof options === "function") {
      callback = options;
      options = null;
    }
    const opts = options || {};
    const promise = new Promise(function (resolve, reject) {
      if (!stream || typeof stream.on !== "function") {
        reject(new TypeError("stream.finished: argument is not a stream"));
        return;
      }
      let settled = false;
      let detach = function () {};
      const settle = function (fn, value) {
        if (settled) return;
        settled = true;
        detach();
        fn(value);
      };
      const onEnd = function () { settle(resolve); };
      const onFinish = function () { settle(resolve); };
      const onClose = function () { settle(resolve); };
      const onError = function (error) { settle(reject, error); };
      detach = function () {
        if (opts.readable !== false) stream.removeListener("end", onEnd);
        if (opts.writable !== false) stream.removeListener("finish", onFinish);
        stream.removeListener("close", onClose);
        stream.removeListener("error", onError);
      };
      stream.once("error", onError);
      if (opts.readable !== false) stream.once("end", onEnd);
      if (opts.writable !== false) stream.once("finish", onFinish);
      stream.once("close", onClose);
      // A stream that was already done before the listener went on never
      // emits again, so its state has to be read rather than awaited.
      // `pipeline` reaches this whenever a source finishes synchronously on
      // the `pipe()` that started the chain.
      if (stream.errored) settle(reject, stream.errored);
      else if (stream.readableEnded === true || stream.writableFinished === true) settle(resolve);
      else if (stream.destroyed === true || stream.closed === true) settle(resolve);
    });
    if (typeof callback === "function") {
      promise.then(function () { callback(null); }, function (error) { callback(error); });
    }
    return promise;
  }

  /**
   * `pipeline(...streams[, callback])` — chain the streams and settle when
   * the tail is done.
   *
   * Node ships two shapes and this serves both: `stream.pipeline` takes a
   * trailing callback and returns the destination, `stream/promises` returns
   * a promise. The callback is therefore optional and the return value
   * follows its presence.
   *
   * The error behaviour is the part worth stating. When any stream in the
   * chain fails, node destroys *every* stream, so a source is not left
   * pushing into a dead transform. That teardown happens here, after the
   * listeners come off, so destroying a stream cannot re-enter this
   * function through the same error it is already handling.
   */
  function pipeline(...args) {
    let callback = null;
    if (typeof args[args.length - 1] === "function") callback = args.pop();
    const streams = args;
    const last = streams[streams.length - 1];
    const promise = new Promise(function (resolve, reject) {
      if (streams.length < 2) {
        reject(new Error("stream.pipeline requires at least two streams"));
        return;
      }
      let settled = false;
      const handlers = [];
      const detach = function () {
        for (const entry of handlers) entry[0].removeListener("error", entry[1]);
        handlers.length = 0;
      };
      // The failure is delivered once, to the pipeline's own caller, so the
      // other streams are torn down *without* it. Re-emitting it on each
      // one instead cascades back through `pipe`'s error relay, which
      // re-emits onto a destination whose listeners have just been removed
      // and throws out of the middle of the teardown.
      const destroyAll = function () {
        for (const stream of streams) {
          if (stream && typeof stream.destroy === "function" && !stream.destroyed) {
            try {
              stream.destroy();
            } catch (ignored) {
              // Teardown is best-effort: the chain is already failing, and a
              // second throw out of `destroy` must not replace the real
              // error the caller is about to receive.
            }
          }
        }
      };
      const onError = function (error) {
        if (settled) return;
        settled = true;
        detach();
        destroyAll();
        reject(error);
      };
      for (const stream of streams) {
        if (stream && typeof stream.on === "function") {
          stream.on("error", onError);
          handlers.push([stream, onError]);
        }
      }
      try {
        for (let index = 0; index < streams.length - 1; index += 1) {
          streams[index].pipe(streams[index + 1]);
        }
      } catch (error) {
        onError(error);
        return;
      }
      finished(last).then(function () {
        if (settled) return;
        settled = true;
        detach();
        resolve();
      }, onError);
    });
    if (callback) {
      promise.then(function () { callback(null); }, function (error) { callback(error); });
      return last;
    }
    return promise;
  }

  const mod = {
    Stream: Stream,
    Readable: Readable,
    Writable: Writable,
    Duplex: Duplex,
    Transform: Transform,
    PassThrough: PassThrough,
    // `pipeline` and `finished` are real, and `node:stream/promises` reuses
    // them. `addAbortSignal` remains a documented gap: it hangs an abort
    // listener off a *process-wide* registry, which this host has no
    // equivalent of.
    pipeline: pipeline,
    finished: finished,
    addAbortSignal: function addAbortSignal() {
      throw new Error("stream.addAbortSignal is not implemented by the pi extension host");
    },
    getDefaultHighWaterMark: function getDefaultHighWaterMark() {
      return HIGH_WATER_MARK;
    },
    isDisturbed: function isDisturbed() {
      return false;
    },
    // The four state probes. They read the stream's own accessors rather
    // than a copy of the flags, so a stream this module did not construct —
    // one that came back from `fs.createReadStream`, say — answers as
    // truthfully as one it did.
    isDestroyed: function isDestroyed(stream) {
      return stream !== null && stream !== undefined && stream.destroyed === true;
    },
    isErrored: function isErrored(stream) {
      return stream !== null && stream !== undefined && stream.errored != null;
    },
    isReadable: function isReadable(stream) {
      if (stream === null || stream === undefined) return false;
      if (typeof stream.readable !== "boolean") return false;
      if (stream.destroyed === true) return false;
      if (stream.readableEnded === true) return false;
      return stream.readable !== false;
    },
    destroy: function destroy(stream, error) {
      // Node's module-level `destroy` is `stream.destroy(error)` with a
      // TypeError for a receiver that has none, because a silent no-op here
      // would turn a teardown bug into a leak.
      if (stream === null || stream === undefined || typeof stream.destroy !== "function") {
        throw new TypeError(
          'The "stream" argument must be an instance of stream.Stream. Received ' +
            (stream === null ? "null" : typeof stream),
        );
      }
      return error === undefined ? stream.destroy() : stream.destroy(error);
    },
    getDefaultAutoDestroy: function getDefaultAutoDestroy() {
      return true;
    },
  };
  // `node:stream` is CommonJS in Node, so the ESM default export is
  // `module.exports` — the same interop shape the other facades use.
  mod.default = mod;
  return mod;
})();

globalThis.__pi_virtual_modules["node:stream"] = __pi_stream_module;
globalThis.__pi_virtual_modules["stream"] = __pi_stream_module;

// ---------------------------------------------------------------------------
// `node:stream/promises` — the promise form of the two helpers above.
//
// It shares this fragment rather than carrying its own because the two
// modules *are* the same code: `stream/promises.pipeline` and
// `stream.pipeline` differ only in whether the callback is supplied, which
// `pipeline` already handles. The consumers that need it are concrete:
// `hono/dist/adapter/aws-lambda/handler.js` and
// `pi-lens/dist/clients/gzip-stage-write.js` import `pipeline`, and
// `pi-subagents/src/runs/shared/external-cli-runner.js` imports `finished`.
// ---------------------------------------------------------------------------
const __pi_stream_promises_module = {
  pipeline: __pi_stream_module.pipeline,
  finished: __pi_stream_module.finished,
};
__pi_stream_promises_module.default = __pi_stream_promises_module;
globalThis.__pi_virtual_modules["node:stream/promises"] = __pi_stream_promises_module;
globalThis.__pi_virtual_modules["stream/promises"] = __pi_stream_promises_module;
