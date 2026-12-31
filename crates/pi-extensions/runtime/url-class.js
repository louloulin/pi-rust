// The WHATWG `URL` and `URLSearchParams` classes, spliced into `node:url`'s
// install IIFE (see `runtime/builtins/url.rs`, which `include_str!`s this
// file the way `assert.rs` splices `assert-module.js`).
//
// What is here is the class identity and nothing else: the ten IDL getters,
// the nine setters, and the live `searchParams` coupling. Every parse, every
// serialization and every setter step is one `__pi_node_call` into
// `runtime/builtins/url_whatwg.rs`, where the `url` crate does the work.
//
// Why the classes are JavaScript at all: registering a Rust type as a JS
// class needs `unsafe`, and this crate is `#![forbid(unsafe_code)]`. That is
// the same boundary `buffer.rs`, `events.rs` and `stream.rs` draw, and the
// reason a "just make it a Rust class" version of this file is not an option.

  const urlCall = (op, args) => globalThis.__pi_node_call(op, args);

  function urlThrowShaped(err) {
    const code = err && typeof err.code === "string" ? err.code : null;
    if (code && code.indexOf("ERR_") === 0) {
      const shaped = new TypeError(err.message);
      shaped.code = code;
      throw shaped;
    }
    throw err;
  }

  // -- URLSearchParams ----------------------------------------------------
  //
  // The list is the state; parsing and serializing are ops, because both are
  // the form-urlencoded codec the `url` crate vendors. Everything else here is
  // list mechanics the standard defines over an ordered list of pairs.

  class URLSearchParams {
    constructor(init) {
      this.__entries = [];
      if (init === undefined || init === null) return;
      if (typeof init === "object" && typeof init[Symbol.iterator] === "function") {
        for (const entry of init) {
          if (entry === null || typeof entry !== "object") {
            throw new TypeError("URLSearchParams: sequence element is not an object");
          }
          this.append(String(entry[0]), String(entry[1]));
        }
        return;
      }
      if (typeof init === "object") {
        for (const key of Object.keys(init)) this.append(key, init[key]);
        return;
      }
      // "If init is a string and starts with U+003F (?), then remove the
      // first code point from init." The `?` belongs to the URL that carried
      // the query, not to the parameter list, so `new URLSearchParams("?a=1")`
      // is one entry and not a name of `?a`.
      const text = String(init);
      this.__entries = urlCall("url.whatwg.paramsParse", {
        text: text.startsWith("?") ? text.slice(1) : text,
      });
    }

    append(key, value) {
      this.__entries.push([String(key), String(value)]);
    }

    delete(name, value) {
      const key = String(name);
      // An explicit `undefined` is "not given", exactly as WebIDL reads it,
      // so it falls into the one-argument branch rather than matching the
      // string "undefined".
      if (arguments.length < 2 || value === undefined) {
        this.__entries = this.__entries.filter((entry) => entry[0] !== key);
        return;
      }
      // The two-argument form removes every pair matching *both* halves, not
      // every pair matching the name: `b=1&b=2&b=1` loses both `b=1`s and
      // keeps the `b=2`. The standard added the form in 2023 and node carries
      // it, and it is invisible on a list with no duplicates — which is why
      // the differential fixture leans on lists that have them.
      const wanted = String(value);
      this.__entries = this.__entries.filter(
        (entry) => entry[0] !== key || entry[1] !== wanted,
      );
    }

    get(name) {
      const key = String(name);
      for (const entry of this.__entries) if (entry[0] === key) return entry[1];
      return null;
    }

    getAll(name) {
      const key = String(name);
      return this.__entries.filter((entry) => entry[0] === key).map((entry) => entry[1]);
    }

    has(name, value) {
      const key = String(name);
      if (arguments.length < 2) return this.__entries.some((entry) => entry[0] === key);
      const wanted = String(value);
      return this.__entries.some((entry) => entry[0] === key && entry[1] === wanted);
    }

    set(name, value) {
      const key = String(name);
      const text = String(value);
      let replaced = false;
      const next = [];
      for (const entry of this.__entries) {
        if (entry[0] !== key) {
          next.push(entry);
        } else if (!replaced) {
          next.push([key, text]);
          replaced = true;
        }
      }
      if (!replaced) next.push([key, text]);
      this.__entries = next;
    }

    // The standard sorts by UTF-16 code unit on the name, which is exactly
    // what the default comparison on JS strings is.
    sort() {
      this.__entries = this.__entries
        .slice()
        .sort((left, right) => (left[0] < right[0] ? -1 : left[0] > right[0] ? 1 : 0));
    }

    get size() {
      return this.__entries.length;
    }

    *entries() {
      for (const entry of this.__entries.slice()) yield [entry[0], entry[1]];
    }

    *keys() {
      for (const entry of this.__entries.slice()) yield entry[0];
    }

    *values() {
      for (const entry of this.__entries.slice()) yield entry[1];
    }

    forEach(callback, thisArg) {
      for (const entry of this.__entries.slice()) {
        callback.call(thisArg, entry[1], entry[0], this);
      }
    }

    toString() {
      return urlCall("url.whatwg.paramsSerialize", { entries: this.__entries });
    }
  }
  Object.defineProperty(URLSearchParams.prototype, Symbol.toStringTag, {
    value: "URLSearchParams",
    configurable: true,
  });
  Object.defineProperty(URLSearchParams.prototype, Symbol.iterator, {
    value: URLSearchParams.prototype.entries,
    configurable: true,
    writable: true,
  });

  // -- URL ----------------------------------------------------------------

  const GETTERS = [
    "href", "origin", "protocol", "username", "password",
    "host", "hostname", "port", "pathname", "search", "hash",
  ];

  class URL {
    constructor(input, base) {
      this.__record = parseRecord(input, base);
      this.__searchParams = null;
    }

    get href() { return this.__record.href; }
    set href(value) { this.__record = parseRecord(String(value)); this.__searchParams = null; }
    get origin() { return this.__record.origin; }
    get protocol() { return this.__record.protocol; }
    set protocol(value) { this.__assign("protocol", value); }
    get username() { return this.__record.username; }
    set username(value) { this.__assign("username", value); }
    get password() { return this.__record.password; }
    set password(value) { this.__assign("password", value); }
    get host() { return this.__record.host; }
    set host(value) { this.__assign("host", value); }
    get hostname() { return this.__record.hostname; }
    set hostname(value) { this.__assign("hostname", value); }
    get port() { return this.__record.port; }
    set port(value) { this.__assign("port", value); }
    get pathname() { return this.__record.pathname; }
    set pathname(value) { this.__assign("pathname", value); }
    get search() { return this.__record.search; }
    set search(value) { this.__assign("search", value); }
    get hash() { return this.__record.hash; }
    set hash(value) { this.__assign("hash", value); }

    get searchParams() {
      if (this.__searchParams === null) this.__searchParams = liveSearchParams(this);
      return this.__searchParams;
    }

    toString() { return this.__record.href; }
    toJSON() { return this.__record.href; }

    static canParse(input, base) {
      try {
        parseRecord(String(input), base === undefined ? undefined : String(base));
        return true;
      } catch (_error) {
        return false;
      }
    }

    static parse(input, base) {
      let record;
      try {
        record = parseRecord(String(input), base === undefined ? undefined : String(base));
      } catch (_error) {
        return null;
      }
      const url = Object.create(URL.prototype);
      url.__record = record;
      url.__searchParams = null;
      return url;
    }
  }
  Object.defineProperty(URL.prototype, Symbol.toStringTag, {
    value: "URL",
    configurable: true,
  });

  function parseRecord(input, base) {
    if (input === null || input === undefined) {
      throw new TypeError("Invalid URL");
    }
    try {
      return urlCall("url.whatwg.parse", {
        input: String(input),
        base: base === undefined || base === null ? null : String(base),
      });
    } catch (err) {
      urlThrowShaped(err);
    }
  }

  function assign(url, field, value) {
    const record = urlCall("url.whatwg.set", {
      href: url.__record.href,
      field: field,
      value: String(value),
    });
    url.__record = record;
    url.__searchParams = null;
  }
  URL.prototype.__assign = function (field, value) { assign(this, field, value); };

  /** A `searchParams` view that writes every mutation back into the record,
   *  so `url.searchParams.set("a", "1")` shows up in `url.href`. */
  function liveSearchParams(url) {
    const params = new URLSearchParams(url.__record.search.replace(/^\?/, ""));
    const sync = () => {
      url.__record = urlCall("url.whatwg.set", {
        href: url.__record.href,
        field: "search",
        value: params.toString(),
      });
    };
    for (const name of ["append", "delete", "set", "sort"]) {
      const original = params[name];
      params[name] = function () {
        const result = original.apply(params, arguments);
        sync();
        return result;
      };
    }
    return params;
  }

  // Node guards both with `typeof === "undefined"`, and so does this host:
  // a future engine that grows a real `URL` should win.
  if (typeof globalThis.URL === "undefined") globalThis.URL = URL;
  if (typeof globalThis.URLSearchParams === "undefined") {
    globalThis.URLSearchParams = URLSearchParams;
  }

  // Read the module object out of the registry rather than off a `mod` the
  // sibling fragment declared: this file is spliced into that IIFE, so
  // reusing its name would be a redeclaration, and depending on it would
  // make the two files fail together.
  const urlModule = globalThis.__pi_virtual_modules["node:url"];
  urlModule.URL = URL;
  urlModule.URLSearchParams = URLSearchParams;
