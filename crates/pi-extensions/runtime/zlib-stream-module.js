// `node:zlib`'s streaming half: the eleven `Transform`s Node publishes.
//
// Why a fragment and not more Rust: a `Transform` is a class with a live
// prototype chain, an `EventEmitter` base, and three hooks the host calls
// back into. The JSON bridge cannot carry any of that — this is the same
// conclusion `node:stream` and `node:net` reached, and for the same reason.
// What *is* Rust is the part that has to be: the codec state. A deflate
// block can be split across any two `write` calls, so the decoder has to be
// one decoder fed repeatedly, which is a resource with a lifetime rather
// than a function call. So the split is the one `node:net` uses — the
// handle and the codec live in `src/zlib_stream.rs`, the class body lives
// here, and the bytes cross as base64.

const Transform = globalThis.__pi_virtual_modules["node:stream"].Transform;
const BufferCtor = globalThis.__pi_virtual_modules["node:buffer"].Buffer;
const mod = globalThis.__pi_virtual_modules["node:zlib"];

// Reused, not re-derived — see the note on `__pi_compressionLevel` in the
// synchronous half. `Object.defineProperty` made it non-enumerable there,
// so reading it here cannot add a name to `Object.keys(zlib)`.
const compressionLevel = mod.__pi_compressionLevel;

/**
 * One of the four host imports, or a diagnosis of a host that shipped
 * without it. The message names the import rather than reporting
 * "undefined is not a function", because the first is a diagnosis and the
 * second is a puzzle.
 */
function hostImport(which) {
  const fn = globalThis[which];
  if (typeof fn !== "function") {
    throw new Error("the pi extension host did not install " + which);
  }
  return fn;
}

/**
 * The codec error the host's `{ok: false}` envelope describes.
 *
 * `code` is the contract, not decoration: `Z_BUF_ERROR` means the input
 * ended before the stream did and `Z_DATA_ERROR` that the bytes were wrong,
 * and an extension tells them apart by branching on exactly that field. A
 * `zlib` error in Node is a plain `Error` with `code` and `message` set and
 * nothing else, so the shape needs nothing added to it.
 */
function codecError(envelope) {
  const error = new Error(envelope.message);
  error.code = envelope.code;
  return error;
}

/**
 * One host answer, as an object.
 *
 * The parse happens *here* rather than in Rust for the reason the `net`
 * fragment gives: a malformed envelope should raise the `SyntaxError` from
 * `JSON.parse` and not an error invented to look like it. The host answers
 * with a string because that is the one shape every import in this host
 * uses, and it is the one shape a Rust `Func` can return without the
 * conversion costing anything on the other side.
 */
function envelope(answer) {
  return typeof answer === "string" ? JSON.parse(answer) : answer;
}

/** The host's answer, or the error it describes. */
function unwrap(answer) {
  const parsed = envelope(answer);
  if (parsed.ok) return parsed.value;
  throw codecError(parsed);
}

/** Bytes back out of the host, as a `Buffer` — a `Transform` pushes those. */
function toBuffer(base64) {
  return BufferCtor.from(base64, "base64");
}

/**
 * The bytes of a chunk, whatever the stream handed `_transform`.
 *
 * A `writable` normally decodes strings to `Buffer` before calling
 * `_transform`, but `decodeStrings: false` and `objectMode: true` are both
 * accepted by `node:stream`, and a `zlib` stream inherits them. A string
 * chunk is the case that has to work: Node's codec streams take it, and an
 * extension that pipes `{ encoding: "utf8" }` into one is not doing anything
 * unusual.
 */
function chunkBytes(chunk, encoding) {
  if (typeof chunk === "string") return BufferCtor.from(chunk, encoding || "utf8");
  if (BufferCtor.isBuffer(chunk)) return chunk;
  if (ArrayBuffer.isView(chunk)) {
    return BufferCtor.from(chunk.buffer, chunk.byteOffset, chunk.byteLength);
  }
  if (chunk instanceof ArrayBuffer) return BufferCtor.from(chunk);
  // Node's gate is the `Buffer.from` one, which rejects a plain Array and
  // a number. The host's own message names the argument, so the same text
  // is reproduced here rather than letting `JSON.stringify` fail on it.
  const error = new TypeError(
    "The \"chunk\" argument must be of type string or an instance of Buffer, " +
      "TypedArray, or DataView. Received " + typeof chunk,
  );
  error.code = "ERR_INVALID_ARG_TYPE";
  throw error;
}

/**
 * The class every zlib `Transform` is.
 *
 * Node's hierarchy is `Zlib extends Transform` with the concrete codecs as
 * one-line subclasses, and it is kept here rather than flattened because a
 * caller can observe it: `createGunzip() instanceof zlib.Zlib` is true on
 * Node, and extension code uses exactly that to recognise a codec stream
 * without naming a codec.
 *
 * The per-class difference is a *name*, not behaviour — `createGzip` and
 * `createGunzip` differ only in which word they are — so the name is the
 * only thing the constructor has to send the host. That is also why the
 * host keeps one table rather than a container lookup and a direction
 * lookup: the two facts come from one name, so they are read from one
 * place.
 */
class Zlib extends Transform {
  constructor(kind, options) {
    // Node's own gate: a non-object, non-null options argument is a
    // TypeError, and it is raised before any stream is created.
    if (options !== undefined && options !== null && typeof options !== "object") {
      const error = new TypeError(
        'The "options" argument must be of type object. Received ' + typeof options,
      );
      error.code = "ERR_INVALID_ARG_TYPE";
      throw error;
    }
    super(options);
    const opened = unwrap(
      hostImport("host_zlib_stream_open")(
        JSON.stringify({
          name: kind,
          level: compressionLevel(options),
          maxOutputLength: maxOutputLength(options),
        }),
      ),
    );
    // The handle is a host-side resource, so it is kept off the prototype
    // chain and off any enumerable key: `Object.keys(stream)` on Node is
    // empty, and a private name here is what keeps it that way.
    this.__pi_handle = opened.handle;
  }

  /**
   * One chunk in, whatever it decoded to out.
   *
   * The bytes are pushed by returning them as the callback's second
   * argument, which is how a `Transform` reports output; there is no
   * `push` here because the `stream` half owns the readable side.
   */
  _transform(chunk, encoding, callback) {
    let handle;
    let bytes;
    try {
      handle = this.__pi_handle;
      bytes = chunkBytes(chunk, encoding);
    } catch (error) {
      callback(error);
      return;
    }
    if (handle === null) {
      // A chunk arriving after `destroy()`. Measured on node v24.16.0:
      // `s.destroy(); s.write(chunk)` returns `false` and leaves
      // `s.errored` as `null` — it neither throws nor errors the stream.
      // Raising `ERR_STREAM_DESTROYED` here would be a stricter host than
      // the one an extension was written against, and a stricter host is a
      // compatibility break: code that tears a stream down early and keeps
      // writing works on Node and would break here.
      callback(null);
      return;
    }
    let answer;
    try {
      answer = envelope(hostImport("host_zlib_stream_write")(handle, bytes.toString("base64")));
    } catch (error) {
      callback(error);
      return;
    }
    if (!answer.ok) {
      // The handle is spent either way: a failed `_transform` destroys the
      // stream, so leaving the codec in the registry would leak it.
      this.__pi_handle = null;
      callback(codecError(answer));
      return;
    }
    // An empty chunk is not pushed. `push(Buffer.alloc(0))` is legal and
    // most consumers ignore it, but a `Transform` that emits one per
    // zero-byte write is observably chattier than Node's.
    callback(null, answer.value.base64 === "" ? undefined : toBuffer(answer.value.base64));
  }

  /**
   * End the stream: the encoder's trailer, or the last of the decoder's
   * output.
   *
   * This is the only point at which an incomplete input is detectable. A
   * deflate stream that has been fed half its bytes looks exactly like one
   * that is between chunks, so the host can only answer `Z_BUF_ERROR` here
   * — which is what Node does, and what an extension that branches on
   * `Z_BUF_ERROR` to mean "feed me more" depends on.
   */
  _flush(callback) {
    const handle = this.__pi_handle;
    // `null` means `_flush` already ran, or `destroy()` got here first.
    // Node answers a second `_flush` with the stream's own error rather
    // than a second set of bytes, and the handle is already gone, so the
    // host would answer `Z_STREAM_ERROR` — the same thing, without a
    // pointless round trip.
    if (handle === null) {
      callback(null);
      return;
    }
    this.__pi_handle = null;
    let answer;
    try {
      answer = envelope(hostImport("host_zlib_stream_finish")(handle));
    } catch (error) {
      callback(error);
      return;
    }
    if (!answer.ok) {
      callback(codecError(answer));
      return;
    }
    callback(null, answer.value.base64 === "" ? undefined : toBuffer(answer.value.base64));
  }

  /**
   * Release the host-side codec.
   *
   * This is the seam `node:stream` provides for exactly this — see
   * `__pi_on_destroy` there — rather than Node's `_destroy`, which this
   * host's `Duplex` does not call. It runs on every path out of a stream,
   * so the registry cannot outlive the `Transform` that owns the handle: a
   * `destroy()` on a half-fed stream, an `error`, and a clean `end()` all
   * land here.
   */
  __pi_on_destroy() {
    const handle = this.__pi_handle;
    if (handle === null || handle === undefined) return;
    this.__pi_handle = null;
    // Best effort by construction. A stream is being torn down and the
    // only thing left to do with the codec is to stop holding it; there is
    // no caller left to hand a failure to, and refusing to finish the
    // teardown over a failed release would leak more than it saves.
    try {
      hostImport("host_zlib_stream_close")(handle);
    } catch (_error) {
      /* the host is already gone; the registry went with it */
    }
  }
}

/**
 * Node's `maxOutputLength`, validated exactly as Node validates it and then
 * read.
 *
 * The ceiling itself is enforced in the host, where the bytes are: DEFLATE's
 * ratio is bounded only by its 32 KiB window, so a few hundred input bytes
 * can legally expand past a gigabyte and the check has to happen as the
 * output is produced rather than after it has been buffered.
 *
 * The validation is Node's, not a tidier version of it. Measured against
 * v24.16.0:
 *
 * * the range test is two comparisons, `limit < 1 || limit > 2^53 - 1`, and
 *   nothing else — so `NaN` and `1.5` are **accepted**. `NaN` fails both
 *   comparisons, so it slips through; a `Number.isSafeInteger` guard, which
 *   is what this used to ask, rejects both and diverges from Node on two
 *   rows of the differential;
 * * a non-finite value is refused separately, with Node's other message;
 * * `undefined` is "not set" rather than a type error, because the option is
 *   read with `!= null` upstream.
 */
function maxOutputLength(options) {
  if (options === undefined || options === null || typeof options !== "object") return null;
  const limit = options.maxOutputLength;
  if (limit === undefined) return null;
  if (typeof limit !== "number") {
    const error = new TypeError(
      'The "options.maxOutputLength" property must be of type number. Received ' +
        describeReceived(limit),
    );
    error.code = "ERR_INVALID_ARG_TYPE";
    throw error;
  }
  // `Number.isFinite` would catch `NaN` too, and Node lets `NaN` through:
  // its own test is the two comparisons below, and `NaN` fails both. Only
  // the two infinities are named separately.
  if (limit === Infinity || limit === -Infinity) {
    const error = new RangeError(
      'The value of "options.maxOutputLength" is out of range. It must be a finite ' +
        "number. Received " + String(limit),
    );
    error.code = "ERR_OUT_OF_RANGE";
    throw error;
  }
  if (limit < 1 || limit > MAX_MAX_OUTPUT_LENGTH) {
    const error = new RangeError(
      'The value of "options.maxOutputLength" is out of range. It must be >= 1 and <= ' +
        MAX_MAX_OUTPUT_LENGTH +
        ". Received " +
        String(limit),
    );
    error.code = "ERR_OUT_OF_RANGE";
    throw error;
  }
  return limit;
}

/** `2 ** 53 - 1`, the ceiling Node names in the range message. */
const MAX_MAX_OUTPUT_LENGTH = 9007199254740991;

/**
 * The "Received …" clause of Node's `ERR_INVALID_ARG_TYPE`, which is its
 * value renderer rather than a bare `typeof`.
 *
 * Measured against v24.16.0: a primitive is named with its type and its
 * value (`type string ('1024')`, `type boolean (true)`, `type bigint (1n)`,
 * `type symbol (Symbol(s))`), `null` stands alone, a function is `function`
 * plus its name, and anything else is `an instance of <Constructor>`.
 */
function describeReceived(value) {
  switch (typeof value) {
    case "string":
      return "type string ('" + value + "')";
    case "boolean":
    case "bigint":
    case "symbol":
      return "type " + typeof value + " (" + String(value) + ")";
    case "function": {
      const name = value.name;
      return name ? "function " + name : "function ";
    }
    case "object":
      if (value === null) return "null";
      return "an instance of " + value.constructor.name;
    default:
      return String(value);
  }
}

/**
 * The concrete codecs.
 *
 * Eleven one-line subclasses, because that is what Node has: the container
 * and the direction are the only things that differ between them, and both
 * are already decided by the name the base class is given. Writing eleven
 * classes that each open a host handle and hand it up is the shape Node
 * uses, and it is what makes `Gunzip.prototype instanceof Zlib` true.
 */
class Gzip extends Zlib {
  constructor(options) {
    super("createGzip", options);
  }
}
class Gunzip extends Zlib {
  constructor(options) {
    super("createGunzip", options);
  }
}
class Deflate extends Zlib {
  constructor(options) {
    super("createDeflate", options);
  }
}
class Inflate extends Zlib {
  constructor(options) {
    super("createInflate", options);
  }
}
class DeflateRaw extends Zlib {
  constructor(options) {
    super("createDeflateRaw", options);
  }
}
class InflateRaw extends Zlib {
  constructor(options) {
    super("createInflateRaw", options);
  }
}
class Unzip extends Zlib {
  constructor(options) {
    super("createUnzip", options);
  }
}

/**
 * The `create*` names, which are factories and not the classes.
 *
 * Measured on node v24.16.0: `zlib.createGunzip !== zlib.Gunzip`, and
 * `createGunzip.toString()` is `function(options) { return new ctor(options); }`.
 * So a stream is `instanceof zlib.Gunzip` but *not*
 * `instanceof zlib.createGunzip` — a factory function's prototype is not in
 * the chain. Publishing the class under both names would pass the first
 * check and quietly fail the second, so the factories are written out.
 */
// -- the buffered codecs ------------------------------------------------------
//
// `createBrotliDecompress()` and the zstd pair have no incremental handle in
// this host: the Brotli and zstd codecs are reached through the *one-shot*
// `zlib.brotliDecompress` / `zlib.zstdDecompress` ops, not through the
// per-kind handle registry the zlib family uses. So this class buffers and
// answers on `_flush`.
//
// That is a real divergence and it is bounded: a consumer that pipes a whole
// body through and reads the result — which is the shape every caller in the
// corpus uses — sees exactly the bytes the one-shot op produces. A consumer
// that wants the first bytes *before* the writer closes waits until then. The
// alternative was refusing the names, which is what the host did before, and
// a refused name fails a package at link time.
class BufferedCodec extends Transform {
  constructor(operation) {
    super();
    this.__pi_operation = operation;
    this.__pi_pending = [];
  }

  _transform(chunk, encoding, callback) {
    try {
      this.__pi_pending.push(chunkBytes(chunk, encoding));
    } catch (error) {
      callback(error);
      return;
    }
    callback(null);
  }

  _flush(callback) {
    let input;
    try {
      input = BufferCtor.concat(this.__pi_pending);
    } catch (error) {
      callback(error);
      return;
    }
    this.__pi_pending = [];
    let answer;
    try {
      answer = globalThis.__pi_node_call(this.__pi_operation, {
        base64: input.toString("base64"),
      });
    } catch (error) {
      callback(error);
      return;
    }
    const bytes = BufferCtor.from(answer.base64, "base64");
    callback(null, bytes.length === 0 ? undefined : bytes);
  }
}

class BrotliCompress extends BufferedCodec {
  constructor() {
    super("zlib.brotliCompress");
  }
}
class BrotliDecompress extends BufferedCodec {
  constructor() {
    super("zlib.brotliDecompress");
  }
}
class ZstdCompress extends BufferedCodec {
  constructor() {
    super("zlib.zstdCompress");
  }
}
class ZstdDecompress extends BufferedCodec {
  constructor() {
    super("zlib.zstdDecompress");
  }
}

const FACTORIES = {
  createGzip: Gzip,
  createGunzip: Gunzip,
  createDeflate: Deflate,
  createInflate: Inflate,
  createDeflateRaw: DeflateRaw,
  createInflateRaw: InflateRaw,
  createBrotliCompress: BrotliCompress,
  createBrotliDecompress: BrotliDecompress,
  createZstdCompress: ZstdCompress,
  createZstdDecompress: ZstdDecompress,
  createUnzip: Unzip,
};

// `Zlib` is deliberately absent. Node keeps the base class internal —
// `Object.keys(zlib)` has no `Zlib` and `require("node:zlib").Zlib` is
// `undefined` — while the prototype chain still passes through it, which is
// the part a caller can observe:
// `Object.getPrototypeOf(zlib.Gunzip.prototype).constructor.name` is
// `"Zlib"`. So the class exists here and is simply not published.
//
// Published in Node's own key order, because `Object.keys(zlib)` is
// something extensions read.
const streaming = {
  Deflate: Deflate,
  DeflateRaw: DeflateRaw,
  Gunzip: Gunzip,
  Gzip: Gzip,
  Inflate: Inflate,
  InflateRaw: InflateRaw,
  BrotliCompress: BrotliCompress,
  BrotliDecompress: BrotliDecompress,
  ZstdCompress: ZstdCompress,
  ZstdDecompress: ZstdDecompress,
  Unzip: Unzip,
};
for (const name in FACTORIES) {
  const Codec = FACTORIES[name];
  streaming[name] = function (options) {
    return new Codec(options);
  };
}
// Node publishes each codec's constructor *and* two factory spellings: the
// `create*` one and the bare one (`zlib.gzip()` is a stream, `zlib.Gzip` is
// the class, and `zlib.createGzip !== zlib.Gzip`). The bare spellings are
// what the corpus calls, so they are factories here too — a caller that
// writes `pipeline(readable, zlib.gzip(), writable)` gets a stream, not a
// constructor it has to `new`.
const ALIAS_FACTORIES = {
  brotliCompress: BrotliCompress,
  brotliDecompress: BrotliDecompress,
  zstdCompress: ZstdCompress,
  zstdDecompress: ZstdDecompress,
  deflate: Deflate,
  deflateRaw: DeflateRaw,
  gzip: Gzip,
  gunzip: Gunzip,
  inflate: Inflate,
  inflateRaw: InflateRaw,
  unzip: Unzip,
};
for (const name in ALIAS_FACTORIES) {
  const Codec = ALIAS_FACTORIES[name];
  streaming[name] = function (options) {
    return new Codec(options);
  };
}
for (const name in streaming) mod[name] = streaming[name];
