// Probe: `node:buffer`'s published shape, its argument gate, and every
// codec round-trip — including the ill-formed UTF-8 sequences a
// hand-written decoder gets wrong. Runs verbatim in the host and under
// node; the recording is fixtures/buffer_node.json.
import bufferModule, { Buffer } from "node:buffer";
import zlib from "node:zlib";

const out = {};
const cap = (fn) => {
  try {
    return { ok: true, value: fn() };
  } catch (e) {
    return { ok: false, name: e.name, code: e.code, message: e.message };
  }
};
const hex = (b) => Buffer.from(b).toString("hex");
const NUL = String.fromCharCode(0);

// -- shape -----------------------------------------------------------------
const B = Buffer.from("ab");
out.shape = {
  keys: Object.keys(Buffer).sort().join(","),
  default_is_module: Buffer === Buffer,
  isBufferOnProto: typeof Buffer.isBuffer,
  alloc: typeof Buffer.alloc,
  allocUnsafe: typeof Buffer.allocUnsafe,
  slowBufferIsBuffer: Buffer.SlowBuffer === Buffer,
  module_keys: Object.keys(bufferModule).sort().join(","),
  default_is_module: bufferModule.default === bufferModule,
  default_is_buffer: bufferModule.default === Buffer,
  slow_buffer_is_buffer: bufferModule.SlowBuffer === Buffer,
  module_constants: Object.keys(bufferModule.constants || {}).sort().map((k) => k + "=" + bufferModule.constants[k]).join(","),
  buffer_constants: typeof Buffer.constants,
  statics: ["alloc", "allocUnsafe", "allocUnsafeSlow", "byteLength", "compare", "concat", "copyBytesFrom", "from", "isBuffer", "isEncoding", "of", "poolSize"].map((n) => n + ":" + typeof Buffer[n]).join(","),
  prototype: Object.getOwnPropertyNames(Buffer.prototype).sort().join(","),
  instance_is_uint8: B instanceof Uint8Array,
  instance_name: B.constructor.name,
  byte_length: B.length,
  own_keys: Object.keys(B).join(","),
  tostring_tag: Object.prototype.toString.call(B),
  json: JSON.stringify(B),
  numeric_surface: [
    "readUInt8", "readUInt16LE", "readUInt16BE", "readUInt32LE", "readUInt32BE",
    "readInt8", "readInt16LE", "readInt32BE", "readFloatLE", "readDoubleBE",
    "writeUInt8", "writeUInt16LE", "writeUInt32BE", "writeInt32LE", "writeFloatBE",
    "readBigUInt64LE", "writeBigInt64BE",
  ].map((n) => n + ":" + typeof B[n]).join(","),
};

// -- the byte-argument gate -------------------------------------------------
// `Buffer.from` is the one place Node's accepted types are subtle: a
// plain Array is fine here, unlike in `node:zlib`.
out.from = {};
const VALUES = {
  string: "hello",
  emptyString: "",
  array: [1, 2, 3],
  emptyArray: [],
  arrayLike: { length: 3, 0: 9, 1: 8, 2: 7 },
  object: {},
  null: null,
  undefined: undefined,
  number: 42,
  bool: true,
  buffer: Buffer.from([1, 2, 3]),
  uint8: new Uint8Array([1, 2, 3]),
  int8: new Int8Array([-1, 2, 3]),
  uint16: new Uint16Array([0x0201]),
  float64: new Float64Array([1.5]),
  dataView: new DataView(new Uint8Array([4, 5, 6]).buffer),
  arrayBuffer: new Uint8Array([7, 8, 9]).buffer,
  sliced: new Uint8Array([1, 2, 3, 4, 5]).subarray(1, 4),
};
for (const [name, value] of Object.entries(VALUES)) {
  out.from[name] = cap(() => hex(Buffer.from(value)));
  out.from[name + "|buf"] = cap(() => Buffer.isBuffer(Buffer.from(value)));
}

// -- string -> bytes, per encoding -----------------------------------------
out.encode = {};
const TEXTS = {
  ascii: "hello world",
  empty: "",
  accents: "héllo wörld",
  cjk: "日本語テキスト",
  emoji: "👋🌍🎉",
  mixed: "a é 日 👋 z",
  nul: "a" + NUL + "b",
  newline: "line1\nline2\r\ttab",
  loneHigh: "\ud800",
  loneLow: "\udc00",
  pair: "😀",
  maxBmp: "￿",
};
for (const [name, text] of Object.entries(TEXTS)) {
  for (const enc of ["utf8", "utf-8", "latin1", "binary", "ascii", "hex", "base64", "base64url", "utf16le", "ucs2", "ucs-2", "UTF8", "Base64", "utf8 "]) {
    out.encode[name + "|" + enc] = cap(() => hex(Buffer.from(text, enc)));
  }
  out.encode[name + "|byteLength"] = cap(() => Buffer.byteLength(text, "utf8"));
}
out.encode["bad-encoding"] = cap(() => hex(Buffer.from("x", "not-an-encoding")));
out.encode["bad-encoding-number"] = cap(() => hex(Buffer.from("x", 7)));
out.encode["no-encoding"] = cap(() => hex(Buffer.from("x")));

// -- bytes -> string, per encoding -----------------------------------------
out.decode = {};
const PAYLOADS = {
  ascii: [0x68, 0x69],
  empty: [],
  highBytes: [0xe9, 0xff, 0x80],
  nul: [0x00, 0x41, 0x00],
  utf8Two: [0xc3, 0xa9],
  utf8Three: [0xe6, 0x97, 0xa5],
  utf8Four: [0xf0, 0x9f, 0x99, 0x8b],
  allBytes: Array.from({ length: 256 }, (_, i) => i),
  // The ill-formed sequences a hand-rolled decoder gets wrong. Each is a
  // *maximal subpart* question, not a "skip N bytes" question.
  strayContinuation: [0x80],
  loneC0: [0xc0, 0x41],
  loneC1: [0xc1, 0xbf],
  overlongE0: [0xe0, 0x80, 0x41],
  overlongE0b: [0xe0, 0x9f, 0xbf],
  overlongF0: [0xf0, 0x80, 0x80, 0x41],
  surrogateEd: [0xed, 0xa0, 0x80],
  tooBigF4: [0xf4, 0x90, 0x80, 0x80],
  f5: [0xf5, 0x80, 0x80, 0x80],
  fe: [0xfe],
  ff: [0xff],
  truncated2: [0xc3],
  truncated3: [0xe6, 0x97],
  truncated3b: [0xe6, 0x41, 0x41],
  truncated4: [0xf0, 0x9f, 0x99],
  e2_82_41: [0xe2, 0x82, 0x41],
  e2_82_ac: [0xe2, 0x82, 0xac],
  mixedBad: [0x41, 0xc3, 0x28, 0x42],
  mixedBad2: [0xe2, 0x28, 0xa1, 0x42],
  c2_80: [0xc2, 0x80],
  f4_8f_bf_bf: [0xf4, 0x8f, 0xbf, 0xbf],
  f0_90_80_80: [0xf0, 0x90, 0x80, 0x80],
  ed_9f_bf: [0xed, 0x9f, 0xbf],
  ed_a0_bd: [0xed, 0xa0, 0xbd],
};
for (const [name, bytes] of Object.entries(PAYLOADS)) {
  const b = Buffer.from(bytes);
  for (const enc of ["utf8", "latin1", "hex", "base64", "base64url", "utf16le"]) {
    out.decode[name + "|" + enc] = cap(() => Buffer.from(bytes).toString(enc));
  }
  out.decode[name + "|json"] = cap(() => JSON.stringify(b));
  out.decode[name + "|length"] = b.length;
}

// -- toString's window ------------------------------------------------------
out.window = {};
const WINDOW_SOURCE = Buffer.from("0123456789abcdef");
for (const [label, start, end] of [
  ["all", undefined, undefined],
  ["0-4", 0, 4],
  ["4-", 4, undefined],
  ["-4", undefined, 4],
  ["2-6", 2, 6],
  ["neg", -4, undefined],
  ["neg2", -6, -2],
  ["over", 4, 100],
  ["over2", 100, 200],
  ["rev", 6, 2],
  ["float", 1.7, 5.2],
  ["nan", NaN, 3],
  ["empty", 5, 5],
]) {
  out.window[label] = cap(() => WINDOW_SOURCE.toString("utf8", start, end));
  out.window[label + "|hex"] = cap(() => WINDOW_SOURCE.toString("hex", start, end));
  out.window[label + "|len"] = cap(() => WINDOW_SOURCE.toString("latin1", start, end).length);
}

// -- hex and base64 decode validation --------------------------------------
out.invalid = {};
for (const [label, text, enc] of [
  ["hex-odd", "abc", "hex"],
  ["hex-bad", "zz", "hex"],
  ["hex-space", "6 1", "hex"],
  ["hex-space2", " 61 ", "hex"],
  ["hex-empty", "", "hex"],
  ["hex-upper", "6A6B", "hex"],
  ["hex-nonhex", "6g", "hex"],
  ["b64-bad", "!!!!", "base64"],
  ["b64-space", "aGVs bG8=", "base64"],
  ["b64-pad", "aGVsbG8=", "base64"],
  ["b64-nopad", "aGVsbG8", "base64"],
  ["b64-empty", "", "base64"],
  ["b64url-bad", "a+b/", "base64url"],
  ["b64url-ok", "-_8", "base64url"],
  ["b64-single", "a", "base64"],
  ["b64-two", "aG", "base64"],
  ["b64-num", "12345678+/", "base64"],
]) {
  out.invalid[label] = cap(() => hex(Buffer.from(text, enc)));
}

// -- alloc / concat / compare ----------------------------------------------
out.build = {};
out.build["alloc0"] = cap(() => hex(Buffer.alloc(0)));
out.build["alloc3"] = cap(() => hex(Buffer.alloc(3)));
out.build["alloc3fill7"] = cap(() => hex(Buffer.alloc(3, 7)));
out.build["alloc3fillHex"] = cap(() => hex(Buffer.alloc(3, "ff", "hex")));
out.build["alloc3fillStr"] = cap(() => hex(Buffer.alloc(3, "z")));
out.build["alloc3fillStrLatin1"] = cap(() => hex(Buffer.alloc(3, "é")));
out.build["alloc3fillStrUtf8"] = cap(() => hex(Buffer.alloc(3, "é", "utf8")));
out.build["alloc3fillNeg"] = cap(() => hex(Buffer.alloc(3, -1)));
out.build["alloc3fill256"] = cap(() => hex(Buffer.alloc(3, 256)));
out.build["allocUnsafe3"] = cap(() => hex(Buffer.allocUnsafe(3)));
for (const [label, list, total] of [
  ["empty", [], undefined],
  ["one", [Buffer.from("a")], undefined],
  ["two", [Buffer.from("a"), Buffer.from("b")], undefined],
  ["trunc3", [Buffer.from("abc"), Buffer.from("def")], 3],
  ["grow3", [Buffer.from("a")], 3],
  ["withString", ["ab", Buffer.from("cd")], undefined],
  ["withArray", [[1, 2], Buffer.from([3])], undefined],
  ["withUint8", [new Uint8Array([9, 8])], undefined],
  ["zeroTotal", [Buffer.from("abc")], 0],
  ["negTotal", [Buffer.from("abc")], -1],
]) {
  out.build["concat|" + label] = cap(() => hex(Buffer.concat(list, total)));
}
out.build["compare|eq"] = cap(() => Buffer.compare(Buffer.from("a"), Buffer.from("a")));
out.build["compare|lt"] = cap(() => Buffer.compare(Buffer.from("a"), Buffer.from("b")));
out.build["compare|prefix"] = cap(() => Buffer.compare(Buffer.from("a"), Buffer.from("ab")));
out.build["compare|empty"] = cap(() => Buffer.compare(Buffer.alloc(0), Buffer.alloc(0)));
out.build["equals"] = cap(() => Buffer.from("a").equals(Buffer.from("a")));
out.build["notEquals"] = cap(() => Buffer.from("a").equals(Buffer.from("b")));
out.build["equalsString"] = cap(() => Buffer.from("a").equals("a"));
out.build["slice"] = cap(() => hex(Buffer.from("0123456789").slice(2, 5)));
out.build["sliceNeg"] = cap(() => hex(Buffer.from("0123456789").slice(-3)));
out.build["subarray"] = cap(() => hex(Buffer.from("0123456789").subarray(2, 5)));
out.build["subarrayIsBuffer"] = cap(() => Buffer.isBuffer(Buffer.from("ab").subarray(0, 1)));
out.build["sliceIsBuffer"] = cap(() => Buffer.isBuffer(Buffer.from("ab").slice(0, 1)));
out.build["index"] = cap(() => Buffer.from("abc")[1]);
out.build["indexNeg"] = cap(() => Buffer.from("abc")[-1]);
out.build["iterable"] = cap(() => Array.from(Buffer.from([1, 2, 3])).join(","));
out.build["byteLengthArray"] = cap(() => Buffer.byteLength([1, 2, 3]));
out.build["byteLengthBuf"] = cap(() => Buffer.byteLength(Buffer.from("héllo")));
out.build["byteLengthStrHex"] = cap(() => Buffer.byteLength("616263", "hex"));
out.build["byteLengthBadEnc"] = cap(() => Buffer.byteLength("abc", "nope"));


// -- the numeric read/write families ---------------------------------------
// The host is documented as lacking these; the whole point of moving the
// codec to Rust is that they can go with it. Byte-order and width are the
// whole contract, so every width, both orders, and both signs are here.
out.numeric = {};
const NUMSRC = Buffer.from([0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0xfe]);
for (const name of [
  "UInt8", "UInt16LE", "UInt16BE", "UInt32LE", "UInt32BE", "Int8",
  "Int16LE", "Int16BE", "Int32LE", "Int32BE", "FloatLE", "FloatBE",
  "DoubleLE", "DoubleBE", "BigUInt64LE", "BigUInt64BE", "BigInt64LE", "BigInt64BE",
]) {
  for (const offset of [0, 1, 4, 8]) {
    const key = "read" + name + "@" + offset;
    out.numeric[key] = cap(() => String(NUMSRC["read" + name](offset)));
  }
  out.numeric["read" + name + "@oob"] = cap(() => String(NUMSRC["read" + name](5)));
  out.numeric["read" + name + "@neg"] = cap(() => String(NUMSRC["read" + name](-1)));
}
for (const name of [
  "UInt8", "UInt16LE", "UInt16BE", "UInt32LE", "UInt32BE", "Int8",
  "Int16LE", "Int16BE", "Int32LE", "Int32BE", "FloatLE", "FloatBE",
  "DoubleLE", "DoubleBE", "BigUInt64LE", "BigInt64LE",
]) {
  for (const [label, value] of [["0", 0], ["1", 1], ["max", name.includes("16") ? 0xffff : 0xffffffff], ["neg", -1], ["big", 0x1234567890abcdefn]]) {
    out.numeric["write" + name + "|" + label] = cap(() => {
      const b = Buffer.alloc(16);
      const written = b["write" + name](value, 2);
      return written + ":" + b.toString("hex");
    });
  }
  out.numeric["write" + name + "|oob"] = cap(() => Buffer.alloc(4)["write" + name](1, 2));
}

// -- fill / copy / indexOf / write ------------------------------------------
out.bytes = {};
out.bytes["fill7"] = cap(() => hex(Buffer.alloc(5).fill(7)));
out.bytes["fillOffset"] = cap(() => hex(Buffer.alloc(5).fill(7, 1, 3)));
out.bytes["fillNegEnd"] = cap(() => hex(Buffer.alloc(5).fill(7, 1, -1)));
out.bytes["fillString"] = cap(() => hex(Buffer.alloc(5).fill("z")));
out.bytes["fillStringUtf8"] = cap(() => hex(Buffer.alloc(4).fill("日", "utf8")));
out.bytes["fillRange"] = cap(() => hex(Buffer.alloc(5).fill(255, 0, 2)));
out.bytes["copy"] = cap(() => {
  const target = Buffer.alloc(6);
  const n = Buffer.from([1, 2, 3]).copy(target, 2);
  return n + ":" + hex(target);
});
out.bytes["copyTrunc"] = cap(() => {
  const target = Buffer.alloc(6);
  const n = Buffer.from([1, 2, 3, 4, 5]).copy(target, 1, 0, 3);
  return n + ":" + hex(target);
});
out.bytes["writeString"] = cap(() => {
  const b = Buffer.alloc(8);
  const n = b.write("hi");
  return n + ":" + hex(b);
});
out.bytes["writeStringOffset"] = cap(() => {
  const b = Buffer.alloc(8);
  const n = b.write("hi", 2, "utf8");
  return n + ":" + hex(b);
});
out.bytes["writeLatin1"] = cap(() => {
  const b = Buffer.alloc(8);
  return b.write("é", 0, "latin1") + ":" + hex(b);
});
out.bytes["indexOf"] = cap(() => Buffer.from("hello").indexOf("l"));
out.bytes["indexOfFrom"] = cap(() => Buffer.from("hello").indexOf("l", 3));
out.bytes["indexOfByte"] = cap(() => Buffer.from("hello").indexOf(0x6c));
out.bytes["indexOfMissing"] = cap(() => Buffer.from("hello").indexOf("z"));
out.bytes["lastIndexOf"] = cap(() => Buffer.from("hello").lastIndexOf("l"));
out.bytes["includes"] = cap(() => Buffer.from("hello").includes("ell"));
out.bytes["includesMissing"] = cap(() => Buffer.from("hello").includes("z"));
out.bytes["includesFrom"] = cap(() => Buffer.from("hello").includes("l", 3));
out.bytes["swap16"] = cap(() => hex(Buffer.from([1, 2, 3, 4]).swap16()));
out.bytes["swap32"] = cap(() => hex(Buffer.from([1, 2, 3, 4, 5, 6, 7, 8]).swap32()));
out.bytes["isEncoding"] = cap(() => [
  Buffer.isEncoding("utf8"), Buffer.isEncoding("hex"), Buffer.isEncoding("nope"),
].join(","));
out.bytes["of"] = cap(() => hex(Buffer.of(1, 2, 300, -1)));
out.bytes["transcode"] = cap(() => hex(Buffer.from("hi").toString("hex") + ":" + Buffer.from("6869", "hex").toString("utf8")));
out.bytes["isAscii"] = cap(() => String(Buffer.isAscii(Buffer.from("abc"))));
out.bytes["isUtf8"] = cap(() => String(Buffer.isUtf8(Buffer.from("abc"))));
out.bytes["isUtf8Bad"] = cap(() => String(Buffer.isUtf8(Buffer.from([0xff]))));

// -- what the other Rust-owned modules do with it ---------------------------
// The bridge hops bytes through `Buffer`, so a codec that round-trips
// wrong shows up everywhere. This is the cross-module check.
out.cross = {};
const text = "the quick brown fox — 日本語 👋";
out.cross["zlib-gzip"] = cap(() => zlib.gunzipSync(zlib.gzipSync(Buffer.from(text))).toString("utf8"));
out.cross["zlib-deflate"] = cap(() => zlib.inflateSync(zlib.deflateSync(Buffer.from(text))).toString("utf8"));
out.cross["zlib-base64"] = cap(() => zlib.gunzipSync(zlib.gzipSync(Buffer.from(text, "utf8"))).toString("base64"));
out.cross["byteLength-agrees"] = Buffer.byteLength(text, "utf8") === Buffer.from(text, "utf8").length;

// -- the argument-normalisation gate ----------------------------------------
// Everything above passes well-formed arguments. These are the ones where
// the *type* of the argument, not its value, decides the answer: which
// `write` truncates mid-character, what a non-string `encoding` does, and
// whether `ascii` and `latin1` are the same codec in each direction.
out.gate = {};
out.gate["enc-number"] = cap(() => hex(Buffer.from("x", 7)));
out.gate["enc-bool"] = cap(() => hex(Buffer.from("x", true)));
out.gate["enc-null"] = cap(() => hex(Buffer.from("x", null)));
out.gate["enc-empty"] = cap(() => hex(Buffer.from("x", "")));
out.gate["enc-object"] = cap(() => hex(Buffer.from("6869", { toString: () => "hex" })));
out.gate["enc-string-object"] = cap(() => hex(Buffer.from("6869", new String("hex"))));
out.gate["enc-symbol"] = cap(() => hex(Buffer.from("x", Symbol("hex"))));
out.gate["enc-array"] = cap(() => hex(Buffer.from("x", ["hex"])));
out.gate["isEncoding-null"] = cap(() => String(Buffer.isEncoding(null)));
out.gate["isEncoding-undef"] = cap(() => String(Buffer.isEncoding(undefined)));
out.gate["isEncoding-num"] = cap(() => String(Buffer.isEncoding(7)));
out.gate["isEncoding-obj"] = cap(() => String(Buffer.isEncoding({ toString: () => "utf8" })));
out.gate["isEncoding-empty"] = cap(() => String(Buffer.isEncoding("")));
out.gate["byteLength-enc-null"] = cap(() => Buffer.byteLength("héllo", null));
out.gate["byteLength-enc-num"] = cap(() => Buffer.byteLength("abc", 7));
out.gate["byteLength-latin1"] = cap(() => Buffer.byteLength("héllo", "latin1"));
out.gate["byteLength-ascii"] = cap(() => Buffer.byteLength("héllo", "ascii"));
out.gate["byteLength-hex"] = cap(() => Buffer.byteLength("616263", "hex"));
out.gate["byteLength-b64"] = cap(() => Buffer.byteLength("aGVsbG8=", "base64"));
out.gate["byteLength-utf16"] = cap(() => Buffer.byteLength("héllo", "utf16le"));
out.gate["byteLength-empty"] = cap(() => Buffer.byteLength("", "nope"));
out.gate["byteLength-buf-latin1"] = cap(() => Buffer.byteLength(Buffer.from("héllo"), "utf8"));

// `ascii` and `latin1` share an alphabet on the way in and not on the way
// out, or the other way round; both directions are recorded.
out.gate["ascii-write-high"] = cap(() => hex(Buffer.from("h\u00e9", "ascii")));
out.gate["latin1-write-high"] = cap(() => hex(Buffer.from("h\u00e9", "latin1")));
out.gate["ascii-read-high"] = cap(() => Buffer.from([0x68, 0xe9]).toString("ascii"));
out.gate["latin1-read-high"] = cap(() => Buffer.from([0x68, 0xe9]).toString("latin1"));
out.gate["ascii-write-ff"] = cap(() => hex(Buffer.from("\u00ff", "ascii")));
out.gate["ascii-read-ff"] = cap(() => Buffer.from([0xff]).toString("ascii"));
out.gate["utf16le-write-lone"] = cap(() => hex(Buffer.from("\ud800", "utf16le")));
out.gate["utf16le-write-pair"] = cap(() => hex(Buffer.from("\ud83d\ude00", "utf16le")));

// `write`'s third argument counts *bytes*, and where the cut lands inside a
// character decides whether the caller gets half of one.
out.gate["write-trunc-utf8"] = cap(() => {
  const b = Buffer.alloc(8);
  return b.write("\u65e5", 0, 2) + ":" + hex(b);
});
out.gate["write-trunc-utf8-1"] = cap(() => {
  const b = Buffer.alloc(8);
  return b.write("\u65e5", 0, 1) + ":" + hex(b);
});
out.gate["write-trunc-utf8-4"] = cap(() => {
  const b = Buffer.alloc(8);
  return b.write("\u65e5", 0, 4) + ":" + hex(b);
});
out.gate["write-trunc-latin1"] = cap(() => {
  const b = Buffer.alloc(8);
  return b.write("h\u00e9llo", 0, 2, "latin1") + ":" + hex(b);
});
out.gate["write-oob"] = cap(() => Buffer.alloc(2).write("hi", 5));
out.gate["write-neg-offset"] = cap(() => Buffer.alloc(4).write("hi", -1));
out.gate["write-nolen"] = cap(() => {
  const b = Buffer.alloc(2);
  return b.write("hello") + ":" + hex(b);
});
out.gate["write-len-undefined-mid"] = cap(() => {
  const b = Buffer.alloc(8);
  return b.write("hi", 1, undefined) + ":" + hex(b);
});
out.gate["write-empty"] = cap(() => Buffer.alloc(4).write(""));
out.gate["write-bad-enc"] = cap(() => Buffer.alloc(4).write("hi", 0, "utf8", "nope"));

// -- the base64 and hex decoders, which never throw -------------------------
out.gate["b64-embedded-space"] = cap(() => hex(Buffer.from("aGV s bG8=", "base64")));
out.gate["b64-tab-nl"] = cap(() => hex(Buffer.from("aGVs\tbG8\n", "base64")));
out.gate["b64-pad-then-more"] = cap(() => hex(Buffer.from("aGVsbG8=dGVz", "base64")));
out.gate["b64-inner-pad"] = cap(() => hex(Buffer.from("aG=sbG8=", "base64")));
out.gate["b64-single-pad"] = cap(() => hex(Buffer.from("aGVsbG8=x", "base64")));
out.gate["b64-3chars"] = cap(() => hex(Buffer.from("aGVs", "base64")));
out.gate["b64-2chars"] = cap(() => hex(Buffer.from("aG8", "base64")));
out.gate["b64-1char"] = cap(() => hex(Buffer.from("a", "base64")));
out.gate["b64-5chars"] = cap(() => hex(Buffer.from("aGVsb", "base64")));
out.gate["b64url-pad"] = cap(() => hex(Buffer.from("aGVsbG8=", "base64url")));
out.gate["b64url-dash"] = cap(() => hex(Buffer.from("-_8=", "base64url")));
out.gate["b64url-mixed"] = cap(() => hex(Buffer.from("a+b/c", "base64url")));
out.gate["b64-nonascii"] = cap(() => hex(Buffer.from("\u00e9\u00e9\u00e9\u00e9", "base64")));
out.gate["hex-upper-odd"] = cap(() => hex(Buffer.from("6A6", "hex")));
out.gate["hex-2digit-prefix"] = cap(() => hex(Buffer.from("6Ag61", "hex")));
out.gate["hex-all-bad"] = cap(() => hex(Buffer.from("zzzz", "hex")));

// -- base64 / hex encoding of bytes, the other direction -------------------
out.gate["b64-encode-1"] = cap(() => Buffer.from([1]).toString("base64"));
out.gate["b64-encode-2"] = cap(() => Buffer.from([1, 2]).toString("base64"));
out.gate["b64-encode-3"] = cap(() => Buffer.from([1, 2, 3]).toString("base64"));
out.gate["b64-encode-0"] = cap(() => Buffer.alloc(0).toString("base64"));
out.gate["b64url-encode-2"] = cap(() => Buffer.from([251, 255]).toString("base64url"));
out.gate["b64-encode-nopad-flag"] = cap(() => Buffer.from([1, 2]).toString("base64", 0, 2));
out.gate["toString-no-arg"] = cap(() => Buffer.from("hi").toString());
out.gate["toString-undef-enc"] = cap(() => Buffer.from("hi").toString(undefined));
out.gate["toString-null-enc"] = cap(() => Buffer.from("hi").toString(null));
out.gate["toString-buffer-enc"] = cap(() => Buffer.from("hi").toString("buffer"));
out.gate["toJSON-sub"] = cap(() => JSON.stringify(Buffer.from([1, 2, 3]).subarray(1)));

// -- argument types the numeric family has to answer for --------------------
// The bounds messages above all assume a plain integer offset. These are
// the values that are not one, and where each of them is noticed.
out.arg = {};
const SRC = Buffer.from([0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0xfe]);
out.arg["read-default-offset"] = cap(() => String(SRC.readUInt16BE()));
out.arg["read-float-offset"] = cap(() => String(SRC.readUInt16BE(1.7)));
out.arg["read-neg-float"] = cap(() => String(SRC.readUInt16BE(-1.7)));
out.arg["read-string-offset"] = cap(() => String(SRC.readUInt16BE("1")));
out.arg["read-nan-offset"] = cap(() => String(SRC.readUInt16BE(NaN)));
out.arg["read-undef-offset"] = cap(() => String(SRC.readUInt16BE(undefined)));
out.arg["read-null-offset"] = cap(() => String(SRC.readUInt16BE(null)));
out.arg["read-noassert"] = cap(() => String(SRC.readUInt16BE(0, true)));
out.arg["read-bigint-on-uint"] = cap(() => String(SRC.readUInt16BE(0) + 1n));
out.arg["read-uint-on-bigint"] = cap(() => String(SRC.readBigUInt64LE(0) + 1));
out.arg["read-bool-as-u8"] = cap(() => String(SRC.readUInt8(true)));
out.arg["write-float-offset"] = cap(() => Buffer.alloc(8).writeUInt16BE(1, 1.7));
out.arg["write-neg-float"] = cap(() => Buffer.alloc(8).writeUInt16BE(1, -1.7));
out.arg["write-string-offset"] = cap(() => Buffer.alloc(8).writeUInt16BE(1, "1"));
out.arg["write-noassert"] = cap(() => Buffer.alloc(8).writeUInt16BE(1, 8, true));
out.arg["write-uint8-oob-noassert"] = cap(() => {
  const b = Buffer.alloc(2);
  return b.writeUInt8(1, 8, true) + ":" + hex(b);
});
out.arg["write-float-value"] = cap(() => Buffer.alloc(8).writeUInt8(1.9));
out.arg["write-neg-frac"] = cap(() => Buffer.alloc(8).writeUInt8(-1.9));
out.arg["write-nan-value"] = cap(() => Buffer.alloc(8).writeUInt8(NaN));
out.arg["write-string-value"] = cap(() => Buffer.alloc(8).writeUInt8("1"));
out.arg["write-bigint-on-uint8"] = cap(() => Buffer.alloc(8).writeUInt8(1n));
out.arg["write-uint-on-bigint"] = cap(() => Buffer.alloc(8).writeBigUInt64LE(1));
out.arg["write-bigint-neg"] = cap(() => Buffer.alloc(8).writeBigInt64LE(-1n, 0));
out.arg["write-bigint-oob"] = cap(() => Buffer.alloc(8).writeBigUInt64LE(2n ** 64n, 0));
out.arg["write-float-nan"] = cap(() => {
  const b = Buffer.alloc(8);
  return b.writeDoubleBE(NaN) + ":" + hex(b);
});
out.arg["write-float-inf"] = cap(() => {
  const b = Buffer.alloc(8);
  return b.writeFloatLE(Infinity) + ":" + hex(b);
});
out.arg["write-length"] = cap(() => {
  const b = Buffer.alloc(8);
  return b.writeUInt16BE(1, 0, 4) + ":" + hex(b);
});
out.arg["read-int8-255"] = cap(() => String(SRC.readInt8(0)));
out.arg["read-uint8-255"] = cap(() => String(SRC.readUInt8(255)));

// -- the deprecated *Slice / *Write pair -------------------------------------
out.arg["dep-asciiSlice"] = cap(() => typeof SRC.asciiSlice);
out.arg["dep-asciiWrite"] = cap(() => typeof SRC.asciiWrite);
out.arg["dep-asciiSlice-call"] = cap(() => SRC.asciiSlice(0, 2));
out.arg["dep-hexWrite"] = cap(() => {
  const b = Buffer.alloc(4);
  return b.hexWrite("6869", 0, 2) + ":" + hex(b);
});
out.arg["dep-base64Slice"] = cap(() => SRC.base64Slice(0, 3));
out.arg["dep-ucs2Slice"] = cap(() => SRC.ucs2Slice(0, 4));
out.arg["dep-utf8Write"] = cap(() => {
  const b = Buffer.alloc(4);
  return b.utf8Write("hi") + ":" + hex(b);
});
out.arg["dep-latin1Write"] = cap(() => {
  const b = Buffer.alloc(4);
  return b.latin1Write("h\u00e9") + ":" + hex(b);
});

// -- fill / copy / indexOf argument handling ---------------------------------
out.arg["fill-buffer"] = cap(() => hex(Buffer.alloc(6).fill(Buffer.from([1, 2]))));
out.arg["fill-buffer-odd"] = cap(() => hex(Buffer.alloc(5).fill(Buffer.from([1, 2]))));
out.arg["fill-pattern"] = cap(() => hex(Buffer.alloc(7).fill(Buffer.from("abc"))));
out.arg["fill-enc"] = cap(() => hex(Buffer.alloc(4).fill("61", "hex")));
out.arg["fill-enc-bad"] = cap(() => hex(Buffer.alloc(4).fill("61", "nope")));
out.arg["fill-nan"] = cap(() => hex(Buffer.alloc(2).fill(NaN)));
out.arg["fill-neg-value"] = cap(() => hex(Buffer.alloc(2).fill(-300)));
out.arg["fill-start-neg"] = cap(() => hex(Buffer.alloc(4).fill(1, -2)));
out.arg["fill-past-end"] = cap(() => hex(Buffer.alloc(4).fill(1, 2, 99)));
out.arg["copy-neg-target"] = cap(() => {
  const t = Buffer.alloc(6);
  return Buffer.from([1, 2, 3]).copy(t, -2) + ":" + hex(t);
});
out.arg["copy-buffer-source"] = cap(() => {
  const t = Buffer.alloc(6);
  return Buffer.from([1, 2, 3]).copy(t, 0, 0, 2) + ":" + hex(t);
});
out.arg["copy-no-args"] = cap(() => {
  const t = Buffer.alloc(6);
  return Buffer.from([1, 2, 3]).copy(t) + ":" + hex(t);
});
out.arg["indexOf-buffer"] = cap(() => Buffer.from("hello").indexOf(Buffer.from("ll")));
out.arg["indexOf-neg-from"] = cap(() => Buffer.from("hello").indexOf("l", -2));
out.arg["indexOf-past-end"] = cap(() => Buffer.from("hello").indexOf("o", 99));
out.arg["indexOf-enc"] = cap(() => Buffer.from("6869").indexOf("69", 0, "hex"));
out.arg["indexOf-empty"] = cap(() => Buffer.from("hello").indexOf(""));
out.arg["indexOf-nan"] = cap(() => Buffer.from("hello").indexOf("l", NaN));
out.arg["lastIndexOf-neg"] = cap(() => Buffer.from("hello").lastIndexOf("l", -1));
out.arg["includes-buffer"] = cap(() => Buffer.from("hello").includes(Buffer.from("ell")));
out.arg["includes-enc"] = cap(() => Buffer.from("6869").includes("69", 0, "hex"));
out.arg["indexOf-byte-string"] = cap(() => Buffer.from("hello").indexOf("108"));

// -- alloc / of / concat / compare shapes ------------------------------------
out.arg["alloc-string-size"] = cap(() => hex(Buffer.alloc("3")));
out.arg["alloc-neg-size"] = cap(() => hex(Buffer.alloc(-1)));
out.arg["alloc-nan-size"] = cap(() => hex(Buffer.alloc(NaN)));
out.arg["alloc-float-size"] = cap(() => hex(Buffer.alloc(2.7)));
out.arg["alloc-big-size"] = cap(() => hex(Buffer.alloc(2n)));
out.arg["alloc-bool-size"] = cap(() => hex(Buffer.alloc(true)));
out.arg["alloc-max-plus-one"] = cap(() => Buffer.alloc(2 ** 32).length);
out.arg["of-neg"] = cap(() => hex(Buffer.of(-1)));
out.arg["of-256"] = cap(() => hex(Buffer.of(256)));
out.arg["of-nan"] = cap(() => hex(Buffer.of(NaN)));
out.arg["of-string"] = cap(() => hex(Buffer.of("3")));
out.arg["of-empty"] = cap(() => hex(Buffer.of()));
out.arg["allocUnsafe-string"] = cap(() => Buffer.allocUnsafe("3").length);
out.arg["concat-non-array"] = cap(() => hex(Buffer.concat(Buffer.from("ab"))));
out.arg["concat-empty-total"] = cap(() => hex(Buffer.concat([], 5)));
out.arg["concat-too-small"] = cap(() => hex(Buffer.concat([Buffer.from("abc")], 2)));
out.arg["concat-float-total"] = cap(() => hex(Buffer.concat([Buffer.from("abc")], 2.7)));
out.arg["compare-string"] = cap(() => Buffer.compare(Buffer.from("a"), "a"));
out.arg["compare-uint8"] = cap(() => Buffer.compare(Buffer.from("a"), new Uint8Array([97])));
out.arg["equals-uint8"] = cap(() => Buffer.from("a").equals(new Uint8Array([97])));
out.arg["equals-null"] = cap(() => Buffer.from("a").equals(null));
out.arg["swap16-odd"] = cap(() => hex(Buffer.from([1, 2, 3]).swap16()));
out.arg["swap64"] = cap(() => hex(Buffer.from([1, 2, 3, 4, 5, 6, 7, 8]).swap64()));
out.arg["swap32-odd"] = cap(() => hex(Buffer.from([1, 2, 3, 4, 5]).swap32()));
out.arg["isBuffer-uint8"] = cap(() => String(Buffer.isBuffer(new Uint8Array(1))));
out.arg["isBuffer-array"] = cap(() => String(Buffer.isBuffer([1])));
out.arg["isBuffer-null"] = cap(() => String(Buffer.isBuffer(null)));
out.arg["slice-over"] = cap(() => hex(Buffer.from("abc").slice(1, 99)));
out.arg["slice-rev"] = cap(() => hex(Buffer.from("abc").slice(2, 1)));
out.arg["slice-float"] = cap(() => hex(Buffer.from("abcdef").slice(1.7, 4.2)));
out.arg["subarray-shares"] = cap(() => {
  const b = Buffer.from([1, 2, 3]);
  const s = b.subarray(0, 1);
  s[0] = 9;
  return hex(b);
});
out.arg["toString-float-window"] = cap(() => Buffer.from("abcdef").toString("utf8", 1.7, 4.2));
out.arg["toString-neg-start"] = cap(() => Buffer.from("abcdef").toString("utf8", -2));
out.arg["toString-string-args"] = cap(() => Buffer.from("abcdef").toString("utf8", "1", "3"));
out.arg["toString-nan-window"] = cap(() => Buffer.from("abcdef").toString("utf8", NaN, 3));
out.arg["transcode"] = cap(() => typeof bufferModule.transcode);
out.arg["kMaxLength"] = cap(() => String(bufferModule.kMaxLength));
out.arg["kStringMaxLength"] = cap(() => String(bufferModule.kStringMaxLength));
out.arg["INSPECT_MAX_BYTES"] = cap(() => String(bufferModule.INSPECT_MAX_BYTES));
out.arg["resolveObjectURL"] = cap(() => typeof bufferModule.resolveObjectURL);
out.arg["blob-is"] = cap(() => typeof bufferModule.Blob);
out.arg["file-is"] = cap(() => typeof bufferModule.File);
out.arg["atob"] = cap(() => atob("aGk="));
out.arg["btoa"] = cap(() => btoa("hi"));
out.arg["buffer-constants"] = cap(() => typeof Buffer.constants);
out.arg["slowbuffer-new"] = cap(() => hex(new bufferModule.SlowBuffer(3)));
out.arg["slowbuffer-from"] = cap(() => hex(bufferModule.SlowBuffer.from("ab")));
out.arg["slowbuffer-proto"] = cap(() =>
  Object.getOwnPropertyNames(bufferModule.SlowBuffer.prototype).sort().join(","));
out.arg["own-props-buffer"] = cap(() => Object.getOwnPropertyNames(Buffer).sort().join(","));
out.arg["proto-length"] = cap(() => String(Buffer.prototype.length));
out.arg["proto-name"] = cap(() => Buffer.prototype.constructor.name);
out.arg["alloc-returns-buffer"] = cap(() => String(Buffer.alloc(2) instanceof Buffer));

// -- lone surrogates ---------------------------------------------------------
// Two inputs above can only produce unpaired surrogates: the `"\ud800"` and
// `"\udc00"` literals, and `toString("utf16le")` over bytes that are not
// aligned to a code point. A Rust `String` cannot hold one and `serde_json`
// refuses a `\udXXX` escape that is not followed by a low surrogate, so both
// sides fold them to U+FFFD before anything else looks at the result. What is
// being compared is the byte-for-byte behaviour either side *up to* that
// point, which is all the bridge can carry across.
function scrubSurrogates(value) {
  if (typeof value === "string") {
    let out = "";
    for (let i = 0; i < value.length; i++) {
      const code = value.charCodeAt(i);
      if (code >= 0xd800 && code <= 0xdbff) {
        const low = value.charCodeAt(i + 1);
        if (low >= 0xdc00 && low <= 0xdfff) {
          out += value[i] + value[i + 1];
          i++;
          continue;
        }
        out += "\ufffd";
        continue;
      }
      if (code >= 0xdc00 && code <= 0xdfff) {
        out += "\ufffd";
        continue;
      }
      out += value[i];
    }
    return out;
  }
  if (Array.isArray(value)) return value.map(scrubSurrogates);
  if (value !== null && typeof value === "object") {
    const result = {};
    for (const key of Object.keys(value)) result[scrubSurrogates(key)] = scrubSurrogates(value[key]);
    return result;
  }
  return value;
}

export function __pi_buffer_differential() {
  return scrubSurrogates(out);
}

console.log(JSON.stringify(__pi_buffer_differential(), null, 1));
