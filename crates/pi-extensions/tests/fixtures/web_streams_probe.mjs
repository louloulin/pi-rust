// The Web Streams differential probe (plan W7).
//
// One shape with node: every value here is a leaf the host either matches
// or is recorded as a named divergence for. What is *not* probed is the
// queue discipline — this asks "what does a stream answer", not "how many
// chunks did it hold", because the second question has no single node
// answer (a `pull` that never settles changes it) and a gate that pinned
// it would be pinning an accident.
//
// Three rules the first reading of the spec gets wrong are pinned here on
// purpose, because an implementation that gets them right by accident
// still gets them right after the next refactor only if they are written
// down:
//
//   * `close()` keeps the queue. `enqueue("a"); enqueue("b"); close()`
//     reads back `"a"` and `"b"`.
//   * A chunk keeps its identity. `(await reader.read()).value === o`.
//   * `highWaterMark` is a double: `2.7` survives, `Infinity` is legal,
//     `NaN` is a `RangeError`, and `desiredSize` may go negative.

const out = {};
const t = (name, fn) => {
  try {
    out[name] = fn();
  } catch (e) {
    out[name] = { __throw: describeError(e) };
  }
};
const ta = async (name, fn) => {
  try {
    out[name] = await fn();
  } catch (e) {
    out[name] = { __throw: describeError(e) };
  }
};

/** A throwable as a stable leaf, so a message change is a diff not a crash. */
function describeError(e) {
  if (e === null || typeof e !== "object") return String(e);
  const ctor = e.constructor ? e.constructor.name : null;
  const name = typeof e.name === "string" ? e.name : null;
  const message = typeof e.message === "string" ? e.message : null;
  return [ctor, name, message].filter((x) => x !== null).join(" | ");
}

/** `Object.getOwnPropertyNames`, which the shape rows compare. */
function protoKeys(ctor) {
  return Object.getOwnPropertyNames(ctor.prototype).sort();
}

// -- shape -----------------------------------------------------------------
export async function probe() {
  t("shape", () => ({
    ctorLengths: {
      rs: ReadableStream.length,
      ws: WritableStream.length,
      ts: TransformStream.length,
      cqs: CountQueuingStrategy.length,
      blqs: ByteLengthQueuingStrategy.length,
    },
    keys: {
      rs: protoKeys(ReadableStream),
      rd: protoKeys(ReadableStreamDefaultReader),
      rdc: protoKeys(ReadableStreamDefaultController),
      ws: protoKeys(WritableStream),
      wr: protoKeys(WritableStreamDefaultWriter),
      wdc: protoKeys(WritableStreamDefaultController),
      ts: protoKeys(TransformStream),
      tsdc: protoKeys(TransformStreamDefaultController),
      cqs: protoKeys(CountQueuingStrategy),
      blqs: protoKeys(ByteLengthQueuingStrategy),
    },
    tags: {
      rs: ReadableStream.prototype[Symbol.toStringTag],
      rd: ReadableStreamDefaultReader.prototype[Symbol.toStringTag],
      rdc: ReadableStreamDefaultController.prototype[Symbol.toStringTag],
      ws: WritableStream.prototype[Symbol.toStringTag],
      wr: WritableStreamDefaultWriter.prototype[Symbol.toStringTag],
      wdc: WritableStreamDefaultController.prototype[Symbol.toStringTag],
      ts: TransformStream.prototype[Symbol.toStringTag],
      tsdc: TransformStreamDefaultController.prototype[Symbol.toStringTag],
      cqs: CountQueuingStrategy.prototype[Symbol.toStringTag],
      blqs: ByteLengthQueuingStrategy.prototype[Symbol.toStringTag],
    },
    arity: {
      getReader: ReadableStream.prototype.getReader.length,
      cancel: ReadableStream.prototype.cancel.length,
      pipeTo: ReadableStream.prototype.pipeTo.length,
      pipeThrough: ReadableStream.prototype.pipeThrough.length,
      tee: ReadableStream.prototype.tee.length,
      values: ReadableStream.prototype.values.length,
      read: ReadableStreamDefaultReader.prototype.read.length,
      getWriter: WritableStream.prototype.getWriter.length,
      write: WritableStreamDefaultWriter.prototype.write.length,
      enqueue: ReadableStreamDefaultController.prototype.enqueue.length,
    },
    valuesIsAsyncIterator:
      ReadableStream.prototype.values === ReadableStream.prototype[Symbol.asyncIterator],
    writableHasAsyncIterator: typeof WritableStream.prototype[Symbol.asyncIterator],
    present: {
      rs: typeof globalThis.ReadableStream,
      rdc: typeof globalThis.ReadableStreamDefaultController,
      ts: typeof globalThis.TransformStream,
      cqs: typeof globalThis.CountQueuingStrategy,
      blqs: typeof globalThis.ByteLengthQueuingStrategy,
    },
  }));

  // -- strategies ------------------------------------------------------------
  t("strategies", () => {
    const rows = {};
    for (const [name, ctor, fallback] of [
      ["count", CountQueuingStrategy, 1],
      ["byte", ByteLengthQueuingStrategy, 0],
    ]) {
      rows[name + "NoArg"] = (() => {
        try {
          return new ctor().highWaterMark;
        } catch (e) {
          return { __throw: describeError(e) };
        }
      })();
      rows[name + "Empty"] = (() => {
        try {
          return new ctor({}).highWaterMark;
        } catch (e) {
          return { __throw: describeError(e) };
        }
      })();
      rows[name + "Mark"] = [
        new ctor({ highWaterMark: 4 }).highWaterMark,
        new ctor({ highWaterMark: 2.7 }).highWaterMark,
        new ctor({ highWaterMark: NaN }).highWaterMark,
        new ctor({ highWaterMark: -1 }).highWaterMark,
        new ctor({ highWaterMark: "3" }).highWaterMark,
        new ctor({ highWaterMark: undefined }).highWaterMark,
      ];
      void fallback;
    }
    rows.countSize = new CountQueuingStrategy({ highWaterMark: 1 }).size("x");
    rows.byteSizeU8 = new ByteLengthQueuingStrategy({ highWaterMark: 1 }).size(new Uint8Array(3));
    rows.byteSizeStr = new ByteLengthQueuingStrategy({ highWaterMark: 1 }).size("abcd");
    return rows;
  });

  // -- high water marks ------------------------------------------------------
  t("highWaterMark", () => {
    const rows = {};
    for (const [name, mark] of [
      ["default", undefined],
      ["fraction", 2.7],
      ["infinity", Infinity],
      ["string", "3"],
      ["nullMark", null],
    ]) {
      rows[name] = (() => {
        let desired;
        try {
          new ReadableStream(
            {
              start(c) {
                desired = c.desiredSize;
              },
            },
            mark === undefined ? undefined : { highWaterMark: mark },
          );
          return desired;
        } catch (e) {
          return { __throw: describeError(e) };
        }
      })();
    }
    rows.nan = (() => {
      try {
        new ReadableStream({}, { highWaterMark: NaN });
        return "made";
      } catch (e) {
        return { __throw: describeError(e) };
      }
    })();
    rows.negative = (() => {
      try {
        new ReadableStream({}, { highWaterMark: -1 });
        return "made";
      } catch (e) {
        return { __throw: describeError(e) };
      }
    })();
    rows.negInfinity = (() => {
      try {
        new ReadableStream({}, { highWaterMark: -Infinity });
        return "made";
      } catch (e) {
        return { __throw: describeError(e) };
      }
    })();
    return rows;
  });

  // -- desiredSize -----------------------------------------------------------
  t("desiredSize", () => {
    let c;
    const rows = {};
    new ReadableStream(
      {
        start(x) {
          c = x;
        },
      },
      { highWaterMark: 4 },
    );
    rows.sequence = [c.desiredSize];
    c.enqueue("a");
    rows.sequence.push(c.desiredSize);
    c.enqueue("b");
    rows.sequence.push(c.desiredSize);
    c.close();
    rows.sequence.push(c.desiredSize);
    return rows;
  });
  t("desiredClosedNonEmpty", () => {
    let c;
    new ReadableStream(
      {
        start(x) {
          c = x;
          c.enqueue("a");
          c.enqueue("b");
        },
      },
      { highWaterMark: 4 },
    );
    c.close();
    return c.desiredSize;
  });
  t("desiredAfterError", () => {
    let c;
    new ReadableStream({
      start(x) {
        c = x;
        c.error(new Error("e"));
      },
    });
    return c.desiredSize === null ? "null" : typeof c.desiredSize;
  });
  t("desiredNegative", () => {
    let c;
    new ReadableStream(
      {
        start(x) {
          c = x;
        },
      },
      { size: () => 5, highWaterMark: 1 },
    );
    c.enqueue("a");
    return c.desiredSize;
  });
  t("sizeRefusals", () => {
    const rows = {};
    for (const [name, size] of [
      ["nan", () => NaN],
      ["infinite", () => Infinity],
      ["negative", () => -3],
    ]) {
      let c;
      new ReadableStream(
        {
          start(x) {
            c = x;
          },
        },
        { size, highWaterMark: 4 },
      );
      rows[name] = (() => {
        try {
          c.enqueue("a");
          return c.desiredSize;
        } catch (e) {
          return { __throw: describeError(e) };
        }
      })();
    }
    return rows;
  });
  t("sizeCoerced", () => {
    let c;
    new ReadableStream(
      {
        start(x) {
          c = x;
        },
      },
      { size: () => "3", highWaterMark: 4 },
    );
    c.enqueue("a");
    return c.desiredSize;
  });
  t("sizeThrows", () => {
    let c;
    new ReadableStream(
      {
        start(x) {
          c = x;
        },
      },
      {
        size() {
          throw new Error("boom");
        },
        highWaterMark: 4,
      },
    );
    c.enqueue("a");
    return c.desiredSize;
  });

  // -- refusals --------------------------------------------------------------
  t("enqueueAfterClose", () => {
    let c;
    new ReadableStream({
      start(x) {
        c = x;
      },
    });
    c.close();
    c.enqueue("a");
    return "ok";
  });
  t("closeTwice", () => {
    let c;
    new ReadableStream({
      start(x) {
        c = x;
      },
    });
    c.close();
    c.close();
    return "ok";
  });
  t("errorAfterClose", () => {
    let c;
    new ReadableStream({
      start(x) {
        c = x;
      },
    });
    c.close();
    c.error(new Error("x"));
    return "ok";
  });
  t("controllerCtor", () => new ReadableStreamDefaultController());
  t("readerOnNonStream", () => new ReadableStreamDefaultReader({}));
  t("writerOnNonStream", () => new WritableStreamDefaultWriter({}));
  t("brandGetReader", () => ReadableStream.prototype.getReader.call({}));
  t("brandEnqueue", () => ReadableStreamDefaultController.prototype.enqueue.call({}, "a"));

  // The promise-returning methods *reject* on a bad brand rather than
  // throwing, and node is inconsistent about which is which on purpose: a
  // method with a promise result has already built the promise by the time
  // it can look at `this`. These rows are therefore awaited, and a
  // synchronous throw in this host is exactly the divergence they exist to
  // catch.
  await ta("brandRead", () => ReadableStreamDefaultReader.prototype.read.call({}));
  await ta("brandCancel", () => ReadableStreamDefaultReader.prototype.cancel.call({}));
  await ta("brandValues", () => ReadableStream.prototype.values.call({}));
  await ta("brandPipeTo", () => ReadableStream.prototype.pipeTo.call({}, new WritableStream()));
  await ta("brandWrite", () => WritableStreamDefaultWriter.prototype.write.call({}, "a"));
  await ta("brandClose", () => WritableStreamDefaultWriter.prototype.close.call({}));
  await ta("brandAbort", () => WritableStreamDefaultWriter.prototype.abort.call({}, "x"));
  await ta("brandStreamCancel", () => ReadableStream.prototype.cancel.call({}));
  await ta("brandStreamClose", () => WritableStream.prototype.close.call({}));
  t("nullSource", () => new ReadableStream(null));
  t("nullSink", () => new WritableStream(null));
  t("locked", () => {
    const s = new ReadableStream();
    const w = new WritableStream();
    const a = s.getReader();
    const b = w.getWriter();
    const rows = { rsWhileLocked: s.locked, wsWhileLocked: w.locked };
    rows.rsSecond = (() => {
      try {
        s.getReader();
        return "ok";
      } catch (e) {
        return describeError(e);
      }
    })();
    rows.wsSecond = (() => {
      try {
        w.getWriter();
        return "ok";
      } catch (e) {
        return describeError(e);
      }
    })();
    a.releaseLock();
    b.releaseLock();
    rows.rsAfterRelease = s.locked;
    rows.wsAfterRelease = w.locked;
    return rows;
  });

  // -- reads -----------------------------------------------------------------
  await ta("closeKeepsQueue", async () => {
    const s = new ReadableStream({
      start(c) {
        c.enqueue("a");
        c.enqueue("b");
        c.close();
      },
    });
    const r = s.getReader();
    return [await r.read(), await r.read(), await r.read()];
  });
  await ta("identityAndCycles", async () => {
    const o = { a: 1 };
    o.self = o;
    let c;
    const s = new ReadableStream({
      start(x) {
        c = x;
        c.enqueue(o);
      },
    });
    const v = (await s.getReader().read()).value;
    return { same: v === o, cyclic: v.self === v };
  });
  await ta("symbolChunk", async () => {
    const sym = Symbol("s");
    let c;
    const s = new ReadableStream({
      start(x) {
        c = x;
        c.enqueue(sym);
      },
    });
    return typeof (await s.getReader().read()).value;
  });
  await ta("readAfterCancel", async () => {
    const s = new ReadableStream({
      start(c) {
        c.enqueue("a");
        c.enqueue("b");
      },
    });
    const r = s.getReader();
    const first = await r.read();
    const cancelled = await r.cancel("why");
    return { first, cancelled, after: await r.read() };
  });
  await ta("errorIdentity", async () => {
    const reason = new RangeError("bad");
    let c;
    const s = new ReadableStream({
      start(x) {
        c = x;
      },
    });
    c.error(reason);
    try {
      await s.getReader().read();
      return "no throw";
    } catch (got) {
      return { same: got === reason, name: got.name, message: got.message };
    }
  });
  await ta("readerClosed", async () => {
    const s = new ReadableStream({
      start(c) {
        c.close();
      },
    });
    return await s.getReader().closed;
  });
  await ta("readAfterReleaseLock", async () => {
    const s = new ReadableStream({
      start(c) {
        c.enqueue("a");
      },
    });
    const r = s.getReader();
    const p = r.read();
    r.releaseLock();
    return await p;
  });
  await ta("readAfterStartThrows", async () => {
    const s = new ReadableStream({
      start(c) {
        c.enqueue("a");
        throw new Error("st");
      },
    });
    try {
      return await s.getReader().read();
    } catch (e) {
      return { __throw: describeError(e) };
    }
  });

  // -- pull ------------------------------------------------------------------
  t("pullAtConstruction", () => {
    const calls = [];
    new ReadableStream({
      start() {
        calls.push("start");
      },
      pull() {
        calls.push("pull");
      },
    });
    return calls;
  });
  t("pullWithoutRoom", () => {
    const calls = [];
    new ReadableStream(
      {
        start() {
          calls.push("start");
        },
        pull() {
          calls.push("pull");
        },
      },
      { highWaterMark: 0 },
    );
    return calls;
  });
  await ta("pullNotReentered", async () => {
    const calls = [];
    let release;
    const gate = new Promise((resolve) => {
      release = resolve;
    });
    const s = new ReadableStream({
      start() {
        calls.push("start");
      },
      pull() {
        calls.push("pull");
        return gate;
      },
    });
    const r = s.getReader();
    const a = r.read();
    const b = r.read();
    release();
    const settled = await Promise.race([
      Promise.all([a, b]).then(() => "settled"),
      new Promise((resolve) => setTimeout(() => resolve("pending"), 20)),
    ]);
    return { calls, settled };
  });

  // -- writable --------------------------------------------------------------
  t("sinkStartArg", () => {
    let got = "unset";
    new WritableStream({
      start(a) {
        got = a === null ? "null" : typeof a;
      },
    });
    return got;
  });
  await ta("sinkWriteArg", async () => {
    let got = "unset";
    const s = new WritableStream({
      write(chunk, controller) {
        got = chunk + "/" + (controller === null ? "null" : typeof controller);
      },
    });
    const w = s.getWriter();
    await w.write("x");
    return got;
  });
  t("writerDesired", () => new WritableStream().getWriter().desiredSize);
  await ta("writeAfterClose", async () => {
    const s = new WritableStream();
    const w = s.getWriter();
    await w.close();
    try {
      await w.write("x");
      return "resolved";
    } catch (e) {
      return { __throw: describeError(e) };
    }
  });
  await ta("desiredAfterClose", async () => {
    const s = new WritableStream();
    const w = s.getWriter();
    await w.close();
    return w.desiredSize;
  });
  await ta("closeLocked", async () => {
    const s = new WritableStream();
    s.getWriter();
    try {
      await s.close();
      return "resolved";
    } catch (e) {
      return { __throw: describeError(e) };
    }
  });
  await ta("closeRunsSink", async () => {
    const log = [];
    const s = new WritableStream({
      close() {
        log.push("close");
      },
    });
    await s.close();
    return log;
  });
  await ta("lockReleasedAfterStreamClose", async () => {
    const s = new WritableStream();
    await s.close();
    return s.locked;
  });
  await ta("sinkWriteThrows", async () => {
    const s = new WritableStream({
      write() {
        throw new Error("sw");
      },
    });
    const w = s.getWriter();
    try {
      await w.write("x");
      return "resolved";
    } catch (e) {
      return { __throw: describeError(e) };
    }
  });
  await ta("closedAfterSinkWriteThrows", async () => {
    const s = new WritableStream({
      write() {
        throw new Error("sw");
      },
    });
    const w = s.getWriter();
    try {
      await w.write("x");
    } catch (_e) {
      // The write is expected to fail; the row is about `closed`.
    }
    try {
      await w.closed;
      return "resolved";
    } catch (e) {
      return { __throw: describeError(e) };
    }
  });
  await ta("abortRunsSink", async () => {
    let got = "unset";
    const s = new WritableStream({
      abort(reason) {
        got = reason;
      },
    });
    await s.abort("why");
    return got;
  });
  await ta("readyWaits", async () => {
    let release;
    const gate = new Promise((resolve) => {
      release = resolve;
    });
    const s = new WritableStream(
      {
        write() {
          return gate;
        },
      },
      { highWaterMark: 1 },
    );
    const w = s.getWriter();
    const pending = w.write("a");
    const rows = { desiredAfterWrite: w.desiredSize };
    let readyState = "pending";
    const ready = w.ready.then(() => {
      readyState = "resolved";
    });
    await new Promise((resolve) => setTimeout(resolve, 0));
    rows.beforeRelease = readyState;
    release();
    await pending;
    await ready;
    rows.afterRelease = readyState;
    rows.desiredAtEnd = w.desiredSize;
    return rows;
  });
  await ta("writesAreSerialised", async () => {
    const log = [];
    const s = new WritableStream({
      async write(chunk) {
        log.push("enter " + chunk);
        await new Promise((resolve) => setTimeout(resolve, 1));
        log.push("leave " + chunk);
      },
    });
    const w = s.getWriter();
    const a = w.write("a");
    const b = w.write("b");
    await Promise.all([a, b]);
    return log;
  });

  // -- piping ----------------------------------------------------------------
  await ta("pipeTo", async () => {
    const got = [];
    const src = new ReadableStream({
      start(c) {
        c.enqueue("a");
        c.enqueue("b");
        c.close();
      },
    });
    const dst = new WritableStream({
      write(chunk) {
        got.push(chunk);
      },
    });
    const ret = await src.pipeTo(dst);
    return { got, ret: ret === undefined ? "undefined" : typeof ret };
  });
  await ta("pipeThrough", async () => {
    const src = new ReadableStream({
      start(c) {
        c.enqueue(1);
        c.close();
      },
    });
    const ts = new TransformStream({
      transform(v, controller) {
        controller.enqueue(v * 2);
      },
    });
    const readable = src.pipeThrough(ts);
    const r = readable.getReader();
    return [await r.read(), await r.read()];
  });
  await ta("pipeToSinkThrows", async () => {
    const src = new ReadableStream({
      start(c) {
        c.enqueue("a");
        c.close();
      },
    });
    const dst = new WritableStream({
      write() {
        throw new Error("dw");
      },
    });
    try {
      await src.pipeTo(dst);
      return "resolved";
    } catch (e) {
      return { __throw: describeError(e) };
    }
  });
  t("pipeThroughBadArg", () => {
    const src = new ReadableStream();
    try {
      src.pipeThrough({});
      return "ok";
    } catch (e) {
      return describeError(e);
    }
  });

  // -- tee / iteration -------------------------------------------------------
  await ta("tee", async () => {
    const s = new ReadableStream({
      start(c) {
        c.enqueue("a");
        c.enqueue("b");
        c.close();
      },
    });
    const [left, right] = s.tee();
    const a = left.getReader();
    const b = right.getReader();
    return [
      await a.read(),
      await b.read(),
      await a.read(),
      await b.read(),
      await a.read(),
      await b.read(),
    ];
  });
  await ta("asyncIteration", async () => {
    const s = new ReadableStream({
      start(c) {
        c.enqueue(1);
        c.enqueue(2);
        c.close();
      },
    });
    const got = [];
    for await (const v of s) got.push(v);
    return got;
  });
  await ta("valuesPreventCancel", async () => {
    let cancelled = "unset";
    const src = new ReadableStream({
      start(c) {
        c.enqueue(1);
        c.enqueue(2);
      },
      cancel(reason) {
        cancelled = reason;
      },
    });
    const got = [];
    for await (const v of src.values({ preventCancel: true })) {
      got.push(v);
      if (got.length === 1) break;
    }
    await new Promise((resolve) => setTimeout(resolve, 0));
    return { got, cancelled };
  });

  // -- transform -------------------------------------------------------------
  t("transformDefaults", () => {
    const ts = new TransformStream();
    return { writableDesired: ts.writable.getWriter().desiredSize };
  });
  t("transformWritableStrategy", () => new TransformStream({}, { highWaterMark: 4 }).writable.getWriter().desiredSize);
  t("transformReadableStrategy", () => new TransformStream({}, undefined, { highWaterMark: 5 }).writable.getWriter().desiredSize);
  t("transformStartArg", () => {
    let got = "unset";
    new TransformStream({
      start(c) {
        got = c === null ? "null" : typeof c;
      },
    });
    return got;
  });
  await ta("transformBackpressure", async () => {
    const ts = new TransformStream();
    const w = ts.writable.getWriter();
    const pending = w.write("a");
    const rows = { desiredAfterWrite: w.desiredSize };
    const r = ts.readable.getReader();
    rows.desiredWithReader = w.desiredSize;
    rows.first = await r.read();
    await pending;
    rows.desiredAfterRead = w.desiredSize;
    return rows;
  });
  await ta("transformPassthrough", async () => {
    const ts = new TransformStream();
    const w = ts.writable.getWriter();
    const r = ts.readable.getReader();
    const pending = w.write("a");
    const rows = [await r.read()];
    await pending;
    await w.close();
    rows.push(await r.read());
    return rows;
  });

  // -- the W5 tail row -------------------------------------------------------
  await ta("blobStream", async () => {
    const blob = new Blob(["hi"]);
    const stream = blob.stream();
    const rows = { isStream: stream instanceof ReadableStream };
    const r = stream.getReader();
    const first = await r.read();
    rows.chunkType = first.value === undefined ? "undefined" : first.value.constructor.name;
    rows.chunkLength = first.value === undefined ? -1 : first.value.length;
    rows.done = (await r.read()).done;
    return rows;
  });

  return out;
}
