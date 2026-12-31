// `node:http2` — the client half.
//
// # What is here
//
// `connect(authority)` → a session; `session.request(headers[, options])` → a
// stream; `stream.write` / `stream.end` / `stream.close`; and the events
// `connect`, `response`, `data`, `end`, `error`, `close`, `goaway` — the
// surface `undici`'s HTTP/2 client drives, which is the only consumer in the
// corpus.
//
// The protocol is Rust (`crate::http2_client` over `h2`); this file is the
// object model over five ops and one event callback. The session's events
// arrive on the same live-callback channel `node:net` uses, routed to streams
// by the id the host assigned.
//
// # What is not
//
//   * `createServer` — nothing in the corpus serves HTTP/2, and a server
//     needs the accept loop, ALPN negotiation and certificate plumbing.
//   * the `push` path (`stream.pushStream`) — server-initiated streams.
//   * session tuning (`session.settings`, `setLocalWindowSize`) — the h2
//     defaults are what this host negotiates, and an option bag that was
//     accepted and ignored would misreport the agreement.
//
// `constants` carries the header-name constants an extension compares
// against; it is deliberately a subset — the names this host's own code path
// can produce or consume.

const __pi_http2_module = (() => {
  const call = (op, args) => globalThis.__pi_node_call(op, args);
  const BufferCtor = globalThis.__pi_virtual_modules["node:buffer"].Buffer;
  const EventEmitter = globalThis.__pi_virtual_modules["node:events"].EventEmitter;

  /** Sessions and streams by the handles the host assigned. */
  const sessions = new Map();
  const streamsBySession = new Map();

  /** `headers` in any of node's three spellings, as the flat pairs the op takes. */
  function headerPairs(headers) {
    const pairs = [];
    if (Array.isArray(headers)) {
      // The flat `[name, value, name, value, …]` array node also accepts.
      for (let index = 0; index + 1 < headers.length; index += 2) {
        pairs.push({ name: String(headers[index]), value: String(headers[index + 1]) });
      }
      return pairs;
    }
    for (const name of Object.keys(headers || {})) {
      const value = headers[name];
      if (value === undefined) continue;
      if (Array.isArray(value)) {
        for (const entry of value) pairs.push({ name: name, value: String(entry) });
      } else {
        pairs.push({ name: name, value: String(value) });
      }
    }
    return pairs;
  }

  /** A response's headers as node's plain object (last value wins). */
  function headersObject(flat) {
    const out = {};
    for (let index = 0; index + 1 < flat.length; index += 2) {
      out[String(flat[index])] = String(flat[index + 1]);
    }
    return out;
  }

  class Http2Stream extends EventEmitter {
    constructor(session, id) {
      super();
      this._session = session;
      this._id = id;
      this.closed = false;
      this.destroyed = false;
      this.sentHeaders = false;
      this._headersSent = false;
    }

    get id() {
      return this._id;
    }

    get session() {
      return this._session;
    }

    /** `stream.write(chunk[, encoding][, callback])`. */
    write(chunk, encoding, callback) {
      if (typeof encoding === "function") {
        callback = encoding;
        encoding = undefined;
      }
      const bytes = BufferCtor.isBuffer(chunk)
        ? chunk
        : BufferCtor.from(String(chunk), encoding || "utf8");
      call("http2.write", {
        session: this._session._handle,
        stream: this._id,
        base64: bytes.toString("base64"),
      });
      if (typeof callback === "function") callback();
      return true;
    }

    /** `stream.end([chunk])` — the request body is complete. */
    end(chunk, encoding, callback) {
      if (typeof chunk === "function") {
        callback = chunk;
        chunk = undefined;
      } else if (typeof encoding === "function") {
        callback = encoding;
        encoding = undefined;
      }
      if (chunk !== undefined) this.write(chunk, encoding);
      call("http2.end", { session: this._session._handle, stream: this._id });
      this.writableEnded = true;
      if (typeof callback === "function") callback();
      return this;
    }

    /**
     * `stream.close([code])` — reset the stream.
     *
     * Node's default is `NGHTTP2_NO_ERROR` (0) when the caller does not name
     * a code, and the code travels as the RST_STREAM reason.
     */
    close(code, callback) {
      if (typeof code === "function") {
        callback = code;
        code = undefined;
      }
      call("http2.reset", {
        session: this._session._handle,
        stream: this._id,
        code: code === undefined ? 0 : Number(code),
      });
      this.closed = true;
      if (typeof callback === "function") callback();
      return undefined;
    }

    destroy() {
      if (!this.closed) this.close(0);
      this.destroyed = true;
      return this;
    }

    /** `true` once the response headers have arrived. */
    get pending() {
      return !this._headersSent;
    }
  }
  Object.defineProperty(Http2Stream.prototype, Symbol.toStringTag, {
    value: "Http2Stream",
    configurable: true,
  });

  class ClientHttp2Stream extends Http2Stream {}
  Object.defineProperty(ClientHttp2Stream.prototype, Symbol.toStringTag, {
    value: "ClientHttp2Stream",
    configurable: true,
  });

  class Http2Session extends EventEmitter {
    constructor(handle) {
      super();
      this._handle = handle;
      this.closed = false;
      this.destroyed = false;
      this.connecting = true;
    }

    /**
     * `session.request(headers[, options])`.
     *
     * The pseudo-headers (`:method`, `:path`, `:scheme`, `:authority`) are
     * the caller's to supply — node requires them and this host passes them
     * through, which is why they are not defaulted here.
     */
    request(headers, options) {
      const endStream =
        options !== null && options !== undefined && options.endStream === true;
      const answer = call("http2.request", {
        session: this._handle,
        headers: headerPairs(headers),
        endStream: endStream,
      });
      const stream = new ClientHttp2Stream(this, answer.stream);
      let byId = streamsBySession.get(this._handle);
      if (byId === undefined) {
        byId = new Map();
        streamsBySession.set(this._handle, byId);
      }
      byId.set(answer.stream, stream);
      return stream;
    }

    /** `session.close()` — let in-flight streams finish, then close. */
    close(callback) {
      if (this.closed) return;
      this.closed = true;
      call("http2.close", { session: this._handle });
      if (typeof callback === "function") callback();
    }

    destroy() {
      this.destroyed = true;
      this.close();
      return this;
    }
  }
  Object.defineProperty(Http2Session.prototype, Symbol.toStringTag, {
    value: "Http2Session",
    configurable: true,
  });

  class ClientHttp2Session extends Http2Session {}
  Object.defineProperty(ClientHttp2Session.prototype, Symbol.toStringTag, {
    value: "ClientHttp2Session",
    configurable: true,
  });

  /**
   * Route one event from the host to the object that owns it.
   *
   * The session's own events carry no stream id; a stream's events carry the
   * id the host assigned, which is what this table is keyed on. An event for
   * a stream nobody holds is dropped rather than delivered to the session,
   * because a caller that dropped its stream has said it does not want it.
   */
  function dispatch(session, raw) {
    let event;
    try {
      event = typeof raw === "string" ? JSON.parse(raw) : raw;
    } catch (_error) {
      return;
    }
    switch (event.t) {
      case "connect":
        session.connecting = false;
        session.emit("connect", session);
        return;
      case "close":
        session.closed = true;
        session.emit("close");
        sessions.delete(session._handle);
        streamsBySession.delete(session._handle);
        return;
      case "goaway":
        session.emit("goaway", Number(event.lastStreamID) || 0, Number(event.errorCode) || 0);
        return;
      default:
        break;
    }
    const byId = streamsBySession.get(session._handle);
    const stream = byId === undefined ? undefined : byId.get(event.stream);
    if (stream === undefined) return;
    switch (event.t) {
      case "response":
        stream._headersSent = true;
        stream.emit("response", headersObject(event.rawHeaders), Number(event.status) || 0, event.rawHeaders);
        return;
      case "data":
        stream.emit("data", BufferCtor.from(event.base64, "base64"));
        return;
      case "end":
        stream.closed = true;
        stream.emit("end");
        stream.emit("close");
        byId.delete(event.stream);
        return;
      case "error": {
        const error = new Error(event.message);
        error.code = "ERR_HTTP2_STREAM_ERROR";
        stream.emit("error", error);
        stream.closed = true;
        byId.delete(event.stream);
        return;
      }
      default:
        return;
    }
  }

  /**
   * `http2.connect(authority[, options])`.
   *
   * The session is returned immediately and connects in the background, as
   * node's does: a caller attaches its `connect` listener to the value it
   * gets back, so the object has to exist before the connection does.
   */
  function connect(authority, options) {
    const url = String(authority);
    const payload = JSON.stringify({
      authority: url,
      rejectUnauthorized:
        options === null || options === undefined || options.rejectUnauthorized !== false,
    });
    // The session is created *after* the call returns, and the callback is
    // created before it — so the callback closes over a binding that is
    // filled in on the next line. Events cannot arrive in between: the host
    // delivers them through the engine's job queue, which runs after this
    // turn.
    let session;
    const raw = globalThis.host_http2_connect(payload, (event) => {
      if (session !== undefined) dispatch(session, event);
    });
    const envelope = typeof raw === "string" ? JSON.parse(raw) : raw;
    if (envelope === null || envelope.ok !== true) {
      const error = new Error(
        envelope && envelope.message ? envelope.message : "the HTTP/2 session could not be opened",
      );
      if (envelope && envelope.code) error.code = envelope.code;
      throw error;
    }
    session = new ClientHttp2Session(envelope.value.handle);
    sessions.set(envelope.value.handle, session);
    return session;
  }

  const constants = Object.freeze({
    HTTP2_HEADER_STATUS: ":status",
    HTTP2_HEADER_METHOD: ":method",
    HTTP2_HEADER_PATH: ":path",
    HTTP2_HEADER_SCHEME: ":scheme",
    HTTP2_HEADER_AUTHORITY: ":authority",
    HTTP2_HEADER_CONTENT_TYPE: "content-type",
    HTTP2_HEADER_CONTENT_LENGTH: "content-length",
    HTTP2_HEADER_ACCEPT: "accept",
    HTTP2_HEADER_USER_AGENT: "user-agent",
    HTTP2_METHOD_GET: "GET",
    HTTP2_METHOD_POST: "POST",
    NGHTTP2_NO_ERROR: 0,
    NGHTTP2_PROTOCOL_ERROR: 1,
    NGHTTP2_INTERNAL_ERROR: 2,
    NGHTTP2_CANCEL: 8,
    NGHTTP2_REFUSED_STREAM: 7,
  });

  const mod = {
    connect: connect,
    Http2Session: Http2Session,
    ClientHttp2Session: ClientHttp2Session,
    Http2Stream: Http2Stream,
    ClientHttp2Stream: ClientHttp2Stream,
    constants: constants,
  };
  mod.default = mod;
  return mod;
})();

globalThis.__pi_virtual_modules["node:http2"] = __pi_http2_module;
globalThis.__pi_virtual_modules["http2"] = __pi_http2_module;
