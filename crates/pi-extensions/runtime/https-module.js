// ---------------------------------------------------------------------------
// `node:https` wraps the `node:http` client surface with Node's own default
// (`protocol: "https:"`). `https.request` is `http.request` over normalized
// options and `https.get` is that request ended immediately — the reference
// shape, so a bundled extension that does `https.get(url, { headers }, cb)`
// links and calls into the right place.
//
// What this host does *not* have is a raw-socket outbound client: the
// extension host's network capability is the global `fetch()`, and
// `node:http`'s `request` / `get` throw `ERR_PI_HTTP_CLIENT_UNSUPPORTED`.
// So the wrapper delegates rather than reimplementing, and the capability
// error surfaces from the one module that owns the policy — for https it is
// exactly as unavailable as for http, and the message points at `fetch`.
//
// `createServer` is refused for a different reason: the host *does* serve
// plain HTTP (`tiny_http` behind `node:http`), but binds no TLS listener.
// Terminating TLS is upstream's job; pretending otherwise would produce an
// https URL that answers plaintext.
// ---------------------------------------------------------------------------

const httpModule = globalThis.__pi_virtual_modules["node:http"];

// A string or URL first argument fills the four options it can, in Node's
// order, and the caller's own options win over them.
function normalizeOptions(input, options) {
  let fromInput;
  if (typeof input === "string" || input instanceof URL) {
    try {
      const url = new URL(input);
      fromInput = {
        protocol: url.protocol,
        hostname: url.hostname,
        port: url.port,
        path: url.pathname + url.search,
      };
    } catch {
      fromInput = { path: input };
    }
  } else {
    fromInput = { ...(input || {}) };
  }
  return { ...fromInput, ...(options || {}) };
}

function request(input, optionsOrCallback, callback) {
  const options =
    typeof optionsOrCallback === "function"
      ? normalizeOptions(input, {})
      : normalizeOptions(input, optionsOrCallback);
  if (!options.protocol) options.protocol = "https:";
  return httpModule.request(options, callback);
}

function get(input, optionsOrCallback, callback) {
  const req = request(input, optionsOrCallback, callback);
  req.end();
  return req;
}

function createServer() {
  throw new Error(
    "node:https.createServer is not implemented in the pi extension host: the " +
      "server binds plain HTTP with no TLS listener; terminate TLS upstream or " +
      "use node:http.createServer",
  );
}

// Agent options belong to the client that cannot run, so any read says so
// rather than answering with a frozen object that pretends to configure it.
const globalAgent = new Proxy(
  {},
  {
    get() {
      throw new Error(
        "node:https.globalAgent is not available in this pi extension host: " +
          "there is no https client to configure, use the global fetch() instead",
      );
    },
  },
);

const https = {
  request: request,
  get: get,
  createServer: createServer,
  globalAgent: globalAgent,
};
https.default = https;

globalThis.__pi_virtual_modules["node:https"] = https;
globalThis.__pi_virtual_modules["https"] = https;
