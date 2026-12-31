// `node:http` — the server half, backed by the `host_http_*` native imports
// (see `src/http_server.rs` and `src/host.rs`). Binding a port, accepting a
// connection, parsing a request line and writing a response are host work;
// what is left here is the Node-shaped surface: `createServer`, `Server`,
// `IncomingMessage`, `ServerResponse` and the header validators.
//
// Divergences from Node, deliberate and mirrored in `docs/NODE_BUILTINS.md`:
//   * the client half (`Agent`, `ClientRequest`, `OutgoingMessage`,
//     `http.get`, `http.request`, `http.globalAgent`) is not implemented.
//     Extensions that need an outbound request already have the `fetch`
//     global, which is the same capability (`Capability::Http`). The names
//     are published and throw `ERR_PI_HTTP_CLIENT_UNSUPPORTED` rather than
//     being `undefined`, so `typeof http.get === "function"` still holds and
//     the failure is a named error instead of a `TypeError`.
//   * the request body is buffered whole by the host (8 MiB cap, then 413)
//     before the handler sees it, so there is no streaming request body and
//     no `100-continue` handling.
//   * `res.write()` accumulates into one buffer and `res.end(chunk)` appends;
//     the response is written to the socket in a single host call.
//   * `setTimeout` / `setKeepAlive` / `setNoDelay` on the response, and
//     `unref` / `ref` on the server, are no-ops: a callback server here is
//     bound for the life of the extension, which is what those calls ask
//     for in Node anyway.
//   * `server.maxConnections`, `keepAliveTimeout` and `headersTimeout` are
//     accepted-and-ignored; the host's own response timeout bounds a
//     handler that never answers.
// ---------------------------------------------------------------------------

const __pi_http_module = (() => {
  const BufferCtor = globalThis.__pi_virtual_modules["node:buffer"].Buffer;
  const Emitter = globalThis.__pi_virtual_modules["node:events"].EventEmitter;
  const constants = __pi_node_call("http.constants", {});

  const STATUS_CODES = Object.freeze(constants.statusCodes);
  const METHODS = Object.freeze(constants.methods);
  const maxHeaderSize = constants.maxHeaderSize;

  // RFC 7230 `tchar`: the only bytes a header field name may be made of.
  const TOKEN = /^[!#$%&'*+\-.^_`|~0-9A-Za-z]+$/;
  // Node forbids CR, LF and NUL in a header value; everything else passes.
  const INVALID_VALUE = /[\0\r\n]/;

  const unsupported = (what) => {
    const error = new Error(
      "node:http's " + what + " is not implemented in the pi extension host; " +
        "use the global fetch() instead",
    );
    error.code = "ERR_PI_HTTP_CLIENT_UNSUPPORTED";
    return error;
  };

  /** Native fns return the `{ok, value}` envelope directly; ops go through
   *  `__pi_node_call`, which unwraps and throws on the error side. */
  const unwrap = (raw, what) => {
    const envelope = typeof raw === "string" ? JSON.parse(raw) : raw;
    if (envelope && envelope.ok === true) return envelope.value;
    const error = new Error(
      (envelope && envelope.message) || ("the http server could not " + what),
    );
    if (envelope && typeof envelope.code === "string") {
      error.code = envelope.code;
    }
    throw error;
  };

  const fail = (code, message) => {
    const error = new Error(message);
    error.code = code;
    return error;
  };

  function validateHeaderName(name) {
    const value = typeof name === "string" ? name : String(name);
    if (!TOKEN.test(value)) {
      throw fail("ERR_INVALID_HTTP_TOKEN", "Header name must be a valid HTTP token: '" + value + "'");
    }
    return value;
  }

  function validateHeaderValue(name, value) {
    if (INVALID_VALUE.test(String(value))) {
      throw fail(
        "ERR_HTTP_INVALID_HEADER_VALUE",
        'Invalid character in header content ["' + name + '"]',
      );
    }
    return value;
  }

  /** The request body as bytes.
   *
   *  The host hands it over base64 because the descriptor is JSON, and a
   *  raw byte array would have to be a list of 0-255 numbers. The decode
   *  goes through `Buffer.from(text, "base64")` rather than a hand-rolled
   *  one: `node:buffer` implements that in Rust, and a second decoder here
   *  would be a second set of rules about padding and stray characters.
   */
  const decodeBody = (encoded) => {
    if (typeof encoded !== "string" || encoded.length === 0) {
      return new Uint8Array(0);
    }
    return BufferCtor.from(encoded, "base64");
  };

  const normalizeHeaders = (pairs) => {
    const list = Array.isArray(pairs) ? pairs : [];
    const headers = Object.create(null);
    const raw = [];
    for (const pair of list) {
      if (!Array.isArray(pair) || pair.length < 2) continue;
      const name = String(pair[0]);
      const value = String(pair[1]);
      // Node joins repeated headers for most names but exposes `set-cookie`
      // as an array, which is the one case a handler actually branches on.
      if (name === "set-cookie") {
        if (headers[name] === undefined) headers[name] = [value];
        else headers[name].push(value);
      } else {
        headers[name] = headers[name] === undefined ? value : headers[name] + ", " + value;
      }
      raw.push(name, value);
    }
    return { headers: headers, raw: raw };
  };

  class IncomingMessage extends Emitter {
    constructor(descriptor) {
      super();
      const normalized = normalizeHeaders(descriptor.headers);
      this.method = descriptor.method;
      this.url = descriptor.url;
      this.httpVersion = descriptor.httpVersion;
      this.httpVersionMajor = Number(String(descriptor.httpVersion).split(".")[0]) || 1;
      this.httpVersionMinor = Number(String(descriptor.httpVersion).split(".")[1]) || 1;
      this.headers = normalized.headers;
      this.rawHeaders = normalized.raw;
      this.rawHeadersDistinct = normalized.raw;
      this.trailers = {};
      this.complete = false;
      this.aborted = false;
      this.destroyed = false;
      this.socket = { remoteAddress: descriptor.remoteAddress };
      this.connection = this.socket;
      this.__body = [];
      this.__encoding = null;
      this.__flowing = false;
      this.__ended = false;
    }

    setEncoding(encoding) {
      this.__encoding = String(encoding).toLowerCase();
      return this;
    }

    /** The buffered body, available once `complete` is true. */
    read() {
      if (this.__body.length === 0) return null;
      return this.__body.length === 1 ? this.__body[0] : BufferCtor.concat(this.__body);
    }

    resume() {
      this.__flowing = true;
      this.__flush();
      this.__maybeFinish();
      return this;
    }

    pause() {
      this.__flowing = false;
      return this;
    }

    on(type, listener) {
      super.on(type, listener);
      const name = String(type);
      // The body may already have arrived -- a request whose handler
      // registered its listeners after an `await` is the same case -- so
      // attaching one is what releases it. Node gets this for free from its
      // stream machinery; here it is explicit, and it is why the events
      // cannot ride a microtask: the host has no event loop to drain one
      // between host calls, and a request arrives whenever the accept
      // thread happens to parse it.
      if (name === "data") {
        this.__flowing = true;
        this.__flush();
        this.__maybeFinish();
      } else if (name === "end" || name === "close" || name === "readable") {
        this.__maybeFinish();
      }
      return this;
    }

    addListener(type, listener) {
      return this.on(type, listener);
    }

    __flush() {
      while (this.__body.length > 0) this.emit("data", this.__body.shift());
    }

    /** `end` / `close` once the body is in and somebody is listening for
     *  the end of it. A handler that never reads the body gets nothing,
     *  which is what Node does for a stream nobody consumed. */
    __maybeFinish() {
      if (this.__ended || !this.complete) return;
      if (!this.__flowing && this.listenerCount("end") === 0) return;
      this.__ended = true;
      this.emit("end");
      this.emit("close");
    }

    /** The host has already buffered the whole body, so this is not a
     *  socket read: it is the value crossing the JSON boundary, and it is
     *  delivered as soon as a handler that reads it is listening. */
    __deliver(bytes) {
      this.__body.push(
        this.__encoding == null ? bytes : bytes.toString(this.__encoding),
      );
      this.complete = true;
      this.__flush();
      this.__maybeFinish();
    }
  }

  class ServerResponse extends Emitter {
    constructor(request, requestId) {
      super();
      this.req = request;
      this.request = request;
      this.__requestId = requestId;
      this.statusCode = 200;
      this.statusMessage = undefined;
      this.headersSent = false;
      this.writableEnded = false;
      this.finished = false;
      this.chunkedEncoding = false;
      this.__headers = [];
      this.__chunks = [];
      this.socket = request.socket;
      this.connection = request.socket;
    }

    setHeader(name, value) {
      this.__assertOpen("set");
      const key = validateHeaderName(name);
      const validated = validateHeaderValue(key, value);
      this.__headers = this.__headers.filter((pair) => pair[0].toLowerCase() !== key.toLowerCase());
      const list = Array.isArray(validated) ? validated : [validated];
      for (const item of list) this.__headers.push([key, String(item)]);
      return this;
    }

    appendHeader(name, value) {
      this.__assertOpen("set");
      const key = validateHeaderName(name);
      const validated = validateHeaderValue(key, value);
      const list = Array.isArray(validated) ? validated : [validated];
      for (const item of list) this.__headers.push([key, String(item)]);
      return this;
    }

    __assertOpen(what) {
      if (this.headersSent) {
        throw fail(
          "ERR_HTTP_HEADERS_SENT",
          "Cannot " + what + " headers after they are sent to the client",
        );
      }
    }

    /** Node keeps the case it was given, so lookups are case-insensitive. */
    __find(name) {
      const key = String(name).toLowerCase();
      return this.__headers.find((pair) => pair[0].toLowerCase() === key);
    }

    getHeader(name) {
      if (this.__find(name) === undefined) return undefined;
      const key = String(name).toLowerCase();
      if (key === "set-cookie") {
        return this.__headers
          .filter((pair) => pair[0].toLowerCase() === key)
          .map((pair) => pair[1]);
      }
      return this.__find(name)[1];
    }

    getHeaders() {
      const result = Object.create(null);
      for (const name of this.getHeaderNames()) result[name] = this.getHeader(name);
      return result;
    }

    getHeaderNames() {
      const names = [];
      for (const pair of this.__headers) {
        if (!names.includes(pair[0])) names.push(pair[0]);
      }
      return names;
    }

    hasHeader(name) {
      return this.__find(name) !== undefined;
    }

    removeHeader(name) {
      this.__assertOpen("remove");
      const key = String(name).toLowerCase();
      this.__headers = this.__headers.filter((pair) => pair[0].toLowerCase() !== key);
      return this;
    }

    writeHead(status, reasonOrHeaders, maybeHeaders) {
      this.__assertOpen("set");
      this.statusCode = Number(status);
      if (typeof reasonOrHeaders === "string") {
        this.statusMessage = reasonOrHeaders;
        if (maybeHeaders) this.__apply(maybeHeaders);
      } else if (reasonOrHeaders && typeof reasonOrHeaders === "object") {
        this.__apply(reasonOrHeaders);
      }
      return this;
    }

    __apply(headers) {
      for (const entry of Object.entries(headers)) {
        if (entry[1] === undefined) continue;
        this.setHeader(entry[0], entry[1]);
      }
    }

    write(chunk, encoding, callback) {
      if (this.writableEnded) {
        throw fail("ERR_STREAM_WRITE_AFTER_END", "write after end. Call the callback first.");
      }
      if (chunk !== undefined && chunk !== null && chunk !== "") {
        this.__chunks.push(
          BufferCtor.isBuffer(chunk)
            ? chunk
            : BufferCtor.from(typeof chunk === "string" ? chunk : String(chunk)),
        );
      }
      if (typeof encoding === "function") encoding();
      if (typeof callback === "function") callback();
      return true;
    }

    end(chunk, encoding, callback) {
      if (this.writableEnded) return this;
      // The final chunk goes through `write`, so the flag is set *after*:
      // `write` refuses to run once the stream is ended, and `end(chunk)`
      // is Node's one legal way to write after handing the stream off.
      this.write(chunk, encoding, callback);
      this.writableEnded = true;
      this.finished = true;
      this.headersSent = true;

      const pairs = this.__headers.map((pair) => [pair[0], pair[1]]);
      const body = this.__chunks.length === 0
        ? BufferCtor.alloc(0)
        : this.__chunks.length === 1
          ? this.__chunks[0]
          : BufferCtor.concat(this.__chunks);
      const bytes = new Uint8Array(body.length);
      bytes.set(body);

      try {
        unwrap(
          host_http_respond(this.__requestId, this.statusCode, JSON.stringify(pairs), bytes),
          "write the response",
        );
      } catch (error) {
        // The connection is already gone (the response timeout fired, or the
        // server closed). Node surfaces that as a stream error, not as a
        // throw out of `end()`.
        __pi_schedule(() => this.emit("error", error));
        return this;
      }

      this.emit("finish");
      this.emit("close");
      return this;
    }

    writeContinue() {
      return this;
    }

    setTimeout() {
      return this;
    }

    setKeepAlive() {
      return this;
    }

    setNoDelay() {
      return this;
    }

    flushHeaders() {
      return this;
    }

    assignSocket() {}

    detachSocket() {}
  }

  class Server extends Emitter {
    constructor(requestListener) {
      super();
      this.__id = 0;
      this.__port = 0;
      this.maxConnections = Infinity;
      this.keepAliveTimeout = 5000;
      this.headersTimeout = 0;
      this.requestTimeout = 0;
      if (typeof requestListener === "function") this.on("request", requestListener);
    }

    listen(...args) {
      let port = 0;
      let host;
      let callback;
      const first = args[0];
      if (typeof first === "object" && first !== null) {
        port = Number(first.port ?? 0);
        host = first.host ?? first.hostname;
        if (typeof args[1] === "function") callback = args[1];
      } else {
        port = Number(first ?? 0);
        if (typeof args[1] === "function") callback = args[1];
        else host = typeof args[1] === "string" ? args[1] : undefined;
        if (typeof args[2] === "function") callback = args[2];
      }

      if (typeof callback === "function") this.once("listening", callback);

      const onRequest = (json) => {
        const descriptor = typeof json === "string" ? JSON.parse(json) : json;
        const request = new IncomingMessage(descriptor);
        const response = new ServerResponse(request, descriptor.requestId);
        if (this.listenerCount("request") === 0) {
          // Node answers 408 and closes; a handler-less server that
          // silently hangs is the failure mode worth avoiding.
          response.statusCode = 408;
          response.end();
          return;
        }
        try {
          this.emit("request", request, response);
          // Inside the same `try` on purpose: the body delivery runs the
          // handler's own `data` / `end` listeners, so a handler that
          // throws in one of them is a handler bug, and the only honest
          // answer to the client is `500` rather than a connection that
          // hangs until the host's response timeout.
          request.__deliver(decodeBody(descriptor.body));
        } catch (error) {
          if (!response.headersSent) {
            response.statusCode = 500;
            response.end(String((error && error.message) || error));
          }
          this.emit("clientError", error, response);
        }
      };

      const onClosed = () => this.emit("close");

      let handle;
      try {
        handle = unwrap(
          host_http_listen(
            Number.isFinite(port) ? port : 0,
            String(host ?? ""),
            onRequest,
            onClosed,
          ),
          "listen",
        );
      } catch (error) {
        __pi_schedule(() => this.emit("error", error));
        return this;
      }

      this.__id = handle.id;
      this.__port = handle.port;
      __pi_schedule(() => this.emit("listening"));
      return this;
    }

    close(callback) {
      if (typeof callback === "function") this.once("close", callback);
      if (this.__id === 0) {
        __pi_schedule(() => this.emit("close"));
        return this;
      }
      const id = this.__id;
      this.__id = 0;
      try {
        unwrap(host_http_close(id), "close the server");
      } catch (error) {
        __pi_schedule(() => this.emit("error", error));
      }
      return this;
    }

    closeAllConnections() {
      return this;
    }

    getConnections(callback) {
      __pi_schedule(() => callback(null, 1));
      return this;
    }

    address() {
      if (this.__id === 0) return null;
      return { address: "0.0.0.0", family: "IPv4", port: this.__port };
    }

    ref() {
      return this;
    }

    unref() {
      return this;
    }
  }

  const http = {
    createServer(requestListener) {
      return new Server(requestListener);
    },
    Server: Server,
    IncomingMessage: IncomingMessage,
    ServerResponse: ServerResponse,
    Agent: class Agent {
      constructor() {
        throw unsupported("Agent");
      }
    },
    globalAgent: new Proxy(
      {},
      {
        get() {
          throw unsupported("globalAgent");
        },
      },
    ),
    ClientRequest: class ClientRequest {
      constructor() {
        throw unsupported("ClientRequest");
      }
    },
    OutgoingMessage: class OutgoingMessage {
      constructor() {
        throw unsupported("OutgoingMessage");
      }
    },
    STATUS_CODES: STATUS_CODES,
    METHODS: METHODS,
    maxHeaderSize: maxHeaderSize,
    maxIdleHTTPParsers: 2000,
    setMaxIdleHTTPParsers() {},
    validateHeaderName: validateHeaderName,
    validateHeaderValue: validateHeaderValue,
    get() {
      throw unsupported("get()");
    },
    request() {
      throw unsupported("request()");
    },
  };

  globalThis.__pi_virtual_modules["node:http"] = http;
  globalThis.__pi_virtual_modules["http"] = http;

  return http;
})();
