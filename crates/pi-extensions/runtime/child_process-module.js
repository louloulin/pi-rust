// `node:child_process` — `exec` / `execFile` / `execSync` / `execFileSync` /
// `spawn` / `spawnSync`, backed by the `child_process.*` host ops (see
// `src/host.rs`). The buffered host op is the primitive: the callback and
// promise forms run it and schedule their result on the microtask queue,
// while `spawn` gets a live handle that a reader task per pipe keeps filled.
//
// Divergences from Node, deliberate and mirrored in `docs/NODE_BUILTINS.md`:
//   * every child is bounded by the host per-call timeout (5 s normally,
//     300 s in interactive mode). When it fires the child is killed and
//     `exit` / `close` report `signal: "SIGKILL"`; `kill()` also always
//     sends SIGKILL and ignores its signal argument.
//   * `spawn` pipes are fully buffered on the host side, so the child never
//     sees backpressure and `maxBuffer` does not apply to `spawn`.
//   * `stdio: "inherit"` is approximated by replaying captured output
//     through `process.stdout` / `process.stderr` when the child exits.
//   * `child.stdin` is a write-only pipe (`write` / `end` / `destroy`) when
//     stdin is `"pipe"` (the default for `spawn`); it has no backpressure
//     (`write` always returns `true`, `drain` never fires). `"inherit"`
//     stdin is `/dev/null`.
//   * `fork` spawns `execPath` (default `node` from PATH) on the module with
//     no IPC channel: `child.send` throws `ERR_IPC_CHANNEL_CLOSED`,
//     `connected` is `false`, and the `message` event never fires.
//   * there is no implicit 1 MiB `maxBuffer` default.
// ---------------------------------------------------------------------------

const __pi_child_process_module = (() => {
  const BufferCtor = globalThis.__pi_virtual_modules["node:buffer"].Buffer;
  const Emitter = globalThis.__pi_virtual_modules["node:events"].EventEmitter;
  const PROMISIFY_CUSTOM = Symbol.for("nodejs.util.promisify.custom");

  /** The `child.stdout` / `child.stderr` shape: the Readable subset the
   *  examples use (`on("data")` / `on("end")` / `setEncoding`). Chunks that
   *  arrive before the first `data` listener are buffered, so attaching the
   *  listener a tick after `spawn` cannot lose output. */
  class ReadableLike extends Emitter {
    constructor() {
      super();
      this.__buffer = [];
      this.__ended = false;
      this.__encoding = null;
    }

    setEncoding(encoding) {
      this.__encoding = normalizeEncoding(encoding);
      return this;
    }

    resume() {
      this.__flush();
      return this;
    }

    pause() {
      return this;
    }

    read() {
      return this.__buffer.length === 0 ? null : this.__buffer.shift();
    }

    on(type, listener) {
      super.on(type, listener);
      if (String(type) === "data") this.__flush();
      return this;
    }

    addListener(type, listener) {
      return this.on(type, listener);
    }

    __push(bytes) {
      const value = this.__encoding == null ? bytes : bytes.toString(this.__encoding);
      if (this.listenerCount("data") > 0) this.emit("data", value);
      else this.__buffer.push(value);
    }

    __flush() {
      while (this.__buffer.length > 0) this.emit("data", this.__buffer.shift());
    }

    __end() {
      if (this.__ended) return;
      this.__ended = true;
      this.__flush();
      this.emit("end");
      this.emit("close");
    }
  }

  /** The `child.stdin` shape: the Writable subset extensions use. Bytes go to
   *  the host's writer task through `child_process.stdinWrite`; `end()` closes
   *  the pipe so the child sees EOF. */
  class WritableLike extends Emitter {
    constructor(handle) {
      super();
      this.__handle = handle;
      this.writable = true;
      this.writableEnded = false;
      this.destroyed = false;
    }

    write(chunk, encoding, callback) {
      if (typeof encoding === "function") {
        callback = encoding;
        encoding = undefined;
      }
      if (this.writableEnded || this.destroyed) {
        const error = new Error("write after end");
        error.code = "ERR_STREAM_WRITE_AFTER_END";
        __pi_schedule(() => {
          if (typeof callback === "function") callback(error);
          this.emit("error", error);
        });
        return false;
      }
      const bytes =
        typeof chunk === "string"
          ? BufferCtor.from(chunk, normalizeEncoding(encoding || "utf8") || "utf8")
          : BufferCtor.from(chunk);
      let accepted = false;
      try {
        accepted = Boolean(
          __pi_node_call("child_process.stdinWrite", {
            handle: this.__handle,
            data: bytes.toString("base64"),
          }),
        );
      } catch (_error) {
        accepted = false;
      }
      if (!accepted) {
        const error = new Error("write EPIPE");
        error.code = "EPIPE";
        error.syscall = "write";
        __pi_schedule(() => {
          if (typeof callback === "function") callback(error);
          this.emit("error", error);
        });
        return false;
      }
      if (typeof callback === "function") __pi_schedule(() => callback(null));
      return true;
    }

    end(chunk, encoding, callback) {
      if (typeof chunk === "function") {
        callback = chunk;
        chunk = undefined;
      } else if (typeof encoding === "function") {
        callback = encoding;
        encoding = undefined;
      }
      if (chunk !== undefined && chunk !== null) this.write(chunk, encoding);
      if (this.writableEnded) return this;
      this.writableEnded = true;
      this.writable = false;
      try {
        __pi_node_call("child_process.stdinEnd", { handle: this.__handle });
      } catch (_error) {
        // The child was already reaped; the stream is closed either way.
      }
      __pi_schedule(() => {
        if (typeof callback === "function") callback();
        this.emit("finish");
        this.emit("close");
      });
      return this;
    }

    setDefaultEncoding() {
      return this;
    }

    cork() {}

    uncork() {}

    destroy() {
      if (this.destroyed) return this;
      this.destroyed = true;
      if (!this.writableEnded) {
        this.writableEnded = true;
        this.writable = false;
        try {
          __pi_node_call("child_process.stdinEnd", { handle: this.__handle });
        } catch (_error) {
          // Already reaped.
        }
      }
      return this;
    }
  }

  // -------------------------------------------------------------------------
  // Options / encodings
  // -------------------------------------------------------------------------

  function normalizeEncoding(encoding) {
    if (encoding === null) return null;
    const name = String(encoding).toLowerCase();
    if (name === "buffer") return null;
    // `Buffer.from("", enc)` validates the name exactly like `toString` does.
    try {
      BufferCtor.from("", name);
    } catch (_error) {
      const error = new TypeError("Unknown encoding: " + encoding);
      error.code = "ERR_UNKNOWN_ENCODING";
      throw error;
    }
    if (name === "utf-8") return "utf8";
    if (name === "ucs2" || name === "ucs-2" || name === "utf-16le") return "utf16le";
    if (name === "binary" || name === "ascii") return "latin1";
    return name;
  }

  /** Node lets `options` be a bare encoding string (`exec(cmd, "utf8", cb)`). */
  function normalizeOptions(options) {
    if (options === undefined || options === null) return undefined;
    if (typeof options === "string") return { encoding: options };
    if (typeof options !== "object") {
      throw new TypeError('The "options" argument must be an object or a string');
    }
    return options;
  }

  function optionEncoding(options, fallback) {
    if (options == null || options.encoding === undefined) {
      return normalizeEncoding(fallback);
    }
    return normalizeEncoding(options.encoding);
  }

  function encodeResult(bytes, encoding) {
    return encoding == null ? bytes : bytes.toString(encoding);
  }

  function normalizeArgs(args) {
    if (args === undefined || args === null) return [];
    if (!Array.isArray(args)) {
      throw new TypeError('The "args" argument must be an array of strings');
    }
    return args.map((arg) => String(arg));
  }

  function normalizeStdio(options) {
    const raw = options == null ? undefined : options.stdio;
    const defaults = { stdin: "pipe", stdout: "pipe", stderr: "pipe" };
    if (raw === undefined || raw === null || raw === "pipe") return defaults;
    if (raw === "ignore") return { stdin: "ignore", stdout: "ignore", stderr: "ignore" };
    if (raw === "inherit") {
      return { stdin: "inherit", stdout: "inherit", stderr: "inherit" };
    }
    if (Array.isArray(raw)) {
      return {
        stdin: stdioEntry(raw[0], "pipe"),
        stdout: stdioEntry(raw[1], "pipe"),
        stderr: stdioEntry(raw[2], "pipe"),
      };
    }
    throw new Error(
      "pi extension host: unsupported `stdio` option " + JSON.stringify(raw),
    );
  }

  function stdioEntry(value, fallback) {
    if (value === undefined || value === null) return fallback;
    if (value === "pipe" || value === "ignore" || value === "inherit") return value;
    throw new Error(
      'pi extension host: `stdio` entries must be "pipe", "ignore" or "inherit" (got ' +
        JSON.stringify(value) +
        '); streams and "ipc" are not supported',
    );
  }

  function buildRequest(program, args, options, defaultShell) {
    if (typeof program !== "string" || program.length === 0) {
      throw new TypeError('The "file" argument must be a non-empty string');
    }
    const opts = options == null ? {} : options;
    const request = {
      program: program,
      args: normalizeArgs(args),
      shell: opts.shell === undefined ? defaultShell : Boolean(opts.shell),
    };
    if (typeof opts.cwd === "string" && opts.cwd.length > 0) request.cwd = opts.cwd;
    if (opts.env != null) {
      if (typeof opts.env !== "object") {
        throw new TypeError('The "env" argument must be an object');
      }
      const env = {};
      for (const key of Object.keys(opts.env)) {
        const value = opts.env[key];
        if (value === undefined) continue;
        env[key] = value === null ? null : String(value);
      }
      request.env = env;
    }
    if (typeof opts.timeout === "number" && opts.timeout > 0) request.timeoutMs = opts.timeout;
    // Node implements `detached` with `setsid()`; the host deliberately uses
    // the smaller `setpgid(0, 0)` so the child still shares this session and
    // can acquire a TTY. Either way the contract an extension can see is the
    // same: the child leads its own process group, and the pid doubles as
    // the group id that `process.kill(-pid, …)` targets.
    if (opts.detached) request.detached = true;
    if (typeof opts.maxBuffer === "number" && opts.maxBuffer > 0) {
      request.maxBuffer = opts.maxBuffer;
    }
    if (opts.input != null) {
      const bytes =
        typeof opts.input === "string"
          ? BufferCtor.from(opts.input, "utf8")
          : BufferCtor.from(opts.input);
      request.input = bytes.toString("base64");
    }
    return request;
  }

  function runSync(request) {
    return __pi_node_call("child_process.runSync", request);
  }

  function toBytes(base64) {
    return BufferCtor.from(typeof base64 === "string" ? base64 : "", "base64");
  }

  /** `stdio: "inherit"` best effort: the captured bytes are replayed through
   *  the host's log-backed `process.stdout` / `process.stderr`. */
  function writeThrough(name, bytes) {
    if (bytes.length === 0) return;
    const stream = globalThis.process[name];
    if (stream && typeof stream.write === "function") {
      stream.write(bytes.toString("utf8"));
    }
  }

  function describeCommand(request) {
    if (request.shell || request.args.length === 0) return request.program;
    return request.program + " " + request.args.join(" ");
  }

  function decorateSpawnError(error, request) {
    if (request) {
      error.spawnargs = [request.program].concat(request.args);
      if (error.syscall === undefined) error.syscall = "spawn " + request.program;
    }
    if (error.status === undefined) error.status = null;
    if (error.signal === undefined) error.signal = null;
    return error;
  }

  function makeMaxBufferError() {
    const error = new Error("stdout maxBuffer length exceeded");
    error.code = "ERR_CHILD_PROCESS_STDIO_MAXBUFFER";
    error.killed = false;
    return error;
  }

  function makeExecError(request, outcome, stdoutBytes, stderrBytes, encoding, fromSync) {
    const commandLine = describeCommand(request);
    const stderrText = stderrBytes.toString("utf8");
    const error = new Error(
      "Command failed: " + commandLine + (stderrText ? "\n" + stderrText : ""),
    );
    const failedBySignal = outcome.killed || outcome.timedOut || outcome.code === null;
    // Node reports a timeout as `ETIMEDOUT` (with `status: null`) for the whole
    // `exec*` family, including `execSync`.
    error.code = outcome.timedOut ? "ETIMEDOUT" : failedBySignal ? null : outcome.code;
    error.killed = Boolean(outcome.killed || outcome.timedOut);
    error.signal = outcome.signal === null ? null : outcome.signal;
    error.cmd = commandLine;
    error.stdout = encodeResult(stdoutBytes, encoding);
    error.stderr = encodeResult(stderrBytes, encoding);
    if (fromSync) {
      // `execSync` / `execFileSync` additionally expose the `spawnSync` shape.
      error.status = outcome.code === null ? null : outcome.code;
      error.output = [null, error.stdout, error.stderr];
      error.pid = outcome.pid;
    }
    return error;
  }

  // -------------------------------------------------------------------------
  // Buffered (one-shot) forms — the source of truth for `exec*` / `*Sync`
  // -------------------------------------------------------------------------

  function spawnSyncImpl(file, args, options) {
    const stdio = normalizeStdio(options);
    const encoding = optionEncoding(options, null);
    let request;
    let outcome;
    try {
      request = buildRequest(file, args, options, false);
      outcome = runSync(request);
    } catch (error) {
      // A spawn failure (ENOENT / EACCES / …) is a *value* for `spawnSync`.
      return {
        error: decorateSpawnError(error, request),
        status: null,
        signal: null,
        output: null,
        pid: 0,
        stdout: undefined,
        stderr: undefined,
      };
    }

    const stdoutBytes = toBytes(outcome.stdout);
    const stderrBytes = toBytes(outcome.stderr);
    if (stdio.stdout === "inherit") writeThrough("stdout", stdoutBytes);
    if (stdio.stderr === "inherit") writeThrough("stderr", stderrBytes);
    const stdout = stdio.stdout === "pipe" ? encodeResult(stdoutBytes, encoding) : null;
    const stderr = stdio.stderr === "pipe" ? encodeResult(stderrBytes, encoding) : null;
    const result = {
      status: outcome.code === null ? null : outcome.code,
      signal: outcome.signal === null ? null : outcome.signal,
      output: [null, stdout, stderr],
      pid: outcome.pid,
      stdout: stdout,
      stderr: stderr,
    };
    if (outcome.maxBufferExceeded) {
      // Node reports ENOBUFS for `spawnSync` and ERR_CHILD_PROCESS_STDIO_MAXBUFFER
      // for the `exec*` family; keep that split.
      const error = new Error("spawnSync " + request.program + " ENOBUFS");
      error.code = "ENOBUFS";
      error.errno = -105;
      error.syscall = "spawnSync " + request.program;
      result.error = error;
    } else if (outcome.timedOut) {
      const error = new Error("spawnSync " + request.program + " ETIMEDOUT");
      error.code = "ETIMEDOUT";
      error.syscall = "spawnSync " + request.program;
      result.error = error;
    }
    return result;
  }

  function execSyncImpl(program, args, options, defaultShell) {
    const encoding = optionEncoding(options, null);
    const request = buildRequest(program, args, options, defaultShell);
    let outcome;
    try {
      outcome = runSync(request);
    } catch (error) {
      throw decorateSpawnError(error, request);
    }
    const stdoutBytes = toBytes(outcome.stdout);
    const stderrBytes = toBytes(outcome.stderr);
    if (outcome.maxBufferExceeded) throw makeMaxBufferError();
    if (outcome.code !== 0 || outcome.killed || outcome.timedOut) {
      throw makeExecError(request, outcome, stdoutBytes, stderrBytes, encoding, true);
    }
    return encodeResult(stdoutBytes, encoding);
  }

  /** Node's default `maxBuffer` for the `exec` family: 1 MiB. */
  const EXEC_DEFAULT_MAX_BUFFER = 1024 * 1024;

  /** Node's `maxBuffer` on the callback-less `exec` / `execFile` forms.
   *
   *  The buffered forms get this from the host's `runSync`; the streaming
   *  one has to count it here, because the host's spawn pump accumulates
   *  without a cap. Node's observable behaviour is that the child is killed
   *  once the cap is passed — `close` reports `signal: "SIGPIPE"` and no
   *  `error` event fires — so this reproduces that rather than inventing a
   *  shim-specific error.
   *
   *  `spawn` is deliberately not covered: Node does not apply `maxBuffer`
   *  there either (a 40 KB child with `maxBuffer: 50` runs to completion and
   *  emits all 40 KB), and this host has no pipe to close the way Node
   *  closes it.
   */
  function enforceExecMaxBuffer(child, options) {
    const opts = options == null ? {} : options;
    const cap =
      typeof opts.maxBuffer === "number" && opts.maxBuffer > 0
        ? opts.maxBuffer
        : EXEC_DEFAULT_MAX_BUFFER;
    let seen = 0;
    let stopped = false;
    const watch = (stream) => {
      if (!stream || typeof stream.__push !== "function") return;
      const push = stream.__push.bind(stream);
      stream.__push = (bytes) => {
        if (stopped) return;
        seen += bytes.length;
        if (seen > cap) {
          // Deliver the part that fits before killing: Node delivers a
          // partial chunk (60 of 10000 bytes at `maxBuffer: 50`) rather
          // than nothing, and a caller reading a stream sees the output
          // that did fit.
          const room = cap - (seen - bytes.length);
          if (room > 0) {
            push(
              room >= bytes.length
                ? bytes
                : BufferCtor.from(Uint8Array.prototype.subarray.call(bytes, 0, room)),
            );
          }
          stopped = true;
          // The host kills with SIGKILL; Node's pipe closes and the child
          // sees SIGPIPE. Reporting the host's signal keeps the value the
          // caller can actually observe truthful.
          child.kill();
          return;
        }
        push(bytes);
      };
    };
    watch(child.stdout);
    watch(child.stderr);
  }

  function execImpl(program, args, options, callback, defaultShell) {
    if (typeof options === "function") {
      callback = options;
      options = undefined;
    }
    if (typeof callback !== "function") {
      // Node returns a live ChildProcess in this shape; only the callback
      // form buffers. `runSync` has no handle to hand back, so the
      // no-callback form has to go through the streaming path.
      const child = spawnImpl(program, args, options, defaultShell);
      enforceExecMaxBuffer(child, options);
      return child;
    }
    const stdio = normalizeStdio(options);
    const encoding = optionEncoding(options, "utf8");
    let request;
    let outcome;
    try {
      request = buildRequest(program, args, options, defaultShell);
      outcome = runSync(request);
    } catch (error) {
      const spawnError = decorateSpawnError(error, request);
      __pi_schedule(() => callback(spawnError, "", ""));
      return;
    }
    const stdoutBytes = toBytes(outcome.stdout);
    const stderrBytes = toBytes(outcome.stderr);
    if (stdio.stdout === "inherit") writeThrough("stdout", stdoutBytes);
    if (stdio.stderr === "inherit") writeThrough("stderr", stderrBytes);
    const stdout = encodeResult(stdoutBytes, encoding);
    const stderr = encodeResult(stderrBytes, encoding);
    if (outcome.maxBufferExceeded) {
      __pi_schedule(() => callback(makeMaxBufferError(), stdout, stderr));
      return;
    }
    if (outcome.code !== 0 || outcome.killed || outcome.timedOut) {
      const error = makeExecError(
        request,
        outcome,
        stdoutBytes,
        stderrBytes,
        encoding,
        false,
      );
      __pi_schedule(() => callback(error, stdout, stderr));
      return;
    }
    __pi_schedule(() => callback(null, stdout, stderr));
  }

  // -------------------------------------------------------------------------
  // `spawn` — live child
  // -------------------------------------------------------------------------

  /** Drain one host-side pipe, handing every chunk to `sink`. */
  async function pump(handle, name, sink) {
    for (;;) {
      const raw = await globalThis.host_child_read(handle, name);
      const chunk = typeof raw === "string" ? JSON.parse(raw) : raw;
      const bytes = toBytes(chunk && chunk.data);
      if (bytes.length > 0) sink(bytes);
      if (!chunk || chunk.done) return;
    }
  }

  async function pumpStream(handle, stream, name) {
    try {
      await pump(handle, name, (bytes) => stream.__push(bytes));
    } catch (_error) {
      // The handle was reaped underneath us; report EOF rather than hanging.
    }
    stream.__end();
  }

  class ChildProcess extends Emitter {
    constructor(handle, pid, stdio, spawnfile) {
      super();
      this.pid = pid;
      this.killed = false;
      this.exitCode = null;
      this.signalCode = null;
      this.spawnfile = spawnfile;
      this.spawnargs = [];
      this.__handle = handle;
      this.__stdio = stdio;
      this.__closed = false;
      this.stdout = stdio.stdout === "pipe" ? new ReadableLike() : null;
      this.stderr = stdio.stderr === "pipe" ? new ReadableLike() : null;
      this.stdin = stdio.stdin === "pipe" ? new WritableLike(handle) : null;
    }

    kill() {
      if (this.killed || this.exitCode !== null || this.signalCode !== null) return false;
      let killed = false;
      try {
        killed = Boolean(__pi_node_call("child_process.kill", { handle: this.__handle }));
      } catch (_error) {
        killed = false;
      }
      if (killed) this.killed = true;
      return killed;
    }

    ref() {
      return this;
    }

    unref() {
      return this;
    }

    __start() {
      const child = this;
      const streamTasks = [];
      if (child.stdout) {
        streamTasks.push(pumpStream(child.__handle, child.stdout, "stdout"));
      } else {
        streamTasks.push(
          pump(child.__handle, "stdout", (bytes) => {
            if (child.__stdio.stdout === "inherit") writeThrough("stdout", bytes);
          }),
        );
      }
      if (child.stderr) {
        streamTasks.push(pumpStream(child.__handle, child.stderr, "stderr"));
      } else {
        streamTasks.push(
          pump(child.__handle, "stderr", (bytes) => {
            if (child.__stdio.stderr === "inherit") writeThrough("stderr", bytes);
          }),
        );
      }

      const exitPromise = globalThis.host_child_wait(child.__handle).then((raw) =>
        typeof raw === "string" ? JSON.parse(raw) : raw,
      );
      exitPromise
        .then((exit) => {
          child.exitCode = exit && exit.code !== undefined ? exit.code : null;
          child.signalCode = exit && exit.signal !== undefined ? exit.signal : null;
          if (child.stdin) child.stdin.writable = false;
          child.emit("exit", child.exitCode, child.signalCode);
        })
        .catch(() => {});

      Promise.all([exitPromise].concat(streamTasks))
        .then((results) => {
          if (child.__closed) return;
          child.__closed = true;
          try {
            __pi_node_call("child_process.reap", { handle: child.__handle });
          } catch (_error) {
            // Already reaped / handle unknown: `close` still fires.
          }
          const exit = results[0] || {};
          child.emit(
            "close",
            exit.code === undefined ? null : exit.code,
            exit.signal === undefined ? null : exit.signal,
          );
        })
        .catch(() => {
          if (child.__closed) return;
          child.__closed = true;
          child.emit("close", null, null);
        });
    }
  }

  function spawnImpl(file, args, options, defaultShell) {
    if (
      typeof globalThis.host_child_read !== "function" ||
      typeof globalThis.host_child_wait !== "function"
    ) {
      throw new Error("child_process.spawn is not available in this host build");
    }
    const stdio = normalizeStdio(options);
    const request = buildRequest(file, args, options, defaultShell);
    request.stdin = stdio.stdin === "pipe" ? "pipe" : "ignore";
    const started = __pi_node_call("child_process.spawn", request);
    const child = new ChildProcess(started.handle, started.pid, stdio, request.program);
    child.spawnargs = [request.program].concat(request.args);
    child.__start();
    return child;
  }

  // -------------------------------------------------------------------------
  // Public surface
  // -------------------------------------------------------------------------

  function spawn(command, args, options) {
    if (options === undefined && args !== null && typeof args === "object" && !Array.isArray(args)) {
      options = args;
      args = [];
    }
    return spawnImpl(command, args, normalizeOptions(options), false);
  }

  function spawnSync(command, args, options) {
    if (options === undefined && args !== null && typeof args === "object" && !Array.isArray(args)) {
      options = args;
      args = [];
    }
    return spawnSyncImpl(command, args, normalizeOptions(options));
  }

  function exec(command, options, callback) {
    if (typeof options === "function") {
      callback = options;
      options = undefined;
    }
    return execImpl(String(command), [], normalizeOptions(options), callback, true);
  }

  function execFile(file, args, options, callback) {
    if (typeof args === "function") {
      callback = args;
      args = [];
      options = undefined;
    } else if (typeof options === "function") {
      callback = options;
      options = undefined;
    }
    return execImpl(file, args, normalizeOptions(options), callback, false);
  }

  function execSync(command, options) {
    return execSyncImpl(String(command), [], normalizeOptions(options), true);
  }

  function execFileSync(file, args, options) {
    if (options === undefined && args !== null && typeof args === "object" && !Array.isArray(args)) {
      options = args;
      args = [];
    }
    return execSyncImpl(file, args, normalizeOptions(options), false);
  }

  /** `fork(modulePath, args?, options?)`: runs `modulePath` under `execPath`
   *  (default `node`). The host has no IPC channel, so the child is a plain
   *  process: `send` throws and `message` never fires. */
  function fork(modulePath, args, options) {
    if (typeof modulePath !== "string" || modulePath.length === 0) {
      throw new TypeError('The "modulePath" argument must be a non-empty string');
    }
    if (options === undefined && args !== null && typeof args === "object" && !Array.isArray(args)) {
      options = args;
      args = [];
    }
    const opts = Object.assign({}, normalizeOptions(options) || {});
    const execArgv = Array.isArray(opts.execArgv) ? opts.execArgv.map(String) : [];
    const execPath = typeof opts.execPath === "string" && opts.execPath ? opts.execPath : "node";
    if (opts.stdio === undefined) opts.stdio = ["ignore", "inherit", "inherit"];
    opts.shell = false;
    const child = spawnImpl(
      execPath,
      execArgv.concat([modulePath], normalizeArgs(args)),
      opts,
      false,
    );
    child.connected = false;
    child.send = function () {
      const error = new Error(
        "Channel closed: child_process.fork has no IPC channel in the pi extension host",
      );
      error.code = "ERR_IPC_CHANNEL_CLOSED";
      throw error;
    };
    child.disconnect = function () {};
    return child;
  }

  /** `promisify(exec)` resolves `{stdout, stderr}` and rejects with the same
   *  error, carrying `.stdout` / `.stderr` (Node installs this hook as the
   *  `util.promisify.custom` symbol on both functions). */
  function promisifyExec(original) {
    return function (...args) {
      return new Promise((resolve, reject) => {
        original.apply(
          this,
          args.concat((error, stdout, stderr) => {
            if (error) {
              error.stdout = stdout;
              error.stderr = stderr;
              reject(error);
            } else {
              resolve({ stdout: stdout, stderr: stderr });
            }
          }),
        );
      });
    };
  }

  exec[PROMISIFY_CUSTOM] = promisifyExec(exec);
  execFile[PROMISIFY_CUSTOM] = promisifyExec(execFile);

  const mod = {
    exec: exec,
    execFile: execFile,
    execSync: execSync,
    execFileSync: execFileSync,
    spawn: spawn,
    spawnSync: spawnSync,
    ChildProcess: ChildProcess,
    fork: fork,
  };
  mod.default = mod;
  // Deliberately not frozen — see the note above `globalThis.__pi_virtual_modules`.
  return mod;
})();

globalThis.__pi_virtual_modules["node:child_process"] = __pi_child_process_module;
globalThis.__pi_virtual_modules["child_process"] = __pi_child_process_module;

