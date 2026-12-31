/**
 * Bytes as base64, for the ops that take their argument that way.
 *
 * Not a `Buffer` static: Node publishes twelve statics and this would be a
 * thirteenth, and `Object.getOwnPropertyNames(Buffer)` is a thing
 * extensions do read. The two call sites in `node:fs` are what it is for.
 */
function __pi_buffer_to_base64(value, encoding) {
  const Buffer = globalThis.__pi_virtual_modules["node:buffer"].Buffer;
  const bytes = typeof value === "string" ? Buffer.from(value, encoding) : Buffer.from(value);
  return bytes.toString("base64");
}

// The bytes `writeFileSync` hands the host, as one of two wire shapes.
//
// A UTF-8 string is by far the most common thing an extension writes, and
// routing it through `Buffer` costs three hostcalls per file: `buffer.encode`
// for the string, `buffer.decode` to turn the resulting bytes back into
// base64, then `fs.writeFile` itself. Hostcalls are the unit the risk layer
// meters (`RuntimeRiskConfig::hostcalls_per_second_max`), so one file
// charging three calls tripled the write rate an extension could reach
// before the cap engaged — the cap was in files, not in bytes, and a
// cap of 1/s refused the first file it was meant to let through.
//
// So the text goes as text. `isWellFormed` is the gate: an unpaired
// surrogate cannot survive a JSON string, which is why `buffer.encode`
// sends UTF-16 code units for that case, and a JSON encoder that silently
// replaced it would write a file the extension never asked for. Anything
// ill-formed, non-UTF-8, or not a string keeps the base64 path, where the
// codecs that can carry a lone surrogate do.
function __pi_file_payload(value, encoding) {
  const isUtf8 =
    encoding === null ||
    encoding === undefined ||
    encoding === "utf8" ||
    encoding === "utf-8" ||
    encoding === "UTF-8";
  if (
    typeof value === "string" &&
    isUtf8 &&
    typeof value.isWellFormed === "function" &&
    value.isWellFormed()
  ) {
    return { text: value };
  }
  return { base64: __pi_buffer_to_base64(value, encoding) };
}

// ---------------------------------------------------------------------------
// `node:fs` (+ `node:fs/promises`) — the subset the extension ecosystem
// actually calls. Path arguments are stringified (`String(path)`), which is
// what lets a `URL` object stand in for a path: the idiomatic
// `readFileSync(new URL('../package.json', import.meta.url), 'utf8')`
// arrives host-side as a `file://…` href. The host decodes it — see
// `node_arg_path` in `src/host.rs`. That decode lives there rather than
// here on purpose: this file is extension-modifiable, and a conversion
// made here is a path the scope and ownership checks never see. `Buffer` is
// accepted as file *data* and returned from reads when no encoding is given.
// ---------------------------------------------------------------------------

const __pi_fs_module = (() => {
  // Both are read out of the registry rather than the prelude's
  // lexical scope: this fragment is `include_str!`-ed into Rust and
  // evaluated as its own script, so it may only depend on the
  // globals the host documents (`__pi_node_call`, `__pi_schedule`)
  // and on the module registry itself.
  const BufferCtor = globalThis.__pi_virtual_modules["node:buffer"].Buffer;
  const Emitter = globalThis.__pi_virtual_modules["node:events"].EventEmitter;
  // One call at boot, so the numbers cannot drift from the ones `libc`
  // reports and no call site pays a round trip for a constant.
  const constants = Object.freeze(__pi_node_call("fs.constants", {}));

  function optionEncoding(options) {
    if (options === undefined || options === null) return null;
    if (typeof options === "string") return options;
    if (typeof options === "object" && options.encoding) return options.encoding;
    return null;
  }

  function optionFlag(options) {
    return options && typeof options === "object" && options.flag ? String(options.flag) : "r";
  }

  function readFileSync(path, options) {
    const flag = optionFlag(options);
    if (flag !== "r" && flag !== "rs" && flag !== "r+") {
      throw new Error("pi extension host fs.readFileSync only supports read flags, got " + flag);
    }
    const result = __pi_node_call("fs.readFile", { path: String(path) });
    const buffer = BufferCtor.from(result.base64, "base64");
    const encoding = optionEncoding(options);
    return encoding ? buffer.toString(encoding) : buffer;
  }

  function writeFileSync(path, data, options) {
    __pi_node_call("fs.writeFile", {
      path: String(path),
      ...__pi_file_payload(data, optionEncoding(options)),
    });
  }

  function appendFileSync(path, data, options) {
    __pi_node_call("fs.appendFile", {
      path: String(path),
      ...__pi_file_payload(data, optionEncoding(options)),
    });
  }

  function existsSync(path) {
    return __pi_node_call("fs.exists", { path: String(path) }) === true;
  }

  // `parentPath` is node's own field (Node 20 renamed `path` to
  // `parentPath` and left no alias), and it is the directory *as the caller
  // spelled it* — `opendir("./sub")` reports `"./sub"` on every entry, not
  // the absolute path the host resolved it to. The Rust side carries it for
  // the same reason (see `src/fs_dir.rs`), so the two entry points that
  // build a `Dirent` — `readdirSync(withFileTypes)` and `Dir.read()` —
  // cannot disagree about it.
  //
  // The four always-false predicates are `false` rather than reported
  // because `std::fs::DirEntry` carries a `FileType` and this host's op
  // channel sends three booleans; a FIFO or a socket in a directory the
  // extension can reach is the only case where the difference is visible,
  // and the two families of entry point are wrong in the *same* way, so
  // `Dir.read()` still agrees with `readdirSync`.
  function makeDirent(entry) {
    if (entry === null) return null;
    return Object.freeze({
      name: entry.name,
      parentPath: entry.parentPath,
      isFile: () => entry.isFile === true,
      isDirectory: () => entry.isDirectory === true,
      isSymbolicLink: () => entry.isSymbolicLink === true,
      isBlockDevice: () => false,
      isCharacterDevice: () => false,
      isFIFO: () => false,
      isSocket: () => false,
    });
  }

  function readdirSync(path, options) {
    const entries = __pi_node_call("fs.readdir", { path: String(path) });
    const withFileTypes = options && typeof options === "object" && options.withFileTypes === true;
    return withFileTypes ? entries.map(makeDirent) : entries.map((entry) => entry.name);
  }

  // -- Stats ----------------------------------------------------------------
  //
  // `Stats` is a class in node and a frozen bag of six numbers plus seven
  // closures here, and every observable difference follows from those two
  // words. This block is node's own shape, transcribed:
  //
  //   * fourteen own data properties, in a fixed order, all of them numbers
  //     and none of them a predicate — the predicates are methods;
  //   * the four `Date` properties are **accessors on the prototype**, and
  //     each getter *assigns* its result, which routes through the setter
  //     and leaves a non-enumerable own data property behind. That is why
  //     `stats.mtime` is the same `Date` on the second read, and why
  //     `mtime` disappears from `for...in` once it has been read;
  //   * the predicates live one level up, on `StatsBase.prototype`, and
  //     they read `mode` rather than carrying a flag of their own. That is
  //     the whole reason `mode` has to carry the file-type bits: a `Stats`
  //     whose `mode` is only permission bits answers `false` to all seven.
  //
  // The order is node's and it is load-bearing three times over, because
  // `Object.keys`, `JSON.stringify` and `util.inspect` all preserve
  // insertion order. The host sends a JSON object, and a JSON object has no
  // order of its own — `serde_json` sorts its keys — so the order lives
  // here, in one array, and `tests/fs_stats.rs` checks it against the Rust
  // side's `FIELD_NAMES` rather than trusting the two to stay in step.
  const STAT_FIELDS = [
    "dev",
    "mode",
    "nlink",
    "uid",
    "gid",
    "rdev",
    "blksize",
    "ino",
    "size",
    "blocks",
    "atimeMs",
    "mtimeMs",
    "ctimeMs",
    "birthtimeMs",
  ];

  // The file-type half of `st_mode`, which is all the predicates read.
  const S_IFMT = 0o170000;
  const S_IFREG = 0o100000;
  const S_IFDIR = 0o040000;
  const S_IFCHR = 0o020000;
  const S_IFBLK = 0o060000;
  const S_IFIFO = 0o010000;
  const S_IFLNK = 0o120000;
  const S_IFSOCK = 0o140000;

  const isWindows = process.platform === "win32";
  const dateFromMs = (ms) => new Date(ms);

  // The predicate mixin. `StatsBase` is deliberately **not** exported —
  // node does not publish it, and an extension that could reach it would be
  // reading something node does not offer.
  class StatsBase {}

  function defineDataProperty(target, name, value) {
    Object.defineProperty(target, name, {
      __proto__: null,
      value,
      writable: true,
      enumerable: true,
      configurable: true,
    });
  }

  // Every one of these is `[ewc]`: enumerable, which is why they all show
  // up in a `for...in` over a `Stats`, and why that list is 25 names long
  // rather than 14.
  defineDataProperty(StatsBase.prototype, "isDirectory", function () {
    return this._checkModeProperty(S_IFDIR);
  });
  defineDataProperty(StatsBase.prototype, "isFile", function () {
    return this._checkModeProperty(S_IFREG);
  });
  defineDataProperty(StatsBase.prototype, "isBlockDevice", function () {
    return this._checkModeProperty(S_IFBLK);
  });
  defineDataProperty(StatsBase.prototype, "isCharacterDevice", function () {
    return this._checkModeProperty(S_IFCHR);
  });
  defineDataProperty(StatsBase.prototype, "isSymbolicLink", function () {
    return this._checkModeProperty(S_IFLNK);
  });
  defineDataProperty(StatsBase.prototype, "isFIFO", function () {
    return this._checkModeProperty(S_IFIFO);
  });
  defineDataProperty(StatsBase.prototype, "isSocket", function () {
    return this._checkModeProperty(S_IFSOCK);
  });

  class Stats extends StatsBase {}

  // The four date properties. `[e-c]`: enumerable, configurable, and an
  // accessor pair, so there is no `writable` to speak of. The getter's
  // assignment is not an optimisation — it is node's memoisation, and the
  // setter is what turns the accessor into an own data property with
  // `enumerable: false`, which is a difference `for...in` can see.
  for (const name of ["atime", "mtime", "ctime", "birthtime"]) {
    Object.defineProperty(Stats.prototype, name, {
      __proto__: null,
      get() {
        return (this[name] = dateFromMs(this[`${name}Ms`]));
      },
      set(value) {
        Object.defineProperty(this, name, {
          __proto__: null,
          value,
          writable: true,
        });
      },
      enumerable: true,
      configurable: true,
    });
  }

  // `_checkModeProperty` sits on `Stats.prototype` even though the callers
  // are on `StatsBase.prototype` — that asymmetry is node's, and moving it
  // down to the base would change `Object.getOwnPropertyNames` of both.
  defineDataProperty(Stats.prototype, "_checkModeProperty", function (property) {
    if (isWindows && (property === S_IFIFO || property === S_IFBLK || property === S_IFSOCK)) {
      // Some types are not available on Windows.
      return false;
    }
    return (this.mode & S_IFMT) === property;
  });

  // `fs.Stats` is node's deprecated constructor shim, and three things about
  // it are readable: `fs.Stats.name` is `"deprecated"`, `fs.Stats.length` is
  // `14` (one parameter per field), and it is a plain function whose own
  // names are exactly `length` / `name` / `prototype`. Pointing its
  // `prototype` at the real one is what makes `x instanceof fs.Stats` work,
  // which is the only reason an extension touches the export.
  function deprecated(
    _dev, _mode, _nlink, _uid, _gid, _rdev, _blksize, _ino,
    _size, _blocks, _atimeMs, _mtimeMs, _ctimeMs, _birthtimeMs,
  ) {
    throw new Error("fs.Stats is deprecated and cannot be constructed");
  }
  deprecated.prototype = Stats.prototype;

  // -- symlink / readlink ---------------------------------------------------
  //
  // The argument grammar is here for the reason every other wrapper in this
  // fragment is: the op channel is JSON, so `undefined`, a number and a
  // `Buffer` all arrive as the same thing, and the `ERR_INVALID_ARG_TYPE`
  // that tells an extension author which one it passed cannot be produced
  // on the other side of the bridge.
  //
  // What is *not* here is any handling of the target. Node stores it
  // verbatim, this host stores it verbatim, and neither asks whether it
  // exists: a dangling link is a legal link, and so is a link pointing out
  // of the sandbox's scope. The scope governs where a directory entry may
  // be *made*; the read that follows is what refuses to follow it.

  function pathArgument(value, name) {
    if (
      typeof value !== "string" &&
      !BufferCtor.isBuffer(value) &&
      !(typeof globalThis.URL === "function" && value instanceof globalThis.URL)
    ) {
      throw invalidArgType(
        'The "' +
          name +
          '" argument must be of type string or an instance of Buffer or URL. Received ' +
          describe(value),
      );
    }
    return String(value);
  }

  const SYMLINK_TYPES = ["dir", "file", "junction"];

  function symlinkSync(target, path, type) {
    const from = pathArgument(target, "target");
    const to = pathArgument(path, "path");
    if (type !== undefined && type !== null && !SYMLINK_TYPES.includes(type)) {
      throw invalidArgValue(
        "type",
        type,
        "must be one of: 'dir', 'file', 'junction', null, undefined",
      );
    }
    const args = { target: from, path: to };
    if (type !== undefined && type !== null) args.type = type;
    __pi_node_call("fs.symlink", args);
  }

  function readlinkEncoding(options) {
    if (options === undefined || options === null) return "utf8";
    if (typeof options === "string") return options;
    if (typeof options !== "object" || Array.isArray(options)) {
      throw invalidArgType(
        'The "options" argument must be one of type string or object. Received ' +
          describe(options),
      );
    }
    const encoding =
      options.encoding === undefined || options.encoding === null ? "utf8" : options.encoding;
    if (encoding !== "buffer" && !BufferCtor.isEncoding(encoding)) {
      throw invalidArgValue("encoding", encoding, "is invalid encoding");
    }
    return encoding;
  }

  function readlinkSync(path, options) {
    const target = pathArgument(path, "path");
    const encoding = readlinkEncoding(options);
    const link = __pi_node_call("fs.readlink", { path: target });
    // `{ encoding: "buffer" }` hands back a `Buffer`, and the string the op
    // returned holds the same bytes. The host has no reason to know which of
    // the two the caller wanted, so the conversion happens here, where
    // `Buffer` is in scope.
    return encoding === "buffer" ? BufferCtor.from(link) : link;
  }

  // `readlink` is registered directly rather than through `callbackify`
  // because it forwards a value *and* takes an options argument, and
  // `callbackify` would hand the options to the callback position. The
  // arity is node's (`3`), and `.length` is readable by any extension.
  function readlink(path, options, callback) {
    if (typeof options === "function") {
      callback = options;
      options = undefined;
    }
    // `readlink(path[, options], callback)` declares three parameters, so
    // `readlink(path, "x")` leaves the slot it reports on empty and node
    // says `Received undefined` rather than describing the options.
    if (typeof callback !== "function") {
      throw __pi_arg_type("cb", "of type function", arguments.length >= 3 ? callback : undefined);
    }
    const value = readlinkSync(path, options);
    __pi_schedule(function () {
      callback(null, value);
    });
  }

  // `symlink` is spelled out rather than run through `callbackify` for one
  // reason that is not style: the `promises` object above is built before
  // this block, and `callbackify` produces a `const`, so the module would
  // evaluate it in its temporal dead zone. A hoisted declaration has the
  // same arity (`4` — one more than the value it forwards, because of the
  // `type` argument) and no ordering constraint.
  function symlink(target, path, type, callback) {
    if (typeof callback !== "function") {
      throw __pi_arg_type("cb", "of type function", arguments.length >= 4 ? callback : undefined);
    }
    symlinkSync(target, path, type);
    __pi_schedule(function () {
      callback(null, undefined);
    });
  }

  /**
   * `fs.open` is the one entry point in this family that does **not** read
   * its declared callback parameter. Node's own body is
   *
   *     if (arguments.length < 3) { callback = flags; flags = 'r'; … }
   *
   * — it *reassigns* the callback slot from `flags` when the caller
   * supplied fewer than three arguments. So `fs.open(path, "r")` says
   * `The "cb" argument must be of type function. Received type string
   * ('r')` while `fs.open(path, "r", 0o600)` and `fs.open(path)` both say
   * `Received undefined`. Measured across all four call shapes on
   * v24.16.0; see the `callbackRequired` corpus in
   * `tests/fixtures/fs_paths2_probe.mjs`.
   *
   * `callbackify` cannot express that, and the arity table cannot either,
   * so this is the one function in the family that is written out.
   */
  function open(path, flags, mode, callback) {
    // `arguments.length`, not a rest parameter, because the three-way
    // branch is the behaviour being reproduced and the count is what
    // selects it.
    const count = arguments.length;
    let slot;
    let openFlags;
    let openMode;
    if (count < 3) {
      slot = flags;
      openFlags = "r";
      openMode = undefined;
    } else if (typeof mode === "function") {
      slot = mode;
      openFlags = flags;
      openMode = undefined;
    } else {
      slot = callback;
      openFlags = flags;
      openMode = mode;
    }
    if (typeof slot !== "function") {
      throw __pi_arg_type("cb", "of type function", slot);
    }
    const descriptor = openSync(path, openFlags, openMode);
    __pi_schedule(function () {
      slot(null, descriptor);
    });
    return undefined;
  }

  Object.defineProperty(open, "length", { value: 4, configurable: true });

  function makeStats(raw) {
    const stats = Object.create(Stats.prototype);
    for (const name of STAT_FIELDS) {
      stats[name] = raw[name];
    }
    return stats;
  }

  // `pathArgument`, not `String(path)`. The `String` spelling was two
  // bugs wearing one expression: a descriptor number became the path
  // `"3"` and came back as a plausible `ENOENT` instead of node's
  // `ERR_INVALID_ARG_TYPE`, and a `Buffer` path became its UTF-8 text,
  // which is only the right answer for an ASCII path. Node routes all of
  // these through one `getValidatedPath`, and every form below —
  // `statSync`, `lstatSync`, their callback forms and their promise forms
  // — is a `callbackify` / `promisify` of these two, so validating here
  // validates the whole family.
  function statSync(path) {
    return makeStats(__pi_node_call("fs.stat", { path: pathArgument(path, "path") }));
  }

  function lstatSync(path) {
    return makeStats(__pi_node_call("fs.lstat", { path: pathArgument(path, "path") }));
  }

  // -- descriptors ---------------------------------------------------------
  //
  // A descriptor is a number this host issued; the handle behind it lives
  // in Rust (`src/fs_descriptors.rs`). What is left here is node's calling
  // convention and nothing else, and the two places it differs from the
  // rest of this fragment are worth naming:
  //
  //   * `openSync`'s third argument is a *file mode*, not an options
  //     object, and its default is 0o666 before the umask. Passing it
  //     through unchanged is what makes `openSync(p, "w", 0o600)` produce
  //     a 0o600 file.
  //   * `open`'s callback receives the descriptor as its second argument,
  //     which `callbackify` already does — but only because the value it
  //     forwards is the number the host returned.

  function openSync(path, flags, mode) {
    // `pathArgument`, not `String(path)`, for the reason `statSync` above
    // spells out: `openSync(3, "r")` is a descriptor number that would
    // become the path `"3"` and come back as a plausible `ENOENT`, where
    // node answers `ERR_INVALID_ARG_TYPE` and names the argument.
    const args = { path: pathArgument(path, "path") };
    // `flags` keeps its type: node accepts a *number* here as the `O_*`
    // bitmask, and stringifying it would turn `O_WRONLY` (1) into the
    // invalid string `"1"`. A string stays a string and everything else
    // is left for the host to refuse, which is what node does with a
    // boolean or an object.
    if (flags !== undefined) args.flags = typeof flags === "number" ? flags : flags;
    if (mode !== undefined) args.mode = mode;
    return __pi_node_call("fs.open", args);
  }

  function closeSync(fd) {
    return __pi_node_call("fs.close", { fd: fd });
  }

  function fstatSync(fd) {
    return makeStats(__pi_node_call("fs.fstat", { fd: fd }));
  }

  function fsyncSync(fd) {
    return __pi_node_call("fs.fsync", { fd: fd });
  }

  function fdatasyncSync(fd) {
    return __pi_node_call("fs.fdatasync", { fd: fd });
  }

  // `length` is declared with a default so `.length` is 1, which is what
  // node reports for `fs.ftruncateSync` even though it reads two
  // arguments. A plain `(fd, length)` would report 2 and fail the gate on
  // a number no caller reads.
  function ftruncateSync(fd, length = 0) {
    return __pi_node_call("fs.ftruncate", { fd: fd, length: length });
  }

  // -- link, truncate, fchmod ----------------------------------------------
  //
  // Three small entry points, and the reason they are grouped here rather
  // than beside `chmodSync` / `utimesSync` is that each one is the
  // *descriptor* or *link* spelling of something already above: `link`
  // beside `symlink`, `fchmod` beside `chmod`, `truncate` beside
  // `ftruncateSync`. Putting each next to its twin is what makes the
  // difference between them readable.

  /** `fs.linkSync(existingPath, newPath)` — a **hard** link.
   *
   *  Not a symlink: the two share a name and nothing else, and node
   *  spells them `link` / `symlink` rather than `hardlink` / `readlink`.
   *  Both argument names are node's, and they are not
   *  interchangeable: the error node prints for a missing source names
   *  `existingPath`, and a host that reported it as `path` would send a
   *  caller looking at the wrong one of the two. */
  function linkSync(existingPath, newPath) {
    __pi_node_call("fs.link", {
      existingPath: pathArgument(existingPath, "existingPath"),
      newPath: pathArgument(newPath, "newPath"),
    });
  }

  /** `fs.truncateSync(path[, len])` — set a file's length **by path**.
   *
   *  The `len` grammar is node's and is checked here rather than in the
   *  host, for the reason every other argument grammar in this fragment is:
   *  the op channel is JSON, so a refusal raised on the Rust side could
   *  not carry `ERR_INVALID_ARG_TYPE` or `ERR_OUT_OF_RANGE` — the two
   *  error *classes* node distinguishes here, and the difference between
   *  "you passed the wrong type" and "you passed a value I cannot use".
   *
   *  Three shapes, all measured on v24.16.0:
   *
   *    - `undefined` → 0. A default, not a check: node's declared default.
   *    - `null`      → `ERR_INVALID_ARG_TYPE`. **Not** the same as
   *      `undefined`, which is the one place this family is
   *      three-valued, and a `len == null` fold would quietly accept it.
   *    - a number    → must be an integer (`NaN` and `2.5` are
   *      `ERR_OUT_OF_RANGE`), and a **negative** one truncates to 0
   *      rather than being refused. `set_len` takes a `u64`, and
   *      rejecting `-1` here would be a rule node does not have. */
  function truncateSync(path, len) {
    __pi_node_call("fs.truncate", {
      path: pathArgument(path, "path"),
      length: truncateLength(len),
    });
  }

  function truncateLength(len) {
    if (len === undefined) return 0;
    if (typeof len !== "number") {
      throw __pi_arg_type("len", "of type number", len);
    }
    if (!Number.isInteger(len)) {
      throw __pi_arg_range("len", "an integer", String(len));
    }
    return len < 0 ? 0 : len;
  }

  /** `fs.fchmodSync(fd, mode)` — `chmod` through an open descriptor.
   *
   *  The op is the same `fs.fchmod` `FileHandle.chmod` already uses, so
   *  this is an entry point and not a second implementation. What is new
   *  here is the *mode* grammar, which differs from the path form's in one
   *  measured way: a string is accepted and read as an **octal** literal
   *  (`fchmodSync(fd, "700")` is mode 0700, not the number 700), and a
   *  boolean is `ERR_INVALID_ARG_TYPE` rather than being coerced to 1.
   *
   *  The upper bound is deliberately absent. Node's own message claims
   *  `>= 0 && <= 4294967295`, and on v24.16.0 a mode above `INT32_MAX`
   *  **aborts the process** — `node_file.cc:2905` asserts
   *  `args[1]->IsInt32()`. So there is no upper bound to be compatible
   *  with; the kernel masks whatever it is given, which is what
   *  `fchmodSync(fd, 0o100000)` records (the file ends up mode 0). */
  function fchmodSync(fd, mode) {
    __pi_node_call("fs.fchmod", { fd: fd, mode: fchmodMode(mode) });
  }

  // The `mode` grammar, in full, as measured on v24.16.0. It is three
  // error *classes* for one argument, which is why it cannot be folded
  // into `normalizeMode` (the by-path `chmod`'s rule, which is looser):
  //
  //   number   must be a non-negative integer. `NaN` and `0.5` are
  //            `ERR_OUT_OF_RANGE` with the reason "an integer";
  //            `-1` is `ERR_OUT_OF_RANGE` with a *different* reason,
  //            ">= 0 && <= 4294967295". Two reason strings for one
  //            argument is node's own shape and the probe records both.
  //   string   must be exactly `[0-7]+` — no `0o` prefix, no sign, no
  //            surrounding space, not empty. Anything else is
  //            `ERR_INVALID_ARG_VALUE`, a third class again, and the one
  //            a `parseInt(mode, 8)` fold would silently turn into `NaN`.
  //   else     `ERR_INVALID_ARG_TYPE`, and `null` is described as
  //            **undefined** — node coalesces the two before describing.
  //
  // ⚠ The upper bound is deliberately not enforced, and cannot be: node
  // v24.16.0 **aborts the process** on a mode above `INT32_MAX`
  // (`node_file.cc:2905` asserts `args[1]->IsInt32()`), while its own
  // error message claims a `4294967295` ceiling. There is no node
  // behaviour at that end to be compatible with, so the kernel's own
  // masking stands — `fchmodSync(fd, 0o100000)` leaves the file mode 0,
  // which is what the probe records.
  function fchmodMode(mode) {
    if (typeof mode === "string") {
      if (!/^[0-7]+$/.test(mode)) {
        throw invalidArgValue(
          "mode",
          mode,
          "must be a 32-bit unsigned integer or an octal string",
        );
      }
      return parseInt(mode, 8);
    }
    if (typeof mode !== "number") {
      throw __pi_arg_type("mode", "of type number", mode === null ? undefined : mode);
    }
    if (!Number.isInteger(mode)) {
      throw __pi_arg_range("mode", "an integer", String(mode));
    }
    if (mode < 0) {
      throw __pi_arg_range("mode", ">= 0 && <= 4294967295", String(mode));
    }
    return mode;
  }

  // -- reading and writing through a descriptor ----------------------------
  //
  // Four functions, two shapes, and the shape is the whole design here.
  // `fs.read` / `fs.write` are the *only* ops in `node:fs` that write into
  // a buffer the caller owns rather than returning a fresh one, so they are
  // the only ones that need the host's payload channel to run backwards.
  // The host decides that from the op name (`fills_payload` in
  // `src/fs_descriptors.rs`), which is why these four pass the buffer as
  // the third argument to `__pi_node_call` and every other function in
  // this file does not.
  //
  // What is left here is node's *argument grammar*, and it is not the shape
  // you would guess from the parameter names:
  //
  //   * `writeSync` is overloaded on the **type** of its second argument.
  //     A string makes the third argument a *position* and the fourth an
  //     *encoding*; a buffer makes them an *offset* and a *length*. Same
  //     five declared parameters, two unrelated meanings.
  //   * A **fractional `length` truncates** (`readSync(fd, b, 0, 2.5, 0)`
  //     reads 2 bytes) while a fractional `offset` or `position` throws.
  //   * An **unknown encoding falls back to utf8** rather than throwing:
  //     `writeSync(fd, "ab", null, "bogus-enc")` writes `6162`. That is
  //     why the encode below is a try/catch and not a direct
  //     `Buffer.from(str, enc)` — the latter throws `ERR_UNKNOWN_ENCODING`
  //     and would turn a working call into a failure.
  //   * `readSync` has a **three-argument form** whose third argument is an
  //     options *object*, not an offset.

  /** Node's `Received ...` renderer, for the three error shapes below. */
  function __pi_describe(value) {
    if (value === null) return "null";
    if (value === undefined) return "undefined";
    if (typeof value === "object") {
      const name = value.constructor && value.constructor.name;
      return "an instance of " + (name || "Object");
    }
    // Strings are quoted; everything else is bare. Node renders this with
    // `util.inspect`, so a string arrives as `type string ('r')` and a
    // number as `type number (3)`. An extension that matches on the
    // message — the documented way to tell a bad flags string from a bad
    // options object — is matching on the quotes.
    if (typeof value === "string") return "type string ('" + value + "')";
    return "type " + typeof value + " (" + String(value) + ")";
  }

  function __pi_arg_type(name, expected, value) {
    const err = new TypeError(
      'The "' + name + '" argument must be ' + expected + ". Received " + __pi_describe(value),
    );
    err.code = "ERR_INVALID_ARG_TYPE";
    return err;
  }

  function __pi_arg_range(name, reason, value) {
    const err = new RangeError(
      'The value of "' + name + '" is out of range. It must be ' + reason + ". Received " + String(value),
    );
    err.code = "ERR_OUT_OF_RANGE";
    return err;
  }

  /** The three shapes node's `readSync` / `writeSync` accept as a buffer. */
  function __pi_is_view(value) {
    return (
      value instanceof Uint8Array ||
      (typeof ArrayBuffer !== "undefined" && ArrayBuffer.isView(value))
    );
  }

  /**
   * The three-argument `readSync` / `read` form, where the third argument
   * is an options object rather than an offset.
   *
   * Node accepts it and rejects a number in the same position with a
   * message that names "options", which is the only way to tell the two
   * forms apart from the argument count alone.
   */
  function __pi_read_window(args, buffer) {
    const third = args[2];
    // `args` is `arguments`, not the declared-parameter array. That is the
    // whole point of this function: `readSync` declares five parameters,
    // so a five-element array cannot tell the three-argument options form
    // from the five-argument positional one, and the two mean different
    // things for the third slot.
    if (args.length <= 3 || (third !== null && typeof third === "object")) {
      if (third !== undefined && third !== null && typeof third !== "object") {
        throw __pi_arg_type("options", "of type object", third);
      }
      const options = third || {};
      return {
        offset: options.offset === undefined ? 0 : options.offset,
        length: options.length === undefined ? buffer.byteLength : options.length,
        position: options.position === undefined ? null : options.position,
      };
    }
    return {
      offset: third,
      length: args[3],
      position: args.length > 4 ? args[4] : null,
    };
  }

  /**
   * The `(offset, length)` a read or a write actually uses.
   *
   * Both halves of this file need it and they do **not** agree, which is
   * why `mode` is a parameter rather than a shared constant. Every row was
   * measured on v24.16.0 against a 4-byte buffer (write) and an 8-byte one
   * (read):
   *
   * | call                             | bytes |
   * | -------------------------------- | ----- |
   * | `writeSync(fd, b)`               | 4     |
   * | `writeSync(fd, b, 1)`            | 3     |
   * | `writeSync(fd, b, 0, 2)`         | 2     |
   * | `writeSync(fd, b, null, 1)`      | 4     |
   * | `writeSync(fd, b, 0, null)`      | 4     |
   * | `writeSync(fd, b, 0, undefined)` | 4     |
   * | `writeSync(fd, b, undefined, 1)` | 1     |
   * | `readSync(fd, b, null, 2)`       | 8     |
   * | `readSync(fd, b, 0, null)`       | 0     |
   * | `readSync(fd, b, 0, undefined)`  | 0     |
   * | `readSync(fd, b, undefined, 2)`  | 2     |
   *
   * Two rules fall out, and both are counter-intuitive enough to be worth
   * stating rather than encoding:
   *
   * 1. **`null` for `offset` means "the whole buffer"** and *discards* an
   *    explicitly passed `length` — for both halves.
   * 2. **A `null` or `undefined` `length` means different things**: the
   *    write half takes the rest of the buffer, the read half takes
   *    **zero**. `readSync(fd, b, 0, null)` reading nothing is not a typo
   *    in node, and reproducing it is the only way an extension that
   *    passes `null` for a length it does not know sees what it sees there.
   */
  function __pi_window(raw, byteLength, mode) {
    const offsetGiven = raw.offset;
    const lengthGiven = raw.length;
    const offset = offsetGiven === null || offsetGiven === undefined ? 0 : offsetGiven;
    let length;
    if (offsetGiven === null) {
      length = byteLength;
    } else if (lengthGiven === null || lengthGiven === undefined) {
      length = mode === "read" ? 0 : byteLength - offset;
    } else {
      length = lengthGiven;
    }
    return { offset: offset, length: length };
  }

  /** Node's per-argument range rules, once the window above is settled. */
  function __pi_check_window(window, bufferLength, position) {
    const offset = window.offset === null || window.offset === undefined ? 0 : window.offset;
    if (typeof offset !== "number" || !Number.isInteger(offset)) {
      throw __pi_arg_range("offset", "an integer", offset);
    }
    if (offset < 0 || offset > Number.MAX_SAFE_INTEGER) {
      throw __pi_arg_range("offset", ">= 0 && <= " + Number.MAX_SAFE_INTEGER, offset);
    }
    const rawLength = window.length;
    const length =
      rawLength === null || rawLength === undefined ? bufferLength : Math.trunc(rawLength);
    if (typeof length !== "number" || Number.isNaN(length) || length < 0) {
      throw __pi_arg_range("length", ">= 0", rawLength);
    }
    if (
      position !== null &&
      position !== undefined &&
      position !== -1 &&
      (typeof position !== "number" || !Number.isInteger(position) || position < 0)
    ) {
      throw __pi_arg_range("position", "an integer", position);
    }
    return {
      offset: offset,
      // `null`, absent and `-1` all mean "the file's own cursor", and the
      // host reads an absent key as exactly that.
      position:
        position === null || position === undefined || position === -1 ? undefined : position,
      length: length,
    };
  }

  function readSync(fd, buffer, offset, length, position) {
    // The five declared parameters exist so that `.length` is 5, which is
    // what node reports. The body reads `arguments` instead, because the
    // three-argument options form is a different call with the same
    // arity from the inside -- see __pi_read_window.
    if (!__pi_is_view(buffer)) {
      throw __pi_arg_type("buffer", "an instance of Buffer, TypedArray, or DataView", buffer);
    }
    const raw = __pi_read_window(arguments, buffer);
    const window = __pi_check_window(
      __pi_window(raw, buffer.byteLength, "read"),
      buffer.byteLength,
      raw.position,
    );
    return __pi_node_call(
      "fs.readSync",
      { fd: fd, offset: window.offset, length: window.length, position: window.position },
      buffer,
    );
  }

  function writeSync(fd, data, offset, length, position) {
    // The overload: a string's third argument is a position and its fourth
    // is an encoding, and everything after that is ignored.
    if (typeof data === "string") {
      // Read the *actual* third and fourth arguments rather than the ones
      // this function declares. For a string those slots are a position
      // and an encoding, while the declared names at the same indices are
      // `offset` and `length` — so `writeSync(fd, "ab", null, "utf8", 5)`
      // puts `"utf8"` in the declared `length` and `5` in the declared
      // `position`, and reading the names would seek to 5 and encode
      // nothing.
      const raw = arguments[2];
      const at = raw === undefined || raw === null ? null : raw;
      const encoding = arguments.length > 3 ? arguments[3] : undefined;
      let bytes;
      try {
        bytes = BufferCtor.from(data, encoding);
      } catch (_e) {
        // Node falls back to utf8 for an encoding it does not know rather
        // than refusing the write, so the fallback has to be here too.
        bytes = BufferCtor.from(data, "utf8");
      }
      if (at !== null && (typeof at !== "number" || !Number.isInteger(at))) {
        throw __pi_arg_range("position", "an integer", at);
      }
      // `offset` / `length` are still sent even though a string's third
      // argument meant a *position*: the host reads the window from these
      // two, and omitting them would leave it with a length of zero.
      return __pi_node_call(
        "fs.writeSync",
        {
          fd: fd,
          offset: 0,
          length: bytes.byteLength,
          position: at === null ? undefined : at,
        },
        bytes,
      );
    }
    if (!__pi_is_view(data)) {
      throw __pi_arg_type(
        "buffer",
        "a string or an instance of Buffer, TypedArray, or DataView",
        data,
      );
    }
    // Two arguments means "the whole buffer"; three means "from `offset`
    // to the end". Both are node's, and both are common.
    const raw =
      arguments.length <= 2
        ? { offset: 0, length: undefined, position: null }
        : arguments.length === 3
          ? { offset: offset, length: undefined, position: null }
          : { offset: offset, length: length, position: position };
    const checked = __pi_check_window(
      __pi_window(raw, data.byteLength, "write"),
      data.byteLength,
      raw.position,
    );
    return __pi_node_call(
      "fs.writeSync",
      { fd: fd, offset: checked.offset, length: checked.length, position: checked.position },
      data,
    );
  }

  /**
   * Split a callback-style call into "everything before the callback" and
   * the callback itself.
   *
   * Scanning from the end rather than reading a fixed parameter is not a
   * shortcut — it is the only correct reading. Node's `fs.write` takes
   * its callback in **four** different positions depending on how many of
   * `offset` / `length` / `position` the caller supplied, and
   * `fs.write(fd, "ZZ", cb)` — the three-argument form `node-pty` uses —
   * puts it third. Reading the sixth parameter there finds `undefined` and
   * turns a working call into a spurious "callback must be a function".
   * `callbackify` above solves the same problem the same way, and reusing
   * its shape is what keeps the two from disagreeing.
   */
  function __pi_split_callback(args) {
    const last = args[args.length - 1];
    if (typeof last !== "function") return null;
    return { rest: args.slice(0, -1), callback: last };
  }

  /**
   * `fs.read`'s callback is `(err, bytesRead, buffer)` — **three**
   * arguments, and the third is the caller's own buffer rather than
   * anything the host produced. `callbackify` cannot express that (it
   * forwards exactly one value), so this is the wrapper, and the reason it
   * exists rather than a `callbackify` with a wider arity.
   */
  function read() {
    const args = Array.prototype.slice.call(arguments);
    const split = __pi_split_callback(args);
    if (split === null) {
      throw __pi_arg_type("cb", "of type function", args.length >= 6 ? args[5] : undefined);
    }
    const buffer = args[1];
    __pi_schedule(function () {
      try {
        split.callback(null, readSync.apply(null, split.rest), buffer);
      } catch (err) {
        split.callback(err);
      }
    });
    return undefined;
  }

  /**
   * `fs.write`'s callback is `(err, bytesWritten, data)` — **three**
   * arguments, the same shape `fs.read` has, and the third is the data
   * that was written rather than anything the host produced.
   *
   * The failure path is the part worth writing down: node calls back with
   * `(err, 0, data)` and **still passes the data**, so a caller that
   * counts arguments to decide whether the write happened gets a coherent
   * answer. Passing only `(err)` would leave `bytesWritten` `undefined`
   * where node says `0`, which is the difference between "wrote nothing"
   * and "do not know".
   */
  function write() {
    const args = Array.prototype.slice.call(arguments);
    const split = __pi_split_callback(args);
    if (split === null) {
      // "cb", not "callback": every entry point in this family names the
      // argument `cb` on node, and `write` was the one that said otherwise.
      throw __pi_arg_type("cb", "of type function", args.length >= 6 ? args[5] : undefined);
    }
    const data = args[1];
    __pi_schedule(function () {
      try {
        split.callback(null, writeSync.apply(null, split.rest), data);
      } catch (err) {
        split.callback(err, 0, data);
      }
    });
    return undefined;
  }

  // `read` / `write` are declared with an explicit arity because their
  // bodies are variadic in every way that matters: node reports 6 for both
  // (`fs.writeSync` reports 5), and a `(...args)` rest parameter would
  // report 0. `callbackify`'s own `.length` is not enough for `read`,
  // whose callback takes three arguments rather than one value.
  Object.defineProperty(read, "length", { value: 6, configurable: true });
  Object.defineProperty(write, "length", { value: 6, configurable: true });

  // -- FileHandle and Dir ---------------------------------------------------
  //
  // Two classes, one op each, and the split between them is the same one
  // the rest of this file draws: **the resource is Rust, the identity and
  // the argument grammar are here.** A `FileHandle` is a number plus a
  // path plus a closed flag; the number means a `std::fs::File` in
  // `src/fs_descriptors.rs` and the flag means a promise that must stop
  // resolving. A `Dir` is a number, a path and a closed flag; the number
  // means a `std::fs::ReadDir` in `src/fs_dir.rs`.
  //
  // What is left here is not a reimplementation of either. It is:
  //
  //   * the **class identity**, which is observable — `fh.constructor.name`
  //     is `"FileHandle"`, `d instanceof fs.Dir` is `true`, and
  //     `fh instanceof EventEmitter` is `true` on node. None of those can
  //     be produced by a Rust value here: registering a Rust class needs
  //     the `unsafe impl JsLifetime` that `JsClass` requires, and this
  //     crate is `#![forbid(unsafe_code)]`. That is the same wall
  //     `node:events` and the two stream classes above already documented,
  //     and it is a limit rather than a queue.
  //   * the **own-property shape**, which is also observable and which
  //     constrains the implementation. Node's `FileHandle` has exactly four
  //     own properties — the three `EventEmitter` internals and a bound
  //     `close` — so the descriptor number cannot be stored as `this.fd`;
  //     it lives in a `WeakMap`. Node's `Dir` has **no** own properties at
  //     all, `Object.getOwnPropertyNames(dir)` included, so its state does
  //     too.
  //   * the **closed-handle refusal**, whose message is not an errno
  //     string at all: `fh.stat()` after `close()` reports `EBADF` /
  //     `fstat` / `file closed`, and `d.read()` after `close()` reports
  //     `ERR_DIR_CLOSED` / `Directory handle was closed`. Both are node's
  //     JavaScript layer answering before the syscall, which is why the
  //     host's `EBADF` (which says `bad file descriptor`, because that is
  //     what a *forged* number deserves) is not what an extension sees here.
  //
  // The three `FileHandle` members this host does not implement —
  // `getAsyncId`, `readableWebStream` and `sync` — are **absent** rather
  // than stubbed. `getAsyncId` needs `AsyncResource` wiring this family
  // does not have, `readableWebStream` needs web streams, and `sync` needs
  // node's thread-pool handle. Publishing a name that throws would make
  // `typeof fh.sync === "function"` true where node's is too and the call
  // behave differently, which is the worst of both; leaving them out makes
  // the absence visible in the one place it is visible, and the gap is a
  // row in `docs/NODE_BUILTINS.md`.

  /** Node's "the handle is closed" refusal, for a `FileHandle`.
   *
   *  The message is `file closed` and not the `bad file descriptor` the
   *  host raises for a number it never issued: node distinguishes a handle
   *  it *closed* from a descriptor that was never valid, and the
   *  distinction is made in JavaScript on its side of the bridge, so it has
   *  to be made here too. `syscall` is the name of the operation that was
   *  refused, which is what node puts in `err.syscall` — and for a
   *  `FileHandle` method that is the *method* name, not the op name, so
   *  every call site below passes its own. */
  function fileClosed(syscall) {
    const err = new Error("file closed");
    err.code = "EBADF";
    err.syscall = syscall;
    return err;
  }

  /** Node's `Dir` closed refusal. `syscall` is `undefined` on node here,
   *  which is why this builder does not set it: the recorded shape of the
   *  failure is `{name: "Error", code: "ERR_DIR_CLOSED", syscall: null,
   *  message: "Directory handle was closed"}` and inventing a syscall name
   *  would be the one field a caller could act on. */
  function dirClosed() {
    const err = new Error("Directory handle was closed");
    err.code = "ERR_DIR_CLOSED";
    return err;
  }

  /** The `encoding` of a `FileHandle` method's options, or `null` for bytes.
   *
   *  The same three-way answer as `optionEncoding` above — `undefined`,
   *  `null` and `"utf8"` are all "no encoding" — with node's validation
   *  added, because these methods are the ones an extension passes a live
   *  `Buffer` to and a silent fallback would write the wrong bytes. */
  function handleEncoding(options) {
    if (options === undefined || options === null) return null;
    if (typeof options === "string") {
      // The same refusal `readlinkSync` raises, for the same reason: an
      // encoding this host cannot decode is a caller mistake, and falling
      // back to utf8 would return text the caller did not ask for.
      if (!BufferCtor.isEncoding(options)) {
        throw invalidArgValue("encoding", options, "is invalid encoding");
      }
      return options;
    }
    if (typeof options === "object" && options.encoding !== undefined && options.encoding !== null) {
      return handleEncoding(options.encoding);
    }
    return null;
  }

  /** `FileHandle` state, off the instance.
   *
   *  A `WeakMap` rather than a symbol-keyed property because node's own
   *  property *names* are observable through `Object.getOwnPropertySymbols`
   *  and a symbol would show up there as one more entry. The map is
   *  module-scoped, so a handle is collectable the moment nothing holds it. */
  const handleState = new WeakMap();

  /** `Dir` state, off the instance, for the same reason — node's `Dir` has
   *  no own properties or symbols at all. */
  const dirState = new WeakMap();

  /** The one place a handle is declared open, so "is this closed" is one
   *  question with one answer rather than a property per method. */
  function requireOpen(state, syscall) {
    if (state.closed) throw fileClosed(syscall);
    return state;
  }

  function requireOpenDir(state) {
    if (state.closed) throw dirClosed();
    return state;
  }

  /** Normalise a `FileHandle.chmod` mode.
   *
   *  Node accepts a number and refuses a string, and it refuses a string
   *  that *parses*: `chmod("0o600")` is a `TypeError`, not a chmod. The
   *  refusal is a `TypeError` here for the same reason `pathArgument`'s is
   *  — the bridge is JSON, so a string that reached the host would arrive
   *  as a number after the op layer coerced it, and the coercion is where
   *  the check has to be. */
  function handleMode(value) {
    if (typeof value !== "number" || !Number.isInteger(value) || value < 0) {
      throw __pi_arg_type("mode", "an integer", value);
    }
    return value;
  }

  /** `utimes`' two timestamps, in the seconds-since-epoch form the host
   *  op takes. A `Date` is node's other spelling and `Number(x)` is the
   *  third (`utimes(1, 2)` works and means one and two seconds past the
   *  epoch), so the conversion is one `instanceof` and one `Number`. */
  function handleTime(value, name) {
    if (value instanceof Date) {
      const ms = value.getTime();
      if (Number.isNaN(ms)) throw __pi_arg_type(name, "a number or a Date", value);
      return ms / 1000;
    }
    if (typeof value === "number" && Number.isFinite(value)) return value;
    throw __pi_arg_type(name, "a number or a Date", value);
  }

  /**
   * `fs.FileHandle` — what `fs/promises.open` resolves to.
   *
   * `extends Emitter` because node's does, and that is observable through
   * `instanceof`; the corpus consumer `pi-web-access` never attaches a
   * listener, but an extension that does is asking whether the class is
   * what it thinks it is.
   *
   * Every method is `async` even where node's is not, because every one of
   * them crosses the op channel and a synchronous throw from a
   * promise-returning method is a rejection node would not have produced.
   * The one exception is the `fd` getter, which node's is a getter and
   * which answers from the `WeakMap` without touching the host — `-1` after
   * a close, which is node's own value and not an invented one.
   */
  class FileHandle extends Emitter {
    constructor(fd, path) {
      super();
      handleState.set(this, { fd: fd, path: path, closed: false });
      // Node's `close` is an **own** property rather than a prototype
      // method: it is a bound `FileHandleRef` closure, and the recording
      // puts it in `Object.getOwnPropertyNames(handle)` beside the three
      // `EventEmitter` internals. A prototype method would be missing from
      // that list, and the list is in the differential.
      const self = this;
      this.close = function () {
        return closeHandle(self);
      };
    }

    get fd() {
      const state = handleState.get(this);
      // `-1` is what node reports for a closed handle, and it is a
      // *number* rather than a throw: `handle.fd` is documented to be
      // usable as a check, and an extension that wrote
      // `if (h.fd !== -1)` would break on a throw.
      return state.closed ? -1 : state.fd;
    }

    async stat(options) {
      const state = requireOpen(handleState.get(this), "fstat");
      void options;
      return makeStats(__pi_node_call("fs.fstat", { fd: state.fd }));
    }

    async read(buffer, offset, length, position) {
      const state = requireOpen(handleState.get(this), "read");
      if (!__pi_is_view(buffer)) {
        throw __pi_arg_type("buffer", "an instance of Buffer, TypedArray, or DataView", buffer);
      }
      // `arguments`, not the declared parameters, and with a hole spliced
      // in front. Both halves matter: node's `read` has four overloads and
      // the third slot means an offset in one of them and an options object
      // in another, which four declared names cannot distinguish -- and
      // `__pi_read_window` above indexes from `fs.readSync(fd, buffer, ...)`,
      // where the buffer is the *second* argument. `FileHandle.read`'s
      // buffer is the first, so passing `arguments` unshifts every index by
      // one: `(buffer, 0, 6, 0)` would be read as offset 6, length 0, and
      // read zero bytes out of a six-byte file. The `undefined` in front
      // restores the offset `fs.readSync` has, and the helper never looks at
      // that slot.
      const raw = __pi_read_window([undefined, ...arguments], buffer);
      const window = __pi_check_window(
        __pi_window(raw, buffer.byteLength, "read"),
        buffer.byteLength,
        raw.position,
      );
      const bytesRead = __pi_node_call(
        "fs.read",
        {
          fd: state.fd,
          offset: window.offset,
          length: window.length,
          position: window.position,
        },
        buffer,
      );
      return { bytesRead: bytesRead, buffer: buffer };
    }

    async readv(buffers, position) {
      const state = requireOpen(handleState.get(this), "readv");
      const views = handleViews(buffers, "buffers");
      // Scatter/gather in the order given, stopping at the first short
      // read: node's `readv` fills as much as it can and reports the total,
      // and a `read` that returns zero ends the batch because nothing
      // after it could have come from a stream that is finished.
      let bytesRead = 0;
      for (const view of views) {
        if (view.length === 0) continue;
        const got = __pi_node_call(
          "fs.read",
          { fd: state.fd, offset: 0, length: view.length, position: handlePosition(position) },
          view,
        );
        bytesRead += got;
        if (got < view.length) break;
      }
      return { bytesRead: bytesRead, buffers: views };
    }

    async write(buffer, offset, length, position) {
      requireOpen(handleState.get(this), "write");
      const view = handleView(buffer);
      const at = handlePosition(position);
      const from = offset === undefined || offset === null ? 0 : offset;
      const upto = length === undefined || length === null ? view.length - from : from + length;
      if (typeof from !== "number" || !Number.isInteger(from) || from < 0) {
        throw __pi_arg_range("offset", "an integer", from);
      }
      return { bytesWritten: await writeAt(this, view, from, upto, at), buffer: buffer };
    }

    async writev(buffers, position) {
      requireOpen(handleState.get(this), "writev");
      const views = handleViews(buffers, "buffers");
      const at = handlePosition(position);
      let bytesWritten = 0;
      for (const view of views) {
        if (view.length === 0) continue;
        bytesWritten += await writeAt(this, view, 0, view.length, at);
      }
      return { bytesWritten: bytesWritten };
    }

    /**
     * `FileHandle.readFile` — from the **cursor**, not from the path.
     *
     * This is the one place a re-implementation is easiest to get
     * invisibly wrong. Reading the file by path would return the same bytes
     * for a handle that has not moved, and different bytes for one that
     * has — and the difference only shows up on the second call, which is
     * exactly what the differential records: after `readFile("utf-8")` has
     * consumed an 11-byte file, a second `readFile()` resolves to an empty
     * buffer, not to the file again.
     *
     * Chunked rather than one `stat` plus one sized read, because a
     * `FileHandle` can be a pipe on node and a `stat` on a pipe reports
     * size 0; reading until a short read is the only rule that is right
     * for both.
     */
    async readFile(options) {
      const state = requireOpen(handleState.get(this), "read");
      const encoding = handleEncoding(options);
      const chunks = [];
      let total = 0;
      const scratch = BufferCtor.alloc(64 * 1024);
      for (;;) {
        const got = __pi_node_call("fs.read", {
          fd: state.fd,
          offset: 0,
          length: scratch.length,
        }, scratch);
        if (got === 0) break;
        // A copy, not a view: `scratch` is reused on the next turn of this
        // loop, so a view of it would be overwritten by the bytes after it.
        const chunk = BufferCtor.alloc(got);
        scratch.copy(chunk, 0, 0, got);
        chunks.push(chunk);
        total += got;
      }
      if (chunks.length === 1) return encoding === null ? chunks[0] : chunks[0].toString(encoding);
      const all = BufferCtor.concat(chunks, total);
      return encoding === null ? all : all.toString(encoding);
    }

    /** `FileHandle.writeFile` — at the cursor, and **without** truncating.
     *
     *  The absence of a truncate is the difference from `fs.writeFileSync`
     *  and it is observable: a handle on a 10-byte file that writes 3 bytes
     *  leaves 10. `truncate: true` in the options is how node spells the
     *  other behaviour, and it is honoured here rather than ignored. */
    async writeFile(data, options) {
      const state = requireOpen(handleState.get(this), "writefile");
      const opts = options === undefined || options === null ? {} : options;
      const encoding = handleEncoding(opts);
      const bytes = handleBytes(data, encoding);
      if (opts.truncate === true) {
        __pi_node_call("fs.ftruncate", { fd: state.fd, length: 0 });
      }
      return this.write(bytes, 0, bytes.length, null);
    }

    /** `FileHandle.appendFile` — always at the end, whatever the cursor is.
     *
     *  Two `O_APPEND`-shaped behaviours, and they are separate: the bytes
     *  land at the end (an `append` on the descriptor), and a *positioned*
     *  write is not available at all, so an extension that tries gets the
     *  end rather than a seek. */
    async appendFile(data, options) {
      const state = requireOpen(handleState.get(this), "appendfile");
      const encoding = handleEncoding(options);
      const bytes = handleBytes(data, encoding);
      return this.write(bytes, 0, bytes.length, null);
    }

    /** `FileHandle.truncate` — `length` defaults to 0, which is a
     *  truncation to nothing and not "leave the size alone". Node's
     *  declared default, and `truncate()` with no argument empties the
     *  file. */
    async truncate(length) {
      const state = requireOpen(handleState.get(this), "ftruncate");
      const size = length === undefined || length === null ? 0 : length;
      if (typeof size !== "number" || !Number.isInteger(size) || size < 0) {
        throw __pi_arg_range("len", "an integer", size);
      }
      return voidOp(__pi_node_call("fs.ftruncate", { fd: state.fd, length: size }));
    }

    async chmod(mode) {
      const state = requireOpen(handleState.get(this), "fchmod");
      return voidOp(__pi_node_call("fs.fchmod", { fd: state.fd, mode: handleMode(mode) }));
    }

    async chown(uid, gid) {
      const state = requireOpen(handleState.get(this), "fchown");
      return voidOp(
        __pi_node_call("fs.fchown", {
          fd: state.fd,
          uid: handleId(uid, "uid"),
          gid: handleId(gid, "gid"),
        }),
      );
    }

    async utimes(atime, mtime) {
      const state = requireOpen(handleState.get(this), "futimes");
      return voidOp(
        __pi_node_call("fs.futimes", {
          fd: state.fd,
          atime: handleTime(atime, "atime"),
          mtime: handleTime(mtime, "mtime"),
        }),
      );
    }

    async datasync() {
      const state = requireOpen(handleState.get(this), "fdatasync");
      return voidOp(__pi_node_call("fs.fdatasync", { fd: state.fd }));
    }

    /**
     * `FileHandle.readLines` — an async iterable of lines, and **not** a
     * promise, so `for await (const line of fh.readLines())` is the only
     * spelling that works. That is why this returns the generator object
     * and not an `async` method: an `async` method would return a promise
     * of a promise.
     *
     * The split is on the **byte** 0x0A rather than on decoded text, and
     * that is not a simplification: a multi-byte UTF-8 character never
     * contains a 0x0A byte, so splitting bytes and then decoding each line
     * cannot cut a character in half, whereas splitting decoded text from
     * a chunked read can. It is why the default encoding is utf8 and why
     * the trailing newline does not produce a final empty line — a file
     * ending in `\n` has no line after the last one, and one that does not
     * end in `\n` still has a last line.
     */
    readLines(options) {
      const state = requireOpen(handleState.get(this), "read");
      const encoding = handleEncoding(options) || "utf8";
      return (async function* () {
        const scratch = BufferCtor.alloc(64 * 1024);
        let held = BufferCtor.alloc(0);
        for (;;) {
          const got = __pi_node_call(
            "fs.read",
            { fd: state.fd, offset: 0, length: scratch.length },
            scratch,
          );
          if (got === 0) break;
          const block = BufferCtor.alloc(got);
          scratch.copy(block, 0, 0, got);
          const joined = held.length === 0 ? block : BufferCtor.concat([held, block]);
          let start = 0;
          // Indexed rather than `indexOf(10)`: a byte loop is the one
          // spelling that cannot depend on how `indexOf` treats a numeric
          // needle against an encoding, and the answer it needs is only
          // "where is the next 0x0A".
          for (let i = 0; i < joined.length; i += 1) {
            if (joined[i] !== 10) continue;
            yield joined.slice(start, i).toString(encoding);
            start = i + 1;
          }
          held = start === 0 ? joined : joined.slice(start);
        }
        if (held.length > 0) yield held.toString(encoding);
      })();
    }

    /**
     * `FileHandle.createReadStream` / `createWriteStream`.
     *
     * `autoClose: false` is forced, and it is the one thing that must be
     * forced: node's default for a handle's stream is *not* to close the
     * handle, and a stream that closed it would take the caller's
     * descriptor with it. Everything else is the path-based stream this
     * host already had, which is a documented divergence in two ways worth
     * naming: it replays the file from its start rather than from the
     * handle's current position, and it reads the whole file up front
     * rather than pulling chunks through the descriptor. Both are
     * invisible to `pipe` / `for await` / `write(chunk, cb)` — the
     * iteration protocol a caller writes is the same — and both are
     * visible to a caller that seeks a handle and then streams it.
     */
    createReadStream(options) {
      const state = requireOpen(handleState.get(this), "createReadStream");
      return createReadStream(state.path, forceNoAutoClose(options));
    }

    createWriteStream(options) {
      const state = requireOpen(handleState.get(this), "createWriteStream");
      return createWriteStream(state.path, forceNoAutoClose(options));
    }

    /** `await using` support. Node has it on both classes; QuickJS ships
     *  `Symbol.asyncDispose` (checked, not assumed) but not the `using`
     *  syntax, so the symbol is all an extension can reach from here. */
    async [Symbol.asyncDispose]() {
      return closeHandle(this);
    }
  }

  /**
   * `FileHandle.close` — **idempotent**, and that asymmetry with
   * `Dir.close` is node's own and is in the recording.
   *
   * `FileHandle.close()` twice resolves twice; `Dir.close()` twice rejects
   * with `ERR_DIR_CLOSED`. The reason is visible in node's source shape: a
   * `FileHandle` wraps a refcounted `FileHandleRef` whose close is "drop my
   * reference", while `Dir` flips a boolean and a second close is a
   * use-after-close. Reproducing one as the other would make either a leak
   * or a spurious rejection, so each is spelled the way node spells it.
   *
   * A module-level function and not a class method, because the recorded
   * prototype member list is node's eighteen names and a nineteenth would
   * be a difference an extension could see through
   * `Object.getOwnPropertyNames(Object.getPrototypeOf(handle))`. Node's own
   * `close` is an **own** property — a bound `FileHandleRef` closure — so
   * it is not on the prototype there either, which is why the constructor
   * assigns this one.
   */
  async function closeHandle(handle) {
    const state = handleState.get(handle);
    if (state.closed) return undefined;
    state.closed = true;
    // The host op is what actually releases the `File`. A refusal from it
    // still counts as closed here: node's handle is closed whether or not
    // the last `close(2)` succeeded, and leaving the JavaScript flag open
    // would let a second `close` try again against a descriptor this host
    // has already dropped.
    try {
      return voidOp(closeSync(state.fd));
    } catch (err) {
      if (err && err.code === "EBADF") return undefined;
      throw err;
    }
  }

  /** A `read` / `write` position, or `null` for node's "use the cursor".
   *
   *  `null`, `undefined` and `-1` are all the same request, and they are
   *  normalised to `null` here so the ops see one spelling. A number that
   *  is not a non-negative integer is a caller mistake node rejects, and it
   *  is rejected here rather than at the op layer because the op layer
   *  receives JSON and would have to guess whether `-1` meant "the end" or
   *  "a mistake". */
  function handlePosition(value) {
    if (value === undefined || value === null) return null;
    if (value === -1) return null;
    if (typeof value !== "number" || !Number.isInteger(value) || value < 0) {
      throw __pi_arg_range("position", "an integer", value);
    }
    return value;
  }

  /**
   * The one write `write`, `writev`, `writeFile` and `appendFile` all go
   * through.
   *
   * A module function rather than a class method for the reason
   * `closeHandle` is one: the recorded prototype member list is node's
   * eighteen names, and a nineteenth would show up in
   * `Object.getOwnPropertyNames(Object.getPrototypeOf(handle))`. Four
   * methods sharing one helper also means the payload direction is decided
   * in one place — `fs.write`, not `fs.writeSync`, and the op's own name is
   * what `descriptor_syscall` reads to render the `EBADF` an unprivileged
   * write gets, so the refusal says `write` where node says `write`.
   */
  async function writeAt(handle, view, from, upto, at) {
    return __pi_node_call(
      "fs.write",
      {
        fd: handleState.get(handle).fd,
        offset: from,
        length: Math.max(0, upto - from),
        position: at === null ? undefined : at,
      },
      view,
    );
  }

  /** A `chmod` / `chown` owner id, or `null` for node's "leave it alone".
   *
   *  `undefined` and `null` are the same request — node's `chown(uid)`
   *  leaves the group alone — and a number is checked here because a
   *  negative or fractional uid is a caller mistake the host would
   *  otherwise turn into a `u32::MAX` guess. */
  function handleId(value, name) {
    if (value === undefined || value === null) return null;
    if (typeof value !== "number" || !Number.isInteger(value) || value < 0) {
      throw __pi_arg_type(name, "an integer", value);
    }
    return value;
  }

  /**
   * An op that answers nothing, discarded.
   *
   * The op channel answers `null` for a refusal-free void op, and node
   * resolves these methods to `undefined`. That is not the same value: the
   * recording distinguishes them, because `JSON.stringify` *drops* a key
   * whose value is `undefined` and *keeps* one whose value is `null`, so
   * `{ ok: true, value: undefined }` and `{ ok: true, value: null }` are two
   * different fixtures. Node's half of the family has always returned
   * `undefined` from these — `closeSync`, `chmodSync`, `utimesSync` all do —
   * and this is where the handle versions catch up.
   */
  function voidOp(_value) {
    return undefined;
  }

  /** The bytes a `writeFile` / `appendFile` argument is.
   *
   *  A string goes through `Buffer.from` with the method's encoding, and an
   *  unknown encoding falls back to utf8 rather than throwing — the same
   *  rule `writeSync` above follows, and for the same reason: node does not
   *  refuse a write over an encoding it does not know. */
  function handleBytes(data, encoding) {
    if (typeof data === "string") {
      try {
        return BufferCtor.from(data, encoding);
      } catch (_err) {
        return BufferCtor.from(data, "utf8");
      }
    }
    if (!__pi_is_view(data)) {
      throw __pi_arg_type(
        "data",
        "a string or an instance of Buffer, TypedArray, or DataView",
        data,
      );
    }
    return data;
  }

  /** One entry of a `readv` / `writev` list, validated.
   *
   *  The list is an array of views and nothing else — node does not accept
   *  a `DataView` in a `readv` because it has no length to read into — so
   *  the check is a loop rather than a `BufferCtor.isBuffer` call that
   *  would let a `DataView` through on the strength of being a view. */
  function handleViews(buffers, name) {
    if (!Array.isArray(buffers)) {
      throw __pi_arg_type(name, "an instance of Array", buffers);
    }
    return buffers.map((buffer) => handleView(buffer, name));
  }

  function handleView(buffer, name) {
    if (!(buffer instanceof Uint8Array)) {
      throw __pi_arg_type(name + "[]", "an instance of Buffer or Uint8Array", buffer);
    }
    return buffer;
  }

  /** Force `autoClose: false` on a handle's stream options.
   *
   *  A `string` options argument is node's `{ encoding }` shorthand, and it
   *  has to survive as one — spreading a string would produce
   *  `{0: "u", 1: "t", ...}`. */
  function forceNoAutoClose(options) {
    if (typeof options === "string") return { encoding: options, autoClose: false };
    const merged = {};
    if (options !== undefined && options !== null) {
      for (const key of Object.keys(options)) merged[key] = options[key];
    }
    merged.autoClose = false;
    return merged;
  }

  /**
   * `fs.Dir` — what `fs.opendir` / `fs.opendirSync` / `fs/promises.opendir`
   * return.
   *
   * The name is published on `node:fs` and `FileHandle` is **not**: node
   * exports no `fs.FileHandle` (measured — `typeof fs.FileHandle ===
   * "undefined"` on v24.16.0), and adding one would be a divergence in the
   * direction that is hardest to notice, because an extension that reached
   * for it would get a working class where node gives it `undefined` and
   * would then depend on it.
   */
  class Dir {
    constructor(id, path) {
      dirState.set(this, { id: id, path: path, closed: false });
    }

    /** Node's `path` is a get **and** set accessor, so both are here. The
     *  setter exists because node's does; nothing in the corpus writes it,
     *  and a one-sided accessor would be a shape an extension could
     *  distinguish with `Object.getOwnPropertyDescriptor`. */
    get path() {
      return dirState.get(this).path;
    }

    set path(value) {
      dirState.get(this).path = String(value);
    }

    /** One entry, or `null` at the end.
     *
     *  The closed check comes before the host call, which is the whole
     *  reason the flag is here: node's `Dir` answers a read on a closed
     *  handle from JavaScript, so the message is `Directory handle was
     *  closed` and not the `EBADF` a stale number would earn. */
    async read() {
      const state = requireOpenDir(dirState.get(this));
      return makeDirent(__pi_node_call("fs.dirread", { id: state.id }));
    }

    readSync() {
      const state = requireOpenDir(dirState.get(this));
      return makeDirent(__pi_node_call("fs.dirread", { id: state.id }));
    }

    /** `Dir.entries` — an async **generator**, not a promise and not an
     *  array.
     *
     *  Measured on v24.16.0: `Object.prototype.toString.call(d.entries())`
     *  is `[object AsyncGenerator]`, and the entries it yields come from
     *  the *same cursor* as `read`, so a `readSync` before it consumes the
     *  first entry. It is also lazy, so `d.entries()` on a directory with a
     *  million entries does not read a million. */
    async *entries() {
      for (;;) {
        const entry = await this.read();
        if (entry === null) return;
        yield entry;
      }
    }

    async close() {
      const state = dirState.get(this);
      if (state.closed) throw dirClosed();
      state.closed = true;
      return voidOp(__pi_node_call("fs.dirclose", { id: state.id }));
    }

    closeSync() {
      const state = dirState.get(this);
      if (state.closed) throw dirClosed();
      state.closed = true;
      return voidOp(__pi_node_call("fs.dirclose", { id: state.id }));
    }

    /**
     * `for await (const entry of dir)`.
     *
     * The `finally` is the load-bearing half: node **closes the handle**
     * when the loop ends, and it does so on the early-`break` path as well
     * as on exhaustion. Measured both ways — after a `break`, the next
     * `read()` is `ERR_DIR_CLOSED` — and it is the difference between
     * `for await` and an explicit `while ((e = await d.read()))` loop, which
     * leaves the handle open for the caller to close.
     *
     * The `finally` is written not to re-close a handle that a `break` left
     * already closed, because node's own `Dir[Symbol.asyncIterator]` is
     * driven by the same rule and a second close would replace the
     * `ERR_DIR_CLOSED` a caller is waiting for with a different one.
     */
    async *[Symbol.asyncIterator]() {
      try {
        for (;;) {
          const entry = await this.read();
          if (entry === null) return;
          yield entry;
        }
      } finally {
        if (!dirState.get(this).closed) await this.close();
      }
    }

    async [Symbol.asyncDispose]() {
      const state = dirState.get(this);
      if (state.closed) return undefined;
      state.closed = true;
      return voidOp(__pi_node_call("fs.dirclose", { id: state.id }));
    }
  }

  /** `fs.opendirSync(path[, options])` — `options` is accepted and
   *  ignored, because the only option node has is `bufferSize` and it is a
   *  hint to the same single-entry read this host does. */
  function opendirSync(path) {
    const opened = __pi_node_call("fs.opendir", { path: pathArgument(path, "path") });
    return new Dir(opened.id, opened.path);
  }

  /** `fs.opendir(path[, options], callback)`.
   *
   *  `callbackify` rather than a hand-written wrapper, because the
   *  callback takes exactly one value here and that is what `callbackify`
   *  forwards. The arity is node's own: `fs.opendir` is declared
   *  `(path, options, callback)` and reports 3, so it is stated rather than
   *  derived. */
  function opendir() {
    const args = Array.prototype.slice.call(arguments);
    const split = __pi_split_callback(args);
    if (split === null) throw __pi_arg_type("callback", "a function", args[args.length - 1]);
    __pi_schedule(function () {
      let failure = null;
      let value = undefined;
      try {
        value = opendirSync(split.rest[0], split.rest[1]);
      } catch (err) {
        failure = err;
      }
      split.callback(failure, value);
    });
    return undefined;
  }

  function mkdirSync(path, options) {
    // Node returns the first created directory for `recursive: true`;
    // the bridge has no cheap way to know it, so this always returns
    // `undefined` (documented divergence).
    __pi_node_call("fs.mkdir", {
      path: String(path),
      recursive: !!(options && typeof options === "object" && options.recursive),
    });
  }

  function rmSync(path, options) {
    __pi_node_call("fs.rm", {
      path: String(path),
      force: !!(options && typeof options === "object" && options.force),
      recursive: !!(options && typeof options === "object" && options.recursive),
    });
  }

  function unlinkSync(path) {
    __pi_node_call("fs.unlink", { path: String(path) });
  }

  function rmdirSync(path) {
    __pi_node_call("fs.rmdir", { path: String(path) });
  }

  function renameSync(from, to) {
    __pi_node_call("fs.rename", { from: String(from), to: String(to) });
  }

  function copyFileSync(from, to) {
    __pi_node_call("fs.copyFile", { from: String(from), to: String(to) });
  }

  function realpathSync(path) {
    return __pi_node_call("fs.realpath", { path: String(path) });
  }

  function accessSync(path, mode) {
    // Only existence is checked: the bridge reports a permission error on
    // the ops that actually need it, and `R_OK`/`W_OK` probes would need a
    // dedicated syscall wrapper for little extension value.
    void mode;
    if (!existsSync(path)) {
      const err = new Error("ENOENT: no such file or directory, access '" + String(path) + "'");
      err.code = "ENOENT";
      err.syscall = "access";
      err.path = String(path);
      throw err;
    }
  }

  /** `chmod` takes a number (or an octal string, which Node parses as an
   *  octal literal). */
  function chmodSync(path, mode) {
    __pi_node_call("fs.chmod", { path: String(path), mode: normalizeMode(mode) });
  }

  function normalizeMode(mode) {
    return typeof mode === "string" ? parseInt(mode, 8) : Number(mode);
  }

  /** `utimes` takes seconds, or a `Date`, which Node converts to seconds. */
  function utimesSync(path, atime, mtime) {
    __pi_node_call("fs.utimes", {
      path: String(path),
      atime: toSeconds(atime),
      mtime: toSeconds(mtime),
    });
  }

  function toSeconds(value) {
    return value instanceof Date ? value.getTime() / 1000 : Number(value);
  }

  // -- cp -------------------------------------------------------------------
  //
  // The recursive copy, and the only `fs` member that is not an op.
  //
  // Everything else here is one host call: an argument in, a value or an
  // error out. `cp` **invents a path per entry** and asks a question
  // about each of them — the caller's own `options.filter`, a live
  // JavaScript predicate — and a predicate cannot cross the JSON op
  // channel in either direction. So this reaches two dedicated imports,
  // `host_fs_cp_sync` and `host_fs_cp`, and the walk itself is Rust
  // (`src/fs_cp.rs`), which is also where the per-entry scope check
  // lives: a library that took a bare root and recursed could not run it
  // on paths the caller never wrote.
  //
  // **Node has two implementations of this and they do not agree.** They
  // are separate files (`cp-sync.js` and `cp.js`), and the promise form
  // is not a promisified `cpSync` — measured on v24.16.0, the same call
  // diverges in three places beyond the error text: a *dangling symlink
  // at the root* copies under `fsp.cp` and is `ENOENT` under `cpSync`; a
  // *directory's mode* is preserved under `fsp.cp` and reset to
  // `mkdir & ~umask` under `cpSync`; and every refusal node raises itself
  // arrives as a `NodeError` with a `cp returned …` sentence rather than
  // a plain `Error`. The two divergences that are behaviour rather than
  // message are registered in `docs/NODE_BUILTINS.md`; the third is
  // reproduced exactly, because an extension that matches on
  // `err.constructor.name` or on the message would otherwise break on
  // whichever form it happened to call.

  /**
   * The `options` grammar, in full.
   *
   * Only two things are refused, and both are `ERR_INVALID_ARG_TYPE` on
   * v24.16.0: a non-object `options`, and a non-function `options.filter`.
   * Everything else is coerced by the truthiness the walk applies to each
   * flag, which is what node does — there is no "must be a boolean" rule
   * for these six.
   *
   * `null` is refused as `options` but an array is **accepted**: node's
   * check is `isObject()`, which an array satisfies, and an array carries
   * none of the six keys so it behaves exactly like `{}`.
   */
  function cpOptions(options) {
    if (options === undefined) return { recursive: false, force: true };
    // An **array** is refused, and `typeof` alone would accept it: node
    // tests `Array.isArray` separately (measured — `Received an instance
    // of Array`), and an array carries none of the six keys, so accepting
    // it would hand a caller a copy configured by nothing at all.
    if (options === null || typeof options !== "object" || Array.isArray(options)) {
      throw invalidArgType(
        'The "options" argument must be of type object. Received ' + describe(options),
      );
    }
    if (options.filter !== undefined && typeof options.filter !== "function") {
      throw invalidArgType(
        'The "options.filter" property must be of type function. Received ' +
          describe(options.filter),
      );
    }
    return {
      recursive: options.recursive === true,
      force: options.force === undefined ? true : options.force,
      errorOnExist: options.errorOnExist === true,
      preserveTimestamps: options.preserveTimestamps === true,
      dereference: options.dereference === true,
      verbatimSymlinks: options.verbatimSymlinks === true,
      filter: options.filter,
    };
  }

  /** Node's internal `NodeError`, for the refusals it raises itself. */
  class NodeErrorClass extends Error {}

  // A class does not take its name from the binding, and `constructor.name`
  // is what an extension comparing `err.constructor.name` reads.
  Object.defineProperty(NodeErrorClass, "name", { value: "NodeError" });

  /**
   * The constructor a refusal arrives on, by name.
   *
   * A closed set rather than a `globalThis` lookup: the names are the
   * host's own two, and a lookup would make an attacker-influenced
   * `name` field — a walk that copies a JSON envelope from somewhere it
   * should not have — a way to reach any constructor on the realm.
   *
   * `Error` is the default because it is what node uses for a real errno
   * and for a predicate's own throw, which is most of this family.
   */
  const CP_ERRORS = { Error: Error, TypeError: TypeError, NodeError: NodeErrorClass };

  function cpConstructor(name) {
    return Object.prototype.hasOwnProperty.call(CP_ERRORS, name) ? CP_ERRORS[name] : Error;
  }

  /**
   * A `{"ok":…}` envelope as the `Error` node's own constructor.
   *
   * `name` is honoured because the two forms do not agree on it: the
   * promise form raises node's internal `NodeError` for its own
   * refusals, and a filter that answered with a `Promise` under
   * `cpSync` is a `TypeError`. The default is a plain `Error`, which is
   * what node uses for a real errno and for a predicate's own throw.
   *
   * An empty `code` is **not** written onto the error. That is how a
   * predicate's `throw new Error("boom")` arrives — node does not wrap it
   * in a `cp` code, and an extension checking `err.code` must see
   * `undefined` rather than `""`.
   */
  function cpError(record) {
    // Node raises its own six refusals through an **internal** class
    // called `NodeError`, which is not on `globalThis` — so the
    // constructor has to be declared here for `err.constructor.name` to
    // read the way node's does. Declared inside this IIFE, so it adds no
    // global: two install scripts may both carry this fragment.
    //
    // `class CpNodeError extends Error {}` and then renaming would leave
    // `constructor.name` as `CpNodeError`; the class has to be *named*
    // `NodeError`, which is why it is not folded into a factory.
    const name = typeof record.name === "string" ? record.name : "";
    const error = new (cpConstructor(name))(String(record.message));
    if (name !== "") {
      // A class does not set `name` on its instances — `Error.prototype
      // .name` is inherited — so the instance name is set here as well.
      error.name = name;
    }
    if (typeof record.code === "string" && record.code !== "") error.code = record.code;
    if (typeof record.syscall === "string") error.syscall = record.syscall;
    if (typeof record.path === "string" && record.path !== "") error.path = record.path;
    return error;
  }

  /** `fs.cpSync(src, dest[, options])` — the synchronous copy. */
  function cpSync(src, dest, options) {
    const resolved = cpOptions(options);
    const filter = resolved.filter;
    delete resolved.filter;
    const record = JSON.parse(cpCall(globalThis.host_fs_cp_sync, src, dest, resolved, filter));
    if (record.ok) return undefined;
    throw cpError(record);
  }

  /**
   * `fs.cp(src, dest[, options], callback)` — the callback form.
   *
   * **Not** `callbackify(cpSync)`, and not `promisify` either. Two
   * measured shapes rule both out: the callback is invoked
   * **asynchronously** even when the copy itself finishes inside the
   * call, and on success it is called with **two** arguments —
   * `(null, undefined)` — while a failure gets **one**, the error alone.
   * `callbackify` hands back one argument in both cases, and the
   * two-argument success shape is the one a callback written against
   * node's own typings destructures.
   *
   * The walk itself is the promise import, not the synchronous one: the
   * promise form is what node runs here too, and it is the one that
   * honours an `async` filter.
   */
  function cp(src, dest, options, callback) {
    if (callback === undefined && typeof options === "function") {
      callback = options;
      options = undefined;
    }
    if (typeof callback !== "function") {
      throw __pi_arg_type("cb", "of type function", callback);
    }
    let pending;
    try {
      pending = cpInvoke(src, dest, options);
    } catch (err) {
      __pi_schedule(function () {
        callback(err);
      });
      return;
    }
    pending.then(
      function (record) {
        __pi_schedule(function () {
          if (record.ok) {
            callback(null, undefined);
            return;
          }
          callback(cpError(record));
        });
      },
      function (err) {
        __pi_schedule(function () {
          callback(err);
        });
      },
    );
  }

  /**
   * `fs/promises.cp(src, dest[, options])` — resolves `undefined`.
   *
   * The whole body is inside the executor, including the argument
   * grammar, because node's promise form **rejects** a bad argument
   * rather than throwing it (measured: `fsp.cp(42, dst)` produces a
   * rejected promise, and so does a non-object `options` and a
   * non-function `filter`). Validating outside would make those three
   * synchronous throws, which is the one observable difference between
   * the two and the reason this is spelled out rather than shared with
   * `cpSync`.
   */
  function cpPromise(src, dest, options) {
    return new Promise(function (resolve, reject) {
      let pending;
      try {
        pending = cpInvoke(src, dest, options);
      } catch (err) {
        reject(err);
        return;
      }
      pending.then(function (record) {
        if (record.ok) {
          resolve(undefined);
          return;
        }
        reject(cpError(record));
      }, reject);
    });
  }

  /**
   * The shared half of the two promise-shaped entry points: validate,
   * then hand the walk its two paths, its six flags and its predicate.
   *
   * Returns the import's promise, already `.then`'d down to a parsed
   * record so neither caller has to touch JSON.
   */
  function cpInvoke(src, dest, options) {
    const resolved = cpOptions(options);
    const filter = resolved.filter;
    delete resolved.filter;
    return globalThis.host_fs_cp
      .apply(null, cpArgs(src, dest, resolved, filter))
      .then(function (text) {
        return JSON.parse(text);
      });
  }

  /**
   * The four arguments both imports take, with the predicate **omitted**
   * when there is none.
   *
   * Not `import(a, b, c, undefined)`. The host's fourth parameter is
   * declared optional, and "optional" there means *absent*: a value that
   * is present but `undefined` is converted as a function and refused.
   * The two spellings are indistinguishable to a reader and very
   * distinguishable to a caller, and the copy with no `filter` is the
   * overwhelmingly common one — so the argument list is built rather
   * than written out four times.
   */
  function cpArgs(src, dest, resolved, filter) {
    const args = [
      pathArgument(src, "src"),
      pathArgument(dest, "dest"),
      JSON.stringify(resolved),
    ];
    if (filter !== undefined) args.push(filter);
    return args;
  }

  /** The synchronous import, applied to [`cpArgs`]. */
  function cpCall(import_, src, dest, resolved, filter) {
    return import_.apply(null, cpArgs(src, dest, resolved, filter));
  }

  function mkdtempSync(prefix) {
    return __pi_node_call("fs.mkdtemp", { prefix: String(prefix) });
  }

  /** `fs.globSync` — matches are strings, or `{name, parentPath}` when
   *  `withFileTypes` is set, which is the shape Node's `Path` objects
   *  publish. `exclude` is applied here rather than on the host because it
   *  is a caller-supplied *function*, and a function has no JSON form; Node
   *  hands it the same object the call would return, which is what this
   *  does. */
  function globSync(pattern, options) {
    const opts = options || {};
    const args = {
      pattern: Array.isArray(pattern) ? pattern.map(String) : [String(pattern)],
    };
    const cwd =
      opts.cwd !== undefined
        ? String(opts.cwd)
        : typeof globalThis._pi_cwd === "string"
          ? globalThis._pi_cwd
          : null;
    if (cwd !== null) args.cwd = cwd;
    const matches = __pi_node_call("fs.glob", args);
    const withFileTypes = opts.withFileTypes === true;
    const shaped = withFileTypes
      ? matches.map((match) => toPathObject(match, cwd))
      : matches;
    if (typeof opts.exclude === "function") {
      return shaped.filter((match) => !opts.exclude(match));
    }
    return shaped;
  }

  /** Node's `withFileTypes` entries are `Path` objects whose `parentPath`
   *  is an absolute directory in the caller's own spelling, so a relative
   *  match is anchored to `cwd` before the split rather than reported
   *  as `"."`. */
  function toPathObject(match, cwd) {
    const absolute = toAbsolute(match, cwd);
    const index = absolute.lastIndexOf("/");
    if (index === -1) return Object.freeze({ name: absolute, parentPath: "." });
    return Object.freeze({
      name: absolute.slice(index + 1),
      parentPath: absolute.slice(0, index) || "/",
    });
  }

  function toAbsolute(match, cwd) {
    if (match.startsWith("/")) return match;
    const base = cwd !== null && cwd !== undefined ? String(cwd) : globalThis._pi_cwd;
    if (typeof base !== "string" || base.length === 0) return match;
    return base.replace(/\/+$/, "") + "/" + match;
  }

  /** Wrap a sync function into Node's `(…, callback)` form. */
  // `declared` is how many parameters node's own signature declares,
  // `callback` included, and it is what decides which value a missing
  // callback is described as — see the throw below. `arity` is node's
  // reported count for the wrapper, which is not always
  // `fn.length + 1`: node declares `fs.close` as `(fd, callback)` and
  // reports 1, `fs.fsync` as `(fd, callback)` and reports 2, and
  // `fs.open` as `(path, flags, mode, callback)` and reports 4. An
  // extension can read `.length`, so the number is stated per call site
  // rather than derived — a `+1` rule would be right for two of the three.
  function callbackify(fn, declared, arity) {
    const wrapper = function () {
      const args = Array.prototype.slice.call(arguments);
      const callback = args.length > 0 ? args[args.length - 1] : undefined;
      // Node requires the callback on **every** `fs` entry point that has
      // one — measured across all 27 of them on v24.16.0, and only `close`
      // and `rm` differ, both of which report asynchronously instead. The
      // previous spelling fell back to `fn.apply(null, args)`, so
      // `fs.stat(path)` with no callback silently ran the *synchronous*
      // form and handed back a `Stats`. An extension that forgot the
      // callback therefore got a plausible answer here and a thrown
      // `TypeError` there, and the bug it then had was in the extension.
      //
      // The value the message names is the one in node's **declared**
      // callback parameter, not the last argument supplied. Node spells
      // that `callback = makeCallback(callback)` — the local, already
      // bound to the declared parameter — so when a caller supplies fewer
      // arguments than the signature declares, the parameter is
      // `undefined` and node says so: `fs.read(fd, buf, 0, 1, 0)` is
      // `Received undefined`, not `Received type number (0)`. That is why
      // `declared` is a separate argument here rather than `arity`: arity
      // is what `fn.length` reports, and `fs.stat` reports 2 for a
      // signature that declares three. `fs.open` is the one function that
      // does not follow this rule, and it is spelled out below.
      if (typeof callback !== "function") {
        throw __pi_arg_type(
          "cb",
          "of type function",
          args.length >= declared ? args[declared - 1] : undefined,
        );
      }
      const rest = args.slice(0, -1);
      let value;
      let failure = null;
      try {
        value = fn.apply(null, rest);
      } catch (err) {
        failure = err;
      }
      __pi_schedule(function () {
        if (failure) callback(failure);
        // One argument, not two, when the op produced no value. Node's
        // `FSReqCallback` hands a void op's callback the error alone, so
        // `fs.link(a, b, cb)` reaches `cb` with `arguments.length === 1`.
        // A caller that counts arguments to decide whether the link was
        // made gets `1` here and `1` there instead of a host-only `2` it
        // would have to learn to ignore.
        else if (value === undefined) callback(null);
        else callback(null, value);
      });
      return undefined;
    };
    Object.defineProperty(wrapper, "length", {
      value: arity === undefined ? fn.length : arity,
      configurable: true,
    });
    return wrapper;
  }

  /** Wrap a sync function into an immediately-resolved Promise. */
  // `length` is node's own `fn.length` for the promise form, stated at
  // every call site rather than derived. It is not `fn.length + 1` — a
  // promise function has no callback to add — and it is not the sync
  // function's arity either: `fs/promises.truncate` is 1 and
  // `truncateSync` is 2, because `len` is optional. An extension can
  // read `.length`, and a variadic wrapper reports 0, which is a number
  // node never produces for these names.
  function promisify(fn, length) {
    const wrapper = function () {
      const args = arguments;
      return new Promise(function (resolve, reject) {
        try {
          resolve(fn.apply(null, args));
        } catch (err) {
          reject(err);
        }
      });
    };
    if (length !== undefined) {
      Object.defineProperty(wrapper, "length", { value: length, configurable: true });
    }
    return wrapper;
  }

  const promises = Object.freeze({
    readFile: promisify(readFileSync, 2),
    writeFile: promisify(writeFileSync, 3),
    appendFile: promisify(appendFileSync, 3),
    readdir: promisify(readdirSync, 2),
    stat: promisify(statSync, 1),
    lstat: promisify(lstatSync, 1),
    mkdir: promisify(mkdirSync, 2),
    rm: promisify(rmSync, 2),
    unlink: promisify(unlinkSync, 1),
    rmdir: promisify(rmdirSync, 2),
    rename: promisify(renameSync, 2),
    copyFile: promisify(copyFileSync, 3),
    // Plan P6j. Not `promisify(cpSync, 3)`: node's promise `cp` is a
    // different implementation with a different error envelope and a
    // filter that is **awaited**, and promisifying the synchronous form
    // would get both wrong while looking identical from outside.
    cp: cpPromise,
    realpath: promisify(realpathSync, 2),
    access: promisify(accessSync, 1),
    glob: globIterator,
    chmod: promisify(chmodSync, 2),
    utimes: promisify(utimesSync, 3),
    mkdtemp: promisify(mkdtempSync, 2),
    symlink: promisify(symlinkSync, 3),
    readlink: promisify(readlinkSync, 2),
    link: promisify(linkSync, 2),
    truncate: promisify(truncateSync, 1),
    // ⚠ **No `fchmod` here, and that is node's shape rather than an
    // omission.** Measured on v24.16.0: `typeof fsp.fchmod` is
    // `"undefined"` and `"fchmod" in fsp` is `false`, while
    // `fs.fchmodSync` / `fs.fchmod` both exist. The descriptor is still
    // reachable — `FileHandle.chmod` is the promise-shaped spelling of
    // the same syscall — so publishing one here would add a name node
    // does not have, and an extension could come to depend on it.
    // The two that resolve to a *resource* rather than to a value.
    //
    // `open` was absent until now for a stated reason — "on node it
    // resolves to a `FileHandle` object, and publishing a bare number there
    // would be a promise that resolves to something `FileHandle` callers
    // cannot use" — and this is the change that makes the honest answer
    // available: `openSync` hands back the same descriptor, and the class
    // around it is defined above. `opendir` is new for the same reason.
    //
    // `promisify` and not `callbackify`, and the difference is load-bearing
    // rather than stylistic: these are *not* `callbackify` of the sync form
    // because a `FileHandle` cannot be built from a bare descriptor by the
    // time `callbackify`'s microtask runs — the `Dir` case is sharper
    // still, since `Dir.close` is idempotent-unfriendly and a handle
    // double-wrapped by two wrappers would have two closed flags.
    open: promisify(function (path, flags, mode) {
      const fd = openSync(path, flags, mode);
      return new FileHandle(fd, pathArgument(path, "path"));
    }, 3),
    opendir: promisify(opendirSync, 3),
  });

  /** `fsp.glob` is an async *iterator*, not a promise: Node's is lazy over
   *  the walk, and this one is eager, but the iteration protocol a caller
   *  writes (`for await (const entry of fsp.glob(...))`) is the same. */
  async function* globIterator(pattern, options) {
    for (const match of globSync(pattern, options)) yield match;
  }

  /** Validate an encoding the way `Buffer#toString` does, so the `encoding`
   *  option and `setEncoding` fail at the call site like Node's. */
  function streamEncoding(encoding) {
    if (encoding === undefined || encoding === null) return null;
    BufferCtor.from("").toString(encoding);
    return encoding;
  }

  /** The `Readable` subset `fs.createReadStream` needs.
   *
   *  The bridge has no live descriptor — `fs.readFile` is blocking — so the
   *  whole file is read up front and replayed to the consumer, the same shape
   *  as `child.stdout` / `child.stderr`: chunks that arrive before a `data`
   *  listener are buffered, so attaching the listener a tick after the call
   *  cannot lose output. `open` / `data` / `end` / `close` are scheduled on the
   *  microtask queue. */
  class ReadStream extends Emitter {
    constructor(path, options) {
      super();
      const opts = typeof options === "string" ? { encoding: options } : options || {};
      this.path = String(path);
      this.flags = opts.flag === undefined ? "r" : String(opts.flag);
      if (this.flags !== "r" && this.flags !== "rs" && this.flags !== "r+") {
        throw new Error(
          "pi extension host fs.createReadStream only supports read flags, got " + this.flags,
        );
      }
      this.bytesRead = 0;
      this.readable = true;
      this.readableEnded = false;
      this.destroyed = false;
      this.closed = false;
      // There is no descriptor to expose; a numeric `fd` would be a fabricated
      // handle the `fs.*` ops cannot use. `options.fd` is therefore ignored.
      this.fd = null;
      this.autoClose = opts.autoClose !== false;
      this.__encoding = streamEncoding(opts.encoding);
      this.__highWaterMark =
        opts.highWaterMark === undefined
          ? 64 * 1024
          : Math.max(1, Math.trunc(Number(opts.highWaterMark)) || 1);
      this.__offset = 0;
      this.__slice = BufferCtor.alloc(0);
      this.__ended = false;
      this.__flowing = false;
      this.__started = false;
      this.__failure = null;
      let source = null;
      try {
        source = readFileSync(this.path, null);
      } catch (err) {
        this.__failure = err;
      }
      if (source) {
        const start =
          opts.start === undefined ? 0 : Math.max(0, Math.trunc(Number(opts.start)) || 0);
        const end = opts.end === undefined ? source.length - 1 : Math.trunc(Number(opts.end));
        const stop = end < start ? start : Math.min(end + 1, source.length);
        this.__slice = source.slice(Math.min(start, source.length), Math.max(stop, start));
      }
      const self = this;
      __pi_schedule(function () {
        self.__open();
      });
    }

    __open() {
      if (this.destroyed) return;
      this.__started = true;
      if (this.__failure) {
        this.readable = false;
        this.emit("error", this.__failure);
        this.__close();
        return;
      }
      this.emit("open", this.fd);
      if (this.__flowing) this.__drain();
    }

    __nextChunk() {
      if (this.__offset >= this.__slice.length) return null;
      const end = Math.min(this.__offset + this.__highWaterMark, this.__slice.length);
      const chunk = this.__slice.slice(this.__offset, end);
      this.__offset = end;
      return chunk;
    }

    __drain() {
      this.__flowing = true;
      if (this.listenerCount("data") === 0) return;
      if (this.__encoding !== null) {
        // Decode the remainder in one pass: a multi-byte character split
        // across a chunk boundary must not become a replacement character.
        const rest = this.__slice.slice(this.__offset);
        this.__offset = this.__slice.length;
        this.bytesRead += rest.length;
        if (rest.length > 0) this.emit("data", rest.toString(this.__encoding));
        this.__finish();
        return;
      }
      while (this.listenerCount("data") > 0) {
        const chunk = this.__nextChunk();
        if (chunk === null) break;
        this.bytesRead += chunk.length;
        this.emit("data", chunk);
      }
      if (this.__offset >= this.__slice.length) this.__finish();
    }

    __finish() {
      if (this.__ended) return;
      this.__ended = true;
      this.readable = false;
      this.readableEnded = true;
      this.emit("end");
      if (this.autoClose) this.__close();
    }

    __close() {
      if (this.closed) return;
      this.closed = true;
      this.destroyed = true;
      this.emit("close");
    }

    setEncoding(encoding) {
      this.__encoding = streamEncoding(encoding);
      return this;
    }

    pause() {
      this.__flowing = false;
      return this;
    }

    resume() {
      if (this.__started) this.__drain();
      else this.__flowing = true;
      return this;
    }

    read() {
      if (this.__encoding !== null && this.__offset < this.__slice.length) {
        const rest = this.__slice.slice(this.__offset);
        this.__offset = this.__slice.length;
        this.bytesRead += rest.length;
        const value = rest.toString(this.__encoding);
        if (!this.__ended) this.__finish();
        return value;
      }
      const chunk = this.__nextChunk();
      if (chunk === null) {
        if (!this.__ended) this.__finish();
        return null;
      }
      this.bytesRead += chunk.length;
      return chunk;
    }

    pipe(destination) {
      this.on("data", function (chunk) {
        destination.write(chunk);
      });
      this.on("end", function () {
        if (destination && typeof destination.end === "function") destination.end();
      });
      return destination;
    }

    unpipe() {
      return this;
    }

    destroy(error) {
      if (error) this.emit("error", error);
      this.readable = false;
      this.__close();
      return this;
    }

    [Symbol.asyncIterator]() {
      const self = this;
      return {
        next() {
          const value = self.read();
          return Promise.resolve(
            value === null ? { done: true, value: undefined } : { done: false, value: value },
          );
        },
        return() {
          self.destroy();
          return Promise.resolve({ done: true, value: undefined });
        },
        [Symbol.asyncIterator]() {
          return this;
        },
      };
    }

    on(type, listener) {
      const result = super.on(type, listener);
      if (String(type) === "data") {
        this.__flowing = true;
        if (this.__started) this.__drain();
      }
      return result;
    }
  }

  function createReadStream(path, options) {
    return new ReadStream(path, options);
  }

  /** The `Writable` subset `fs.createWriteStream` needs.
   *
   *  The write half of the same blocking bridge: `fs.writeFile` /
   *  `fs.appendFile` take the whole payload in one base64 hop and hand back no
   *  descriptor, so a write stream accumulates its chunks in memory and flushes
   *  once, on `end()` — the mirror image of `ReadStream`'s buffered replay.
   *
   *  What each event therefore means:
   *  - `write(chunk, …)` means "the bytes are in this stream's buffer", *not*
   *    "the bytes are on disk". Its callback succeeds as soon as it runs, and
   *    `bytesWritten` counts accepted bytes (Node's `bytesWritten` is also the
   *    number handed to the stream, so the accounting matches).
   *  - `finish`, the `end()` callback and `close` only fire after the single
   *    `fs.writeFile` / `fs.appendFile` call has returned.
   *  - A failed flush surfaces both as an `error` event and as the `end()`
   *    callback's error argument; it is never swallowed, and `finish` is not
   *    emitted.
   *  - `write()` always returns `true`: there is no backpressure to signal
   *    (the buffer grows until `end()`), so `drain` is never emitted.
   *  - `cork()` / `uncork()` are no-ops — every write already waits in the
   *    buffer until the flush, so there is nothing for cork to hold back.
   */
  class WriteStream extends Emitter {
    constructor(path, options) {
      super();
      const opts = typeof options === "string" ? { encoding: options } : options || {};
      this.path = String(path);
      this.flags = opts.flags === undefined ? "w" : String(opts.flags);
      if (this.flags !== "w" && this.flags !== "a") {
        throw new Error(
          "pi extension host fs.createWriteStream only supports the `w` (truncate) and `a` (append) flags, got " +
            this.flags,
        );
      }
      this.__append = this.flags === "a";
      // Default like Node; only consulted for string chunks.
      this.__encoding = streamEncoding(opts.encoding) || "utf8";
      this.bytesWritten = 0;
      this.writable = true;
      this.writableEnded = false;
      this.writableFinished = false;
      this.destroyed = false;
      this.closed = false;
      // There is no descriptor to expose; a numeric `fd` would be a fabricated
      // handle the `fs.*` ops cannot use.
      this.fd = null;
      this.autoClose = opts.autoClose !== false;
      this.__chunks = [];
      this.__endCallbacks = [];
      this.__flushed = false;
      const self = this;
      __pi_schedule(function () {
        self.__open();
      });
    }

    __open() {
      if (this.destroyed) return;
      // The bridge cannot open a file without also writing it, so `open` /
      // `ready` are announced optimistically; a real failure arrives with the
      // flush as `error`.
      this.emit("open", this.fd);
      this.emit("ready");
    }

    __toBuffer(chunk, encoding) {
      if (typeof chunk === "string") {
        return BufferCtor.from(chunk, streamEncoding(encoding) || this.__encoding);
      }
      if (BufferCtor.isBuffer(chunk) || chunk instanceof Uint8Array) {
        return BufferCtor.from(chunk);
      }
      throw new TypeError(
        'The "chunk" argument must be of type string or an instance of Buffer or Uint8Array',
      );
    }

    write(chunk, encoding, callback) {
      if (typeof encoding === "function") {
        callback = encoding;
        encoding = undefined;
      }
      const done = typeof callback === "function" ? callback : null;
      if (this.writableEnded || this.destroyed) {
        const err = new Error("write after end");
        err.code = "ERR_STREAM_WRITE_AFTER_END";
        const self = this;
        __pi_schedule(function () {
          if (done) done(err);
          else self.emit("error", err);
        });
        return false;
      }
      let buffer;
      try {
        buffer = this.__toBuffer(chunk, encoding);
      } catch (err) {
        const self = this;
        __pi_schedule(function () {
          if (done) done(err);
          else self.emit("error", err);
        });
        return false;
      }
      this.__chunks.push(buffer);
      this.bytesWritten += buffer.length;
      if (done) {
        __pi_schedule(function () {
          done(null);
        });
      }
      return true;
    }

    end(chunk, encoding, callback) {
      if (typeof chunk === "function") {
        callback = chunk;
        chunk = undefined;
        encoding = undefined;
      } else if (typeof encoding === "function") {
        callback = encoding;
        encoding = undefined;
      }
      const done = typeof callback === "function" ? callback : null;
      if (this.writableEnded || this.destroyed) {
        if (done) {
          const err = new Error("write after end");
          err.code = "ERR_STREAM_ALREADY_FINISHED";
          __pi_schedule(function () {
            done(err);
          });
        }
        return this;
      }
      if (chunk !== undefined && chunk !== null) this.write(chunk, encoding);
      this.writableEnded = true;
      if (done) this.__endCallbacks.push(done);
      const self = this;
      // Scheduled, not inline: `write` callbacks queued before this call must
      // run before `finish`, the order Node gives them.
      __pi_schedule(function () {
        self.__flush();
      });
      return this;
    }

    __flush() {
      if (this.__flushed || this.destroyed) return;
      this.__flushed = true;
      const payload = BufferCtor.concat(this.__chunks);
      this.__chunks = [];
      const callbacks = this.__endCallbacks;
      this.__endCallbacks = [];
      let failure = null;
      try {
        __pi_node_call(this.__append ? "fs.appendFile" : "fs.writeFile", {
          path: this.path,
          base64: payload.toString("base64"),
        });
      } catch (err) {
        failure = err;
      }
      if (failure) {
        this.writable = false;
        this.emit("error", failure);
        for (const cb of callbacks) cb(failure);
        this.__close();
        return;
      }
      this.writableFinished = true;
      this.emit("finish");
      for (const cb of callbacks) cb();
      this.__close();
    }

    __close() {
      if (this.closed) return;
      this.closed = true;
      this.destroyed = true;
      this.writable = false;
      this.emit("close");
      return this;
    }

    destroy(error) {
      if (this.destroyed) return this;
      // Buffered bytes are dropped: `destroy()` abandons the stream before the
      // single flush, exactly like Node cancelling its pending writes.
      this.__chunks = [];
      this.__endCallbacks = [];
      this.writableEnded = true;
      if (error) this.emit("error", error);
      return this.__close();
    }

    cork() {
      return this;
    }

    uncork() {
      return this;
    }
  }

  function createWriteStream(path, options) {
    return new WriteStream(path, options);
  }

  // -----------------------------------------------------------------
  // `fs.watch` — the `FSWatcher` an extension gets back.
  //
  // Node's own `FSWatcher` is *not* an ES class: `fs.FSWatcher` is
  // `undefined`, its four prototype methods are enumerable, anonymous and
  // zero-arity, and the fifth own property is a `Symbol(kFSWatchStart)`.
  // A `class` body makes every one of those five non-enumerable and named
  // after its key, so the prototype is assembled with
  // `Object.defineProperty` and the exact shape node publishes is
  // reproduced (`tests/fs_watch.rs` records it from node v24.16.0).
  //
  // The events themselves are Rust's: `host_fs_watch_next` is awaited once
  // per event and this loop turns the JSON record into the
  // `(eventType, filename)` pair a listener receives. Nothing about the
  // kernel stream is visible here.
  // -----------------------------------------------------------------
  const WATCH_STATE = new WeakMap();

  /**
   * Free the watcher's kernel stream when the JS object is collected,
   * the same guard `WebSocket` uses: a watcher nobody closes would
   * otherwise keep a thread and a file descriptor for the life of the
   * runtime. The handle travels as the held value rather than the state
   * object, because holding the object would keep it alive and the
   * callback would never run.
   */
  const WATCH_RELEASER =
    typeof FinalizationRegistry === "function"
      ? new FinalizationRegistry((handle) => {
          try {
            __pi_node_call("fs.watch.release", { handle: handle });
          } catch (_error) {
            // A host that is already shutting down answers nothing; every
            // watcher it still holds is released by the store's own drop.
          }
        })
      : null;

  /** Node's `webidl.brandCheck` wording for a prototype method. */
  function watchBrandCheck() {
    const error = new TypeError("Illegal invocation");
    error.code = "ERR_INVALID_THIS";
    return error;
  }

  function watchState(self) {
    const state = WATCH_STATE.get(self);
    if (state === undefined) throw watchBrandCheck();
    return state;
  }

  /** A `{kind:"error", …}` record as the `Error` a listener receives. */
  function watchError(record) {
    const error = new Error(String(record.message));
    if (typeof record.code === "string") error.code = record.code;
    if (typeof record.syscall === "string") error.syscall = record.syscall;
    if (typeof record.path === "string" && record.path !== "") error.path = record.path;
    return error;
  }

  /**
   * The filename as node renders it: a `Buffer` under
   * `{ encoding: "buffer" }`, otherwise a string decoded with the
   * caller's encoding. The host sends the platform bytes base64-encoded
   * so neither conversion loses a non-UTF-8 name.
   */
  function watchFilename(state, encoded) {
    if (encoded === null || encoded === undefined) return null;
    const bytes = BufferCtor.from(encoded, "base64");
    return state.encoding === "buffer" ? bytes : bytes.toString(state.encoding);
  }

  /**
   * One `await host_fs_watch_next` loop per watcher.
   *
   * `closed` and `none` both mean "stop": the first is a watch JS closed,
   * the second a handle the store no longer has. Either way the `'close'`
   * event is emitted exactly once, and asynchronously — node's `close()`
   * returns before its `'close'` fires, because the handle is torn down
   * off the current tick.
   */
  async function pumpWatch(watcher, state) {
    for (;;) {
      let raw;
      try {
        raw = await globalThis.host_fs_watch_next(state.handle);
      } catch (_error) {
        break;
      }
      let event;
      try {
        event = typeof raw === "string" ? JSON.parse(raw) : raw;
      } catch (_error) {
        break;
      }
      if (event.kind === "change") {
        watcher.emit("change", event.eventType, watchFilename(state, event.filename));
        continue;
      }
      if (event.kind === "error") {
        watcher.emit("error", watchError(event));
        continue;
      }
      break;
    }
    if (!state.finished) {
      state.finished = true;
      watcher.emit("close");
    }
  }

  class FSWatcher extends Emitter {
    constructor(...args) {
      super();
      WATCH_STATE.set(this, args[0]);
    }
  }

  /**
   * Install one prototype method the way node builds it: anonymous
   * (`name` is `""`), zero-arity and *enumerable*, none of which a `class`
   * body produces.
   */
  function defineWatchMethod(target, key, fn) {
    Object.defineProperty(fn, "name", { value: "", configurable: true });
    Object.defineProperty(target, key, {
      value: fn,
      writable: true,
      enumerable: true,
      configurable: true,
    });
  }

  defineWatchMethod(FSWatcher.prototype, "start", function () {});
  defineWatchMethod(FSWatcher.prototype, "close", function () {
    const state = watchState(this);
    if (state.requested) return;
    state.requested = true;
    if (state.signal !== null && state.onAbort !== null) {
      state.signal.removeEventListener("abort", state.onAbort);
    }
    // The `'close'` event is the pump loop's to emit: tearing the handle
    // down here and emitting here would double it, and a watcher the
    // store already dropped answers `none` instead.
    __pi_node_call("fs.watch.close", { handle: state.handle });
  });
  defineWatchMethod(FSWatcher.prototype, "ref", function () {
    watchState(this);
    return this;
  });
  defineWatchMethod(FSWatcher.prototype, "unref", function () {
    watchState(this);
    return this;
  });
  // Node's internal starter, which `fs.watch` calls and an extension can
  // reach. It is a *different* function from `prototype.start` on node and
  // takes five parameters; both facts are observable, so both are copied.
  Object.defineProperty(FSWatcher.prototype, Symbol("kFSWatchStart"), {
    value: (function () {
      const starter = function (filename, persistent, recursive, context, signal) {
        void filename;
        void persistent;
        void recursive;
        void context;
        void signal;
      };
      Object.defineProperty(starter, "name", { value: "", configurable: true });
      return starter;
    })(),
    writable: true,
    enumerable: true,
    configurable: true,
  });

  /**
   * `fs.watch(path[, options][, listener])`.
   *
   * The validation order is node's and was measured rather than read:
   * `options`' type, then its `encoding`, then `options.signal`, then the
   * path, then the listener. `fs.watch(123, { encoding: "bogus" })` reports
   * the encoding, and `fs.watch(123, {}, 5)` reports the path — the two
   * orderings a spec reading would get backwards.
   */
  function watch(path, options, listener) {
    if (typeof options === "function") {
      listener = options;
      options = undefined;
    }
    if (options === undefined || options === null) options = {};
    if (typeof options === "string") options = { encoding: options };
    if (typeof options !== "object" || Array.isArray(options)) {
      throw invalidArgType(
        'The "options" argument must be one of type string or object. Received ' +
          describe(options),
      );
    }
    const encoding =
      options.encoding === undefined || options.encoding === null
        ? "utf8"
        : options.encoding;
    if (encoding !== "buffer" && !BufferCtor.isEncoding(encoding)) {
      throw invalidArgValue("encoding", encoding, "is invalid encoding");
    }
    const signal = options.signal;
    if (
      signal !== undefined &&
      !(typeof globalThis.AbortSignal === "function" && signal instanceof globalThis.AbortSignal)
    ) {
      throw invalidArgType(
        'The "options.signal" property must be an instance of AbortSignal. Received ' +
          describe(signal),
      );
    }
    if (
      typeof path !== "string" &&
      !BufferCtor.isBuffer(path) &&
      !(typeof globalThis.URL === "function" && path instanceof globalThis.URL)
    ) {
      throw invalidArgType(
        'The "path" argument must be of type string or an instance of Buffer or URL. Received ' +
          describe(path),
      );
    }
    if (listener !== undefined && typeof listener !== "function") {
      throw invalidArgType(
        'The "listener" argument must be of type function. Received ' + describe(listener),
      );
    }
    const opened = __pi_node_call("fs.watch", {
      path: String(path),
      recursive: Boolean(options.recursive),
    });
    const state = {
      handle: opened.handle,
      encoding: encoding,
      signal: signal === undefined ? null : signal,
      onAbort: null,
      requested: false,
      finished: false,
    };
    const watcher = new FSWatcher(state);
    if (WATCH_RELEASER !== null) WATCH_RELEASER.register(watcher, state.handle);
    if (listener !== undefined) watcher.on("change", listener);
    if (state.signal !== null) {
      state.onAbort = function () {
        watcher.close();
      };
      state.signal.addEventListener("abort", state.onAbort, { once: true });
    }
    void pumpWatch(watcher, state);
    return watcher;
  }

  // -- the polling watchers ---------------------------------------------------
  //
  // `fs.watch` is the kernel's; `fs.watchFile` is node's own **stat poll**,
  // and that is why it is a second mechanism rather than an alias:
  // it works on filesystems where the kernel watcher does not, at the cost of
  // an interval. `StatWatcher`'s documented default is 5007 ms, which is
  // preserved here — it is a number a caller reasons about, not an
  // implementation detail.
  const statWatchers = new Map();

  function statKey(path) {
    return String(path);
  }

  /** The comparison node makes: a changed `mtime` or `size` is a change. */
  function sameStat(left, right) {
    if (left === null || right === null) return false;
    return left.mtimeMs === right.mtimeMs && left.size === right.size;
  }

  function watchFile(filename, options, listener) {
    if (typeof options === "function") {
      listener = options;
      options = {};
    }
    if (options === null || options === undefined) options = {};
    if (typeof listener !== "function") {
      throw new TypeError('The "listener" argument must be of type function. Received ' + typeof listener);
    }
    const interval = options.interval === undefined ? 5007 : Number(options.interval);
    const key = statKey(filename);
    let entry = statWatchers.get(key);
    if (entry === undefined) {
      entry = { listeners: [], timer: null, previous: null };
      statWatchers.set(key, entry);
    }
    entry.listeners.push(listener);
    if (entry.timer === null) {
      // The first stat is the baseline, and it is taken now rather than on
      // the first tick so a change made between `watchFile` and the first
      // interval is still reported.
      try {
        entry.previous = statSync(filename);
      } catch (_error) {
        entry.previous = null;
      }
      entry.timer = globalThis.setInterval(() => {
        let current = null;
        try {
          current = statSync(filename);
        } catch (_error) {
          current = null;
        }
        if (sameStat(entry.previous, current)) return;
        const previous = entry.previous;
        entry.previous = current;
        for (const handler of entry.listeners.slice()) {
          try {
            handler(current, previous);
          } catch (_error) {
            // A throwing listener must not stop the watcher, which is what
            // node does: the interval keeps ticking and the next change is
            // still reported.
          }
        }
      }, Number.isFinite(interval) && interval > 0 ? interval : 5007);
    }
  }

  /**
   * `fs.unwatchFile(filename[, listener])`.
   *
   * With no listener it drops every watcher on that path; with one it drops
   * only that handler, and the interval stops once the last one is gone.
   * A path nobody is watching is not an error — node returns undefined.
   */
  function unwatchFile(filename, listener) {
    const key = statKey(filename);
    const entry = statWatchers.get(key);
    if (entry === undefined) return undefined;
    if (listener === undefined) {
      entry.listeners.length = 0;
    } else {
      entry.listeners = entry.listeners.filter((handler) => handler !== listener);
    }
    if (entry.listeners.length === 0) {
      if (entry.timer !== null) globalThis.clearInterval(entry.timer);
      statWatchers.delete(key);
    }
    return undefined;
  }

  const mod = {
    watchFile: watchFile,
    unwatchFile: unwatchFile,
    readFileSync: readFileSync,
    writeFileSync: writeFileSync,
    appendFileSync: appendFileSync,
    existsSync: existsSync,
    readdirSync: readdirSync,
    statSync: statSync,
    lstatSync: lstatSync,
    openSync: openSync,
    closeSync: closeSync,
    fstatSync: fstatSync,
    fsyncSync: fsyncSync,
    fdatasyncSync: fdatasyncSync,
    ftruncateSync: ftruncateSync,
    // The three P6i entries. `linkSync` sits with the link family below
    // rather than here; `truncateSync` and `fchmodSync` sit with the
    // descriptor entries they belong to, which is also where node's own
    // documentation groups them.
    truncateSync: truncateSync,
    fchmodSync: fchmodSync,
    readSync: readSync,
    writeSync: writeSync,
    read: read,
    write: write,
    mkdirSync: mkdirSync,
    rmSync: rmSync,
    unlinkSync: unlinkSync,
    rmdirSync: rmdirSync,
    renameSync: renameSync,
    copyFileSync: copyFileSync,
    // Plan P6j, beside `copyFileSync` because that is where node's own
    // documentation puts it and because the two share a name.
    cpSync: cpSync,
    realpathSync: realpathSync,
    accessSync: accessSync,
    globSync: globSync,
    chmodSync: chmodSync,
    utimesSync: utimesSync,
    mkdtempSync: mkdtempSync,
    watch: watch,
    createReadStream: createReadStream,
    ReadStream: ReadStream,
    createWriteStream: createWriteStream,
    WriteStream: WriteStream,
    readFile: callbackify(readFileSync, 3),
    writeFile: callbackify(writeFileSync, 4),
    appendFile: callbackify(appendFileSync, 4),
    readdir: callbackify(readdirSync, 3),
    stat: callbackify(statSync, 3),
    lstat: callbackify(lstatSync, 3),
    // Node's `fs.open(path, flags[, mode], callback)` hands the descriptor
    // to the callback, not to a promise — which is why these are
    // `callbackify` and not `promisify`, and why `fs/promises.open` below
    // is absent: on node it resolves to a `FileHandle` object, and
    // publishing a bare number there would be a promise that resolves to
    // something `FileHandle` callers cannot use.
    // `read` / `write` are registered directly rather than through
    // `callbackify`: `read`'s callback takes `(err, bytesRead, buffer)`
    // and `callbackify` forwards exactly one value, and `write`'s
    // trailing callback can sit in four different positions. Both carry
    // their own wrapper above.
    open: open,
    close: callbackify(closeSync, 2, 1),
    fstat: callbackify(fstatSync, 3, 1),
    fsync: callbackify(fsyncSync, 2, 2),
    fdatasync: callbackify(fdatasyncSync, 2, 2),
    ftruncate: callbackify(ftruncateSync, 3, 1),
    // Arity is node's, and it is not `fn.length + 1` in either case:
    // `fs.truncate(path[, len], cb)` reports **3** even though `len` is
    // optional, and `fs.fchmod(fd, mode, cb)` reports 3. Stated rather
    // than derived, for the same reason `fs.fsync` is stated above.
    truncate: callbackify(truncateSync, 3, 3),
    fchmod: callbackify(fchmodSync, 3, 3),
    mkdir: callbackify(mkdirSync, 3),
    rm: callbackify(rmSync, 3),
    unlink: callbackify(unlinkSync, 2),
    rmdir: callbackify(rmdirSync, 3),
    rename: callbackify(renameSync, 3),
    copyFile: callbackify(copyFileSync, 4),
    // Plan P6j. Spelled out rather than `callbackify`d, for two measured
    // reasons: the callback runs asynchronously even when the copy
    // finishes inside the call, and success passes **two** arguments
    // (`null, undefined`) where a failure passes one. `callbackify`
    // would hand back one in both cases.
    cp: cp,
    realpath: callbackify(realpathSync, 3),
    access: callbackify(accessSync, 3),
    // Node's `fs.glob` callback is invoked once per match when
    // `withFileTypes` is false and once with the array otherwise; this
    // host always calls it once with the whole array (recorded divergence).
    glob: callbackify(globSync, 3),
    chmod: callbackify(chmodSync, 3),
    utimes: callbackify(utimesSync, 4),
    mkdtemp: callbackify(mkdtempSync, 3),
    promises: promises,
    // The platform's own numbers, read off `libc` by the host; the prelude
    // used to publish seven transcribed ones.
    constants: constants,
    // The link family. `symlink` stores its target verbatim — a dangling
    // link, or one pointing out of scope, is a legal link — and
    // `readlink` returns that same string rather than a resolved path.
    symlinkSync: symlinkSync,
    symlink: symlink,
    readlinkSync: readlinkSync,
    readlink: readlink,
    // The hard link, which belongs to this family by name and to none of
    // it by behaviour: `symlink` stores its target verbatim and a
    // dangling one is legal, while `link` needs the source to exist and
    // shares its inode. `fs.link` reports **3** (`(existing, new, cb)`).
    linkSync: linkSync,
    link: callbackify(linkSync, 3, 3),
    // The `Stats` class itself, so `x instanceof fs.Stats` and
    // `Object.getPrototypeOf(x)` answer what they answer on node. Every
    // `stat` / `lstat` / `fstat` result above is an instance of it.
    Stats: deprecated,
    // `Dir` and its two constructors. `FileHandle` is deliberately
    // **not** here: node publishes no `fs.FileHandle` (measured on
    // v24.16.0 — `typeof fs.FileHandle === "undefined"`), so a host that
    // exported it would hand an extension a class where node hands it
    // `undefined`, and the extension would come to depend on it. The class
    // is reachable the way node makes it reachable: through `open()`.
    opendir: opendir,
    opendirSync: opendirSync,
    Dir: Dir,
  };
  mod.default = mod;
  // Deliberately not frozen — see the note above `globalThis.__pi_virtual_modules`.
  return mod;
})();

globalThis.__pi_virtual_modules["node:fs"] = __pi_fs_module;
globalThis.__pi_virtual_modules["fs"] = __pi_fs_module;
globalThis.__pi_virtual_modules["node:fs/promises"] = __pi_fs_module.promises;
globalThis.__pi_virtual_modules["fs/promises"] = __pi_fs_module.promises;
