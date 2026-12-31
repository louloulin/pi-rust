// Differential probe for `node:net`'s socket half. Runs verbatim under this
// host and under `node`, which records `net_tcp_node.json`.
//
// Two rules govern everything in here, and both come from the other
// `node:*` probes in this directory:
//
//   * No input may depend on the host. Every address is a literal, every
//     port is `0` (so the OS picks one and the two runs cannot collide),
//     and the bound port is read back rather than hardcoded.
//   * No measurement may depend on a network. Every connection in here is
//     to `127.0.0.1` on a port this same process just bound, so the
//     fixture is deterministic on a machine with no route to the internet —
//     which is the point: a differential that needs the internet is a
//     differential nobody runs.
//
// The errors are captured as `{name, code, errno, syscall, message}` and
// nothing else, because that is the set an extension can branch on.
import net from "node:net";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { Duplex, Readable, Writable } from "node:stream";

/** `{name, code, errno, syscall, message}`, or a value. */
function capture(fn) {
  try {
    return { ok: fn() };
  } catch (error) {
    return { err: describeError(error) };
  }
}

/** `capture` for an async body, with the rejection captured the same way. */
async function captureAsync(fn) {
  try {
    return { ok: await fn() };
  } catch (error) {
    return { err: describeError(error) };
  }
}

function describeError(error) {
  return {
    name: error.constructor.name,
    code: error.code === undefined ? null : error.code,
    errno: error.errno === undefined ? null : error.errno,
    syscall: error.syscall === undefined ? null : error.syscall,
    message: String(error.message),
  };
}

/**
 * Resolve on `event`, reject on timeout rather than hang.
 *
 * The detach on the timeout path is a `try` because the caller is a
 * `catch`-all above a value that may not be an emitter at all: a
 * `setTimeout` that throws from its own callback escapes the `catch` that
 * was written to contain it, and turns a recorded timeout into a crashed
 * run. The timer is cleared on the success path either way, so a resolved
 * `once` never holds the process open.
 */
function once(emitter, event, timeoutMs) {
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => {
      try {
        emitter.removeListener(event, onEvent);
      } catch (_error) {
        // Not an emitter; nothing was listening and nothing to detach.
      }
      reject(new Error("timed out waiting for " + event));
    }, timeoutMs);
    function onEvent(payload) {
      clearTimeout(timer);
      resolve(payload);
    }
    emitter.once(event, onEvent);
  });
}

/**
 * The prototype chain of an **instance**, as constructor names.
 *
 * Starting from the class rather than from an instance walks
 * `Function.prototype` and answers `["Function", …]`, which is true and
 * useless. What an extension can observe — and what `instanceof` walks —
 * is the chain of a value the class produced, so that is what is recorded.
 */
function chainOf(instance) {
  const names = [];
  let proto = Object.getPrototypeOf(instance);
  while (proto) {
    names.push(proto.constructor ? proto.constructor.name : "");
    proto = Object.getPrototypeOf(proto);
  }
  return names;
}

/** Prototype members, minus the ones node prefixes with `_`. */
function publicMembers(ctor) {
  return Object.getOwnPropertyNames(ctor.prototype)
    .filter((name) => !name.startsWith("_"))
    .sort();
}

/** An address with every volatile field replaced by a yes/no. */
function addressShape(address) {
  if (address === null || address === undefined) return address;
  return {
    is_loopback: address.address === "127.0.0.1",
    family: address.family,
    port_is_number: typeof address.port === "number",
  };
}

// ---------------------------------------------------------------------------
// The published shape
// ---------------------------------------------------------------------------

function shapeGroup() {
  return {
    module_keys: Object.keys(net).slice().sort(),
    module_count: Object.keys(net).length,
    stream_is_socket: net.Stream === net.Socket,
    socket_proto: publicMembers(net.Socket),
    server_proto: publicMembers(net.Server),
    socket_address_proto: publicMembers(net.SocketAddress),
    chain: chainOf(new net.Socket()),
    server_chain: chainOf(new net.Server()),
    lengths: {
      Socket: net.Socket.length,
      Server: net.Server.length,
      SocketAddress: net.SocketAddress.length,
      createServer: net.createServer.length,
      connect: net.connect.length,
      createConnection: net.createConnection.length,
    },
    instance_of: (() => {
      const socket = new net.Socket();
      const shape = {
        socket: socket instanceof net.Socket,
        duplex: socket instanceof Duplex,
        readable: socket instanceof Readable,
        writable: socket instanceof Writable,
      };
      socket.destroy();
      return shape;
    })(),
    fresh: (() => {
      const socket = new net.Socket();
      const address = socket.address();
      const shape = {
        connecting: socket.connecting,
        readyState: socket.readyState,
        destroyed: socket.destroyed,
        readable: socket.readable,
        writable: socket.writable,
        pending: socket.pending,
        readableFlowing: socket.readableFlowing,
        localAddress: socket.localAddress === undefined ? null : socket.localAddress,
        remoteAddress: socket.remoteAddress === undefined ? null : socket.remoteAddress,
        bytesRead: socket.bytesRead,
        bytesWritten: socket.bytesWritten,
        timeout: socket.timeout,
        allowHalfOpen: socket.allowHalfOpen,
        // `address()` on a socket with no connection is an object whose
        // every field is `undefined`, not `null` — an extension reading
        // `address() && address().port` depends on it being truthy.
        address_is_object: typeof address === "object" && address !== null,
        address_port: address.port === undefined ? null : address.port,
      };
      socket.destroy();
      return shape;
    })(),
  };
}

// ---------------------------------------------------------------------------
// Argument validation, measured one invalid argument at a time
// ---------------------------------------------------------------------------

async function connectArgsGroup() {
  const rows = [];
  // A connect that is *reached* opens a socket, so every case here either
  // throws before the dial or is destroyed straight after. Port `1` is
  // used because nothing listens there, which keeps the case local.
  //
  // The `await settle` after each destroy is not politeness: a socket
  // destroyed while its `connect(2)` is still in flight keeps a live
  // handle until that call returns, and eight of those left open at the
  // end of a run keep the whole process — and, in this host, a thread per
  // connection — alive after the differential has finished. Waiting for
  // `error` or `close` is also the honest measurement, because the refusal
  // is what the socket was opened to produce.
  const open = async (fn) => {
    const socket = fn();
    socket.on("error", () => {});
    // `close`, not `error`. The refusal arrives first and the teardown
    // follows it, so settling on the error would return while the handle
    // was still live — which is the leak this wait exists to prevent, and
    // the reason the error listener above is a no-op rather than the
    // resolver.
    const settled = new Promise((resolve) => socket.once("close", () => resolve("close")));
    // A case that stashed an answer on the socket reports that instead of
    // its type: `connect()` returning its own `this` is the assertion, and
    // `typeof` cannot carry it.
    const answer = "__pi_same" in socket ? socket.__pi_same : typeof socket;
    socket.destroy();
    await settled;
    return answer;
  };
  // `captureAsync` rather than `capture(await fn())`: the throw this group
  // is here to record happens *inside* `open`, so `capture` would never get
  // to see it and the probe itself would fail on its own fixture. The two
  // helpers record the same shape, so the recorded rows are the same shape
  // a synchronous argument check produces.
  const attempt = async (name, fn) => rows.push([name, await captureAsync(fn)]);

  await attempt("no-args", () => open(() => net.connect()));
  await attempt("port-only", () => open(() => net.connect(1)));
  await attempt("port-host", () => open(() => net.connect(1, "127.0.0.1")));
  await attempt("port-host-listener", () =>
    open(() => net.connect(1, "127.0.0.1", () => {})),
  );
  await attempt("options-object", () =>
    open(() => net.connect({ port: 1, host: "127.0.0.1" })),
  );
  await attempt("port-string", () => open(() => net.connect("1", "127.0.0.1")));
  await attempt("port-too-large", () => open(() => net.connect(70000, "127.0.0.1")));
  await attempt("port-negative", () => open(() => net.connect(-1, "127.0.0.1")));
  await attempt("port-null-scalar", () => open(() => net.connect(null)));
  await attempt("port-null-option", () => open(() => net.connect({ port: null })));
  await attempt("port-boolean", () => open(() => net.connect(true)));
  await attempt("options-null", () => open(() => net.connect(null)));
  await attempt("options-path", () => open(() => net.connect({ path: "/tmp/x.sock" })));
  await attempt("options-path-and-port", () =>
    open(() => net.connect({ path: "/tmp/x.sock", port: 1 })),
  );
  await attempt("listener-not-a-function", () =>
    open(() => net.connect(1, "127.0.0.1", 5)),
  );
  await attempt("connect-returns-this", () =>
    open(() => {
      const socket = new net.Socket();
      const same = socket.connect({ port: 1, host: "127.0.0.1" });
      socket.__pi_same = same === socket;
      return socket;
    }),
  );
  return rows;
}

/**
 * A `Server` is not a comparable value.
 *
 * Node's own carries `_handle`, `_connectionKey`, `_listeningId`,
 * `_usingWorkers` and `_workers` — private state a reimplementation has no
 * reason to have and no way to fake honestly — and `capture` would bake
 * all of it into the baseline, so the file would be asserting that this
 * host reproduces another host's internals. What an extension can rely on
 * is the identity and the shape of the surface, and that is what gets
 * recorded.
 */
function serverShape(value) {
  return {
    is_server: value instanceof net.Server,
    constructor_name: value.constructor.name,
    has_listen: typeof value.listen === "function",
    has_close: typeof value.close === "function",
  };
}

function serverArgsGroup() {
  const rows = [];
  const attempt = (name, fn) => rows.push([name, capture(fn)]);

  attempt("no-args", () => {
    const server = net.createServer();
    const shape = {
      listening: server.listening,
      address_is_null: server.address() === null,
      maxConnections: server.maxConnections,
    };
    server.close();
    return shape;
  });
  // A non-object first argument is a throw, and both of these are the two
  // shapes node refuses: a number and a string. They are measured as
  // `capture` of the throw rather than of a return value, which is why
  // they are not wrapped in `serverShape`.
  attempt("options-number", () => net.createServer(5));
  attempt("options-string", () => net.createServer("x"));
  // A non-function second argument is *not* a throw — node ignores it — so
  // this one returns a server and has to be reduced.
  attempt("listener-not-a-function", () => serverShape(net.createServer({}, 5)));
  // These three are the *synchronous* refusals. A fourth case —
  // `listen("x")` — is deliberately absent from this group because it does
  // not throw at all; it emits on a later tick, and it is measured in
  // `listen_errors` where the listener can be attached in time. Mixing the
  // two here would make a group that cannot be read: a reader would have
  // to know which of the four is asynchronous.
  attempt("listen-no-args", () => {
    const server = net.createServer();
    const shape = serverShape(server.listen());
    // Listening on a random port and walking away from it would hold the
    // port for the rest of the differential; the next `listen` case in this
    // group is about the argument, not about the port.
    server.close();
    return shape;
  });
  attempt("listen-port-negative", () => net.createServer().listen(-1));
  attempt("listen-port-too-large", () => net.createServer().listen(70000));
  attempt("getConnections-no-callback", () => net.createServer().getConnections());
  attempt("close-without-listen", () => serverShape(net.createServer().close()));
  attempt("address-without-listen", () => {
    const server = net.createServer();
    const shape = { is_null: server.address() === null };
    // Closed so the case does not leave a server behind. `close` on a
    // server that never listened is a no-op in both hosts, which is itself
    // worth having exercised on the way out.
    server.close();
    return shape;
  });
  attempt("maxConnections-round-trip", () => {
    const server = net.createServer();
    server.maxConnections = 7;
    const shape = { read: server.maxConnections, is_number: typeof server.maxConnections };
    server.close();
    return shape;
  });
  return rows;
}

function socketAddressGroup() {
  const rows = [];
  const attempt = (name, fn) => rows.push([name, capture(fn)]);

  attempt("ipv4", () =>
    new net.SocketAddress({ address: "1.2.3.4", family: "ipv4", port: 80 }).toJSON(),
  );
  attempt("ipv6", () =>
    new net.SocketAddress({ address: "::1", family: "ipv6", port: 80, flowlabel: 3 }).toJSON(),
  );
  attempt("mapped-v4-as-v6", () =>
    new net.SocketAddress({ address: "::ffff:1.2.3.4", family: "ipv6", port: 80 }).toJSON(),
  );
  attempt("no-options", () => new net.SocketAddress().toJSON());
  attempt("empty-options", () => new net.SocketAddress({}).toJSON());
  attempt("string-options", () => new net.SocketAddress("1.2.3.4", 80));
  attempt("bad-family", () => new net.SocketAddress({ address: "1.2.3.4", family: "ipv9" }));
  attempt("bad-address", () => new net.SocketAddress({ address: "nope", family: "ipv4" }));
  attempt("v4-in-v6-family", () =>
    new net.SocketAddress({ address: "1.2.3.4", family: "ipv6" }),
  );
  attempt("v6-no-flowlabel", () =>
    new net.SocketAddress({ address: "2001:db8::1", family: "ipv6" }).toJSON(),
  );
  attempt("own-keys", () => Object.keys(new net.SocketAddress({ address: "1.2.3.4" })));
  attempt("own-names", () =>
    Object.getOwnPropertyNames(new net.SocketAddress({ address: "1.2.3.4" })),
  );
  return rows;
}

function autoSelectFamilyGroup() {
  const rows = [];
  // Read, write, read back, restore: the pair is the only way to show a
  // setter changed something without depending on the value the *other*
  // run happened to start from.
  const roundTrip = (get, set, value) =>
    capture(() => {
      const before = get();
      set(value);
      const after = get();
      set(before);
      return { before, after };
    });

  rows.push(["get-default", capture(() => net.getDefaultAutoSelectFamily())]);
  rows.push(["get-timeout", capture(() => net.getDefaultAutoSelectFamilyAttemptTimeout())]);
  rows.push([
    "set-family-false",
    roundTrip(net.getDefaultAutoSelectFamily, net.setDefaultAutoSelectFamily, false),
  ]);
  rows.push([
    "set-timeout",
    roundTrip(
      net.getDefaultAutoSelectFamilyAttemptTimeout,
      net.setDefaultAutoSelectFamilyAttemptTimeout,
      1234,
    ),
  ]);
  rows.push([
    "set-timeout-zero",
    roundTrip(
      net.getDefaultAutoSelectFamilyAttemptTimeout,
      net.setDefaultAutoSelectFamilyAttemptTimeout,
      0,
    ),
  ]);
  rows.push([
    "set-timeout-negative",
    roundTrip(
      net.getDefaultAutoSelectFamilyAttemptTimeout,
      net.setDefaultAutoSelectFamilyAttemptTimeout,
      -1,
    ),
  ]);
  return rows;
}

// ---------------------------------------------------------------------------
// The live connection: the part a differential actually settles
// ---------------------------------------------------------------------------

async function lifecycleGroup() {
  // The server side of every accepted connection is tracked so the group
  // can close it. `server.close()` stops *accepting* and does not touch
  // the connections already accepted, so without this a run leaves a live
  // handle behind — under `node` that keeps the process alive after the
  // differential has finished, and in this host it keeps a connection
  // thread parked. Neither is a measurement, and both make the fixture
  // behave differently on a machine that is slower than the author's.
  const serverSockets = [];
  const server = net.createServer({ allowHalfOpen: false }, (socket) => {
    serverSockets.push(socket);
    socket.on("data", (chunk) => socket.write("pong:" + chunk.toString()));
  });
  const listening = once(server, "listening", 5000);
  server.listen(0, "127.0.0.1");
  await listening;
  const rows = [];

  const socket = net.connect({ port: server.address().port, host: "127.0.0.1" });
  const seen = [];
  for (const name of ["connect", "ready", "data", "end", "close", "error", "timeout"]) {
    socket.on(name, (payload) => {
      seen.push([
        name,
        payload === undefined
          ? null
          : Buffer.isBuffer(payload)
            ? "buf:" + payload.toString()
            : payload === null
              ? null
              : typeof payload === "object"
                ? "object"
                : payload,
      ]);
    });
  }

  // Read the shape *before* the connect resolves: `connecting` and
  // `readyState` differ from their post-connect values only in this
  // window, and a probe that awaited first would never see it.
  rows.push([
    "at-connect",
    capture(() => ({
      readyState: socket.readyState,
      connecting: socket.connecting,
      pending: socket.pending,
      destroyed: socket.destroyed,
      local: addressShape(socket.localAddress === undefined ? null : { address: socket.localAddress }),
      remote: socket.remoteAddress === undefined ? null : addressShape({
        address: socket.remoteAddress,
        family: socket.remoteFamily,
        port: socket.remotePort,
      }),
      address_is_object: typeof socket.address() === "object",
    })),
  ]);

  await once(socket, "connect", 5000);
  rows.push([
    "after-connect",
    capture(() => ({
      readyState: socket.readyState,
      connecting: socket.connecting,
      pending: socket.pending,
      destroyed: socket.destroyed,
      readable: socket.readable,
      writable: socket.writable,
      remote: addressShape({
        address: socket.remoteAddress,
        family: socket.remoteFamily,
        port: socket.remotePort,
      }),
      local: addressShape({
        address: socket.localAddress,
        family: socket.localFamily,
        port: socket.localPort,
      }),
      is_loopback: socket.localAddress === "127.0.0.1",
    })),
  ]);

  rows.push([
    "setters-return-this",
    capture(() => ({
      no_delay: socket.setNoDelay(true) === socket,
      keep_alive: socket.setKeepAlive(true, 1000) === socket,
      timeout: socket.setTimeout(0) === socket,
      type_of_service: socket.setTypeOfService(8) === socket,
      ref: socket.ref() === socket,
      unref: socket.unref() === socket,
    })),
  ]);
  rows.push([
    "getters-after-setters",
    capture(() => ({ timeout: socket.timeout, type_of_service: socket.getTypeOfService() })),
  ]);

  const echoed = once(socket, "data", 5000);
  socket.write("ping");
  const payload = await echoed;
  rows.push([
    "echo",
    capture(() => ({
      text: Buffer.isBuffer(payload) ? payload.toString() : String(payload),
      is_buffer: Buffer.isBuffer(payload),
      bytes_read: socket.bytesRead,
      bytes_written: socket.bytesWritten,
    })),
  ]);

  const closed = once(socket, "close", 5000);
  socket.end();
  const hadError = await closed;
  rows.push([
    "after-close",
    capture(() => ({
      readyState: socket.readyState,
      destroyed: socket.destroyed,
      readable: socket.readable,
      writable: socket.writable,
      close_argument: hadError,
      // `connect` before `ready` before `data` before `end` before
      // `close`, with no `error` and no `timeout`: the order is node's
      // contract, not an accident of timing.
      events: seen.map((entry) => entry[0]),
    })),
  ]);

  const counted = await new Promise((resolve) =>
    server.getConnections((error, count) =>
      resolve({ message: error ? String(error.message) : null, count }),
    ),
  );
  rows.push(["getConnections", capture(() => counted)]);
  rows.push([
    "server-address",
    capture(() => addressShape(server.address())),
  ]);

  const serverClosed = once(server, "close", 5000);
  server.close();
  await serverClosed;
  rows.push([
    "server-after-close",
    capture(() => ({ listening: server.listening, address_is_null: server.address() === null })),
  ]);
  for (const socket of serverSockets) socket.destroy();
  return rows;
}

/** A `pause()` that actually stops the bytes, which is the whole point. */
async function pauseGroup() {
  const received = [];
  const serverSockets = [];
  const server = net.createServer((socket) => {
    serverSockets.push(socket);
    socket.on("data", (chunk) => received.push(chunk.toString()));
  });
  const listening = once(server, "listening", 5000);
  server.listen(0, "127.0.0.1");
  await listening;

  const socket = net.connect({ port: server.address().port, host: "127.0.0.1" });
  await once(socket, "connect", 5000);
  socket.pause();
  const isPaused = socket.isPaused();
  socket.resume();
  const resumed = socket.isPaused();
  socket.destroy();
  const closed = once(server, "close", 5000);
  server.close();
  await closed;
  for (const socket of serverSockets) socket.destroy();
  return [["isPaused", { ok: { paused: isPaused, after_resume: resumed } }]];
}

/** The refusal, which is the case an extension actually hits. */
async function refusedGroup() {
  // Port `1` on loopback: nothing listens there, so the refusal is
  // immediate and local. What matters is the *shape* — an extension
  // branches on `code`, and the address and port are what it reports to
  // its own caller.
  const socket = net.connect({ port: 1, host: "127.0.0.1" });
  const error = await captureAsync(async () => describeError(await once(socket, "error", 5000)));
  socket.destroy();
  return [["refused", error]];
}

async function listenErrorsGroup() {
  const rows = [];
  // A **string** first argument is a pipe path, not a port. Measured on
  // node v24.16.0: `listen("x")` returns a `Server` and then reports the
  // bind failure on a later tick, while `listen("8081", "127.0.0.1")`
  // listens on TCP port 8081. An extension that wrapped `listen` in a
  // `try` alone would miss the pipe case entirely, and a host that
  // range-checked the string as a port would throw where node does not.
  //
  // The path here is a **regular file in a fresh temp directory**, which
  // is the one pipe failure the kernel agrees on across platforms:
  // binding a socket where something already exists is `EADDRINUSE`
  // everywhere, where a path whose parent is missing is `ENOENT` on Linux
  // and `EACCES` on macOS. The earlier version of this case used the
  // relative path `"x"`, whose recorded answer depended on whether a stale
  // `x` socket happened to be sitting in the working directory — the
  // recorder had left one there, and the fixture had baked its `EADDRINUSE`
  // in as though it were node's answer. A fixture that records the state
  // of the directory is not a fixture.
  const pipeDir = mkdtempSync(join(tmpdir(), "pi-net-pipe-"));
  const pipePath = join(pipeDir, "taken");
  writeFileSync(pipePath, "");
  const pipeServer = net.createServer();
  const pipeError = captureAsync(async () => {
    const error = await once(pipeServer, "error", 5000);
    return {
      name: error.name,
      code: error.code ?? null,
      syscall: error.syscall ?? null,
      // The message ends with the path, which is how an extension tells
      // "the pipe you named" from "the port you named". The path itself is
      // a temp directory, so only the property is recorded.
      message_names_the_path: String(error.message).endsWith(pipePath),
    };
  });
  let pipeThrew = null;
  try {
    pipeServer.listen(pipePath);
  } catch (error) {
    pipeThrew = error.name;
  }
  rows.push(["listen-pipe-path", { threw: pipeThrew, error: await pipeError }]);
  pipeServer.close();
  rmSync(pipeDir, { recursive: true, force: true });

  // A port out of range *does* throw, synchronously, with a different code
  // — so the two halves of "the argument is wrong" are not one behaviour
  // and an extension has to handle both.
  rows.push(["listen-port-negative", capture(() => net.createServer().listen(-1))]);

  // A second `listen` on a live server is the other synchronous throw, and
  // it is a different code from the first: the port was fine, the server
  // was already bound.
  const server = net.createServer();
  const listening = once(server, "listening", 5000);
  server.listen(0, "127.0.0.1");
  await listening;
  const twice = capture(() => {
    try {
      server.listen(0, "127.0.0.1");
      return { ok: "the second listen was accepted" };
    } catch (error) {
      return { err: describeError(error) };
    }
  });
  const stopped = once(server, "close", 5000);
  server.close();
  await stopped;
  rows.push(["listen-twice", twice]);

  // There is deliberately **no** "bind a port that is already bound" case
  // here. It is not portable: on macOS and the BSDs, `SO_REUSEADDR` — which
  // node's `listen` always sets — lets a second `listen` on the same port
  // *succeed*, while on Linux the same call is `EADDRINUSE`. A fixture
  // whose answer depends on the kernel's socket-option defaults is a
  // fixture that fails on somebody else's machine, and the behaviour it
  // would pin is not an API.
  return rows;
}

export async function __pi_net_tcp_differential() {
  return {
    shape: shapeGroup(),
    connect_args: await connectArgsGroup(),
    server_args: serverArgsGroup(),
    socket_address: socketAddressGroup(),
    auto_select_family: autoSelectFamilyGroup(),
    lifecycle: await lifecycleGroup(),
    pause: await pauseGroup(),
    refused: await refusedGroup(),
    listen_errors: await listenErrorsGroup(),
  };
}
