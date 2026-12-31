const call = (op, args) => globalThis.__pi_node_call(op, args);
// Read on first use, not at install time: `node:net` installs before
// `node:util` in the registry, and pinning the function here would make the
// two modules' boot order a hard dependency rather than a preference.
const inspect = (value) => globalThis.__pi_virtual_modules["node:util"].inspect(value);

/**
 * What Node prints after `Received ` in an `ERR_INVALID_ARG_TYPE`.
 *
 * The shape is measured, not guessed: an object is named by its
 * constructor (`an instance of Object`), a function by its name
 * (`function ` with nothing after it when it is anonymous), and
 * everything else is `type <typeof> (<util.inspect>)` — which is why
 * the single-quote cases need `util.inspect` and not `String()`.
 */
function describe(value) {
  if (value === null) return "null";
  if (value === undefined) return "undefined";
  const kind = typeof value;
  if (kind === "object") {
    const ctor = value.constructor;
    return "an instance of " + ((ctor && ctor.name) || "Object");
  }
  if (kind === "function") return "function " + (value.name || "");
  try {
    return "type " + kind + " (" + inspect(value) + ")";
  } catch (_error) {
    return "type " + kind;
  }
}

/**
 * The value as `String(value)`, for the two messages that quote it.
 * `String` throws on an object with no `toString` and on a null
 * prototype, and neither can reach one of those messages — but a
 * throw here would replace a `TypeError` about the *argument* with a
 * `TypeError` about the *host*, which is a much worse diagnostic.
 */
function printed(value) {
  try {
    return typeof value === "symbol" ? value.toString() : String(value);
  } catch (_error) {
    return "[object]";
  }
}

/**
 * What crosses the bridge for one argument.
 *
 * `v` is deliberately absent for everything JSON cannot carry. A
 * `BigInt` makes `JSON.stringify` throw outright, a cycle does the
 * same, and a function or a symbol is dropped anyway. None of those
 * can be a valid address, so Rust never needs the value: it reads
 * `t` first, and every one of them fails the type check there. The
 * two cases that *do* need a value — a string address and a numeric
 * prefix — are exactly the two that survive.
 */
function arg(value) {
  const kind = typeof value;
  let wire;
  if (kind === "string" || kind === "boolean") wire = value;
  else if (kind === "number") wire = Number.isFinite(value) ? value : null;
  else if (value === null) wire = null;
  return { t: kind, d: describe(value), s: printed(value), v: wire };
}

/** The `type` argument, with the `= "ipv4"` default applied. */
function familyArg(type) {
  return arg(type === undefined ? "ipv4" : type);
}

/**
 * Rethrow a bridge failure as the class Node promises.
 *
 * The distinction is not cosmetic: `https-proxy-agent` reads
 * `error.code` to tell "this host is not allowed to reach there" from
 * "this input was wrong", and an extension that wraps a call in
 * `catch (e) { if (e instanceof TypeError) ... }` misses a
 * `RangeError` entirely if the class is wrong.
 */
function throwShaped(err) {
  const code = err && typeof err.code === "string" ? err.code : null;
  if (code === "ERR_INVALID_ARG_TYPE" || code === "ERR_INVALID_ARG_VALUE") {
    const shaped = new TypeError(err.message);
    shaped.code = code;
    throw shaped;
  }
  if (code === "ERR_OUT_OF_RANGE") {
    const shaped = new RangeError(err.message);
    shaped.code = code;
    throw shaped;
  }
  if (code === "ERR_INVALID_ADDRESS") {
    const shaped = new Error(err.message);
    shaped.code = code;
    throw shaped;
  }
  throw err;
}

function isIP(input) {
  // `"" + input` rather than `String(input)`: the addition rejects a
  // Symbol, which is what Node does, and `String(symbol)` would
  // quietly accept it.
  const text = typeof input === "string" ? input : "" + input;
  return call("net.isIP", { address: text });
}

// The rules of one list. A `WeakMap` rather than a property, so the
// list has no visible own keys — `Object.keys(new BlockList())` is
// `[]` in Node, and `Object.keys` on the prelude's version answered
// `["_rules"]`.
const ruleSets = new WeakMap();

class BlockList {
  constructor() {
    ruleSets.set(this, []);
  }

  addAddress(address, type) {
    const list = ruleSets.get(this);
    try {
      list.push(
        call("net.addRule", {
          method: "addAddress",
          family: familyArg(type),
          address: arg(address),
        }),
      );
    } catch (err) {
      throwShaped(err);
    }
  }

  addRange(start, end, type) {
    const list = ruleSets.get(this);
    try {
      list.push(
        call("net.addRule", {
          method: "addRange",
          family: familyArg(type),
          start: arg(start),
          end: arg(end),
        }),
      );
    } catch (err) {
      throwShaped(err);
    }
  }

  addSubnet(network, prefix, type) {
    const list = ruleSets.get(this);
    try {
      list.push(
        call("net.addRule", {
          method: "addSubnet",
          family: familyArg(type),
          network: arg(network),
          prefix: arg(prefix),
        }),
      );
    } catch (err) {
      throwShaped(err);
    }
  }

  check(address, type) {
    try {
      return call("net.check", {
        address: arg(address),
        family: familyArg(type),
        rules: ruleSets.get(this),
      });
    } catch (err) {
      throwShaped(err);
    }
  }

  /** The rules as text, newest first — Node's own `rules` shape. */
  toJSON() {
    return call("net.rulesText", { rules: ruleSets.get(this) });
  }

  /**
   * Load rules from the text `toJSON` writes.
   *
   * A string is JSON-parsed *here* rather than in Rust, so a malformed
   * one is the `SyntaxError` from `JSON.parse` and not one of ours.
   * Whatever comes out has to be an array; if it is not, the error
   * describes the *parsed* value, which is why `fromJSON('5')` blames
   * the number 5 rather than the string.
   */
  fromJSON(data) {
    // A string is JSON-parsed *here* rather than in Rust, so a
    // malformed one is the `SyntaxError` from `JSON.parse` and not one
    // of ours. Whatever comes out then has to be an array, and the
    // error names the *parsed* value — which is why `fromJSON('5')`
    // blames the number 5 and not the string that spelled it.
    const value = typeof data === "string" ? JSON.parse(data) : data;
    if (!Array.isArray(value)) {
      const shaped = new TypeError(
        'The "data" argument must be of type string or string[]. Received ' + describe(value),
      );
      shaped.code = "ERR_INVALID_ARG_TYPE";
      throw shaped;
    }
    // An array with a non-string in it is refused as a whole, and the
    // refusal names the *array* — `fromJSON([1, 2])` says "an instance
    // of Array", not "Received type number (1)". So this is not a
    // per-entry skip.
    for (const entry of value) {
      if (typeof entry === "string") continue;
      const shaped = new TypeError(
        'The "data" argument must be of type string or string[]. Received ' + describe(value),
      );
      shaped.code = "ERR_INVALID_ARG_TYPE";
      throw shaped;
    }
    const list = ruleSets.get(this);
    try {
      for (const rule of call("net.fromJSON", { entries: value })) list.push(rule);
    } catch (err) {
      // A prefix out of range and a reversed range both come back from
      // Rust as the same codes `addSubnet` / `addRange` throw, and both
      // are `RangeError` / `TypeError` here rather than the one `Error`
      // the bridge raises.
      throwShaped(err);
    }
  }
}

Object.defineProperty(BlockList.prototype, "rules", {
  get: function () {
    return this.toJSON();
  },
  enumerable: false,
  configurable: true,
});


// ---------------------------------------------------------------------------
// Outbound TCP
//
// Everything below this line is the half `BlockList` above could not be: a
// *live* connection rather than a value. The split is the one §5.46.1 of the
// plan writes down, and it is worth restating here because the shape is not
// obvious from the code.
//
//   Rust (`src/net_tcp.rs`) owns the socket: a thread per connection, a
//   `std::net::TcpStream`, the resolver, the socket options, the byte
//   counters. It publishes every number a getter has to answer *synchronously*
//   — `readyState`, `bytesRead`, `localAddress`, `timeout` — through one
//   `host_net_info` call, because a getter cannot await.
//
//   This file owns the *class*, and the class is a subclass of one that
//   already exists: `Socket extends Duplex` is `node:stream`'s own `Duplex`,
//   with its real `_readableState` / `_writableState` / `push()` / backpressure.
//   So `pipe()`, `for await`, `read()`, `readable`, `writable` and the high
//   water mark are not reimplemented here — they are inherited, and the only
//   things this file overrides are the four hooks that talk to a socket:
//   `_write`, `_read`, `_destroy` and the lifecycle `destroy()`.
//
// The events travel the other way as a **direct callback**: `host_net_connect`
// takes this file's dispatcher, and a runtime task calls it. There is no
// polling loop and no per-event tick, which is what §5.46.1's criterion 4
// asks for and what the `WebSocket` global's `await`-per-event pump cannot give.
// ---------------------------------------------------------------------------

const BufferCtor = globalThis.__pi_virtual_modules["node:buffer"].Buffer;
const Duplex = globalThis.__pi_virtual_modules["node:stream"].Duplex;
const Emitter = globalThis.__pi_virtual_modules["node:events"].EventEmitter;

/** Node's four `readyState` values, in the order the numbers arrive. */
const READY_STATES = ["opening", "open", "readOnly", "closed"];

/** Per-socket state that must not be an own property. */
const socketState = new WeakMap();

/** Per-server state, for the same reason. */
const serverState = new WeakMap();

/**
 * A host envelope, turned into the value or thrown.
 *
 * The three fields `error` carries beyond `code` and `message` are
 * `errno`, `syscall` and `address`/`port`, and they are the ones an
 * extension reads: `https-proxy-agent`-shaped code branches on
 * `error.code` to tell "this host may not reach there" from "this input was
 * wrong", and a proxy agent additionally reports `error.address` and
 * `error.port` back to its caller. Dropping them would make a refusal
 * undiagnosable.
 */
function unwrapHost(raw, what) {
  let envelope = raw;
  if (typeof envelope === "string") {
    try {
      envelope = JSON.parse(envelope);
    } catch (_error) {
      throw new Error("the pi extension host returned malformed JSON for " + what);
    }
  }
  if (envelope && envelope.ok === true) return envelope.value;
  const error = new Error(
    (envelope && envelope.message) || ("the pi extension host could not " + what),
  );
  if (envelope && typeof envelope.code === "string") error.code = envelope.code;
  // The one non-node field on this error, and the reason a capability
  // refusal can be told from a syscall failure. See `net_capability_error`.
  if (envelope && envelope.refused === true) error.refused = true;
  if (envelope && typeof envelope.errno === "number") error.errno = envelope.errno;
  if (envelope && typeof envelope.syscall === "string") error.syscall = envelope.syscall;
  if (envelope && typeof envelope.address === "string") error.address = envelope.address;
  if (envelope && typeof envelope.port === "number") error.port = envelope.port;
  throw error;
}

function hostNet(which) {
  const fn = globalThis[which];
  if (typeof fn !== "function") {
    // Every one of these is installed by `install_imports`, so this is only
    // reachable if a host was built without them. The message names the
    // import rather than saying "undefined is not a function", because the
    // first is a diagnosis and the second is a puzzle.
    throw new Error("the pi extension host did not install " + which);
  }
  return fn;
}

/**
 * The four `connect` argument shapes node accepts, as one options object.
 *
 * Measured on node v24.16.0 (`tests/fixtures/net_tcp_probe.mjs` pins every
 * rejection below):
 *
 *   connect()                        ERR_MISSING_ARGS
 *   connect(port)                    port, host "localhost"
 *   connect(port, host)              port, host
 *   connect(port, host, listener)    + `connect` listener
 *   connect({port, host, …})         as written
 *
 * The `port` type check is the one with a real trap: `"8080"` is accepted and
 * resolved, `null` is not, and `70000` is a `RangeError` *before* anything
 * else looks at the host. So the order is: is there an argument at all, then
 * the port's type, then its range, then the host's type.
 */
/**
 * Node's rule for "is this first argument a path or a port?".
 *
 * A **string** is a port when it reads as one and a pipe path when it does
 * not, and that is the whole of node's `isPipeName`. It is worth stating
 * because the two spellings are indistinguishable in the argument list --
 * `listen("8080")` and `listen("/tmp/s.sock")` are the same call shape --
 * and a host that validated the string as a port would answer a
 * `RangeError` where node answers a `Server`. Measured on node v24.16.0:
 * `listen("8081", "127.0.0.1")` listens on TCP port 8081, and
 * `listen("x")` returns a `Server` and then reports a bind failure
 * asynchronously.
 *
 * Not `Number.isNaN`, because node's `toNumber` treats a negative number as
 * "not a number" too -- so `listen(-1)` is a port and is range-checked,
 * which is the behaviour `ERR_SOCKET_BAD_PORT` exists for.
 */
function isPipeName(value) {
  if (typeof value !== "string") return false;
  const port = Number(value);
  return !(port >= 0);
}

function normalizeConnect(args) {
  if (args.length === 0) {
    const error = new TypeError(
      'The "options" or "port" or "path" argument must be specified',
    );
    error.code = "ERR_MISSING_ARGS";
    throw error;
  }
  const first = args[0];
  if (first !== null && typeof first === "object") {
    const options = first;
    // `path` wins over `port` rather than being exclusive. Measured on node
    // v24.16.0: `connect({ path, port })` returns a `Socket` and connects
    // to the path, so a host that rejected the combination would refuse a
    // call node accepts. The port is then not range-checked either, because
    // it is not the endpoint -- validating it would report a bad argument
    // for a value the kernel never sees.
    if (typeof options.path === "string") {
      return {
        path: options.path,
        host: "",
        port: 0,
        allowHalfOpen: Boolean(options.allowHalfOpen),
        noDelay: options.noDelay,
        keepAlive:
          options.keepAlive === undefined
            ? null
            : [Boolean(options.keepAlive), Number(options.keepAliveInitialDelay) || 0],
        listener: typeof args[1] === "function" ? args[1] : null,
      };
    }
    validatePortOption(options.port);
    return {
      path: null,
      host: options.host === undefined ? "localhost" : String(options.host),
      port: Number(options.port === undefined ? 0 : options.port),
      allowHalfOpen: Boolean(options.allowHalfOpen),
      noDelay: options.noDelay,
      keepAlive:
        options.keepAlive === undefined
          ? null
          : [Boolean(options.keepAlive), Number(options.keepAliveInitialDelay) || 0],
      listener: typeof args[1] === "function" ? args[1] : null,
    };
  }
  // A path in the scalar position ends the normalization: there is no
  // second argument to read a host out of, and `connect("x", "1.2.3.4")`
  // is still a connection to the pipe named `x`.
  if (isPipeName(first)) {
    return {
      path: String(first),
      host: "",
      port: 0,
      allowHalfOpen: Boolean(args[1] && args[1].allowHalfOpen),
      noDelay: args[1] ? args[1].noDelay : undefined,
      keepAlive:
        !args[1] || args[1].keepAlive === undefined
          ? null
          : [Boolean(args[1].keepAlive), Number(args[1].keepAliveInitialDelay) || 0],
      listener: typeof args[2] === "function" ? args[2] : null,
    };
  }
  // The scalar form. `port` is required here and its type is checked
  // before the host is looked at, so `connect(null)` blames the port.
  validatePortOption(first);
  const port = Number(first);
  if (args.length > 1 && args[1] !== null && typeof args[1] === "object") {
    const error = new TypeError(
      'The "options" argument must be of type object. Received ' + describe(args[1]),
    );
    error.code = "ERR_INVALID_ARG_TYPE";
    throw error;
  }
  return {
    path: null,
    host: args.length > 1 && args[1] !== undefined ? String(args[1]) : "localhost",
    port,
    allowHalfOpen: Boolean(args[1] && args[1].allowHalfOpen),
    noDelay: args[1] ? args[1].noDelay : undefined,
    keepAlive:
      !args[1] || args[1].keepAlive === undefined
        ? null
        : [Boolean(args[1].keepAlive), Number(args[1].keepAliveInitialDelay) || 0],
    listener: typeof args[2] === "function" ? args[2] : null,
  };
}

/**
 * `ERR_SOCKET_BAD_PORT` and its type-check sibling, in node's two wordings.
 *
 * There are two, and the asymmetry between them is node's rather than
 * tidy. Measured on node v24.16.0:
 *
 *   connect(true)              The "options.port" property must be …
 *   listen(true)               The argument 'options' is invalid. …
 *   connect(-1) / listen(-1)   Port should be >= 0 and < 65536. …
 *   listen({port: -1})         options.port should be >= 0 and < 65536. …
 *
 * So the *type* message always names the `options.port` property, even for
 * the scalar form, while the *range* message names `Port` for a scalar and
 * `options.port` for the options object. `property` is the range label;
 * the type label is fixed. An extension matching on either string would be
 * wrong about the other if they were normalised.
 *
 * The range message also ends in a period after the rendered value and the
 * type message does not, which is the kind of detail that survives into
 * test fixtures and breaks them if it is "tidied".
 */
function validatePortOption(port, property) {
  if (port === undefined) return;
  if (port === null || typeof port === "boolean" || typeof port === "object" ||
      typeof port === "function" || typeof port === "symbol") {
    const error = new TypeError(
      'The "options.port" property must be one of type number or string. Received ' +
        describe(port),
    );
    error.code = "ERR_INVALID_ARG_TYPE";
    throw error;
  }
  const value = Number(port);
  if (Number.isNaN(value) || value < 0 || value >= 65536) {
    const label = property || "Port";
    const error = new RangeError(
      label + " should be >= 0 and < 65536. Received " + describe(port) + ".",
    );
    error.code = "ERR_SOCKET_BAD_PORT";
    throw error;
  }
}

/**
 * The `Socket` a `Server` hands to its `connection` listener.
 *
 * Node's own constructor with a `handle` already attached, which is the
 * one case where the transport half is skipped: there is nothing to
 * connect, so this only registers the dispatcher and adopts the address
 * pair the accept thread already reported.
 */
class Socket extends Duplex {
  // One declared parameter, so `Socket.length` is `1` the way node's is:
  // node's constructor takes options and nothing else, and a
  // `connectionListener` here would both change the arity an extension can
  // read and accept an argument node ignores.
  constructor(options) {
    const opts = options === null || typeof options !== "object" ? {} : options;
    super({ allowHalfOpen: Boolean(opts.allowHalfOpen) });
    this.allowHalfOpen = Boolean(opts.allowHalfOpen);
    this.connecting = false;
    this.server = opts.server || null;
    this._host = null;
    // A socket that has not connected yet reports `readyState` `"open"`
    // with `pending` true — measured, and surprising enough to be worth
    // pinning: node has already allocated the JS object and has not yet
    // decided there is no connection.
    socketState.set(this, {
      handle: 0,
      closed: false,
      hadError: false,
      fresh: { readyState: 1, destroyed: false, connecting: false, pending: true,
               bytesRead: 0, bytesWritten: 0, timeout: 0,
               local: null, remote: null, typeOfService: null },
    });
  }

  /** Start connecting. Returns `this`, as node does. */
  connect(options, listener) {
    const normalized = normalizeConnect(
      options === undefined && listener === undefined ? [] : [options, listener],
    );
    this._host = normalized.host;
    if (normalized.listener) this.once("connect", normalized.listener);
    const state = socketState.get(this);
    if (state.handle !== 0 || state.closed) return this;
    const opened = unwrapHost(
      hostNet("host_net_connect")(
        JSON.stringify({
          path: normalized.path === undefined ? null : normalized.path,
          host: normalized.host,
          port: normalized.port,
          allowHalfOpen: normalized.allowHalfOpen,
          noDelay: normalized.noDelay === undefined ? null : normalized.noDelay,
          keepAlive: normalized.keepAlive,
          // Set by `node:tls`; `node:net` never sets it. The host completes
          // the handshake *before* the connection event, so a socket that
          // carries this is already secure by the time `connected` arrives —
          // which is what lets `dispatch` emit `secureConnect` from the same
          // event rather than a second one.
          tls: this._piTlsOptions === undefined ? null : this._piTlsOptions,
        }),
        (event) => dispatch(this, event),
      ),
      "connect",
    );
    // A refused connect has no handle, and `opened.handle` is `undefined`
    // for it. Assigning that over the constructor's `0` would leave the
    // state saying "a socket exists" while the handle is not a handle, and
    // the first `destroy()` would hand `undefined` to the host -- which
    // rquickjs rejects, because an `i64` is read as an `f64` and
    // `undefined` is not a number. Leaving the `0` in place is what makes
    // every later `socketOp` the no-op it is meant to be.
    if (opened.handle !== undefined && opened.handle !== null) state.handle = opened.handle;
    this.connecting = true;
    // Node emits `connect` from a listener registered *before* the connect
    // is started; when the host connects synchronously — the refused case —
    // that listener has to still be there, which it is, because `connect`
    // registers it above before calling the host.
    if (opened.error) {
      const error = socketError(opened.error);
      this.connecting = false;
      queueMicrotask(() => this.emit("error", error));
    }
    return this;
  }

  /**
   * The address pair, as node's `address()`.
   *
   * `{}` rather than `null` for a socket with no connection: node returns an
   * object with every field `undefined`, and an extension that reads
   * `address() && address().port` depends on that being truthy.
   */
  address() {
    const info = this.__pi_info();
    if (!info) return {};
    return {
      address: info.local ? info.local.address : undefined,
      family: info.local ? info.local.family : undefined,
      port: info.local ? info.local.port : undefined,
    };
  }

  get readyState() {
    // Node's own getter short-circuits on `connecting` (`if (this.connecting
    // || !this._handle) return 'opening'`): a socket is `opening` from the
    // moment `connect()` returns until the `connect` event is emitted. The
    // host's transport can finish the dial on its own thread before that
    // event is dispatched, so reading `host_net_info` directly here would
    // report `open` several loop turns early. `dispatch` clears
    // `connecting` immediately before emitting `connect`, so the post-event
    // answer is still the host's.
    if (this.connecting) return "opening";
    const info = this.__pi_info();
    return info ? READY_STATES[info.readyState] : "closed";
  }

  // `connecting` is the gate on all six address getters and on `pending`:
  // this host's transport completes its connection synchronously inside
  // `connect()`, but node does not — the lookup and the OS handshake
  // finish on a later loop turn, and until the `connect` event fires
  // node's getters still report the pre-connect answer (`pending` true,
  // every address `undefined`). The probe in `tests/net_tcp.rs` reads the
  // socket between `net.connect()` returning and `connect` firing, and
  // without this gate it would see the post-connect state three loop
  // turns early. `dispatch` clears `connecting` before the `connect`
  // listener runs, so the real addresses are visible from the event on.

  get pending() {
    if (this.connecting) return true;
    const info = this.__pi_info();
    return info ? Boolean(info.pending) : false;
  }

  get bytesRead() {
    const info = this.__pi_info();
    return info ? info.bytesRead : 0;
  }

  get bytesWritten() {
    const info = this.__pi_info();
    return info ? info.bytesWritten : 0;
  }

  get localAddress() {
    if (this.connecting) return undefined;
    const info = this.__pi_info();
    return info && info.local ? info.local.address : undefined;
  }

  get localPort() {
    if (this.connecting) return undefined;
    const info = this.__pi_info();
    return info && info.local ? info.local.port : undefined;
  }

  get localFamily() {
    if (this.connecting) return undefined;
    const info = this.__pi_info();
    return info && info.local ? info.local.family : undefined;
  }

  get remoteAddress() {
    if (this.connecting) return undefined;
    const info = this.__pi_info();
    return info && info.remote ? info.remote.address : undefined;
  }

  get remotePort() {
    if (this.connecting) return undefined;
    const info = this.__pi_info();
    return info && info.remote ? info.remote.port : undefined;
  }

  get remoteFamily() {
    if (this.connecting) return undefined;
    const info = this.__pi_info();
    return info && info.remote ? info.remote.family : undefined;
  }

  setTimeout(msecs, callback) {
    socketOp(this, "setTimeout", String(msecs));
    // An own property, not an accessor, and that is node's arrangement
    // rather than a shortcut. Measured on node v24.16.0: a fresh socket has
    // no `timeout` at all and reads `undefined`, and `setTimeout(0)` adds
    // `timeout` to `Object.getOwnPropertyNames(socket)` with the value `0`.
    // A getter cannot express that pair -- it has no way to be absent for one
    // socket and present-and-zero for the next -- so the value is written
    // here, which leaves the read inherited from the instance and keeps
    // `Object.getOwnPropertyNames(net.Socket.prototype)` at the twenty-six
    // names node publishes rather than twenty-seven.
    this.timeout = Number(msecs);
    if (typeof callback === "function") this.once("timeout", callback);
    return this;
  }

  /**
   * The members node publishes on `Socket.prototype` but that this host
   * cannot make meaningful, kept so the prototype carries node's names.
   *
   * `bufferSize` is the readable buffer's length and `undefined` rather
   * than `0` before anything has been read -- measured on node v24.16.0,
   * where it is a getter over a symbol the host does not have. `read` is
   * the stream's `read`, which here means what a caller's `socket.read(n)`
   * means anyway: the transport already reads continuously, so there is no
   * separate nudge to give. `destroySoon` and `resetAndDestroy` are node's
   * two deprecated spellings of `destroy`.
   */
  get bufferSize() {
    const length = this._readableState.length;
    return length > 0 ? length : undefined;
  }

  read(size) {
    return Duplex.prototype.read.call(this, size);
  }

  destroySoon() {
    return this.destroy();
  }

  resetAndDestroy() {
    return this.destroy();
  }

  setNoDelay(noDelay) {
    socketOp(this, "setNoDelay", noDelay === false ? "false" : "true");
    return this;
  }

  setKeepAlive(enable, initialDelay) {
    socketOp(this, "setKeepAlive", JSON.stringify([enable !== false, initialDelay || 0]));
    return this;
  }

  setTypeOfService(type) {
    socketOp(this, "setTypeOfService", String(Number(type) | 0));
    return this;
  }

  getTypeOfService() {
    const info = this.__pi_info();
    return info && info.typeOfService !== null && info.typeOfService !== undefined
      ? info.typeOfService
      : 8;
  }

  ref() {
    return this;
  }

  unref() {
    return this;
  }

  /**
   * The teardown, as the inherited `destroy` asks for it.
   *
   * `Socket.prototype` publishes no `destroy` of its own -- measured on
   * node v24.16.0, the name is absent from
   * `Object.getOwnPropertyNames(net.Socket.prototype)` because a socket
   * destroys as the `Duplex` it is. This is that subclass's half of the
   * work, and it is reached through the hook rather than by overriding
   * `destroy`, so an extension that calls `socket.destroy()` gets the
   * stream's `destroy` -- with the stream's synchronous `destroyed` and its
   * `error`-before-`close` order -- plus the transport's teardown.
   *
   * It does *not* emit `close` itself. Node's `destroy()` is a request and
   * the `close` event is the confirmation, which is observable: a
   * `destroy()` on a socket with a peer that has not answered still emits
   * `close`, and it emits it after the teardown rather than inside the
   * call. So this marks the request and the transport's `Close` event does
   * the emitting -- which is the whole reason the event is a callback and
   * not a flag this class polls.
   */
  __pi_on_destroy(error) {
    const state = socketState.get(this);
    if (state.closed) return;
    if (error !== undefined && error !== null) {
      state.hadError = true;
      this._readableState.errored = error;
      this._writableState.errored = error;
    }
    this.connecting = false;
    // A socket whose `connect` was refused never had a transport, so there
    // is nothing for the host to tear down and no `Close` event will ever
    // come back for it. Node still emits `close` on such a socket -- on
    // the next tick, not inside the call -- so this one has to be emitted
    // here or an extension that waits for `close` waits forever. Every
    // socket that *did* reach the transport leaves this branch alone, and
    // its `Close` event remains the only thing that emits.
    if (state.handle === 0) {
      state.closed = true;
      queueMicrotask(() => this.emit("close", Boolean(state.hadError)));
      return;
    }
    socketOp(this, "destroy", null);
  }

  /**
   * Suppresses the stream's own `close`, because the transport's is the
   * real one and arrives after the teardown rather than inside the call.
   */
  __pi_emit_close() {}

  /**
   * The write half's close.
   *
   * `Duplex.end()` finishes the *JavaScript* writable side — it drains the
   * buffer and emits `finish` — and on a socket the transport has to learn
   * about it too, or the peer waits for a `FIN` that never comes. So this
   * calls the inherited `end` and then shuts the socket's write half down,
   * in that order: the bytes `end(chunk)` wrote have to be on the wire
   * before the `FIN` that follows them.
   */
  end(chunk, encoding, callback) {
    const result = Duplex.prototype.end.call(this, chunk, encoding, callback);
    endWrite(this);
    return result;
  }

  /** The node-shaped name for a `destroy(error)` argument. */
  __pi_fail(error) {
    const state = socketState.get(this);
    state.hadError = true;
    this._readableState.errored = error;
    this._writableState.errored = error;
    this.emit("error", error);
  }

  /**
   * The synchronous read every getter above is built on.
   *
   * Cached per event rather than per call: a getter that asked the host
   * each time would be a bridge round trip inside `bytesRead`, and the
   * numbers only move when an event arrives — which is exactly when
   * `dispatch` drops the cache.
   */
  __pi_info() {
    const state = socketState.get(this);
    if (!state) return null;
    if (state.handle === 0) return state.fresh;
    if (!state.last) {
      state.last = unwrapHost(hostNet("host_net_info")(state.handle), "read a socket");
    }
    return state.last;
  }

  _write(chunk, encoding, callback) {
    const state = socketState.get(this);
    if (state.handle === 0 || state.closed) {
      callback(new Error("This socket is closed"));
      return;
    }
    const bytes = toBytes(chunk, encoding);
    try {
      socketOp(this, "write", base64Of(bytes));
    } catch (error) {
      callback(error);
      return;
    }
    callback(null);
  }

  /**
   * Resume reading.
   *
   * The hook `Readable` calls when its buffer drains, so this is where a
   * paused socket is restarted. The transport's `Pause` is the real
   * backpressure: the kernel socket buffer stops filling, which is a
   * stronger signal than a JavaScript buffer that keeps accepting.
   */
  _read() {
    socketOp(this, "resume", null);
  }

  pause() {
    socketOp(this, "pause", null);
    return Duplex.prototype.pause.call(this);
  }

  resume() {
    socketOp(this, "resume", null);
    return Duplex.prototype.resume.call(this);
  }
}

/** The `end()` half: node closes the write side and the read side follows. */
function endWrite(socket) {
  socketOp(socket, "end", null);
}

/** `Socket` with a handle already attached, for a server's `connection`. */
Socket.__pi_adopt = function __pi_adopt(handle, local, remote, options) {
  const socket = new Socket(options || {});
  const state = socketState.get(socket);
  state.handle = handle;
  state.fresh = null;
  state.last = { readyState: 1, destroyed: false, connecting: false, pending: false,
                 bytesRead: 0, bytesWritten: 0, timeout: 0, local, remote,
                 typeOfService: null };
  return socket;
};

/** Send one command down to the thread that owns this socket. */
function socketOp(socket, op, arg) {
  const state = socketState.get(socket);
  if (!state || state.handle === 0) return;
  const host = hostNet("host_net_socket");
  const envelope =
    arg === null || arg === undefined ? host(state.handle, op) : host(state.handle, op, arg);
  unwrapHost(envelope, op + " a socket");
}

/** A chunk as bytes, in the encoding `write` resolved it to. */
function toBytes(chunk, encoding) {
  if (typeof chunk === "string") {
    return BufferCtor.from(chunk, encoding || "utf8");
  }
  if (BufferCtor.isBuffer(chunk)) return chunk;
  if (chunk instanceof Uint8Array) return BufferCtor.from(chunk);
  if (chunk instanceof ArrayBuffer) return BufferCtor.from(new Uint8Array(chunk));
  // Node's `write` accepts a number-like object through `String(value)` in
  // non-object mode; the host's `Writable` has already decoded strings, so
  // this only sees a genuine object-mode value, which a socket is not.
  throw new TypeError(
    "The \"chunk\" argument must be of type string or an instance of Buffer, TypedArray, or DataView. Received " +
      describe(chunk),
  );
}

function base64Of(bytes) {
  let binary = "";
  for (let index = 0; index < bytes.length; index++) binary += String.fromCharCode(bytes[index]);
  return btoa(binary);
}

/** A host error envelope, as the `Error` node would have thrown. */
function socketError(payload) {
  const error = new Error(payload.message || "socket error");
  if (payload.code) error.code = payload.code;
  if (typeof payload.errno === "number") error.errno = payload.errno;
  if (payload.syscall) error.syscall = payload.syscall;
  if (payload.address) error.address = payload.address;
  if (typeof payload.port === "number") error.port = payload.port;
  return error;
}

/**
 * One transport event, as an object.
 *
 * The host hands events over as JSON text, the same wire format as the
 * `{ok, value}` envelopes `unwrapHost` reads, so that a runtime task can
 * carry them as a `String` and this side can read them with one parser
 * rather than two. Anything that is already an object is passed through, so
 * a caller inside this file is not forced through the text form.
 */
function eventOf(raw) {
  return typeof raw === "string" ? JSON.parse(raw) : raw;
}

/**
 * One transport event, turned into the events node emits.
 *
 * The order is node's and it is not the order they arrive: `error` before
 * `close`, `end` before either, and a `data` chunk pushed into the readable
 * side rather than emitted — because `push` is what feeds `pipe()` and
 * `for await`, and an emitted `data` would bypass both.
 */
function dispatch(socket, raw) {
  const state = socketState.get(socket);
  if (!state) return;
  const event = eventOf(raw);
  // The getter cache has to go on every event: a `data` chunk changes
  // `bytesRead`, and a `Close` changes `readyState` and `destroyed`.
  state.last = null;
  switch (event.t) {
    case "connected":
      state.last = null;
      socket.connecting = false;
      socket.emit("connect");
      // Node's `TLSSocket` emits `secureConnect` after the handshake and
      // `connect` for the transport underneath. The host does both before
      // this event, so the order here is the one a listener sees either way.
      if (socket.encrypted === true) socket.emit("secureConnect");
      socket.emit("ready");
      return;
    case "data":
      socket.push(BufferCtor.from(event.base64, "base64"));
      return;
    case "end":
      socket.push(null);
      if (!socket.allowHalfOpen) endWrite(socket);
      return;
    case "timeout":
      // Node emits `timeout` and then destroys the socket *itself*, so a
      // caller that only listens for `timeout` still sees `close`.
      socket.emit("timeout");
      socket.destroy();
      return;
    case "error": {
      const error = socketError(event);
      state.hadError = true;
      // A socket that failed to connect is not connecting any more, and
      // node's `connecting` says so before the `error` listener runs.
      socket.connecting = false;
      socket._readableState.errored = error;
      socket._writableState.errored = error;
      socket.emit("error", error);
      return;
    }
    case "close": {
      if (state.closed) return;
      state.closed = true;
      state.last = null;
      socket.connecting = false;
      socket._readableState.destroyed = true;
      socket._writableState.destroyed = true;
      socket.emit("close", Boolean(state.hadError));
      return;
    }
    default:
      return;
  }
}

// ---------------------------------------------------------------------------
// `node:net`'s listener half
// ---------------------------------------------------------------------------

class Server extends Emitter {
  constructor(options, connectionListener) {
    super();
    const opts = options === null || typeof options !== "object" ? {} : options;
    if (options !== undefined && options !== null &&
        (typeof options === "number" || typeof options === "string")) {
      const error = new TypeError(
        'The "options" argument must be of type object. Received ' + describe(options),
      );
      error.code = "ERR_INVALID_ARG_TYPE";
      throw error;
    }
    this.allowHalfOpen = Boolean(opts.allowHalfOpen);
    this.pauseOnConnect = Boolean(opts.pauseOnConnect);
    this.noDelay = opts.noDelay;
    this.keepAlive = opts.keepAlive;
    this.keepAliveInitialDelay = opts.keepAliveInitialDelay;
    // `maxConnections` is a plain property, which is what node has: measured
    // on node v24.16.0, `net.Server.prototype` has no `maxConnections`
    // accessor and a fresh server answers `undefined` for it. Writing the
    // option straight onto the instance reproduces both -- a configured cap
    // is readable, an unconfigured one reads `undefined` rather than `0`, and
    // the prototype carries the eight names node's does.
    if (opts.maxConnections !== undefined) this.maxConnections = opts.maxConnections;
    this._maxListeners = 0;
    serverState.set(this, { id: 0, listening: false, port: 0, address: null });
    // Node only attaches the listener when it is a function, so
    // `createServer({}, 5)` is a `Server` rather than a `TypeError`.
    // Measured on node v24.16.0, and the difference is visible: a caller
    // that passes a listener it built conditionally should get a server
    // that accepts connections it can attach to later.
    if (typeof connectionListener === "function") {
      this.on("connection", connectionListener);
    }
  }

  /**
   * Bind, and start accepting.
   *
   * The three argument shapes are `(port[, host][, cb])`,
   * `(path[, cb])` and `(options[, cb])`, and the *type* checks run before
   * the bind so a `RangeError` for a bad port is thrown from the call
   * rather than emitted — which is what node does and what an extension's
   * `try { listen(...) } catch` depends on.
   */
  listen(...args) {
    const normalized = normalizeListen(args);
    const state = serverState.get(this);
    if (state.listening) {
      const error = new Error("Listen method has been called more than once without closing.");
      error.code = "ERR_SERVER_ALREADY_LISTEN";
      throw error;
    }
    let bound;
    try {
      bound = unwrapHost(
        hostNet("host_net_listen")(
          JSON.stringify({
            path: normalized.path === undefined ? null : normalized.path,
            host: normalized.host,
            port: normalized.port,
            allowHalfOpen: this.allowHalfOpen,
            noDelay: this.noDelay === undefined ? null : this.noDelay,
            keepAlive:
              this.keepAlive === undefined
                ? null
                : [Boolean(this.keepAlive), Number(this.keepAliveInitialDelay) || 0],
            ipv6Only: Boolean(normalized.ipv6Only),
          }),
          (event) => this.__pi_event(event),
        ),
        "listen",
      );
    } catch (error) {
      // A *bind* failure is reported on a task, not by throwing. Measured on
      // node v24.16.0, `listen(<a path that is taken>)` and `listen(<a port
      // already bound>)` both return the `Server` and emit `error` on a
      // later tick, and an extension's `try { listen() } catch` does not see
      // either. Throwing here would be the wrong answer in the direction
      // that breaks the common shape: attach `server.on("error")`, call
      // `listen`, and let the event say no.
      //
      // A **capability refusal** is the one failure that stays a throw, and
      // it is not a bind failure at all: the host declined to attempt it.
      // Node has no analogue, so the rule is the host's own — a denial is
      // not something an extension may absorb with a listener, which is
      // what makes `deny_caps: [http]` mean what it says. The host marks
      // these with `refused`, because the codes overlap with the ones a
      // real bind failure carries and the code cannot be the test.
      if (error && error.refused) throw error;
      queueMicrotask(() => this.emit("error", error));
      return this;
    }
    state.id = bound.id;
    state.port = bound.port;
    state.listening = true;
    if (normalized.callback) this.once("listening", normalized.callback);
    // Node emits `listening` from a task, not synchronously, so a
    // `listen(...); server.on('listening')` still catches it.
    queueMicrotask(() => this.__pi_emitListening());
    return this;
  }

  /** The bound address, or `null` before `listen` and after `close`. */
  address() {
    const state = serverState.get(this);
    if (!state.listening || state.id === 0) return null;
    return unwrapHost(hostNet("host_net_server")(state.id, "address"), "read a server address");
  }

  get listening() {
    return serverState.get(this).listening;
  }

  getConnections(callback) {
    const state = serverState.get(this);
    if (typeof callback !== "function") {
      const error = new TypeError(
        'The "callback" argument must be of type function. Received ' + describe(callback),
      );
      error.code = "ERR_INVALID_ARG_TYPE";
      throw error;
    }
    if (!state.listening) {
      const error = new Error("Server is not running.");
      error.code = "ERR_SERVER_NOT_RUNNING";
      queueMicrotask(() => callback(error));
      return this;
    }
    const count = unwrapHost(
      hostNet("host_net_server")(state.id, "connections"),
      "count connections",
    );
    queueMicrotask(() => callback(null, count));
    return this;
  }

  /**
   * Stop accepting and release the port.
   *
   * Node's `close` is *not* `unref`-like: it stops listening immediately and
   * emits `close` once every accepted connection is gone. This emits it
   * right away, which is the one timing difference recorded in
   * `tests/net_tcp.rs::DIVERGENCES` — a server with a live connection would
   * keep the host's `close` pending for as long as that connection lives.
   */
  close(callback) {
    const state = serverState.get(this);
    if (!state.listening) {
      const error = new Error("Server is not running.");
      error.code = "ERR_SERVER_NOT_RUNNING";
      if (typeof callback === "function") queueMicrotask(() => callback(error));
      return this;
    }
    unwrapHost(hostNet("host_net_server")(state.id, "close"), "close a server");
    state.listening = false;
    state.id = 0;
    if (typeof callback === "function") this.once("close", callback);
    queueMicrotask(() => this.emit("close"));
    return this;
  }

  ref() {
    return this;
  }

  unref() {
    return this;
  }

  __pi_emitListening() {
    if (!serverState.get(this).listening) return;
    this.emit("listening");
  }

  /** One transport event for this server. */
  __pi_event(raw) {
    const state = serverState.get(this);
    const event = eventOf(raw);
    switch (event.t) {
      case "accepted": {
        const socket = Socket.__pi_adopt(event.handle, event.local, event.remote, {
          allowHalfOpen: this.allowHalfOpen,
          server: this,
        });
        // Claim the connection's buffered events *before* the `connection`
        // listener runs, so a listener that reads synchronously sees the
        // same order the transport saw. The handle is live from the
        // `Accepted` event, so this cannot fail for want of a socket.
        unwrapHost(
          hostNet("host_net_attach")(event.handle, (transport) => dispatch(socket, transport)),
          "attach a socket",
        );
        socket.server = this;
        this.emit("connection", socket);
        return;
      }
      case "closed":
        state.listening = false;
        this.emit("close");
        return;
      default:
        return;
    }
  }
}

/** The three `listen` argument shapes, with node's validation order. */
function normalizeListen(args) {
  const first = args[0];
  const callback =
    typeof args[args.length - 1] === "function" ? args[args.length - 1] : null;
  if (first !== null && typeof first === "object") {
    const options = first;
    // `path` beats `port` here too, and for the same measured reason.
    if (typeof options.path === "string") {
      return {
        path: options.path,
        host: "",
        port: 0,
        ipv6Only: false,
        callback: typeof args[1] === "function" ? args[1] : null,
      };
    }
    validatePortOption(options.port, '"options.port" property');
    return {
      path: null,
      host: options.host === undefined ? "" : String(options.host),
      port: Number(options.port === undefined ? 0 : options.port),
      ipv6Only: Boolean(options.ipv6Only),
      callback: typeof args[1] === "function" ? args[1] : null,
    };
  }
  // `listen("x")` is a pipe, so it must not be range-checked as a port:
  // node returns the `Server` and reports the bind failure on a later
  // tick, and a synchronous `RangeError` here would be a failure the
  // caller cannot catch with a `try` around the bind it did correctly.
  if (isPipeName(first)) {
    return { path: String(first), host: "", port: 0, ipv6Only: false, callback };
  }
  // `listen()` with no argument is a random port on the wildcard address,
  // not a mistake: measured on node v24.16.0 it listens on `::` and reports
  // the port the OS gave it. Refusing it would break the `server.listen()`
  // shorthand, which is the form an extension writes when it does not care
  // which port it gets.
  if (first === undefined) {
    return { path: null, host: "", port: 0, ipv6Only: false, callback };
  }
  // The `options.port` label even in the scalar form, which is node's
  // asymmetry and not a typo here: measured on node v24.16.0,
  // `createServer().listen(-1)` says `options.port should be >= 0 and <
  // 65536.` while `connect(-1)` says `Port should be >= 0 and < 65536.`.
  // An extension matching on the string has to match on both.
  validatePortOption(first, "options.port");
  const host = args.length > 1 && args[1] !== undefined && typeof args[1] !== "function"
    ? String(args[1])
    : "";
  return { path: null, host, port: Number(first), ipv6Only: false, callback };
}

function createServer(options, connectionListener) {
  // `createServer(connectionListener)` is node's one-argument form, so a
  // leading function is the listener rather than the options. Without this
  // the server comes back with no `connection` listener at all -- and since
  // a `Server` with no listener drops the connections it accepts, that
  // reads as "the server never accepted anything" rather than as the
  // argument mistake it is.
  if (typeof options === "function" && connectionListener === undefined) {
    return new Server({}, options);
  }
  return new Server(options, connectionListener);
}

function connect(...args) {
  const normalized = normalizeConnect(args);
  const socket = new Socket({ allowHalfOpen: normalized.allowHalfOpen });
  return socket.connect(
    { path: normalized.path === undefined ? null : normalized.path,
      port: normalized.port, host: normalized.host, allowHalfOpen: normalized.allowHalfOpen,
      noDelay: normalized.noDelay, keepAlive: normalized.keepAlive },
    normalized.listener,
  );
}

// ---------------------------------------------------------------------------
// `SocketAddress` — a value, so it is the one class here with no transport
// ---------------------------------------------------------------------------

/**
 * Node's `SocketAddress`, which is a plain value object: four getters and
 * a `toJSON`. There is no socket behind it, which is why this one is not a
 * `Stream` and why it costs no Rust at all.
 *
 * The defaults are measured: `new SocketAddress()` answers
 * `{address: "127.0.0.1", port: 0, family: "ipv4", flowlabel: 0}`, so a
 * missing `address` is not an error but the loopback. A `family` that is
 * not `"ipv4"` / `"ipv6"` is `ERR_INVALID_ARG_VALUE` and an `address` that
 * does not parse for the family is `ERR_INVALID_ADDRESS` — two different
 * classes of mistake, and an extension that gets one wrong needs to know
 * which.
 */
class SocketAddress {
  // No declared parameter, so `SocketAddress.length` is `0` — measured on
  // node v24.16.0. The option is still read from `arguments[0]`, which is
  // how node spells it: a class constructor's declared arity is part of
  // the published shape and an extension can read it.
  constructor() {
    const options = arguments[0];
    if (options !== undefined && (options === null || typeof options !== "object")) {
      const error = new TypeError(
        'The "options" argument must be of type object. Received ' + describe(options),
      );
      error.code = "ERR_INVALID_ARG_TYPE";
      throw error;
    }
    const opts = options || {};
    const family = opts.family === undefined ? "ipv4" : String(opts.family);
    if (family !== "ipv4" && family !== "ipv6") {
      const error = new TypeError(
        "The property 'options.family' is invalid. Received '" + family + "'",
      );
      error.code = "ERR_INVALID_ARG_VALUE";
      throw error;
    }
    const address = opts.address === undefined ? "127.0.0.1" : String(opts.address);
    if (call("net.isIP", { address }) !== (family === "ipv4" ? 4 : 6)) {
      const error = new Error("Invalid socket address");
      error.code = "ERR_INVALID_ADDRESS";
      throw error;
    }
    const port = opts.port === undefined ? 0 : Number(opts.port);
    this[SLOTS.address] = address;
    this[SLOTS.port] = port;
    this[SLOTS.family] = family;
    this[SLOTS.flowlabel] = opts.flowlabel === undefined ? 0 : Number(opts.flowlabel);
  }

  get address() {
    return this[SLOTS.address];
  }

  get port() {
    return this[SLOTS.port];
  }

  get family() {
    return this[SLOTS.family];
  }

  get flowlabel() {
    return this[SLOTS.flowlabel];
  }

  toJSON() {
    return {
      address: this[SLOTS.address],
      port: this[SLOTS.port],
      family: this[SLOTS.family],
      flowlabel: this[SLOTS.flowlabel],
    };
  }
}

/**
 * Node's `SocketAddress` keeps its four values in private internal slots,
 * and `Object.keys(new SocketAddress({...}))` is `[]`. Four own properties
 * would be `["address", "port", "family", "flowlabel"]`, and an extension
 * that enumerated the object would see a difference that has nothing to do
 * with the address. `Symbol`s are the closest thing to a private field that
 * a class can have without a `WeakMap`, and they keep `Object.keys` empty.
 */
const SLOTS = {
  address: Symbol("address"),
  port: Symbol("port"),
  family: Symbol("family"),
  flowlabel: Symbol("flowlabel"),
};

// ---------------------------------------------------------------------------
// The auto-select-family accessors
//
// `getaddrinfo` already returns both families here, and `dial` tries them
// in the resolver's order, so the two knobs are a *reported* setting rather
// than a behaviour switch: node's default is `true` / `250` and an
// extension that reads them is asking what the default was, not what this
// host will do differently. They are kept because they are four published
// names an extension can call at import time, and because a getter that
// answers the measured default is more useful than one that throws.
// ---------------------------------------------------------------------------

let autoSelectFamily = true;
let autoSelectFamilyAttemptTimeout = 250;

const mod = {
  isIP: isIP,
  isIPv4: (input) => isIP(input) === 4,
  isIPv6: (input) => isIP(input) === 6,
  BlockList: BlockList,
  Socket: Socket,
  Server: Server,
  SocketAddress: SocketAddress,
  createServer: createServer,
  createConnection: connect,
  connect: connect,
  getDefaultAutoSelectFamily: () => autoSelectFamily,
  setDefaultAutoSelectFamily: (value) => {
    if (typeof value !== "boolean") {
      const error = new TypeError(
        'The "value" argument must be of type boolean. Received ' + describe(value),
      );
      error.code = "ERR_INVALID_ARG_TYPE";
      throw error;
    }
    autoSelectFamily = value;
  },
  getDefaultAutoSelectFamilyAttemptTimeout: () => autoSelectFamilyAttemptTimeout,
  setDefaultAutoSelectFamilyAttemptTimeout: (value) => {
    // Both checks are node's and both are observable. Measured on node
    // v24.16.0: a non-number is `ERR_INVALID_ARG_TYPE` and a number below
    // `1` or above `2147483647` is `ERR_OUT_OF_RANGE`, and in every failing
    // case the getter still reads back the previous value. Silently keeping
    // the old value — which is what this did — reports success for a call
    // node refuses, and an extension that reads the value back to confirm
    // its setting took effect would be told it did.
    if (typeof value !== "number") {
      const error = new TypeError(
        'The "value" argument must be of type number. Received ' + describe(value),
      );
      error.code = "ERR_INVALID_ARG_TYPE";
      throw error;
    }
    if (!(value >= 1 && value <= 2147483647)) {
      const error = new RangeError(
        'The value of "value" is out of range. It must be >= 1 && <= 2147483647. Received ' +
          String(value),
      );
      error.code = "ERR_OUT_OF_RANGE";
      throw error;
    }
    autoSelectFamilyAttemptTimeout = value;
  },
  // `net.Stream` is `net.Socket`, not a separate class — measured on
  // node v24.16.0 — and the two internal names are published so that
  // `Object.keys(net)` matches; they are node's own helpers and are
  // re-expressed as the two things they are for.
  Stream: Socket,
  _normalizeArgs: (args) => {
    const normalized = normalizeConnect([args]);
    return [{ port: normalized.port, host: normalized.host }, null];
  },
  _createServerHandle: () => ({ handle: null, group: null }),
};
// `default` is how `import net from "node:net"` finds this object, and it
// is deliberately **not** an export: measured on node v24.16.0,
// `Object.keys(require("node:net"))` is the seventeen published names with
// no `default` among them. An enumerable one would be a name an extension
// can find in `Object.keys(net)` and a name node does not publish.
Object.defineProperty(mod, "default", { value: mod, enumerable: false });
globalThis.__pi_virtual_modules["node:net"] = mod;
globalThis.__pi_virtual_modules["net"] = mod;
