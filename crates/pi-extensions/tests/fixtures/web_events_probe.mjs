// Probe: the Web platform event globals (`Event` / `EventTarget` /
// `CustomEvent` / `MessageEvent`) and the `AbortSignal` that has to be built
// on top of them.
//
// The probe runs twice: under real node (v24.16.0, which is what the
// upstream extensions are written against) to produce
// `fixtures/web_events_node.json`, and again inside the extension host from
// `tests/web_events.rs`. The host run has to reproduce the recording, so the
// probe records *observations* rather than asserting: every entry is either
// the value node produced, or `{threw: <error name>}`.
//
// Re-record with:
//
//   node tests/fixtures/web_events_probe.mjs > tests/fixtures/web_events_node.json
//
// The corpus measurement behind this file: 640 `addEventListener`, 359
// `removeEventListener`, 123 `dispatchEvent`, 42 `new Event(`, 21 `extends
// EventTarget`, 8 `new CustomEvent(` in the installed npm corpus, with
// `eventsource` (`class ErrorEvent extends Event`), `undici` (`class
// WebSocket extends EventTarget`, `class FileReader extends EventTarget`) and
// `linkedom` on the direct path of installed extensions.

const MARK_UNDEFINED = "<undefined>";
const MARK_FUNCTION = "<function>";
const MARK_SYMBOL = "<symbol>";

// node reports an error thrown by a listener by rethrowing it from a
// `process.nextTick` callback. That is fatal by default and would kill the
// probe before it printed anything. The recording only cares about the
// synchronous outcome of `dispatchEvent`, so the async rethrow is swallowed
// (and kept for debugging) instead of terminating the process.
export const rethrownListenerErrors = [];
if (typeof process !== "undefined" && typeof process.on === "function") {
  process.on("uncaughtException", (error) => {
    rethrownListenerErrors.push(error && error.message ? String(error.message) : String(error));
  });
}

/** A JSON-safe rendering of one observed value. */
function j(value) {
  if (value === undefined) return MARK_UNDEFINED;
  if (typeof value === "function") return MARK_FUNCTION;
  if (typeof value === "symbol") return MARK_SYMBOL;
  if (value === null) return null;
  const kind = typeof value;
  if (kind === "string" || kind === "number" || kind === "boolean") return value;
  if (Array.isArray(value)) return value.map(j);
  const plain = {};
  for (const key of Object.keys(value)) plain[key] = j(value[key]);
  return plain;
}

/**
 * The observable shape of one object: own property names and the symbols the
 * WebIDL spec names (`Symbol.toStringTag`). node's internal slots
 * (`kCreateEvent`, `kNewListener`, `nodejs.internal.kHybridDispatch`) and its
 * `nodejs.util.inspect.custom` hook are deliberately excluded: they are
 * implementation details of node's own EventTarget, not part of the surface
 * an extension can rely on.
 */
function shape(value) {
  return {
    names: Object.getOwnPropertyNames(value).sort(),
    symbols: Object.getOwnPropertySymbols(value)
      .filter((symbol) => symbol.description && symbol.description.startsWith("Symbol."))
      .map((symbol) => String(symbol.description))
      .sort(),
  };
}

/** One accessor/descriptor rendered as the parts a caller can observe. */
function descriptor(target, key) {
  const found = Object.getOwnPropertyDescriptor(target, key);
  if (!found) return null;
  return {
    kind: "value" in found ? "value" : "accessor",
    writable: found.writable === true,
    enumerable: found.enumerable === true,
    configurable: found.configurable === true,
    length: typeof found.value === "function" ? found.value.length : null,
    name: typeof found.value === "function" ? String(found.value.name) : null,
  };
}

export function probe() {
  const out = {};
  const record = (key, fn) => {
    try {
      out[key] = j(fn());
    } catch (error) {
      out[key] = {
        threw: error && error.name ? String(error.name) : String(error),
        code: error && error.code ? String(error.code) : null,
      };
    }
  };

  // --- presence and shape -------------------------------------------------
  // Installed inside `probe()` so the host-side run observes the host's
  // globals and node's run observes node's.
  if (typeof globalThis.performance === "undefined") {
    globalThis.performance = {};
  }
  if (typeof globalThis.performance.now !== "function") {
    let __base = Date.now();
    globalThis.performance.now = () => Date.now() - __base;
  }
  record("typeof", () => ({
    Event: typeof Event,
    EventTarget: typeof EventTarget,
    CustomEvent: typeof CustomEvent,
    MessageEvent: typeof MessageEvent,
  }));
  record("ctorLength", () => ({
    Event: Event.length,
    EventTarget: EventTarget.length,
    CustomEvent: CustomEvent.length,
    MessageEvent: MessageEvent.length,
  }));
  record("prototypeShape", () => ({
    Event: shape(Event.prototype),
    EventTarget: shape(EventTarget.prototype),
    CustomEvent: shape(CustomEvent.prototype),
    MessageEvent: shape(MessageEvent.prototype),
  }));
  record("protoChain", () => ({
    eventTargetToObject: Object.getPrototypeOf(EventTarget.prototype) === Object.prototype,
    customEventToEvent: Object.getPrototypeOf(CustomEvent.prototype) === Event.prototype,
    messageEventToEvent: Object.getPrototypeOf(MessageEvent.prototype) === Event.prototype,
    eventTargetCtorToFunction: Object.getPrototypeOf(EventTarget) === Function.prototype,
    eventCtorToFunction: Object.getPrototypeOf(Event) === Function.prototype,
  }));
  record("toStringTag", () => ({
    event: Object.prototype.toString.call(new Event("x")),
    target: Object.prototype.toString.call(new EventTarget()),
    custom: Object.prototype.toString.call(new CustomEvent("x")),
    message: Object.prototype.toString.call(new MessageEvent("x")),
  }));
  record("phaseStatics", () => ({
    NONE: Event.NONE,
    CAPTURING_PHASE: Event.CAPTURING_PHASE,
    AT_TARGET: Event.AT_TARGET,
    BUBBLING_PHASE: Event.BUBBLING_PHASE,
  }));
  record("instanceof", () => {
    const target = new EventTarget();
    const event = new Event("x");
    return {
      event: event instanceof Event,
      customFromEvent: new CustomEvent("x") instanceof Event,
      messageFromEvent: new MessageEvent("x") instanceof Event,
      targetIsObject: target instanceof Object,
      signalIsTarget: AbortSignal.abort() instanceof EventTarget,
    };
  });

  // --- Event construction and defaults ------------------------------------
  record("eventDefaults", () => {
    const event = new Event("click");
    return {
      type: event.type,
      bubbles: event.bubbles,
      cancelable: event.cancelable,
      composed: event.composed,
      defaultPrevented: event.defaultPrevented,
      target: event.target,
      currentTarget: event.currentTarget,
      eventPhase: event.eventPhase,
      isTrusted: event.isTrusted,
      cancelBubble: event.cancelBubble,
      returnValue: event.returnValue,
      timeStampIsNumber: typeof event.timeStamp === "number",
      timeStampPositive: event.timeStamp > 0,
      composedPath: event.composedPath().length,
      srcElement: event.srcElement,
    };
  });
  record("eventInit", () => {
    const event = new Event("t", { bubbles: true, cancelable: true, composed: true });
    return { bubbles: event.bubbles, cancelable: event.cancelable, composed: event.composed };
  });
  record("eventOwnProps", () => shape(new Event("x")));
  record("eventNoArg", () => new Event().type);
  record("eventReceivers", () => {
    const describe = (fn) => {
      try {
        return fn();
      } catch (error) {
        return error.name;
      }
    };
    return {
      typeOnObject: describe(() => Event.prototype.type.call({})),
      bubblesOnObject: describe(() => Event.prototype.bubbles.call({})),
      composedPathOnObject: describe(() => Event.prototype.composedPath.call({})),
      typeOnOtherEvent: describe(() => {
        const other = new CustomEvent("y");
        return Event.prototype.type.call(other);
      }),
    };
  });
  record("preventDefault", () => {
    const plain = new Event("x");
    const returned = plain.preventDefault();
    const cancelable = new Event("x", { cancelable: true });
    cancelable.preventDefault();
    cancelable.preventDefault();
    return {
      returned: returned,
      plainDefaultPrevented: plain.defaultPrevented,
      cancelableDefaultPrevented: cancelable.defaultPrevented,
      cancelableReturnValue: cancelable.returnValue,
    };
  });
  record("cancelBubbleSetter", () => {
    const event = new Event("x");
    event.cancelBubble = true;
    const afterTrue = event.cancelBubble;
    event.cancelBubble = 0;
    return { afterTrue, afterFalsy: event.cancelBubble };
  });
  record("returnValueSetter", () => {
    const event = new Event("x", { cancelable: true });
    event.returnValue = false;
    const prevented = event.defaultPrevented;
    event.returnValue = true;
    return { prevented, restored: event.defaultPrevented };
  });
  record("initEvent", () => {
    const event = new Event("first");
    event.initEvent("second", true, true);
    return { type: event.type, bubbles: event.bubbles, cancelable: event.cancelable };
  });
  record("stopPropagationIsObservable", () => {
    // `cancelBubble` is the only observable side of stopPropagation on a
    // single target: there is no ancestor chain to stop at.
    const target = new EventTarget();
    const seen = [];
    target.addEventListener("x", (event) => {
      seen.push(["first", event.cancelBubble]);
      event.stopPropagation();
      seen.push(["after", event.cancelBubble]);
    });
    target.addEventListener("x", () => seen.push(["second"]));
    target.dispatchEvent(new Event("x"));
    return seen;
  });

  // --- CustomEvent / MessageEvent ----------------------------------------
  record("customEvent", () => {
    const plain = new CustomEvent("c");
    const withDetail = new CustomEvent("c", { detail: { a: 1 } });
    const undefinedDetail = new CustomEvent("c", { detail: undefined });
    return {
      plainDetail: plain.detail,
      detail: withDetail.detail,
      undefinedDetail: undefinedDetail.detail,
      ownProps: shape(plain).names,
    };
  });
  record("messageEvent", () => {
    const plain = new MessageEvent("m");
    const full = new MessageEvent("m", {
      data: { a: 1 },
      origin: "https://x.example",
      lastEventId: "7",
      source: null,
      ports: [],
    });
    return {
      plainData: plain.data,
      plainOrigin: plain.origin,
      plainLastEventId: plain.lastEventId,
      plainSource: plain.source,
      plainPortsIsArray: Array.isArray(plain.ports),
      plainPortsLength: plain.ports.length,
      data: full.data,
      origin: full.origin,
      lastEventId: full.lastEventId,
      ownProps: shape(plain).names,
    };
  });

  // --- EventTarget dispatch ----------------------------------------------
  record("listenerOrder", () => {
    const target = new EventTarget();
    const seen = [];
    target.addEventListener("x", () => seen.push(1));
    target.addEventListener("x", () => seen.push(2));
    const returned = target.dispatchEvent(new Event("x"));
    return { seen, returned };
  });
  record("listenerThis", () => {
    const target = new EventTarget();
    let received = null;
    let receivedThis = null;
    target.addEventListener("x", function (event) {
      received = event;
      receivedThis = this;
    });
    target.dispatchEvent(new Event("x"));
    return {
      isFunction: typeof received === "function" === false,
      eventType: received && received.type,
      thisIsTarget: receivedThis === target,
      targetDuringDispatch: received && received.target === target,
    };
  });
  record("currentTargetAfterDispatch", () => {
    const target = new EventTarget();
    const event = new Event("x");
    let during = null;
    let phaseDuring = null;
    target.addEventListener("x", (received) => {
      during = received.currentTarget;
      phaseDuring = received.eventPhase;
    });
    target.dispatchEvent(event);
    return {
      duringIsTarget: during === target,
      phaseDuring,
      afterCurrentTarget: event.currentTarget,
      afterPhase: event.eventPhase,
      afterTarget: event.target === target,
    };
  });
  record("duplicateListener", () => {
    const target = new EventTarget();
    let calls = 0;
    const listener = () => {
      calls += 1;
    };
    target.addEventListener("x", listener);
    target.addEventListener("x", listener);
    target.dispatchEvent(new Event("x"));
    return calls;
  });
  record("captureVariantsAreDistinct", () => {
    const target = new EventTarget();
    const seen = [];
    const listener = () => seen.push("call");
    target.addEventListener("x", listener, true);
    target.addEventListener("x", listener, false);
    target.addEventListener("x", listener, { capture: true });
    target.dispatchEvent(new Event("x"));
    target.removeEventListener("x", listener, true);
    target.dispatchEvent(new Event("x"));
    return seen;
  });
  record("onceListener", () => {
    const target = new EventTarget();
    let calls = 0;
    target.addEventListener("x", () => {
      calls += 1;
    }, { once: true });
    target.dispatchEvent(new Event("x"));
    target.dispatchEvent(new Event("x"));
    return calls;
  });
  record("onceReentrantDispatch", () => {
    // A `once` listener is removed *before* it runs, so a dispatch from
    // inside it does not reach it again.
    const target = new EventTarget();
    let calls = 0;
    target.addEventListener("x", () => {
      calls += 1;
      if (calls === 1) target.dispatchEvent(new Event("x"));
    }, { once: true });
    target.dispatchEvent(new Event("x"));
    return calls;
  });
  record("stopImmediatePropagation", () => {
    const target = new EventTarget();
    const seen = [];
    target.addEventListener("x", (event) => {
      seen.push("first");
      event.stopImmediatePropagation();
    });
    target.addEventListener("x", () => seen.push("second"));
    const returned = target.dispatchEvent(new Event("x"));
    return { seen, returned };
  });
  record("preventDefaultReturn", () => {
    const target = new EventTarget();
    target.addEventListener("x", (event) => event.preventDefault());
    return target.dispatchEvent(new Event("x", { cancelable: true }));
  });
  record("preventDefaultReturnNotCancelable", () => {
    const target = new EventTarget();
    target.addEventListener("x", (event) => event.preventDefault());
    return target.dispatchEvent(new Event("x"));
  });
  record("handleEventObject", () => {
    const target = new EventTarget();
    const seen = [];
    const listener = {
      handleEvent(event) {
        seen.push(event.type);
      },
    };
    target.addEventListener("x", listener);
    target.dispatchEvent(new Event("x"));
    target.removeEventListener("x", listener);
    target.dispatchEvent(new Event("x"));
    return seen;
  });
  record("handleEventThis", () => {
    const target = new EventTarget();
    let thisValue = null;
    const listener = {
      handleEvent() {
        thisValue = this;
      },
    };
    target.addEventListener("x", listener);
    target.dispatchEvent(new Event("x"));
    return thisValue === listener;
  });
  record("nonCallableListener", () => {
    const target = new EventTarget();
    const results = [];
    for (const listener of [null, undefined, 1, "x", {}]) {
      try {
        target.addEventListener("x", listener);
        target.removeEventListener("x", listener);
        results.push("ok");
      } catch (error) {
        results.push(error.name);
      }
    }
    return results;
  });
  record("listenerErrorsAreIsolated", () => {
    const target = new EventTarget();
    const seen = [];
    target.addEventListener("x", () => {
      seen.push("first");
      throw new Error("listener blew up");
    });
    target.addEventListener("x", () => seen.push("second"));
    const returned = target.dispatchEvent(new Event("x"));
    return { seen, returned };
  });
  record("dispatchNonEvent", () => {
    const target = new EventTarget();
    const attempt = (value) => {
      try {
        target.dispatchEvent(value);
        return "ok";
      } catch (error) {
        return error.name;
      }
    };
    return {
      plainObject: attempt({}),
      string: attempt("x"),
      null: attempt(null),
      event: attempt(new Event("x")),
    };
  });
  record("dispatchDuringDispatch", () => {
    const target = new EventTarget();
    const result = [];
    target.addEventListener("x", (event) => {
      try {
        target.dispatchEvent(event);
        result.push("ok");
      } catch (error) {
        result.push(error.name);
      }
    });
    target.dispatchEvent(new Event("x"));
    return result;
  });
  record("removeEventListenerCaptureMismatch", () => {
    const target = new EventTarget();
    let calls = 0;
    const listener = () => {
      calls += 1;
    };
    target.addEventListener("x", listener, true);
    target.removeEventListener("x", listener, false);
    target.dispatchEvent(new Event("x"));
    return calls;
  });
  record("subclass", () => {
    class MyTarget extends EventTarget {}
    class MyEvent extends Event {}
    const target = new MyTarget();
    const seen = [];
    target.addEventListener("x", (event) => seen.push([event instanceof MyEvent, event.type]));
    target.dispatchEvent(new MyEvent("x"));
    return { seen, targetIsTarget: target instanceof EventTarget };
  });
  record("signalOption", () => {
    const target = new EventTarget();
    const controller = new AbortController();
    let calls = 0;
    target.addEventListener("x", () => {
      calls += 1;
    }, { signal: controller.signal });
    target.dispatchEvent(new Event("x"));
    controller.abort();
    target.dispatchEvent(new Event("x"));
    return calls;
  });
  record("signalAlreadyAborted", () => {
    const target = new EventTarget();
    let calls = 0;
    target.addEventListener("x", () => {
      calls += 1;
    }, { signal: AbortSignal.abort() });
    target.dispatchEvent(new Event("x"));
    return calls;
  });
  record("passiveOption", () => {
    const target = new EventTarget();
    const event = new Event("x", { cancelable: true });
    target.addEventListener("x", (received) => received.preventDefault(), { passive: true });
    const returned = target.dispatchEvent(event);
    return { returned, defaultPrevented: event.defaultPrevented };
  });
  record("listenerRemovesItself", () => {
    const target = new EventTarget();
    const seen = [];
    const listener = () => {
      seen.push("first");
      target.removeEventListener("x", listener);
    };
    target.addEventListener("x", listener);
    target.dispatchEvent(new Event("x"));
    target.dispatchEvent(new Event("x"));
    return seen;
  });
  record("addDuringDispatch", () => {
    // Listeners added while a dispatch is running do not run in that
    // dispatch (the spec copies the list first).
    const target = new EventTarget();
    const seen = [];
    target.addEventListener("x", () => {
      seen.push("first");
      target.addEventListener("x", () => seen.push("added"));
    });
    target.dispatchEvent(new Event("x"));
    return seen;
  });

  // --- AbortSignal on top of EventTarget ---------------------------------
  record("abortSurface", () => {
    const controller = new AbortController();
    const signal = controller.signal;
    const seen = [];
    signal.addEventListener("abort", (event) => {
      seen.push({
        type: event.type,
        isEvent: event instanceof Event,
        targetIsSignal: event.target === signal,
      });
    });
    return {
      abortedBefore: signal.aborted,
      reasonBefore: signal.reason,
      isTarget: signal instanceof EventTarget,
      ownProps: shape(signal).names,
      prototypeIsSignal: Object.getPrototypeOf(signal) === AbortSignal.prototype,
    };
  });
  record("abortDispatch", () => {
    const controller = new AbortController();
    const signal = controller.signal;
    const seen = [];
    signal.addEventListener("abort", (event) => {
      seen.push({
        type: event.type,
        isEvent: event instanceof Event,
        targetIsSignal: event.target === signal,
        abortedDuring: signal.aborted,
      });
    });
    signal.addEventListener("abort", () => seen.push("second"));
    controller.abort();
    controller.abort();
    return {
      seen,
      aborted: signal.aborted,
      reasonName: signal.reason && signal.reason.name,
      reasonCode: signal.reason && signal.reason.code,
    };
  });
  record("onabortProperty", () => {
    const controller = new AbortController();
    const signal = controller.signal;
    let receivedType = null;
    signal.onabort = (event) => {
      receivedType = event && event.type;
    };
    const descriptorBefore = descriptor(AbortSignal.prototype, "onabort");
    controller.abort();
    return { receivedType, descriptorBefore, after: signal.onabort === null ? "null" : typeof signal.onabort };
  });
  record("abortStatics", () => {
    const aborted = AbortSignal.abort("why");
    const combined = AbortSignal.any([AbortSignal.abort("first"), new AbortController().signal]);
    return {
      staticAbortReason: aborted.reason,
      staticAbortAborted: aborted.aborted,
      anyReason: combined.reason,
      anyIsSignal: combined instanceof AbortSignal,
      anyIsTarget: combined instanceof EventTarget,
      timeoutType: typeof AbortSignal.timeout,
    };
  });
  record("throwIfAborted", () => {
    const bare = AbortSignal.abort();
    try {
      bare.throwIfAborted();
      return { threw: false };
    } catch (error) {
      return { threw: true, name: error.name, code: error.code, isDomException: error instanceof DOMException };
    }
  });
  record("abortTimeStamp", () => {
    const controller = new AbortController();
    let stamp = null;
    controller.signal.addEventListener("abort", (event) => {
      stamp = typeof event.timeStamp === "number" && event.timeStamp > 0;
    });
    controller.abort();
    return stamp;
  });

  return out;
}

// `node tests/fixtures/web_events_probe.mjs` prints the recording; the host
// run ignores this branch because `process` is absent there.
if (typeof process !== "undefined" && process.argv && process.argv[1] && process.argv[1].endsWith("web_events_probe.mjs")) {
  process.stdout.write(JSON.stringify(probe(), null, 2) + "\n");
}
