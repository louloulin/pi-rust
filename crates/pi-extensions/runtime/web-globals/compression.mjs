// The Web Streams compression pair — `CompressionStream` and
// `DecompressionStream`.
//
// # Why this is a fragment and not Rust
//
// The bytes never touch this file's logic: the codec is the host's
// `zlib_stream` registry, reached through the same four imports
// (`host_zlib_stream_open` / `_write` / `_finish` / `_close`) the
// `node:zlib` fragment uses. What lives here is the *stream* half — a
// `TransformStream` subclass whose `readable` / `writable` are the pair
// node hands out, and whose `Symbol.toStringTag` is what a consumer
// feature-detects. Rust cannot be `instanceof TransformStream` without
// re-declaring the class the `stream` fragment already owns, so the class
// body belongs on this side. Same split, same reason as
// `zlib-stream-module.js`.
//
// # What node does, and what this reproduces
//
// Measured on node v24.16.0:
//
//   * `new CompressionStream("gzip") instanceof TransformStream` is
//     `true` — both classes genuinely extend `TransformStream` — so a
//     consumer that tests the prototype chain keeps working.
//   * `format` defaults to `"deflate"` when omitted or `undefined`; every
//     other value is stringified and checked against exactly three names,
//     and anything else raises `ERR_INVALID_ARG_VALUE` *before* a codec is
//     opened.
//   * output appears as writes happen (a one-byte write does not wait for
//     `close()`), which is why this drives the host's streaming handle per
//     chunk instead of buffering the body and compressing once at the end.
//     A one-shot version passes a round-trip test and still breaks a
//     `pipeThrough` into a reader that wants the first bytes early.
//
// # Divergences
//
// None a consumer can observe through the stream contract: the container
// bytes are the host codec's, which `node:zlib` already matches, and the
// errors are the host's `{code, message}` pair surfaced the way
// `zlib-stream-module.js` surfaces them (a plain `Error` carrying `code`).
//
// ---------------------------------------------------------------------------

(function installCompressionStreams() {
  // The stream half is the load-bearing dependency: without
  // `TransformStream` there is no class to extend, and a fragment that
  // published a look-alike would fail every `instanceof` an extension uses
  // to detect it. `stream.mjs` runs before this one (see the registry).
  if (typeof globalThis.TransformStream !== "function") return;
  // Without the host codec imports there is nothing to compress with.
  if (typeof globalThis.host_zlib_stream_open !== "function") return;

  const BASE64_ALPHABET =
    "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

  /**
   * A `Uint8Array` as base64.
   *
   * Hand-rolled rather than `Buffer.from(bytes).toString("base64")`: this
   * fragment runs before the virtual-module registry is published, so
   * `Buffer` is not reachable at install time, and base64 is the encoding
   * the host imports use because it survives a JS string boundary without a
   * per-byte JSON array.
   */
  function toBase64(bytes) {
    let out = "";
    let i = 0;
    for (; i + 2 < bytes.length; i += 3) {
      const n = (bytes[i] << 16) | (bytes[i + 1] << 8) | bytes[i + 2];
      out +=
        BASE64_ALPHABET[(n >> 18) & 63] +
        BASE64_ALPHABET[(n >> 12) & 63] +
        BASE64_ALPHABET[(n >> 6) & 63] +
        BASE64_ALPHABET[n & 63];
    }
    const rest = bytes.length - i;
    if (rest === 1) {
      const n = bytes[i] << 16;
      out += BASE64_ALPHABET[(n >> 18) & 63] + BASE64_ALPHABET[(n >> 12) & 63] + "==";
    } else if (rest === 2) {
      const n = (bytes[i] << 16) | (bytes[i + 1] << 8);
      out +=
        BASE64_ALPHABET[(n >> 18) & 63] +
        BASE64_ALPHABET[(n >> 12) & 63] +
        BASE64_ALPHABET[(n >> 6) & 63] +
        "=";
    }
    return out;
  }

  /** The reverse, into the `Uint8Array` a Web Streams reader hands out. */
  function fromBase64(text) {
    if (text.length === 0) return new Uint8Array(0);
    let padding = 0;
    if (text.charCodeAt(text.length - 1) === 61) padding++;
    if (text.length > 1 && text.charCodeAt(text.length - 2) === 61) padding++;
    const bytes = new Uint8Array((text.length / 4) * 3 - padding);
    let out = 0;
    let buffer = 0;
    let bits = 0;
    for (let i = 0; i < text.length; i++) {
      const value = BASE64_ALPHABET.indexOf(text[i]);
      if (value < 0) continue;
      buffer = (buffer << 6) | value;
      bits += 6;
      if (bits >= 8) {
        bits -= 8;
        bytes[out++] = (buffer >> bits) & 0xff;
      }
    }
    return bytes;
  }

  /** One host answer, as an object — the envelope every import uses. */
  function envelope(answer) {
    return typeof answer === "string" ? JSON.parse(answer) : answer;
  }

  /**
   * The error a `{ok: false}` answer describes.
   *
   * A codec error in node is a plain `Error` with `code` set — the shape
   * `zlib-stream-module.js` already builds — so an extension that branches
   * on `error.code === "Z_DATA_ERROR"` keeps working through a stream.
   */
  function codecError(envelope) {
    const error = new Error(envelope.message);
    error.code = envelope.code;
    return error;
  }

  /**
   * The bytes of a written chunk.
   *
   * A Web Streams writable takes `BufferSource` and nothing else: a string
   * is not decoded (that is `TextEncoderStream`'s job), so the rejection is
   * node's `ERR_INVALID_ARG_TYPE` rather than a silent `String(chunk)`.
   */
  function toBytes(chunk) {
    if (chunk instanceof ArrayBuffer) return new Uint8Array(chunk);
    if (ArrayBuffer.isView(chunk)) {
      return new Uint8Array(chunk.buffer, chunk.byteOffset, chunk.byteLength);
    }
    const error = new TypeError(
      'The "chunk" argument must be of type BufferSource. Received ' +
        (chunk === null ? "null" : typeof chunk),
    );
    error.code = "ERR_INVALID_ARG_TYPE";
    throw error;
  }

  /** `ERR_INVALID_ARG_VALUE`, built the way node builds it for `format`. */
  function invalidFormat(format) {
    const error = new TypeError(
      "The argument 'format' is invalid. Received " + JSON.stringify(format),
    );
    error.code = "ERR_INVALID_ARG_VALUE";
    return error;
  }

  /**
   * The three formats and the `zlib` constructor each maps to per direction.
   *
   * `deflate-raw` is a bare DEFLATE body, `deflate` the zlib wrapper (a
   * two-byte header and an Adler-32 trailer), `gzip` the gzip container.
   * The names on the right are the host's `zlib_stream::open` kinds — the
   * same ones `node:zlib` opens.
   */
  const FORMATS = {
    gzip: { compress: "createGzip", decompress: "createGunzip" },
    deflate: { compress: "createDeflate", decompress: "createInflate" },
    "deflate-raw": {
      compress: "createDeflateRaw",
      decompress: "createInflateRaw",
    },
  };

  /**
   * The `format` argument, validated as node validates it.
   *
   * `undefined` (an omitted argument) means `"deflate"`; every other value
   * is stringified first, so `new CompressionStream(null)` reports the
   * error for `"null"` and not for `null`.
   */
  function resolveFormat(format) {
    const name = format === undefined ? "deflate" : String(format);
    const entry = FORMATS[name];
    if (entry === undefined) throw invalidFormat(name);
    return entry;
  }

  /** Close a codec handle once, tolerating a host that is already gone. */
  function release(handle) {
    if (handle === null) return;
    try {
      globalThis.host_zlib_stream_close(handle);
    } catch (_error) {
      /* the host's registry died with the runtime; there is nothing to free */
    }
  }

  /**
   * The transformer both classes install.
   *
   * `start` opens the codec, so an unavailable backend fails at
   * construction where node fails it — not on the first write, which a
   * consumer may never make.
   *
   * The handle and the controller live in this closure because a
   * transformer has no other per-stream storage: `TransformStream` binds
   * `this` to the transformer object, and this factory makes a fresh one
   * per stream, so the closure *is* the per-stream state.
   */
  function createTransformer(kind) {
    let handle = null;
    // The controller is captured in `start` because this host's
    // `TransformStream` calls `flush` with no arguments (its close path is
    // `source.flush.call(source)`), while the spec passes the controller.
    // Reading the argument first and falling back to the captured one
    // keeps this correct under either call shape.
    let controller = null;

    return {
      start(given) {
        controller = given;
        const opened = envelope(
          globalThis.host_zlib_stream_open(JSON.stringify({ name: kind })),
        );
        if (!opened.ok) throw codecError(opened);
        handle = opened.value.handle;
      },
      transform(chunk) {
        if (handle === null) return;
        const answer = envelope(
          globalThis.host_zlib_stream_write(handle, toBase64(toBytes(chunk))),
        );
        if (!answer.ok) {
          // The handle is spent either way: a failed `transform` errors the
          // stream, so leaving the codec in the registry would leak it.
          const spent = handle;
          handle = null;
          release(spent);
          throw codecError(answer);
        }
        // An empty answer is not enqueued. A flushed encoder emits its
        // trailer on the *next* write, so "nothing came out" is a legal
        // answer to a legal chunk, and enqueuing a zero-length one would
        // make this stream observably chattier than node's.
        if (answer.value.base64 !== "") {
          controller.enqueue(fromBase64(answer.value.base64));
        }
      },
      flush(given) {
        const target = given === undefined ? controller : given;
        if (handle === null) return;
        const spent = handle;
        handle = null;
        const answer = envelope(globalThis.host_zlib_stream_finish(spent));
        release(spent);
        if (!answer.ok) {
          // A truncated stream fails at the end, where node fails it: the
          // trailer is the first place a gzip CRC or an Adler-32 can be
          // checked, which is why the error surfaces here and not on a
          // write.
          throw codecError(answer);
        }
        if (answer.value.base64 !== "") {
          target.enqueue(fromBase64(answer.value.base64));
        }
      },
    };
  }

  /**
   * The shared class body for both directions.
   *
   * `direction` picks the `zlib` name off the format table; everything
   * else — the argument gate, the prototype chain, `readable` / `writable`
   * — is identical, which is why node has one implementation with a switch
   * and this has one factory with a key.
   */
  function defineCodecStream(name, direction) {
    const CodecStream = class extends globalThis.TransformStream {
      constructor(format) {
        const entry = resolveFormat(format);
        super(createTransformer(entry[direction]));
      }
    };
    Object.defineProperty(CodecStream, "name", { value: name, configurable: true });
    Object.defineProperty(CodecStream.prototype, Symbol.toStringTag, {
      value: name,
      configurable: true,
    });
    return CodecStream;
  }

  const CompressionStream = defineCodecStream("CompressionStream", "compress");
  const DecompressionStream = defineCodecStream("DecompressionStream", "decompress");

  // Non-enumerable, like every other ambient class this host installs: a
  // `for…in` over `globalThis` on node does not list them, and an
  // extension that snapshots the global surface should see the same set.
  Object.defineProperty(globalThis, "CompressionStream", {
    value: CompressionStream,
    writable: true,
    configurable: true,
    enumerable: false,
  });
  Object.defineProperty(globalThis, "DecompressionStream", {
    value: DecompressionStream,
    writable: true,
    configurable: true,
    enumerable: false,
  });
})();
