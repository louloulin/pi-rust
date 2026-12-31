// Probe: node:zlib's published shape, its validation order, and the
// round-trips that must agree byte for byte. Runs verbatim in the host
// and under node; the recording is fixtures/zlib_node.json.
import zlib from "node:zlib";
import crypto from "node:crypto";

// The host harness cannot read `console.log` (it goes to `host_log`), so
// the same body answers both ways: an exported function for the host, and
// a `console.log` for a bare `node tests/fixtures/zlib_probe.mjs`.
export function __pi_zlib_differential() {
const out = {};
const cap = (fn) => {
  try {
    const v = fn();
    return { ok: true, value: v };
  } catch (e) {
    return { ok: false, name: e.name, code: e.code, message: e.message };
  }
};

// --- shape -----------------------------------------------------------------
out.shape = {
  keys: Object.keys(zlib).sort().join(","),
  default_is_module: zlib.default === zlib,
  constants_keys: Object.keys(zlib.constants).sort().join(","),
  // `codes` is not an alias for `constants` on Node: it is the nine
  // return codes, each in both directions. Recorded here so the host's
  // table is checked against Node's rather than against this file.
  codes: Object.keys(zlib.codes).sort().map((k) => k + ":" + zlib.codes[k]).join(","),
  constants_frozen: Object.isFrozen(zlib.constants),
  each: Object.keys(zlib)
    .sort()
    .map((k) => k + ":" + typeof zlib[k])
    .join(","),
};

// --- compression level validation ------------------------------------------
// Node rejects a level outside -1..=9 with a RangeError; the boundary
// values and the non-integer shapes are the interesting half.
const LEVEL_PROBE = [-9, -2, -1, 0, 1, 9, 10, 1.5, "3", null, true, NaN, Infinity];
out.level = {};
for (const op of ["deflateSync", "gzipSync", "deflateRawSync"]) {
  for (const level of LEVEL_PROBE) {
    out.level[op + "|" + String(level)] = cap(() => zlib[op](Buffer.from("hi"), { level }).length);
  }
}
out.zstdLevel = {};
for (const level of LEVEL_PROBE) {
  out.zstdLevel["options.params|" + String(level)] = cap(
    () => zlib.zstdCompressSync(Buffer.from("hi"), { params: { 100: level } }).length,
  );
  out.zstdLevel["options.level|" + String(level)] = cap(
    () => zlib.zstdCompressSync(Buffer.from("hi"), { level }).length,
  );
}

// --- argument validation ---------------------------------------------------
// A compressor takes bytes; a decompressor takes bytes. The interesting
// question is what each one says about a *string*, since an extension
// that forgot `.toString()` should get a named error rather than a
// silently wrong answer.
out.args = {};
for (const op of [
  "deflateSync", "inflateSync", "deflateRawSync", "inflateRawSync",
  "gzipSync", "gunzipSync", "zstdCompressSync", "zstdDecompressSync",
  "crc32",
]) {
  out.args[op + "|no-args"] = cap(() => zlib[op]());
  out.args[op + "|string"] = cap(() => zlib[op]("hello"));
  out.args[op + "|null"] = cap(() => zlib[op](null));
  out.args[op + "|number"] = cap(() => zlib[op](42));
  out.args[op + "|array"] = cap(() => zlib[op]([1, 2, 3]));
  out.args[op + "|empty"] = cap(() => zlib[op](Buffer.alloc(0)));
  out.args[op + "|object"] = cap(() => zlib[op]({}));
}

// --- round-trips, byte for byte -------------------------------------------
// Deterministic inputs: the codec is ours, so a mismatch has to be in
// the framing or the options, not in the compressor's search.
const INPUTS = {
  empty: Buffer.alloc(0),
  one: Buffer.from([0x41]),
  ascii: Buffer.from("hello world"),
  nul: Buffer.from([0x00, 0x01, 0x02, 0xff]),
  repeat: Buffer.alloc(4096, 0x5a),
  random: crypto.createHash("sha256").update("seed").digest(),
};
out.roundtrip = {};
for (const [name, buf] of Object.entries(INPUTS)) {
  out.roundtrip["len|" + name] = buf.length;
  out.roundtrip["deflate|" + name] = zlib.deflateSync(buf).toString("base64");
  out.roundtrip["inflate|" + name] = zlib.inflateSync(zlib.deflateSync(buf)).toString("base64");
  out.roundtrip["deflateRaw|" + name] = zlib.deflateRawSync(buf).toString("base64");
  out.roundtrip["inflateRaw|" + name] =
    zlib.inflateRawSync(zlib.deflateRawSync(buf)).toString("base64");
  out.roundtrip["gzip|" + name] = zlib.gzipSync(buf).toString("base64");
  out.roundtrip["gunzip|" + name] = zlib.gunzipSync(zlib.gzipSync(buf)).toString("base64");
  out.roundtrip["zstd|" + name] = zlib.zstdCompressSync(buf).toString("base64");
  out.roundtrip["zstdDec|" + name] = zlib.zstdDecompressSync(zlib.zstdCompressSync(buf)).toString("base64");
  out.roundtrip["crc32|" + name] = zlib.crc32(buf);
}

// crc32's second argument is the running value, which is what makes a
// streaming checksum expressible without a stateful object.
out.crc32 = {};
const RUNNING = [undefined, 0, 1, 0xffffffff, 0x12345678, -1, 1.5, "16", NaN];
for (const seed of RUNNING) {
  const label = seed === undefined ? "none" : String(seed);
  out.crc32[label] = cap(() => zlib.crc32(Buffer.from("hello"), seed));
  out.crc32["chained|" + label] = cap(() => {
    let v = 0;
    for (let i = 0; i < 5; i++) v = zlib.crc32(Buffer.from([0x41]), v);
    return zlib.crc32(Buffer.from("hello"), seed === undefined ? v : v);
  });
}

// --- level changes the bytes, not the result ------------------------------
// Compression level is observable in the *output*, which is the reason
// the level is threaded to the host at all.
out.level_effect = {};
for (const level of [0, 1, 6, 9]) {
  out.level_effect["deflate|" + level] = zlib
    .deflateSync(INPUTS.repeat, { level })
    .length;
  out.level_effect["gzip|" + level] = zlib.gzipSync(INPUTS.repeat, { level }).length;
}

// --- corrupt input is a named error, not a panic --------------------------
out.corrupt = {};
const good = zlib.deflateSync(INPUTS.ascii);
for (const [name, bytes] of [
  ["truncated", good.subarray(0, good.length - 1)],
  ["flipped", (() => { const b = Buffer.from(good); b[3] ^= 0xff; return b; })()],
  ["garbage", Buffer.from([0xde, 0xad, 0xbe, 0xef])],
  ["text", Buffer.from("not compressed at all")],
]) {
  out.corrupt["inflate|" + name] = cap(() => zlib.inflateSync(bytes).toString("hex"));
  out.corrupt["gunzip|" + name] = cap(() => zlib.gunzipSync(bytes).toString("hex"));
  out.corrupt["inflateRaw|" + name] = cap(() => zlib.inflateRawSync(bytes).toString("hex"));
  out.corrupt["zstdDec|" + name] = cap(() => zlib.zstdDecompressSync(bytes).toString("hex"));
}

// --- cross-codec refusals --------------------------------------------------
// Each decompressor only accepts its own format. A caller that picked the
// wrong one has to be told, not handed a partial answer.
out.cross = {};
out.cross["gzip_into_inflate"] = cap(() => zlib.inflateSync(zlib.gzipSync(INPUTS.ascii)).length);
out.cross["deflateRaw_into_inflate"] = cap(() =>
  zlib.inflateSync(zlib.deflateRawSync(INPUTS.ascii)).length,
);
out.cross["gzip_into_gunzip"] = cap(() => zlib.gunzipSync(zlib.deflateSync(INPUTS.ascii)).length);
out.cross["gzip_into_zstdDec"] = cap(() =>
  zlib.zstdDecompressSync(zlib.gzipSync(INPUTS.ascii)).length,
);

return out;
}

console.log(JSON.stringify(__pi_zlib_differential(), null, 1));
