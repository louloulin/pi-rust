// ---------------------------------------------------------------------------
// `node:readline` — line reading off a stream-like input, plus UI-backed
// questions.
//
// `createInterface({ input })` accepts any object with `on("data")` /
// `on("end")` — exactly the `child.stdout` shape `node:child_process` hands
// out, which is what the TUI's own tools read (`core/tools/grep.ts:169` and
// `core/tools/find.ts:217` do `createInterface({ input: child.stdout })` +
// `on("line")`, and `examples/rpc-extension-ui.ts:521` does the same over a
// spawned agent's stdout with `terminal: false`). Lines split on `\n` /
// `\r\n` / lone `\r`; a `\r\n` pair straddling two chunks is still one break
// because a pending CR is remembered instead of using Node's 100 ms
// `crlfDelay` timer — the same thing `core/session-manager.ts:698` asks for
// with `crlfDelay: Infinity`, and `git-merge-and-resolve.ts:37` gets with
// `for await (const line of rl)` over a file stream.
//
// Terminal/raw mode is a documented gap, not a fake: there is no TTY in the
// embedded engine and the host owns stdin, so `terminal: true` throws
// `ERR_READLINE_TTY_UNSUPPORTED`. The `process.stdin` callers
// (`packages/ai/src/cli.ts:48`, `core/main.ts:283`) therefore take the
// UI-dialog path: with no `input`, `question()` goes through the session's UI
// (`host_ui_input`, the channel `ctx.ui.input` uses); a host without UI fails
// fast from `createInterface` with `ERR_READLINE_NO_INPUT` instead of handing
// back an interface whose promises never settle. `close()` (and input `end`)
// settles every pending consumer.
// ---------------------------------------------------------------------------
// ---------------------------------------------------------------------------

const __pi_readline_module = (() => {
  const BufferCtor = globalThis.__pi_virtual_modules["node:buffer"].Buffer;
  const Emitter = globalThis.__pi_virtual_modules["node:events"].EventEmitter;

  function readlineError(code, message) {
    const error = new Error(message);
    error.code = code;
    return error;
  }

  function chunkToString(chunk) {
    if (typeof chunk === "string") return chunk;
    if (chunk instanceof Uint8Array) return BufferCtor.from(chunk).toString("utf8");
    return String(chunk);
  }

  function uiInputAvailable() {
    let hasUI = false;
    if (typeof globalThis._pi_tool_ctx === "string") {
      try {
        hasUI = JSON.parse(globalThis._pi_tool_ctx).hasUI === true;
      } catch (_e) {
        hasUI = false;
      }
    }
    return hasUI && typeof globalThis.host_ui_input === "function";
  }

  /** Renders `query` where Node would: the `output` stream, else the log. */
  function writeQuery(output, query) {
    if (output && typeof output.write === "function") {
      output.write(query);
      return;
    }
    if (typeof globalThis.host_log === "function") {
      globalThis.host_log("info", query.replace(/\n+$/, "") || query);
    }
  }

  class Interface extends Emitter {
    constructor(input, output) {
      super();
      this.__input = input;
      this.__output = output;
      this.__queue = [];
      this.__waiters = [];
      this.__buffer = "";
      this.__pendingCR = false;
      this.__closed = false;
      this.__ended = false;
      this.__prompt = "";
      if (input) {
        this.__onData = (chunk) => this.__push(chunkToString(chunk));
        this.__onEnd = () => this.__finish();
        input.on("data", this.__onData);
        input.on("end", this.__onEnd);
      }
    }

    __push(text) {
      if (this.__closed) return;
      for (let index = 0; index < text.length; index++) {
        const char = text[index];
        if (this.__pendingCR) {
          this.__pendingCR = false;
          // `\r\n` split across two chunks is one break, not two lines.
          if (char === "\n") continue;
        }
        if (char === "\n" || char === "\r") {
          if (char === "\r") this.__pendingCR = true;
          this.__emitLine();
          continue;
        }
        this.__buffer += char;
      }
    }

    __emitLine() {
      const line = this.__buffer;
      this.__buffer = "";
      this.emit("line", line);
      const waiter = this.__waiters.shift();
      if (waiter) waiter({ done: false, value: line });
      else this.__queue.push(line);
    }

    __next() {
      if (this.__queue.length > 0) {
        return Promise.resolve({ done: false, value: this.__queue.shift() });
      }
      if (this.__ended || this.__closed) {
        return Promise.resolve({ done: true, value: undefined });
      }
      return new Promise((resolve) => {
        this.__waiters.push(resolve);
      });
    }

    __settleWaiters() {
      const waiters = this.__waiters;
      this.__waiters = [];
      for (const resolve of waiters) resolve({ done: true, value: undefined });
    }

    __finish() {
      if (this.__ended || this.__closed) return;
      this.__ended = true;
      // Node emits a trailing line without a terminating newline.
      if (this.__buffer.length > 0) this.__emitLine();
      this.__detach();
      this.__settleWaiters();
      if (!this.__closed) {
        this.__closed = true;
        this.emit("close");
      }
    }

    __detach() {
      const input = this.__input;
      if (!input || !this.__onData) return;
      const remove =
        typeof input.off === "function"
          ? input.off
          : typeof input.removeListener === "function"
            ? input.removeListener
            : null;
      if (!remove) return;
      remove.call(input, "data", this.__onData);
      remove.call(input, "end", this.__onEnd);
    }

    /**
     * Ask a question and resolve the next line.
     *
     * With a stream `input` this is Node's behaviour (write the query, take
     * the next line; `null` when the stream ends first). Without one the
     * session UI supplies the answer, and a host that cannot prompt never
     * gets here (`createInterface` already threw).
     */
    question(query, options, callback) {
      if (typeof options === "function") {
        callback = options;
        options = undefined;
      }
      void options;
      const text = query === undefined || query === null ? "" : String(query);
      if (this.__closed) {
        throw readlineError(
          "ERR_USE_AFTER_CLOSE",
          "readline.Interface was closed: no more questions can be asked",
        );
      }
      writeQuery(this.__output, text);
      const answer = this.__input
        ? this.__next().then((result) => (result.done ? null : result.value))
        : Promise.resolve(globalThis.host_ui_input(text, "")).then(
            (value) => (typeof value === "string" ? value : null),
            () => null,
          );
      if (typeof callback === "function") {
        answer.then((value) => callback(value));
        return undefined;
      }
      return answer;
    }

    /** `rl.write(data)` feeds `data` through the same line splitter. */
    write(data) {
      this.__push(String(data));
      return this;
    }

    pause() {
      return this;
    }

    resume() {
      return this;
    }

    setPrompt(prompt) {
      this.__prompt = prompt === undefined ? "" : String(prompt);
      return this;
    }

    getPrompt() {
      return this.__prompt;
    }

    prompt(preserveCursor) {
      void preserveCursor;
      writeQuery(this.__output, this.__prompt);
      return this;
    }

    close() {
      if (this.__closed) return this;
      this.__closed = true;
      this.__detach();
      this.__settleWaiters();
      this.emit("close");
      return this;
    }

    [Symbol.asyncIterator]() {
      const self = this;
      return {
        next: () => self.__next(),
        return: () => Promise.resolve({ done: true, value: undefined }),
        [Symbol.asyncIterator]() {
          return this;
        },
      };
    }
  }

  function createInterface(input, output, terminal) {
    // Node's deprecated positional form `(input, output, terminal)` and the
    // options-object form both reach here.
    let options;
    if (
      input &&
      typeof input === "object" &&
      typeof input.on !== "function" &&
      typeof input.read !== "function"
    ) {
      options = input;
    } else {
      options = { input: input, output: output, terminal: terminal };
    }

    const stream = options.input;
    const outputStream = options.output === undefined ? null : options.output;
    const isTerminal =
      options.terminal === undefined
        ? Boolean(outputStream && outputStream.isTTY === true)
        : Boolean(options.terminal);

    if (isTerminal) {
      throw readlineError(
        "ERR_READLINE_TTY_UNSUPPORTED",
        "readline terminal (raw TTY) mode is not available in the pi extension host: the embedded engine has no TTY and the host owns stdin",
      );
    }
    if (stream !== undefined && stream !== null && typeof stream.on !== "function") {
      throw readlineError(
        "ERR_INVALID_ARG_TYPE",
        'The "input" argument must be a readable stream. Received ' + typeof stream,
      );
    }
    if ((stream === undefined || stream === null) && !uiInputAvailable()) {
      throw readlineError(
        "ERR_READLINE_NO_INPUT",
        "readline.createInterface needs an `input` stream or a session UI: the pi extension host does not expose process.stdin",
      );
    }
    return new Interface(stream === undefined ? null : stream, outputStream);
  }

  const mod = {
    createInterface: createInterface,
    Interface: Interface,
  };
  mod.default = mod;
  // Deliberately not frozen — see the note above `globalThis.__pi_virtual_modules`.
  return mod;
})();

globalThis.__pi_virtual_modules["node:readline"] = __pi_readline_module;
globalThis.__pi_virtual_modules["readline"] = __pi_readline_module;
