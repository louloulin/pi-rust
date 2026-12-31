// ---------------------------------------------------------------------------
// `WebSocket`, `CloseEvent`, and the local `ErrorEvent` (plan W3)
//
// The transport is `src/web_socket.rs`: RFC 6455 framing behind one OS
// thread per socket, with an event queue a JS `await` drains. What is
// left for this file is the part that is only observable as a live JS
// value, and node's shape is the contract:
//
//   * `class WebSocket extends EventTarget` — `instanceof EventTarget` is
//     true and `instanceof Event` is false, which is what undici does and
//     what an extension branching on either reads.
//   * the constructor validates the URL and the subprotocols
//     *synchronously* and returns with `readyState === CONNECTING`; the
//     connection, and every event after it, is asynchronous.
//   * the instance has no own properties at all (`Object.getOwnPropertyNames(ws)`
//     is `[]`), so the state lives in a `WeakMap`. Node keeps it in private
//     fields, which are own *symbols*; this host has none, and that is the
//     one recorded divergence in the shape.
//   * `onopen` / `onerror` / `onclose` / `onmessage` are accessors that
//     share storage with `addEventListener`, and they are declared between
//     `protocol` and `binaryType` because `WebSocket.prototype`'s own key
//     order is compared key for key.
//
// Where the bytes are decided:
//
//   * a text frame arrives as `MessageEvent.data === string`;
//   * a binary frame arrives as a `Blob` or an `ArrayBuffer` according to
//     `binaryType`, and node's default is `"blob"`;
//   * `send()` accepts a `Blob`, a `BufferSource` or *anything else as a
//     string* — `ws.send(123)` sends `"123"`, which is what WebIDL's
//     `USVString` arm of the union does and what a hand-written
//     `instanceof` chain would get wrong.
//
// Measured on node v24.16.0, whose `WebSocket` is undici's. The rules that
// are not guessable from the spec text and are reproduced here:
//
//   * a URL with a fragment is refused with the message `"hash"`, and a
//     scheme that is not `ws:`/`wss:`/`http:`/`https:` with
//     `"expected a ws: or wss: url"`.
//   * repeated subprotocols are compared *case-insensitively*, and both
//     the repeat and a non-token are one `SyntaxError`.
//   * `close()`'s code is WebIDL `unsigned short` **with `Clamp`**:
//     `close(-1)` is code `0`, which is then refused as `"invalid code"`.
//     A reason of 123 bytes is allowed and 124 is not, even though the
//     message says "less than 123".
//   * `close(undefined, "r")` sends 1000 with the reason; `close()` sends
//     a close frame with *no* status code at all.
//   * `send()` with no arguments is a `TypeError` about arity, and the
//     data conversion runs before the `readyState` check, so
//     `send(Symbol())` is a `TypeError` while `send(1)` on a connecting
//     socket is an `InvalidStateError`.
//   * `ErrorEvent` is *not* a node global. It exists only as the class of
//     the `error` event's object, so `globalThis.ErrorEvent` must stay
//     `undefined` — a host that installed it would diverge the way
//     installing `reportError` would.
// ---------------------------------------------------------------------------
(function installWebSocketGlobals() {
  if (typeof globalThis.host_node_call !== "function") return;
  if (typeof globalThis.host_ws_next !== "function") return;

  /** Per-instance state. A `WeakMap`, so `Object.getOwnPropertyNames(ws)`
   *  stays `[]` the way node's private fields leave it. */
  const WS_STATE = new WeakMap();

  /** `CloseEvent`'s three dictionary members, for the same reason. */
  const CLOSE_STATE = new WeakMap();

  /**
   * Free the Rust side when a socket is collected.
   *
   * Without this the store would keep one thread and one file descriptor
   * per `WebSocket` for the life of the runtime, and the engine's
   * finalizer is the only hook that runs. Registered with the handle
   * rather than the object, because holding the object would keep it
   * alive and the callback would never run.
   */
  const finalizer =
    typeof FinalizationRegistry === "function"
      ? new FinalizationRegistry((handle) => {
          try {
            __pi_node_call("webSocket.release", { handle });
          } catch (_error) {
            // A host that is already shutting down answers nothing, and it
            // aborts every socket it still holds; there is nothing to do.
          }
        })
      : null;

  /** node's `webidl.brandCheck` failure: a `TypeError`, not the
   *  `ERR_INVALID_THIS` message the `EventTarget` accessors use. */
  function illegalInvocation() {
    const error = new TypeError("Illegal invocation");
    error.code = "ERR_INVALID_THIS";
    return error;
  }

  function wsState(self) {
    const state = WS_STATE.get(self);
    if (state === undefined) throw illegalInvocation();
    return state;
  }

  function closeState(self) {
    const state = CLOSE_STATE.get(self);
    if (state === undefined) throw illegalInvocation();
    return state;
  }

  /**
   * WebIDL's `USVString`: the template-literal `ToString` (which *throws*
   * for a `Symbol`, where the `String()` function would not) followed by
   * the well-formed repair.
   */
  function toUSVString(value) {
    if (typeof value === "symbol") {
      throw new TypeError("Cannot convert a Symbol value to a string");
    }
    const text = `${value}`;
    return typeof text.toWellFormed === "function" ? text.toWellFormed() : text;
  }

  /**
   * WebIDL `unsigned short` with the `Clamp` flag — the conversion
   * `close()` uses. The clamp branch rounds toward the even integer,
   * which is why `close(2.5)` is code `2` and not `3`.
   */
  function clampUint16(value) {
    let x = Number(value);
    if (Number.isNaN(x)) x = 0;
    x = Math.min(Math.max(x, 0), 65535);
    return Math.floor(x) % 2 === 0 ? Math.floor(x) : Math.ceil(x);
  }

  /**
   * WebIDL `unsigned short` *without* a flag — the conversion
   * `CloseEvent`'s `code` member uses. The spec's modulo branch keeps the
   * sign of the dividend, which is how node reports `code: -1` for
   * `new CloseEvent("x", { code: -1 })`.
   */
  function moduloUint16(value) {
    const x = Number(value);
    if (Number.isNaN(x) || x === Infinity || x === -Infinity) return 0;
    return Math.trunc(x) % 65536;
  }

  /**
   * The `protocols` argument, as the list of strings the host validates.
   *
   * The union is `DOMString or sequence<DOMString> or WebSocketInit`, and
   * every arm is reachable in practice: a string is *one* protocol (not
   * its characters), a plain object is the dictionary whose `protocols`
   * member is read, an iterable is taken element by element, and a number
   * or `null` goes through `DOMString`. Measured against the request
   * headers node sends: `null` becomes `"null"`, `5` becomes `"5"`, `{}`
   * sends no header at all.
   */
  function websocketProtocols(protocols) {
    if (typeof protocols === "symbol") {
      // The bare case: undici's `DOMString` converter labels the argument
      // `undefined` when neither the prefix nor the label reached it.
      throw new TypeError(
        "undefined: undefined is a symbol, which cannot be converted to a DOMString.",
      );
    }
    let list;
    if (typeof protocols === "string") {
      list = [protocols];
    } else if (protocols === undefined) {
      list = [];
    } else if (protocols !== null && typeof protocols === "object") {
      if (typeof protocols[Symbol.iterator] === "function") {
        list = Array.from(protocols);
      } else if (protocols.protocols === undefined) {
        list = [];
      } else {
        list = Array.from(protocols.protocols);
      }
    } else {
      list = [protocols];
    }
    return list.map((entry, index) => {
      if (typeof entry === "symbol") {
        // `String(symbol)` succeeds, so this has to be refused explicitly:
        // node answers a `TypeError` from the WebIDL `DOMString`
        // converter, not the `SyntaxError` a `"Symbol()"` token would
        // earn. A sequence element is labelled `undefined[i]`; the bare
        // value case is handled above.
        throw new TypeError(
          `undefined: undefined[${index}] is a symbol, which cannot be converted to a DOMString.`,
        );
      }
      return String(entry);
    });
  }

  /** Bytes as base64 — the wire shape the socket events use. */
  function encodeBase64(bytes) {
    return globalThis.__pi_virtual_modules["node:buffer"]
      .Buffer.from(bytes)
      .toString("base64");
  }

  /** Base64 back to an `ArrayBuffer`, copied so it is exactly the frame. */
  function decodeBase64(text) {
    const view = new Uint8Array(
      globalThis.__pi_virtual_modules["node:buffer"].Buffer.from(text, "base64"),
    );
    return view.slice().buffer;
  }

  /**
   * One `send()` argument, split into the frame the host will write.
   *
   * `Blob` and `BufferSource` are the two binary arms of node's union;
   * everything else is `USVString`, including numbers and plain objects.
   */
  function websocketSendData(data) {
    if (data !== null && typeof data === "object") {
      const blob = globalThis.Blob;
      if (typeof blob === "function" && data instanceof blob && typeof data.arrayBuffer === "function") {
        const slot = data[__pi_binary_slot];
        const handle = slot === undefined ? undefined : slot.handle;
        if (typeof handle === "number") {
          const read = __pi_node_call("webBinary.readBase64", { handle });
          return { binary: true, base64: read.base64, bytes: read.size };
        }
      }
      if (data instanceof ArrayBuffer) {
        const view = new Uint8Array(data);
        return { binary: true, base64: encodeBase64(view), bytes: view.byteLength };
      }
      if (ArrayBuffer.isView(data)) {
        const view = new Uint8Array(data.buffer, data.byteOffset, data.byteLength);
        return { binary: true, base64: encodeBase64(view), bytes: view.byteLength };
      }
    }
    const text = toUSVString(data);
    return { binary: false, text, bytes: text.length };
  }

  /** `send()` on a socket that has not connected yet. Node's message. */
  function sentBeforeConnected() {
    if (typeof DOMException === "function") {
      return new DOMException("Sent before connected.", "InvalidStateError");
    }
    return makeDomError("InvalidStateError", "Sent before connected.", 11);
  }

  /** Dispatch one event record the host sent. */
  function dispatchSocketEvent(ws, state, event) {
    if (event.kind === "open") {
      state.readyState = 1;
      state.protocol = event.protocol;
      state.extensions = event.extensions;
      ws.dispatchEvent(new Event("open"));
      return;
    }
    if (event.kind === "message") {
      let data;
      if (event.binary) {
        const buffer = decodeBase64(event.base64);
        data = state.binaryType === "arraybuffer" ? buffer : new Blob([buffer]);
      } else {
        data = event.text;
      }
      ws.dispatchEvent(new MessageEvent("message", { data }));
      return;
    }
    if (event.kind === "error") {
      // Node fires `new ErrorEvent("error", { error: new TypeError(reason) })`
      // with an empty `message`; the host's transport text is carried on
      // the inner error, which is where node puts the only detail it has.
      ws.dispatchEvent(new ErrorEvent("error", { error: new TypeError(event.message || "") }));
      return;
    }
    if (event.kind === "close") {
      state.readyState = 3;
      ws.dispatchEvent(
        new CloseEvent("close", {
          code: event.code,
          reason: event.reason,
          wasClean: event.wasClean,
        }),
      );
    }
  }

  /** The one `await` loop per socket, driven by `host_ws_next`. */
  function pumpSocket(ws) {
    const state = WS_STATE.get(ws);
    if (state === undefined || state.pumping) return;
    state.pumping = true;
    const step = () => {
      if (state.finished) return;
      globalThis.host_ws_next(state.handle).then(
        (raw) => {
          let event;
          try {
            event = JSON.parse(raw);
          } catch (_error) {
            event = { kind: "none" };
          }
          if (event.kind === "none") {
            state.finished = true;
            return;
          }
          dispatchSocketEvent(ws, state, event);
          if (event.kind === "close") {
            state.finished = true;
            return;
          }
          step();
        },
        () => {
          state.finished = true;
        },
      );
    };
    step();
  }

  /**
   * The class of the `error` event, which is *not* a node global.
   *
   * Keeping it out of `globalThis` is the point: node only ever reports it
   * through `event.constructor.name`, and installing it would add a name
   * node's module scope does not have.
   */
  class ErrorEvent extends Event {
    constructor(type, init = {}) {
      if (arguments.length === 0) {
        throw new TypeError(
          "ErrorEvent constructor: 1 argument required, but 0 found.",
        );
      }
      super(type, init);
      const members = init == null ? {} : init;
      ERROR_STATE.set(this, {
        message: members.message === undefined ? "" : toUSVString(members.message),
        filename: members.filename === undefined ? "" : toUSVString(members.filename),
        lineno: members.lineno === undefined ? 0 : Number(members.lineno) || 0,
        colno: members.colno === undefined ? 0 : Number(members.colno) || 0,
        error: members.error === undefined ? null : members.error,
      });
    }

    get message() {
      return errorState(this).message;
    }

    get filename() {
      return errorState(this).filename;
    }

    get lineno() {
      return errorState(this).lineno;
    }

    get colno() {
      return errorState(this).colno;
    }

    get error() {
      return errorState(this).error;
    }
  }

  const ERROR_STATE = new WeakMap();

  function errorState(self) {
    const state = ERROR_STATE.get(self);
    if (state === undefined) throw illegalInvocation();
    return state;
  }

  Object.defineProperty(ErrorEvent.prototype, Symbol.toStringTag, {
    value: "ErrorEvent",
    writable: false,
    enumerable: false,
    configurable: true,
  });
  for (const key of ["message", "filename", "lineno", "colno", "error"]) {
    const descriptor = Object.getOwnPropertyDescriptor(ErrorEvent.prototype, key);
    descriptor.enumerable = true;
    Object.defineProperty(ErrorEvent.prototype, key, descriptor);
  }

  /** A `CloseEvent`: an `Event` with `code`, `reason` and `wasClean`. */
  class CloseEvent extends Event {
    constructor(type, init = {}) {
      if (arguments.length === 0) {
        throw new TypeError(
          "CloseEvent constructor: 1 argument required, but 0 found.",
        );
      }
      super(type, init);
      const members = init == null ? {} : init;
      CLOSE_STATE.set(this, {
        wasClean: Boolean(members.wasClean),
        code: moduloUint16(members.code),
        reason: members.reason === undefined ? "" : toUSVString(members.reason),
      });
    }

    get wasClean() {
      return closeState(this).wasClean;
    }

    get code() {
      return closeState(this).code;
    }

    get reason() {
      return closeState(this).reason;
    }
  }

  Object.defineProperty(CloseEvent.prototype, Symbol.toStringTag, {
    value: "CloseEvent",
    writable: false,
    enumerable: false,
    configurable: true,
  });
  for (const key of ["wasClean", "code", "reason"]) {
    const descriptor = Object.getOwnPropertyDescriptor(CloseEvent.prototype, key);
    descriptor.enumerable = true;
    Object.defineProperty(CloseEvent.prototype, key, descriptor);
  }

  class WebSocket extends EventTarget {
    constructor(url, protocols = undefined) {
      // The arity message is node's, and it fires before the `super()` so
      // no `EventTarget` slots are allocated for a refused construction.
      if (arguments.length === 0) {
        throw new TypeError(
          "WebSocket constructor: 1 argument required, but 0 found.",
        );
      }
      super();
      const opened = __pi_node_call("webSocket.open", {
        url: toUSVString(url),
        protocols: websocketProtocols(protocols),
      });
      const state = {
        handle: opened.handle,
        url: opened.url,
        binaryType: "blob",
        protocol: "",
        extensions: "",
        readyState: 0,
        buffered: 0,
        pumping: false,
        finished: false,
      };
      WS_STATE.set(this, state);
      if (finalizer !== null) finalizer.register(this, opened.handle);
      pumpSocket(this);
    }

    close(code = undefined, reason = undefined) {
      const state = wsState(this);
      const normalizedCode = code === undefined ? null : clampUint16(code);
      const normalizedReason = reason === undefined ? "" : toUSVString(reason);
      __pi_node_call("webSocket.close", {
        handle: state.handle,
        code: normalizedCode,
        reason: normalizedReason,
      });
      // Node marks a socket CLOSING synchronously, before the frame is on
      // the wire, and an extension that polls `readyState` right after
      // `close()` sees 2.
      if (state.readyState < 2) state.readyState = 2;
    }

    send(data) {
      const state = wsState(this);
      if (arguments.length === 0) {
        throw new TypeError(
          "WebSocket.send: 1 argument required, but 0 found.",
        );
      }
      // The conversion runs first, so a bad *type* is a `TypeError` even on
      // a socket that is not open; only then does the state check refuse it.
      const frame = websocketSendData(data);
      // The mirror, not the host's own counter, decides this. Node's state
      // machine is single-threaded, so an extension's synchronous block
      // after `new WebSocket(...)` always observes CONNECTING — while this
      // host's socket thread can already have failed the connection by
      // then. Reading the host's state would make the answer depend on how
      // fast a refused `connect()` returns; the mirror is only advanced by
      // an event the engine dispatched, which is the same edge node sees.
      if (state.readyState === 0) throw sentBeforeConnected();
      // CLOSING and CLOSED are silent no-ops rather than throws.
      if (state.readyState !== 1) return;
      __pi_node_call("webSocket.send", {
        handle: state.handle,
        binary: frame.binary,
        text: frame.text,
        base64: frame.base64,
      });
      state.buffered += frame.bytes;
    }

    get readyState() {
      return wsState(this).readyState;
    }

    get bufferedAmount() {
      const state = wsState(this);
      // The mirror is exact until the socket is live; once it is, the Rust
      // side is the only place that knows how much has actually drained.
      if (state.readyState === 1 || state.readyState === 2) {
        try {
          const info = __pi_node_call("webSocket.info", { handle: state.handle });
          state.buffered = info.bufferedAmount;
          return info.bufferedAmount;
        } catch (_error) {
          // A released or failed socket keeps the last known value.
        }
      }
      return state.buffered;
    }

    get url() {
      return wsState(this).url;
    }

    get extensions() {
      return wsState(this).extensions;
    }

    get protocol() {
      return wsState(this).protocol;
    }
  }

  // The four named handlers, in node's position: after `protocol` and
  // before `binaryType`, because `WebSocket.prototype`'s own key order is
  // part of the surface.
  __pi_define_event_handler(WebSocket.prototype, "open");
  __pi_define_event_handler(WebSocket.prototype, "error");
  __pi_define_event_handler(WebSocket.prototype, "close");
  __pi_define_event_handler(WebSocket.prototype, "message");

  // Node's methods and accessors are `enumerable`, which a class body does
  // not give them. Redefining in place keeps the key order above intact.
  for (const key of ["close", "send", "readyState", "bufferedAmount", "url", "extensions", "protocol"]) {
    const descriptor = Object.getOwnPropertyDescriptor(WebSocket.prototype, key);
    descriptor.enumerable = true;
    Object.defineProperty(WebSocket.prototype, key, descriptor);
  }

  Object.defineProperty(WebSocket.prototype, "binaryType", {
    get() {
      return wsState(this).binaryType;
    },
    set(value) {
      const state = wsState(this);
      // Anything that is not one of the two names is *silently* ignored,
      // which is what node does rather than a `TypeError`.
      if (value === "blob" || value === "arraybuffer") state.binaryType = value;
    },
    enumerable: true,
    configurable: true,
  });

  for (const [name, value] of [
    ["CONNECTING", 0],
    ["OPEN", 1],
    ["CLOSING", 2],
    ["CLOSED", 3],
  ]) {
    for (const holder of [WebSocket, WebSocket.prototype]) {
      Object.defineProperty(holder, name, {
        value,
        writable: false,
        enumerable: true,
        configurable: false,
      });
    }
  }

  Object.defineProperty(WebSocket.prototype, Symbol.toStringTag, {
    value: "WebSocket",
    writable: false,
    enumerable: false,
    configurable: true,
  });

  // The same guard as `Event` / `Blob` above: fill a gap, never replace a
  // working implementation. `CloseEvent` is a node global; `ErrorEvent` is
  // deliberately not installed, because node's is not either.
  if (typeof globalThis.CloseEvent === "undefined") globalThis.CloseEvent = CloseEvent;
  if (typeof globalThis.WebSocket === "undefined") globalThis.WebSocket = WebSocket;
})();
