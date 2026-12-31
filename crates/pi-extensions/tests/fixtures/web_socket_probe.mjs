
// The `WebSocket` / `CloseEvent` differential probe.
//
// Recorded on node v24.16.0 by `scripts/record_web_socket.mjs` and replayed
// inside the host by `tests/web_socket.rs`. Everything here is
// *construct-time*: no server is started, so the recording is the same on
// any machine, and the parts that need a peer are covered by the live
// round-trip test instead.
//
// The one thing this cannot record is the opening handshake's request
// headers, and those are where node's `permessage-deflate` offer lives.
// That divergence is documented in the plan rather than asserted here.

const URL = "ws://127.0.0.1:1/";

/** Run `fn`, folding either the value or the throwable into one shape. */
function attempt(fn) {
  try {
    return { ok: true, value: fn() };
  } catch (error) {
    return {
      ok: false,
      ctor: error.constructor.name,
      name: error.name,
      code: typeof error.code === "number" ? error.code : null,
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
    value: "value" in found ? (typeof found.value === "function" ? "function" : found.value) : null,
  };
}

function shape() {
  const keys = Object.getOwnPropertyNames(WebSocket.prototype);
  const descriptors = {};
  for (const key of keys) descriptors[key] = descriptor(WebSocket.prototype, key);
  const staticDescriptors = {};
  for (const key of Object.getOwnPropertyNames(WebSocket)) {
    if (key === "prototype" || key === "length" || key === "name") continue;
    staticDescriptors[key] = descriptor(WebSocket, key);
  }
  const closeKeys = Object.getOwnPropertyNames(CloseEvent.prototype);
  const closeDescriptors = {};
  for (const key of closeKeys) closeDescriptors[key] = descriptor(CloseEvent.prototype, key);
  return {
    length: WebSocket.length,
    name: WebSocket.name,
    prototypeKeys: keys,
    prototypeDescriptors: descriptors,
    prototypeSymbols: Object.getOwnPropertySymbols(WebSocket.prototype).map((s) => String(s)),
    staticKeys: Object.getOwnPropertyNames(WebSocket),
    staticDescriptors,
    prototypeChain: [
      Object.getPrototypeOf(WebSocket) === Function.prototype,
      Object.getPrototypeOf(WebSocket.prototype) === EventTarget.prototype,
      WebSocket.prototype instanceof EventTarget,
    ],
    toStringTag: descriptor(WebSocket.prototype, Symbol.toStringTag),
    methodLengths: {
      send: WebSocket.prototype.send.length,
      close: WebSocket.prototype.close.length,
      constructor: WebSocket.prototype.constructor.length,
    },
    closeEvent: {
      length: CloseEvent.length,
      name: CloseEvent.name,
      prototypeKeys: closeKeys,
      prototypeDescriptors: closeDescriptors,
      prototypeSymbols: Object.getOwnPropertySymbols(CloseEvent.prototype).map((s) => String(s)),
      toStringTag: descriptor(CloseEvent.prototype, Symbol.toStringTag),
      prototypeChain: [
        Object.getPrototypeOf(CloseEvent) === Event,
        Object.getPrototypeOf(CloseEvent.prototype) === Event.prototype,
      ],
    },
    errorEventIsGlobal: typeof globalThis.ErrorEvent,
  };
}

function urls() {
  const cases = [
    ["plain", "ws://127.0.0.1:1"],
    ["upper", "WS://127.0.0.1:1"],
    ["http", "http://127.0.0.1:1"],
    ["https", "https://127.0.0.1:1"],
    ["userinfo", "ws://u:p@127.0.0.1:1"],
    ["path", "ws://127.0.0.1:1/a/b?c=d"],
    ["fragment", "ws://127.0.0.1:1/#f"],
    ["ftp", "ftp://h/"],
    ["file", "file://h/"],
    ["empty", ""],
    ["relative", "/relative"],
    ["nonsense", "not a url"],
    ["undefined", undefined],
    ["number", 1],
    ["badPort", "ws://127.0.0.1:99999"],
  ];
  const out = {};
  for (const [label, url] of cases) {
    out[label] = attempt(() => {
      const ws = new WebSocket(url);
      const value = ws.url;
      ws.close();
      return value;
    });
  }
  return out;
}

function protocols() {
  const cases = [
    ["token", ["chat.v1"]],
    ["two", ["chat.v1", "mcp"]],
    ["string", "abc"],
    ["number", 5],
    ["null", null],
    ["undefined", undefined],
    ["plainObject", {}],
    ["dictionary", { protocols: ["x.y"] }],
    ["nullEntry", [null]],
    ["undefinedEntry", [undefined]],
    ["numberEntry", [1]],
    ["emptyEntry", [""]],
    ["spaceEntry", ["has space"]],
    ["duplicate", ["a", "a"]],
    ["duplicateCase", ["a", "A"]],
    ["objectEntry", [{}]],
    ["symbolEntry", [Symbol("s")]],
    ["symbol", Symbol("s")],
  ];
  const out = {};
  for (const [label, value] of cases) {
    out[label] = attempt(() => {
      const ws = new WebSocket(URL, value);
      const protocol = ws.protocol;
      ws.close();
      return protocol;
    });
  }
  return out;
}

function closeEvents() {
  const codes = [-1, 0, 2.5, 999, 1000, 1001, 1005, 1006, 1015, 3000, 4999, 5000, 65535, 65536, 70000, 5e9, 1e18, NaN, Infinity, -Infinity, null, undefined, true, "1"];
  const codeTable = {};
  for (const code of codes) {
    codeTable[String(code)] = attempt(() => new CloseEvent("close", { code }).code);
  }
  return {
    defaults: attempt(() => {
      const event = new CloseEvent("close");
      return [
        event.type,
        event.code,
        event.reason,
        event.wasClean,
        event.bubbles,
        event.cancelable,
        event.composed,
        event.isTrusted,
        event instanceof Event,
        Object.getOwnPropertyNames(event).length,
      ];
    }),
    init: attempt(() => {
      const event = new CloseEvent("close", { code: 1001, reason: "bye", wasClean: true, bubbles: true, cancelable: true });
      return [event.code, event.reason, event.wasClean, event.bubbles, event.cancelable];
    }),
    reasonNull: attempt(() => new CloseEvent("close", { reason: null }).reason),
    reasonUndef: attempt(() => new CloseEvent("close", { reason: undefined }).reason),
    reasonNumber: attempt(() => new CloseEvent("close", { reason: 5 }).reason),
    reasonLong: attempt(() => new CloseEvent("close", { reason: "y".repeat(124) }).reason.length),
    wasCleanTruthy: attempt(() => new CloseEvent("close", { wasClean: 1 }).wasClean),
    wasCleanZero: attempt(() => new CloseEvent("close", { wasClean: 0 }).wasClean),
    nullInit: attempt(() => {
      const event = new CloseEvent("close", null);
      return [event.code, event.reason, event.wasClean];
    }),
    noArgs: attempt(() => new CloseEvent()),
    extraArgs: attempt(() => new CloseEvent("close", { code: 1000 }, "ignored").code),
    codeTable,
  };
}

function methods() {
  const ws = new WebSocket(URL, ["chat.v1"]);
  const result = {
    state: [ws.readyState, ws.bufferedAmount, ws.binaryType, ws.protocol, ws.extensions, ws.url],
    instanceof: [ws instanceof WebSocket, ws instanceof EventTarget, ws instanceof Event],
    ownKeys: Object.getOwnPropertyNames(ws),
    ownSymbols: Object.getOwnPropertySymbols(ws).length,
    brandChecks: {
      readyState: attempt(() => WebSocket.prototype.readyState.call({})),
      url: attempt(() => WebSocket.prototype.url.call({})),
      send: attempt(() => WebSocket.prototype.send.call({}, "x")),
      close: attempt(() => WebSocket.prototype.close.call({})),
    },
    sends: {
      noArgs: attempt(() => ws.send()),
      number: attempt(() => ws.send(1)),
      text: attempt(() => ws.send("x")),
      symbol: attempt(() => ws.send(Symbol("s"))),
    },
    binaryTypes: (() => {
      const out = {};
      for (const value of ["arraybuffer", "blob", "Blob", "nope", "", 5]) {
        ws.binaryType = value;
        out[String(value)] = ws.binaryType;
      }
      return out;
    })(),
    handlerIdentity: (() => {
      const fn = function named() {};
      ws.onopen = fn;
      const same = ws.onopen === fn;
      const before = [typeof ws.onerror, ws.onerror];
      return [same, before];
    })(),
    closes: {
      zero: attempt(() => ws.close(0)),
      notAllowed: attempt(() => ws.close(1001)),
      under3000: attempt(() => ws.close(2999)),
      over4999: attempt(() => ws.close(5000)),
      reason124: attempt(() => ws.close(1000, "x".repeat(124))),
      reason123: attempt(() => ws.close(1000, "x".repeat(123))),
      code1000: attempt(() => ws.close(1000)),
      reasonOnly: attempt(() => ws.close(undefined, "r")),
      bare: attempt(() => ws.close()),
      again: attempt(() => ws.close()),
      afterCloseSend: attempt(() => ws.send("x")),
    },
    finalState: ws.readyState,
  };
  return result;
}

function uncovered() {
  return {
    eventSourceUndefined: typeof globalThis.EventSource === "undefined",
    readableStreamUndefined: typeof globalThis.ReadableStream === "undefined",
  };
}

export async function probe() {
  return {
    shape: shape(),
    urls: urls(),
    protocols: protocols(),
    closeEvents: closeEvents(),
    methods: methods(),
    uncovered: uncovered(),
  };
}
