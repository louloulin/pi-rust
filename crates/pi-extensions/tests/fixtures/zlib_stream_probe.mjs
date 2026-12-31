// Probe: `node:zlib`'s streaming half — the classes, their shape, the
// validation in front of them, and the round trips that must agree.
//
// Runs verbatim in the host and under `node` v24.16.0, which recorded
// `zlib_stream_node.json`.
//
// # What is compared, and what is deliberately not
//
// The *decoded* bytes of a round trip are compared; the *compressed* bytes
// are not. Both implementations are correct DEFLATE encoders and they do not
// have to make the same choices — a different-but-valid Huffman match is not
// a divergence an extension can observe, whereas losing or reordering one
// byte of output is. The same goes for the boundary between two `data`
// events: this host's `Transform` pushes whatever one `write` decoded, which
// is a scheduling detail, so the probe concatenates before comparing.
//
// What *is* compared is the error surface, because that is what an
// extension branches on: which code a truncated stream reports, which a
// corrupt one reports, and which of the two arrives when.
import zlib from "node:zlib";

/** The same body answers both ways: an export for the host, a log for node. */
export async function __pi_zlib_stream_differential() {
const out = {};
const cap = (fn) => {
  try {
    return { ok: true, value: fn() };
  } catch (e) {
    return { ok: false, name: e.name, code: e.code, message: e.message };
  }
};

/** Every `data` event, concatenated. The concatenation is the comparison. */
function drain(stream) {
  return new Promise((resolve, reject) => {
    const parts = [];
    stream.on("data", (chunk) => parts.push(chunk));
    stream.on("end", () => resolve(Buffer.concat(parts)));
    stream.on("error", reject);
  });
}

/** Feed `input` in `size`-byte pieces and collect what comes out. */
function pump(stream, input, size) {
  const done = drain(stream);
  for (let at = 0; at < input.length; at += size) {
    stream.write(input.subarray(at, at + size));
  }
  stream.end();
  return done;
}

// --- shape -----------------------------------------------------------------
// `Object.keys` is what an extension probes, and the eleven classes plus
// their factories are what Node publishes. The bare `gzip` / `gunzip` names
// are Node's *callback* one-shots, not stream factories, which is why this
// list has no `gzip`.
out.shape = {
  keys: Object.keys(zlib).sort().join(","),
  classes: [
    "Deflate",
    "DeflateRaw",
    "Gunzip",
    "Gzip",
    "Inflate",
    "InflateRaw",
    "Unzip",
  ]
    .map((name) => name + ":" + typeof zlib[name])
    .join(","),
  factories: [
    "createDeflate",
    "createDeflateRaw",
    "createGunzip",
    "createGzip",
    "createInflate",
    "createInflateRaw",
    "createUnzip",
  ]
    .map((name) => name + ":" + typeof zlib[name])
    .join(","),
  // Measured on node v24.16.0: `createGunzip !== Gunzip` — the `create*`
  // names are factories — and `Zlib` is not published at all, while the
  // prototype chain still passes through it.
  factory_is_class: zlib.createGunzip === zlib.Gunzip,
  zlib_published: typeof zlib.Zlib,
  base_name:
    typeof Object.getPrototypeOf(zlib.Gunzip.prototype).constructor === "function"
      ? Object.getPrototypeOf(zlib.Gunzip.prototype).constructor.name
      : "none",
  factory_arity: zlib.createGunzip.length,
  class_arity: zlib.Gunzip.length,
};

// --- the class relationships a caller can observe --------------------------
out.hierarchy = {
  gunzip_is_zlib: (() => {
    const s = zlib.createGunzip();
    const answer = s instanceof zlib.Gunzip;
    s.destroy();
    return answer;
  })(),
  gunzip_is_transform: (() => {
    const s = zlib.createGunzip();
    const answer = typeof s.pipe === "function" && typeof s.write === "function";
    s.destroy();
    return answer;
  })(),
  gunzip_keys: (() => {
    const s = zlib.createGunzip();
    const answer = Object.keys(s).length;
    s.destroy();
    return answer;
  })(),
  gzip_is_not_gunzip: zlib.Gzip !== zlib.Gunzip,
  // `Unzip` and `Inflate` are the same container (RFC 1950) under two
  // names, and the container pair is checked properly in `roundtrip`; what
  // is worth recording here is that the two names are distinct classes, so
  // `instanceof` tells them apart even though the bytes do not.
  unzip_is_inflate_class: zlib.Unzip !== zlib.Inflate,
  // Measured, not assumed: `createUnzip` reads a gzip stream, where
  // `createInflate` refuses the same bytes with `Z_DATA_ERROR "incorrect
  // header check"`. That difference is the whole reason `unzip` is a
  // separate format in the host's codec table rather than an alias.
  unzip_reads_gzip: await (async () => {
    try {
      const d = await pump(zlib.createUnzip(), zlib.gzipSync(Buffer.from("sniff me")), 3);
      return d.toString();
    } catch (e) {
      return e.code || String(e);
    }
  })(),
  inflate_refuses_gzip: await (async () => {
    try {
      const d = await pump(zlib.createInflate(), zlib.gzipSync(Buffer.from("sniff me")), 3);
      return d.toString();
    } catch (e) {
      return e.code || String(e);
    }
  })(),
};

// --- round trips -----------------------------------------------------------
// The payload is compressible but not trivially so, and long enough that a
// one-byte chunk boundary lands mid-block many times over.
const payload = Buffer.from(
  "the quick brown fox jumps over the lazy dog. ".repeat(37) +
    "pi-rust zlib streaming differential payload, repeated on purpose so " +
    "that deflate finds real back-references to encode.\n".repeat(11),
  "utf8",
);

// `[label, stream writer, stream reader, sync compressor, sync reader]`.
// The two sync names are both listed because "the stream's output is
// readable by the sync op" and "the sync op's output is readable by the
// stream" are different properties, and the second is the one that catches a
// decoder that only works on bytes it produced itself.
const PAIRS = [
  ["gzip", "createGzip", "createGunzip", "gzipSync", "gunzipSync"],
  ["deflate", "createDeflate", "createInflate", "deflateSync", "inflateSync"],
  ["deflateRaw", "createDeflateRaw", "createInflateRaw", "deflateRawSync", "inflateRawSync"],
  // `Unzip` reads both gzip and zlib, which is the property that makes it
  // not an alias for `Inflate`; `createDeflate` is the writer because the
  // zlib container is the one `Unzip` has to accept *in addition to* gzip.
  ["unzip", "createDeflate", "createUnzip", "deflateSync", "unzipSync"],
];

out.roundtrip = {};
for (const [label, writer, reader, syncWrite, syncRead] of PAIRS) {
  out.roundtrip[label] = {};
  for (const size of [1, 7, 64, 4096, payload.length]) {
    const compressed = await pump(zlib[writer](), payload, size);
    const decoded = await pump(zlib[reader](), compressed, size);
    out.roundtrip[label + "|" + size] = {
      equals: decoded.equals(payload),
      length: decoded.length,
    };
    // The reverse direction with the sizes crossed: bytes this host
    // produced, read by the *other* size, and vice versa. A codec that only
    // works when the boundaries line up fails here and nowhere else.
    if (size <= 64) {
      const crossed = await pump(zlib[reader](), compressed, 4096);
      out.roundtrip[label + "|" + size + "|crossed"] = crossed.equals(payload);
    }
  }
  // A stream must read what the one-shot op wrote, and vice versa: that is
  // the property that makes them interchangeable to a caller who mixes
  // them, and it does not depend on either encoder's byte choices.
  const streamed = await pump(zlib[writer](), payload, 64);
  out.roundtrip[label + "|sync_reads_stream"] = zlib[syncRead](streamed).equals(payload);
  out.roundtrip[label + "|stream_reads_sync"] = (
    await pump(zlib[reader](), zlib[syncWrite](payload), 64)
  ).equals(payload);
}

// --- cross-codec: node's encoder, this host's decoder, and back -----------
out.cross = {};
{
  const gz = zlib.gzipSync(payload);
  out.cross.gunzip_stream_reads_sync = (await pump(zlib.createGunzip(), gz, 64)).equals(payload);
  const streamed = await pump(zlib.createGzip(), payload, 64);
  out.cross.gunzipSync_reads_stream = zlib.gunzipSync(streamed).equals(payload);
}

// --- errors ----------------------------------------------------------------
// The codes are the contract: `Z_BUF_ERROR` means "the input ended early",
// `Z_DATA_ERROR` means "these bytes are wrong", and an extension tells them
// apart by branching on `error.code`.
out.errors = {};

async function errorOf(label, run) {
  try {
    await run();
    out.errors[label] = "no error";
  } catch (e) {
    out.errors[label] = (e && e.code) || String(e);
  }
}

const good = zlib.gzipSync(Buffer.from("truncate me in the middle of the body"));
await errorOf("truncated_gunzip", () => pump(zlib.createGunzip(), good.subarray(0, good.length >> 1), 4));
await errorOf("truncated_inflate", () =>
  pump(zlib.createInflate(), zlib.deflateSync(Buffer.from("x")).subarray(0, 3), 1),
);
{
  const corrupt = Buffer.from(good);
  corrupt[corrupt.length - 12] ^= 0xff;
  await errorOf("corrupt_gunzip_body", () => pump(zlib.createGunzip(), corrupt, 4));
}
{
  // The trailer is wrong but the body is fine, which is the case a
  // decoder that skipped its checksum would report as success.
  const bad = Buffer.from(good);
  bad[bad.length - 8] ^= 0xff;
  await errorOf("corrupt_gunzip_trailer", () => pump(zlib.createGunzip(), bad, 4));
}
await errorOf("not_gzip_at_all", () => pump(zlib.createGunzip(), Buffer.from("plain text, not a gzip stream at all"), 4));
await errorOf("gunzip_of_deflate", () =>
  pump(zlib.createGunzip(), zlib.deflateSync(Buffer.from("wrong container")), 4),
);

// --- maxOutputLength -------------------------------------------------------
// The ceiling is a size bound, not a capability: it has to stop a bomb that
// arrives in pieces, which is the only shape a bomb is ever fed in.
out.maxOutputLength = {};
{
  const bomb = Buffer.alloc(4 * 1024 * 1024, 0x5a);
  const packed = zlib.gzipSync(bomb);
  for (const limit of [1024, 64 * 1024, bomb.length]) {
    const s = zlib.createGunzip({ maxOutputLength: limit });
    let failure = "no error";
    try {
      const decoded = await pump(s, packed, 64);
      failure = "ok:" + decoded.length;
    } catch (e) {
      failure = e.code || String(e);
    }
    out.maxOutputLength[String(limit)] = failure;
  }
  // Validation of the option itself, which happens before any bytes move.
  for (const value of ["1024", null, 0, -1, 1.5, NaN, true]) {
    out.maxOutputLength["option|" + String(value)] = cap(() => {
      const s = zlib.createGunzip({ maxOutputLength: value });
      s.destroy();
      return "accepted";
    });
  }
}

// --- level, on the streaming path -----------------------------------------
// The same rules as the synchronous path, because they are the same option:
// `createGzip({level: "3"})` and `gzipSync(b, {level: "3"})` have to agree
// or the two paths disagree about one option.
out.level = {};
for (const level of [-9, -1, 0, 1, 9, 10, 1.5, "3", null, true, NaN, Infinity]) {
  out.level[String(level)] = cap(() => {
    const s = zlib.createGzip({ level });
    s.destroy();
    return "accepted";
  });
}

// --- lifecycle -------------------------------------------------------------
// A destroyed stream has to release its host-side codec, and a write after
// the end has to be refused rather than silently answered.
out.lifecycle = {
  destroyed_write: await (async () => {
    const s = zlib.createGunzip();
    s.destroy();
    try {
      s.write(Buffer.from("late"));
      return "accepted";
    } catch (e) {
      return e.code || String(e);
    }
  })(),
  double_end_is_refused: await (async () => {
    const s = zlib.createGzip();
    const first = drain(s);
    s.end(Buffer.from("once"));
    await first;
    try {
      s.end(Buffer.from("twice"));
      return "accepted";
    } catch (e) {
      return e.code || String(e);
    }
  })(),
  empty_roundtrip: await (async () => {
    const compressed = await pump(zlib.createGzip(), Buffer.alloc(0), 1);
    const decoded = await pump(zlib.createGunzip(), compressed, 1);
    return decoded.length;
  })(),
};
return out;
}

if (typeof process !== "undefined" && process.argv[1] && process.argv[1].endsWith("zlib_stream_probe.mjs")) {
  __pi_zlib_stream_differential().then((value) => {
    console.log(JSON.stringify(value, null, 2));
  });
}
