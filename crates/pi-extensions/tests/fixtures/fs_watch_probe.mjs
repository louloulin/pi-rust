
// The `fs.watch` differential probe.
//
// Recorded on node v24.16.0 by a throwaway script and replayed inside the
// host by `tests/fs_watch.rs`. Everything here is *static*: no file is
// written, so the recording is the same on any machine.
//
// The event stream is deliberately absent. Both node and this host sit on
// FSEvents (or inotify) and both coalesce, so the exact sequence a write
// produces is a property of the platform scheduler, not of either
// implementation — a recorded set would be a flake waiting to happen.
// `tests/fs_watch.rs` asserts delivery semantically instead: a write
// under a live watch must produce at least one event naming the file,
// and a recursive watch must report the nested path.
//
// One thing the recording cannot capture is that node *leaks* a watcher
// on two of the validation paths: on node v24.16.0, `listenerNotFunction`
// and `missingPath` each leave an `FSWatcher` in
// `process._getActiveHandles()`, because they throw after the object is
// built. This host validates first and opens second, so it leaks none.
// Nothing in the returned JSON depends on it, and it is recorded in the
// plan rather than asserted here.

import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { EventEmitter } from "node:events";

/** Run `fn`, folding either the value or the throwable into one shape. */
function attempt(fn) {
  try {
    const value = fn();
    if (value !== undefined && typeof value.close === "function") value.close();
    return { ok: true };
  } catch (error) {
    return {
      ok: false,
      name: error.name,
      code: typeof error.code === "string" ? error.code : null,
      message: error.message,
    };
  }
}

/** A compact descriptor, so a flag difference is one path in the diff. */
function descriptor(holder, key) {
  const found = Object.getOwnPropertyDescriptor(holder, key);
  if (found === undefined) return null;
  return {
    writable: "writable" in found ? found.writable : null,
    enumerable: found.enumerable,
    configurable: found.configurable,
    get: typeof found.get === "function" ? "function" : null,
    set: typeof found.set === "function" ? "function" : null,
    valueType: "value" in found ? typeof found.value : null,
    valueLength:
      "value" in found && typeof found.value === "function" ? found.value.length : null,
    valueName: "value" in found && typeof found.value === "function" ? found.value.name : null,
  };
}

function api() {
  return {
    type: typeof fs.watch,
    length: fs.watch.length,
    name: fs.watch.name,
    ownKeys: Object.getOwnPropertyNames(fs.watch),
    fswatcherExported: typeof fs.FSWatcher,
  };
}

function instanceShape(watcher) {
  const prototype = Object.getPrototypeOf(watcher);
  const keys = Object.getOwnPropertyNames(prototype);
  const descriptors = {};
  for (const key of keys) descriptors[key] = descriptor(prototype, key);
  const symbols = Object.getOwnPropertySymbols(prototype);
  const symbolDescriptors = {};
  for (const symbol of symbols) symbolDescriptors[String(symbol)] = descriptor(prototype, symbol);
  return {
    toStringTag: Object.prototype.toString.call(watcher),
    constructorName: watcher.constructor.name,
    constructorOwnKeys: Object.getOwnPropertyNames(watcher.constructor),
    constructorLength: watcher.constructor.length,
    isEventEmitter: watcher instanceof EventEmitter,
    grandPrototypeIsEventEmitter:
      Object.getPrototypeOf(prototype) === EventEmitter.prototype,
    prototypeKeys: keys,
    prototypeDescriptors: descriptors,
    prototypeSymbols: symbols.map(String),
    prototypeSymbolDescriptors: symbolDescriptors,
    // Node's own instance keys and symbols are its private fields
    // (`_events`, `_eventsCount`, `_handle`, `_ignoreMatcher`,
    // `Symbol(shapeMode)`, `Symbol(kCapture)`). This host's `EventEmitter`
    // stores its listeners under different private names, exactly as it
    // does for every other emitter — the divergence is the emitter's, not
    // `fs.watch`'s, and both leaves are registered in the gate's ACCEPTED
    // list.
    instanceOwnKeys: Object.getOwnPropertyNames(watcher),
    instanceSymbols: Object.getOwnPropertySymbols(watcher).map(String),
    hasClosedProperty: "closed" in watcher,
    closedValue: watcher.closed === undefined ? "undefined" : typeof watcher.closed,
    closeType: typeof watcher.close,
    closeLength: watcher.close.length,
    refType: typeof watcher.ref,
    refLength: watcher.ref.length,
    unrefType: typeof watcher.unref,
    unrefLength: watcher.unref.length,
    hasRefType: typeof watcher.hasRef,
    refReturnsSelf: watcher.ref() === watcher,
    unrefReturnsSelf: watcher.unref() === watcher,
  };
}

async function closeLifecycle(watcher) {
  let events = 0;
  let args = null;
  const closed = new Promise((resolve) => {
    watcher.once("close", (...received) => {
      events += 1;
      args = received.length;
      resolve();
    });
  });
  const returned = watcher.close();
  await closed;
  const afterFirst = events;
  watcher.close();
  // A second `close()` is a no-op; give it a tick to prove no event
  // follows rather than assuming the absence.
  await new Promise((resolve) => setTimeout(resolve, 20));
  return {
    returnsUndefined: returned === undefined,
    eventArgs: args,
    eventsAfterFirstClose: afterFirst,
    eventsAfterSecondClose: events,
  };
}

export async function probe() {
  const dir = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), "pi-fsw-")));
  /** Every path in a message is the scratch dir's, which differs per run. */
  const scrub = (value) => String(value).split(dir).join("<DIR>");
  const scrubResult = (result) => {
    if (result.ok) return result;
    return { ...result, message: scrub(result.message) };
  };

  const watcher = fs.watch(dir);
  const shape = instanceShape(watcher);
  const lifecycle = await closeLifecycle(watcher);

  const errors = {
    noArgs: scrubResult(attempt(() => fs.watch())),
    numberPath: scrubResult(attempt(() => fs.watch(123))),
    optionsNumber: scrubResult(attempt(() => fs.watch(dir, 5))),
    badEncoding: scrubResult(attempt(() => fs.watch(dir, { encoding: "bogus" }))),
    encodingNumber: scrubResult(attempt(() => fs.watch(dir, { encoding: 5 }))),
    signalPlain: scrubResult(attempt(() => fs.watch(dir, { signal: {} }))),
    listenerNotFunction: scrubResult(attempt(() => fs.watch(dir, {}, 5))),
    missingPath: scrubResult(attempt(() => fs.watch(path.join(dir, "missing")))),
    // Two orderings a spec reading gets backwards: the encoding is
    // validated before the path, and the signal before both the path and
    // the listener.
    encodingBeforePath: scrubResult(attempt(() => fs.watch(123, { encoding: "bogus" }))),
    signalBeforePath: scrubResult(attempt(() => fs.watch(123, { signal: {} }))),
    pathBeforeListener: scrubResult(attempt(() => fs.watch(123, {}, 5))),
  };

  const accepted = {
    stringOptions: attempt(() => fs.watch(dir, "utf8")),
    nullOptions: attempt(() => fs.watch(dir, null)),
    bufferEncoding: attempt(() => fs.watch(dir, { encoding: "buffer" })),
    bufferPath: attempt(() => fs.watch(Buffer.from(dir))),
    urlPath: attempt(() => fs.watch(new URL("file://" + dir))),
    recursiveTruthy: attempt(() => fs.watch(dir, { recursive: "yes" })),
    abortedSignal: attempt(() => {
      const controller = new AbortController();
      const live = fs.watch(dir, { signal: controller.signal });
      controller.abort();
      return live;
    }),
  };

  // A live watcher a listener was attached to through the shorthand form,
  // so the constructor argument shuffle is exercised.
  const shorthand = fs.watch(dir, () => {});
  const shorthandShape = {
    listenerCount: shorthand.listenerCount("change"),
    onReturnsSelf: shorthand.on("change", () => {}) === shorthand,
  };
  await new Promise((resolve) => {
    shorthand.once("close", resolve);
    shorthand.close();
  });

  fs.rmSync(dir, { recursive: true, force: true });

  return {
    api: api(),
    instance: shape,
    closeLifecycle: lifecycle,
    errors: errors,
    acceptedOptions: accepted,
    shorthand: shorthandShape,
  };
}
