// The Web Streams text pair — `TextEncoderStream` and
// `TextDecoderStream`.
//
// # Why this is a fragment
//
// Same reason as `compression.mjs`: the codec is already here
// (`TextEncoder` / `TextDecoder`, which `node:util` exports and the host
// installs), and what is missing is the *stream* half — a
// `TransformStream` subclass with the `encoding` / `fatal` / `ignoreBOM`
// shape a consumer reads. Rust cannot be `instanceof TransformStream`, so
// the class body belongs on this side.
//
// # What node does, and what this reproduces
//
// Measured on node v24.16.0:
//
//   * `encoding` on a `TextDecoderStream` is the *normalized* label the
//     underlying decoder reports — `new TextDecoderStream("utf8").encoding`
//     is `"utf-8"`, not the string that was passed. Delegating the getter
//     to the decoder is what keeps the two from disagreeing.
//   * the decoder is created once and kept: a multi-byte character split
//     across two written chunks decodes correctly, which only works if
//     `decode(chunk, {stream: true})` runs on the same instance for every
//     chunk and one final `decode()` runs at the end. A per-chunk decoder
//     would mangle every split sequence.
//   * a `TextEncoderStream` writable takes a string (`USVString`), and a
//     `TextDecoderStream` writable takes `BufferSource` and nothing else —
//     writing a string to it is node's `ERR_INVALID_ARG_TYPE`.
//   * both are `instanceof TransformStream` and both expose `readable` /
//     `writable`.
//
// # Divergences
//
// The `encoding` labels are the decoder's, so they are the set the host's
// `TextDecoder` accepts. An unknown label therefore raises whatever that
// constructor raises, which is the same `RangeError` node raises for an
// unsupported label.
//
// ---------------------------------------------------------------------------

(function installTextCodecStreams() {
  // The stream half first: without `TransformStream` there is no class to
  // extend, and a look-alike would fail every `instanceof` a consumer uses
  // to detect these. `stream.mjs` runs before this one (see the registry).
  if (typeof globalThis.TransformStream !== "function") return;
  // The codec half is deliberately *not* guarded here. `TextEncoder` /
  // `TextDecoder` are `node:util` globals, and the host publishes the
  // virtual-module registry *after* this list runs — so an install-time
  // `typeof` check would be false on every boot and the pair would never
  // install at all. Both are read inside the methods, once an extension is
  // actually streaming, which is the same lazy resolution
  // `webassembly.mjs` uses for `Buffer` (and for the same reason).

  /**
   * The bytes of a written chunk.
   *
   * A `TextDecoderStream`'s writable takes `BufferSource` and nothing else:
   * a string is not decoded here (that is the encoder's direction), so the
   * rejection is node's `ERR_INVALID_ARG_TYPE` rather than a silent
   * re-encoding of the string's characters.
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

  /**
   * The `{ fatal, ignoreBOM }` options, validated as node validates them.
   *
   * Both are Web IDL `boolean`s: any value is coerced, and `undefined`
   * means `false`. A non-object `options` is the `ERR_INVALID_ARG_TYPE`
   * node raises before the decoder is built.
   */
  function readOptions(options) {
    if (options === undefined || options === null) {
      return { fatal: false, ignoreBOM: false };
    }
    if (typeof options !== "object") {
      const error = new TypeError(
        'The "options" argument must be of type object. Received ' + typeof options,
      );
      error.code = "ERR_INVALID_ARG_TYPE";
      throw error;
    }
    return { fatal: Boolean(options.fatal), ignoreBOM: Boolean(options.ignoreBOM) };
  }

  /**
   * `TextEncoderStream`: strings in, UTF-8 bytes out.
   *
   * The encoder is stateless for UTF-8 (every string encodes on its own),
   * so one instance is enough and no `flush` work is left over.
   */
  const TextEncoderStream = class extends globalThis.TransformStream {
    constructor() {
      super({
        transform(chunk, controller) {
          // `USVString`, which is `String(chunk)`: node's writable converts
          // before the transformer sees it, and a lone surrogate becomes
          // U+FFFD exactly as it does there.
          controller.enqueue(new globalThis.TextEncoder().encode(String(chunk)));
        },
      });
    }

    get encoding() {
      return "utf-8";
    }
  };
  Object.defineProperty(TextEncoderStream.prototype, Symbol.toStringTag, {
    value: "TextEncoderStream",
    configurable: true,
  });

  /**
   * `TextDecoderStream`: bytes in, strings out, with the decoder's state
   * carried across chunks.
   *
   * The decoder lives under a private symbol rather than a `#field`: the
   * getters have to read the *same* decoder the transformer writes through,
   * and a symbol is the shape the rest of this host uses for exactly that
   * (`__pi_stream_slot`, `pi.wasm`), so it stays consistent with the
   * fragments around it and cannot collide with an extension's own key.
   *
   * One decoder per stream is what makes a split multi-byte character
   * decode correctly: every chunk goes through `decode(chunk, {stream:true})`
   * on the same instance, and one final `decode()` drains the remainder.
   */
  const DECODER = Symbol("pi.textDecoder");

  const TextDecoderStream = class extends globalThis.TransformStream {
    constructor(encoding, options) {
      const { fatal, ignoreBOM } = readOptions(options);
      // The label is passed through as given, so an unknown label raises the
      // `RangeError` node raises from the same constructor. An *omitted*
      // label is spelled `"utf-8"` rather than passed as `undefined`: this
      // engine's argument binding converts a passed-in `undefined` into a
      // value, and a decoder built that way reports no `encoding` at all
      // (measured — `new TextDecoder(undefined)` here is not
      // `new TextDecoder()`).
      const decoder =
        encoding === undefined
          ? new globalThis.TextDecoder("utf-8", { fatal, ignoreBOM })
          : new globalThis.TextDecoder(encoding, { fatal, ignoreBOM });
      // This host's `TransformStream` calls `flush` with no arguments (its
      // close path is `source.flush.call(source)`), while the spec passes
      // the controller. Capturing it in `start` and preferring the argument
      // keeps this correct under either call shape.
      let controller = null;
      super({
        start(given) {
          controller = given;
        },
        transform(chunk) {
          // `{stream: true}` is the whole point: it tells the decoder to
          // hold an incomplete trailing sequence for the next chunk instead
          // of replacing it with U+FFFD.
          const text = decoder.decode(toBytes(chunk), { stream: true });
          if (text !== "") controller.enqueue(text);
        },
        flush(given) {
          // The final call with no arguments drains whatever the last chunk
          // left pending. Under `fatal` this is also where a body that ends
          // mid-character raises — the failure node reports at the end, for
          // the same reason.
          const target = given === undefined ? controller : given;
          const text = decoder.decode();
          if (text !== "") target.enqueue(text);
        },
      });
      Object.defineProperty(this, DECODER, { value: decoder, configurable: true });
    }

    get encoding() {
      return this[DECODER].encoding;
    }

    get fatal() {
      return this[DECODER].fatal;
    }

    get ignoreBOM() {
      return this[DECODER].ignoreBOM;
    }
  };
  Object.defineProperty(TextDecoderStream.prototype, Symbol.toStringTag, {
    value: "TextDecoderStream",
    configurable: true,
  });

  // Non-enumerable, like every other ambient class this host installs.
  Object.defineProperty(globalThis, "TextEncoderStream", {
    value: TextEncoderStream,
    writable: true,
    configurable: true,
    enumerable: false,
  });
  Object.defineProperty(globalThis, "TextDecoderStream", {
    value: TextDecoderStream,
    writable: true,
    configurable: true,
    enumerable: false,
  });
})();
