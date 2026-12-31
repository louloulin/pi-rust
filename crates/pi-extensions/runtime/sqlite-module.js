// `node:sqlite` — the synchronous database API.
//
// # Where the work is
//
// The engine is Rust (`crate::sqlite` over `rusqlite`, the same bundled
// SQLite the session store uses), and the host ops carry JSON both ways.
// What lives here is the *object* layer: the `DatabaseSync` /
// `StatementSync` classes, the argument marshalling node's callers rely on
// (positional *or* named parameters, `Uint8Array` blobs), and the two
// setters — neither of which changes what this host does, and both of which
// must exist because a caller reads them back.
//
// # Divergences
//
//   * `iterate(...)` answers an array iterator, not a lazy cursor. The rows
//     are already materialised by the op, and a "lazy" iterator over a
//     materialised array would be a promise the host cannot keep; the
//     iteration protocol is the part a caller uses.
//   * `setReadBigInts(true)` is recorded and does **not** change the
//     returned numbers: integers cross as JSON numbers, which is exact up
//     to 2^53. A caller that sets it for a value beyond that would get a
//     rounded number rather than an error — recorded in
//     docs/NODE_BUILTINS.md as the one place this module is not exact.
//   * `createFunction` / `createSession` / `backup` are absent: they would
//     need a callback path into the engine from inside SQLite's own call,
//     which the JSON op boundary does not have.
//
// ---------------------------------------------------------------------------

const __pi_sqlite_module = (() => {
  const call = (op, args) => globalThis.__pi_node_call(op, args);

  /** A `Uint8Array` as the tagged blob form the op binds. */
  function toWire(value) {
    if (value instanceof Uint8Array) {
      return { $blob: Buffer.from(value).toString("base64") };
    }
    if (value instanceof ArrayBuffer) {
      return { $blob: Buffer.from(new Uint8Array(value)).toString("base64") };
    }
    if (ArrayBuffer.isView(value)) {
      return {
        $blob: Buffer.from(new Uint8Array(value.buffer, value.byteOffset, value.byteLength)).toString(
          "base64",
        ),
      };
    }
    if (typeof value === "bigint") {
      // The op carries integers as JSON numbers; a bigint in range is exact.
      return Number(value);
    }
    if (value === undefined || value === null) return null;
    return value;
  }

  /** A tagged blob back into the `Uint8Array` node answers with. */
  function fromWire(value) {
    if (
      value !== null &&
      typeof value === "object" &&
      !Array.isArray(value) &&
      typeof value.$blob === "string"
    ) {
      return new Uint8Array(Buffer.from(value.$blob, "base64"));
    }
    if (value !== null && typeof value === "object" && !Array.isArray(value)) {
      const out = {};
      for (const key of Object.keys(value)) out[key] = fromWire(value[key]);
      return out;
    }
    return value;
  }

  /**
   * The parameters of one statement call.
   *
   * Node's rule, and it is observable: a **single object** argument is the
   * named form, everything else is positional. That is why this cannot be a
   * spread-only `.apply` — `get({id: 1})` and `get(1)` are different
   * bindings of the same statement.
   */
  function parametersOf(args) {
    if (args.length === 1) {
      const only = args[0];
      if (only !== null && typeof only === "object" && !ArrayBuffer.isView(only) && !(only instanceof ArrayBuffer)) {
        const named = {};
        for (const key of Object.keys(only)) named[key] = toWire(only[key]);
        return named;
      }
    }
    return args.map(toWire);
  }

  class StatementSync {
    constructor(database, sql) {
      this._database = database;
      const prepared = call("sqlite.prepare", { handle: database._handle, sql: String(sql) });
      this._handle = prepared.statement;
      this._sourceSQL = String(sql);
      this._readBigInts = false;
      this._allowBareNamedParameters = true;
    }

    get sourceSQL() {
      return this._sourceSQL;
    }

    run(...args) {
      const answer = call("sqlite.query", {
        handle: this._database._handle,
        statement: this._handle,
        params: parametersOf(args),
        mode: "run",
      });
      return { changes: answer.changes, lastInsertRowid: answer.lastInsertRowid };
    }

    get(...args) {
      const answer = call("sqlite.query", {
        handle: this._database._handle,
        statement: this._handle,
        params: parametersOf(args),
        mode: "get",
      });
      // Node answers `undefined` for "no row", and the op's `null` is the
      // JSON spelling of the same thing — so it is translated here rather
      // than making every caller check for both.
      return answer.row === null ? undefined : fromWire(answer.row);
    }

    all(...args) {
      const answer = call("sqlite.query", {
        handle: this._database._handle,
        statement: this._handle,
        params: parametersOf(args),
        mode: "all",
      });
      return answer.rows.map(fromWire);
    }

    iterate(...args) {
      // Materialised, then iterated — see the module docs.
      const rows = this.all(...args);
      return rows[Symbol.iterator]();
    }

    setReadBigInts(enabled) {
      this._readBigInts = enabled === true;
    }

    setAllowBareNamedParameters(enabled) {
      this._allowBareNamedParameters = enabled !== false;
    }
  }
  Object.defineProperty(StatementSync.prototype, Symbol.toStringTag, {
    value: "StatementSync",
    configurable: true,
  });

  class DatabaseSync {
    constructor(path, options) {
      if (options !== undefined && options !== null && typeof options !== "object") {
        throw new TypeError(
          'The "options" argument must be of type object. Received ' + typeof options,
        );
      }
      // Node accepts a `path` that is a string, a Buffer or a URL. The op
      // takes the string; the other two forms are their string spelling.
      const location =
        path instanceof URL ? path.pathname : typeof path === "string" ? path : String(path);
      const opened = call("sqlite.open", { path: location });
      this._handle = opened.handle;
      this._closed = false;
      this._path = location;
    }

    get isOpen() {
      return !this._closed;
    }

    open() {
      if (!this._closed) return;
      const opened = call("sqlite.open", { path: this._path });
      this._handle = opened.handle;
      this._closed = false;
    }

    close() {
      if (this._closed) return;
      call("sqlite.close", { handle: this._handle });
      this._closed = true;
    }

    exec(sql) {
      call("sqlite.exec", { handle: this._handle, sql: String(sql) });
      return undefined;
    }

    prepare(sql) {
      return new StatementSync(this, sql);
    }
  }
  Object.defineProperty(DatabaseSync.prototype, Symbol.toStringTag, {
    value: "DatabaseSync",
    configurable: true,
  });

  const mod = { DatabaseSync: DatabaseSync, StatementSync: StatementSync };
  mod.default = mod;
  return mod;
})();

globalThis.__pi_virtual_modules["node:sqlite"] = __pi_sqlite_module;
globalThis.__pi_virtual_modules["sqlite"] = __pi_sqlite_module;
