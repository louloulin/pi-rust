// `node:tls` — the client half.
//
// # What is here
//
// `connect()` over the `net` layer with a TLS handshake, which is the shape
// every caller in the corpus uses (`undici`'s `https:` branch,
// `defuddle`'s proxy path). The socket is the net fragment's `Socket` with
// `encrypted` set, so the read/write/`end`/`destroy`/event machinery is the
// one that already exists rather than a second copy — and `secureConnect`
// comes from the same `connected` event, because the host completes the
// handshake *before* it reports the connection.
//
// # What is not
//
//   * `createServer` / `Server` — a TLS *server* would need the accept loop
//     plus a certificate and key, and nothing in the corpus serves TLS.
//   * `createSecureContext` — rustls is configured by the host, not by a
//     JavaScript options bag, and a version that accepted one and ignored
//     it would be a lie about which ciphers a connection used.
//   * `getPeerCertificate` / `getProtocol` / `alpnProtocol` — the handshake
//     details would have to travel back with the connection event; until
//     they do, these are absent rather than empty strings.
//
// `rejectUnauthorized: false` **is** honoured: the host builds a verifier
// that accepts any certificate, which is what a self-signed endpoint needs
// and what node's own option does.

const __pi_tls_module = (() => {
  const net = globalThis.__pi_virtual_modules["node:net"];
  const Socket = net.Socket;

  /** The versions this host's rustls build negotiates. */
  const DEFAULT_MIN_VERSION = "TLSv1.2";
  const DEFAULT_MAX_VERSION = "TLSv1.3";

  /**
   * `TLSSocket` — the net socket, marked encrypted.
   *
   * A subclass rather than a wrapper so `instanceof` and the whole event
   * surface are the net ones: node's `TLSSocket` extends `net.Socket` for
   * the same reason, and a wrapper would have to forward twenty methods.
   */
  class TLSSocket extends Socket {
    constructor() {
      super({});
      this.encrypted = true;
      this.authorized = true;
      this.authorizationError = null;
      this.alpnProtocol = false;
    }

    /** `true` once the handshake has completed, as node reports it. */
    get secureConnecting() {
      return this.connecting === true;
    }
  }
  Object.defineProperty(TLSSocket.prototype, Symbol.toStringTag, {
    value: "TLSSocket",
    configurable: true,
  });

  /**
   * `tls.connect(options[, listener])` and its positional spelling.
   *
   * The argument shapes are node's: an options object (with an optional
   * trailing listener), a listener alone, or `(port[, host][, listener])`.
   * `tls.connect` has no pipe form, which is why this normalizes its own
   * arguments instead of reusing the net module's.
   */
  function connect(...args) {
    let options = {};
    let listener;
    if (typeof args[0] === "function") {
      listener = args[0];
    } else if (args[0] !== null && typeof args[0] === "object") {
      options = args[0];
      if (typeof args[1] === "function") listener = args[1];
    } else {
      options = { port: args[0], host: args[1] };
      if (typeof args[2] === "function") listener = args[2];
    }

    const host = options.host === undefined ? "localhost" : String(options.host);
    // `servername` is the SNI name and the name the certificate must be
    // valid for. Node defaults it to `host`, and so does this.
    const servername = options.servername === undefined ? host : String(options.servername);

    const socket = new TLSSocket();
    socket._piTlsOptions = {
      servername: servername,
      // Node's default is `true`; only an explicit `false` turns checking
      // off.
      rejectUnauthorized: options.rejectUnauthorized !== false,
    };
    if (typeof listener === "function") socket.once("secureConnect", listener);
    return socket.connect({
      host: host,
      port: options.port,
      allowHalfOpen: options.allowHalfOpen === true,
      noDelay: options.noDelay,
      keepAlive: options.keepAlive,
    });
  }

  /**
   * `tls.getCiphers()` — the suite names this build can negotiate.
   *
   * The names come from rustls through the host rather than being typed in:
   * a list written here would be a claim about a provider it cannot see, and
   * the two would drift the first time the provider changed.
   */
  function getCiphers() {
    if (typeof globalThis.__pi_node_call !== "function") return [];
    try {
      const answer = globalThis.__pi_node_call("tls.ciphers", {});
      return Array.isArray(answer.ciphers) ? answer.ciphers.slice() : [];
    } catch (_error) {
      // A host without the op answers an empty list rather than a wrong one.
      return [];
    }
  }

  const mod = {
    connect: connect,
    TLSSocket: TLSSocket,
    getCiphers: getCiphers,
    DEFAULT_MIN_VERSION: DEFAULT_MIN_VERSION,
    DEFAULT_MAX_VERSION: DEFAULT_MAX_VERSION,
  };
  mod.default = mod;
  return mod;
})();

globalThis.__pi_virtual_modules["node:tls"] = __pi_tls_module;
globalThis.__pi_virtual_modules["tls"] = __pi_tls_module;
