// Probe: `node:crypto`'s published shape, its argument gate, and every
// deterministic byte the module produces (digest and HMAC vectors, error
// shapes). Entropy itself is never recorded — only its structure (length,
// Buffer-ness, two draws differing). Runs verbatim in the host and under
// node; the recording is fixtures/crypto_node.json.
import cryptoModule, {
  checkPrime,
  checkPrimeSync,
  createHash,
  createHmac,
  getFips,
  getHashes,
  getRandomValues,
  hash,
  hkdf,
  hkdfSync,
  pbkdf2,
  pbkdf2Sync,
  randomBytes,
  randomFill,
  randomFillSync,
  randomInt,
  randomUUID,
  randomUUIDv7,
  scrypt,
  scryptSync,
  secureHeapUsed,
  setFips,
  subtle,
  timingSafeEqual,
  webcrypto,
} from "node:crypto";
import { Buffer } from "node:buffer";

const out = {};
const cap = (fn) => {
  try {
    return { ok: true, value: fn() };
  } catch (e) {
    return { ok: false, name: e.name, code: e.code, message: e.message };
  }
};
const capDom = (fn) => {
  try {
    return { ok: true, value: fn() };
  } catch (e) {
    return {
      ok: false,
      name: e.name,
      code: e.code,
      message: e.message,
      // Node throws a `DOMException` here and so does the host: the class is
      // an engine global (quickjs-ng installs it with `atob`), so this is a
      // real `instanceof` check on both sides.
      isDomException:
        typeof globalThis.DOMException === "function" && e instanceof globalThis.DOMException,
    };
  }
};
const asyncCap = async (fn) => {
  try {
    return { ok: true, value: await fn() };
  } catch (e) {
    return { ok: false, name: e.name, code: e.code, message: e.message };
  }
};
const hex = (bytes) => Buffer.from(bytes).toString("hex");
const isBuffer = (value) => Buffer.isBuffer(value);
const inRange = (value, min, max) => typeof value === "number" && value >= min && value < max;

// -- shape -----------------------------------------------------------------
const PUBLISHED = [
  "randomBytes",
  "randomInt",
  "randomUUID",
  "getRandomValues",
  "createHash",
  "createHmac",
  "getHashes",
  "subtle",
  "webcrypto",
];
// A sample of the names Node publishes and this host does not: the gap is a
// row in docs/NODE_BUILTINS.md, and the probe records which side of it each
// name falls on.
//
// The KDFs and `timingSafeEqual` were in this list until the derivation
// surface landed in `crate::kdf`, and `createCipheriv` / `createDecipheriv` /
// `createSign` / `createVerify` / `getCiphers` until the AES and RSA PKCS#1
// v1.5 backends landed in `crate::cipher` / `crate::signing`; they stay out
// now so that the row is a measurement of the *current* gap rather than a
// stale copy of the old one. `getCurves` / `generatePrime` are the deliberate
// half of the boundary — an empty array from either reads as "this host has
// no curves/primes", which is the same plausible-shaped lie as publishing one.
const NODE_ONLY = [
  "getCurves",
  "generatePrime",
  "createSecretKey",
  "generateKeyPairSync",
  "generateKeySync",
  "createPrivateKey",
  "createPublicKey",
  "X509Certificate",
];

out.shape = {
  published: Object.fromEntries(PUBLISHED.map((name) => [name, typeof cryptoModule[name]])),
  node_only: Object.fromEntries(NODE_ONLY.map((name) => [name, typeof cryptoModule[name]])),
  default_is_module: cryptoModule.default === cryptoModule,
  default_is_buffer: typeof cryptoModule.default,
  webcrypto_subtle_is_module_subtle: webcrypto.subtle === cryptoModule.subtle,
  webcrypto_uuid_is_module_uuid: webcrypto.randomUUID === cryptoModule.randomUUID,
  webcrypto_keys: Object.keys(webcrypto).sort().join(","),
  subtle_sample: Object.fromEntries(
    ["digest", "encrypt", "decrypt", "sign", "verify", "generateKey", "importKey", "deriveBits"].map(
      (name) => [name, typeof subtle[name]],
    ),
  ),
  hashes_type: typeof getHashes === "function" ? "function" : typeof getHashes,
  hashes_cover_sha1: getHashes().includes("sha1"),
  hashes_cover_sha224: getHashes().includes("sha224"),
  hashes_cover_sha256: getHashes().includes("sha256"),
  hashes_cover_sha384: getHashes().includes("sha384"),
  hashes_cover_sha512: getHashes().includes("sha512"),
  hashes_cover_md5: getHashes().includes("md5"),
  hashes_cover_sha3_224: getHashes().includes("sha3-224"),
  hashes_cover_sha3_256: getHashes().includes("sha3-256"),
  hashes_cover_sha3_384: getHashes().includes("sha3-384"),
  hashes_cover_sha3_512: getHashes().includes("sha3-512"),
  // SHAKE is in Node's `getHashes()` and is an extendable-output function
  // rather than a fixed-length digest — Node's `digest()` on it takes an
  // `outputLength` option. Recorded as a *type* so the gap stays visible
  // without pretending this host can answer it.
  hashes_cover_shake128: getHashes().includes("shake128"),
  hashes_cover_shake256: getHashes().includes("shake256"),
  global_crypto_is_webcrypto: globalThis.crypto === webcrypto,
  global_crypto_uuid: typeof globalThis.crypto.randomUUID,
};

// -- randomBytes -----------------------------------------------------------
// Only structure is recorded: an entropy value is different on every run,
// which is the one thing a differential can assert about it.
const draw = randomBytes(4);
const other = randomBytes(4);
out.bytes = {
  len: draw.length,
  is_buffer: isBuffer(draw),
  is_uint8: draw instanceof Uint8Array,
  distinct: hex(draw) !== hex(other),
  zero: randomBytes(0).length,
  one_and_a_half: randomBytes(1.5).length,
  string: cap(() => randomBytes("5")),
  missing: cap(() => randomBytes()),
  null: cap(() => randomBytes(null)),
  nan: cap(() => randomBytes(NaN)),
  negative: cap(() => randomBytes(-1)),
  max_plus_one: cap(() => randomBytes(2 ** 31)),
  huge: cap(() => randomBytes(2 ** 32)),
  infinity: cap(() => randomBytes(Infinity)),
  callback_number: cap(() => randomBytes(4, 3)),
};

// -- randomInt -------------------------------------------------------------
out.int = {
  single_in_range: inRange(randomInt(5), 0, 5),
  pair_in_range: inRange(randomInt(10, 20), 10, 20),
  negative_in_range: inRange(randomInt(-5, 5), -5, 5),
  wide_in_range: inRange(randomInt(0, 2 ** 48 - 1), 0, 2 ** 48),
  same: cap(() => randomInt(5, 5)),
  inverted: cap(() => randomInt(10, 5)),
  zero: cap(() => randomInt(0)),
  string: cap(() => randomInt("5")),
  float: cap(() => randomInt(1.5)),
  nan: cap(() => randomInt(NaN)),
  missing: cap(() => randomInt()),
  too_wide: cap(() => randomInt(2 ** 48)),
  unsafe: cap(() => randomInt(2 ** 53)),
  callback_number: cap(() => randomInt(5, 3)),
};

// -- randomUUID ------------------------------------------------------------
const UUID_V4 = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/;
const uuidFormat = (value) => typeof value === "string" && UUID_V4.test(value);
out.uuid = {
  format: uuidFormat(randomUUID()),
  distinct: randomUUID() !== randomUUID(),
  unbuffered: uuidFormat(randomUUID({ disableEntropyCache: true })),
  empty_options: uuidFormat(randomUUID({})),
  null_options: cap(() => uuidFormat(randomUUID(null))),
  number: cap(() => randomUUID(1)),
  string_options: cap(() => randomUUID("x")),
  bad_disable: cap(() => randomUUID({ disableEntropyCache: "yes" })),
};

// -- getRandomValues -------------------------------------------------------
const u8 = new Uint8Array(8);
const u8Again = getRandomValues(u8);
const u16 = new Uint16Array(4);
const i32 = new Int32Array(2);
const big = new BigInt64Array(1);
const clamped = new Uint8ClampedArray(4);
const empty = new Uint8Array(0);
out.grv = {
  returns_argument: u8Again === u8,
  filled: u8.some((byte) => byte !== 0),
  uint16: getRandomValues(u16) === u16 && u16.length === 4,
  int32: getRandomValues(i32).length,
  bigint64: getRandomValues(big).length,
  clamped: getRandomValues(clamped).length,
  empty: getRandomValues(empty).length,
  max: getRandomValues(new Uint8Array(65536)).length,
  over_quota: capDom(() => getRandomValues(new Uint8Array(65537))),
  data_view: capDom(() => getRandomValues(new DataView(new ArrayBuffer(8)))),
  float64: capDom(() => getRandomValues(new Float64Array(2))),
  float32: capDom(() => getRandomValues(new Float32Array(2))),
  array: capDom(() => getRandomValues([1, 2, 3])),
  array_buffer: capDom(() => getRandomValues(new ArrayBuffer(8))),
  null: capDom(() => getRandomValues(null)),
  missing: capDom(() => getRandomValues()),
  string: capDom(() => getRandomValues("abcd")),
};

// -- createHash ------------------------------------------------------------
const hashDigest = (algorithm, data, encoding) =>
  encoding === undefined
    ? hex(createHash(algorithm).update(data).digest())
    : createHash(algorithm).update(data).digest(encoding);
// SHAKE is the only algorithm whose output length is the caller's, so it is
// the only one whose second argument is read at all.
const shakeDigest = (algorithm, data, options, encoding) =>
  encoding === undefined
    ? hex(createHash(algorithm, options).update(data).digest())
    : createHash(algorithm, options).update(data).digest(encoding);
const seen = createHash("sha256");
out.hash = {
  sha1_abc: hashDigest("sha1", "abc"),
  sha224_abc: hashDigest("sha224", "abc"),
  sha256_abc: hashDigest("sha256", "abc"),
  sha384_abc: hashDigest("sha384", "abc"),
  sha512_abc: hashDigest("sha512", "abc"),
  // FIPS 202. Node publishes these four in `getHashes()`, and the sponge
  // shape is why they live on a different RustCrypto trait generation than
  // everything above — see the `hmac13_with!` note in `digest.rs`.
  sha3_224_abc: hashDigest("sha3-224", "abc"),
  sha3_256_abc: hashDigest("sha3-256", "abc"),
  sha3_384_abc: hashDigest("sha3-384", "abc"),
  sha3_512_abc: hashDigest("sha3-512", "abc"),
  sha3_compact_name: cap(() => hashDigest("sha3224", "abc")),
  sha3_uppercase_name: hashDigest("SHA3-256", "abc"),
  sha3_empty: hashDigest("sha3-256", ""),
  // SHAKE128 / SHAKE256 are extendable-output functions, so their length is
  // the caller's rather than the algorithm's and the default is Node's
  // (16 / 32 bytes — measured, and *not* the FIPS rate).
  shake128_default: hashDigest("shake128", "abc"),
  shake256_default: hashDigest("shake256", "abc"),
  shake128_8: shakeDigest("shake128", "abc", { outputLength: 8 }),
  shake256_16: shakeDigest("shake256", "abc", { outputLength: 16 }),
  shake256_0: shakeDigest("shake256", "abc", { outputLength: 0 }),
  shake256_100: shakeDigest("shake256", "abc", { outputLength: 100 }),
  shake256_empty_options: shakeDigest("shake256", "abc", {}),
  shake256_non_object_options: shakeDigest("shake256", "abc", 5),
  shake256_null_options: shakeDigest("shake256", "abc", null),
  // `outputLength` is read off the prototype chain and read exactly once, at
  // construction — the getter row asserts the count.
  shake256_inherited_length: shakeDigest("shake256", "abc", Object.create({ outputLength: 8 })),
  shake256_length_read_once: (() => {
    let reads = 0;
    const options = { get outputLength() { reads += 1; return 8; } };
    const value = createHash("shake256", options).update("abc").digest("hex");
    return { reads, value };
  })(),
  // Naming a length for a fixed-output digest is an OpenSSL error at
  // *construction* — there is no message to hash yet.
  sha256_output_length: cap(() => createHash("sha256", { outputLength: 16 })),
  md5_output_length: cap(() => createHash("md5", { outputLength: 8 })),
  output_length_negative: cap(() => createHash("shake256", { outputLength: -1 })),
  output_length_fractional: cap(() => createHash("shake256", { outputLength: 2.5 })),
  output_length_nan: cap(() => createHash("shake256", { outputLength: NaN })),
  output_length_infinity: cap(() => createHash("shake256", { outputLength: Infinity })),
  output_length_over_max: cap(() => createHash("shake256", { outputLength: 4294967296 })),
  output_length_string: cap(() => createHash("shake256", { outputLength: "16" })),
  output_length_boolean: cap(() => createHash("shake256", { outputLength: true })),
  output_length_null: cap(() => createHash("shake256", { outputLength: null })),
  output_length_object: cap(() => createHash("shake256", { outputLength: {} })),
  output_length_array: cap(() => createHash("shake256", { outputLength: [] })),
  output_length_bigint: cap(() => createHash("shake256", { outputLength: 8n })),
  output_length_undefined: shakeDigest("shake256", "abc", { outputLength: undefined }),
  // Node's order: the `algorithm` type, then `outputLength`, then the name.
  output_length_before_name: cap(() => createHash("nope", { outputLength: -1 })),
  algorithm_type_before_length: cap(() => createHash(5, { outputLength: -1 })),
  uppercase_name: hashDigest("SHA-256", "abc"),
  chained: createHash("sha256").update("a").update("bc").digest("hex"),
  returns_self: seen.update("a") === seen,
  base64: createHash("sha256").update("abc").digest("base64"),
  base64url: createHash("sha256").update("abc").digest("base64url"),
  latin1: createHash("sha256").update("abc").digest("latin1"),
  view_data: hashDigest("sha256", new Uint8Array([0x61, 0x62, 0x63])),
  hex_encoding: createHash("sha256").update("616263", "hex").digest("hex"),
  empty: hashDigest("sha256", ""),
  digest_is_buffer: isBuffer(createHash("sha256").update("a").digest()),
  digest_string_is_not_buffer: isBuffer(createHash("sha256").update("a").digest("hex")),
  copy_type: typeof createHash("sha256").copy,
  unknown_encoding: cap(() => createHash("sha256").update("a", "nope").digest("hex")),
  hex_odd_length: cap(() => createHash("sha256").update("a", "hex").digest("hex")),
  digest_unknown_encoding: cap(() => isBuffer(createHash("sha256").update("a").digest("nope"))),
  digest_buffer_option: cap(() => isBuffer(createHash("sha256").update("a").digest("buffer"))),
  array_data: cap(() => createHash("sha256").update([1, 2, 3])),
  number_data: cap(() => createHash("sha256").update(42)),
  unknown_algorithm: cap(() => createHash("nope")),
  md5: cap(() => hashDigest("md5", "abc")),
  empty_algorithm: cap(() => createHash("")),
  number_algorithm: cap(() => createHash(256)),
  missing_algorithm: cap(() => createHash()),
  reused: cap(() => {
    const hash = createHash("sha256");
    hash.update("a").digest();
    hash.update("b");
  }),
  reused_digest: cap(() => {
    const hash = createHash("sha256");
    hash.update("a").digest();
    return hash.digest("hex");
  }),
};

// -- createHmac ------------------------------------------------------------
// RFC 4231 vectors, plus the RFC 2202 SHA-1 one the Node docs print.
const hmacDigest = (algorithm, key, data, encoding) =>
  encoding === undefined
    ? hex(createHmac(algorithm, key).update(data).digest())
    : createHmac(algorithm, key).update(data).digest(encoding);
const KEY_0B = Buffer.alloc(20, 0x0b);
const seenHmac = createHmac("sha256", "key");
out.hmac = {
  rfc4231_case1: hmacDigest("sha256", KEY_0B, "Hi There"),
  rfc4231_case2: hmacDigest("sha256", "Jefe", "what do ya want for nothing?"),
  sha1: hmacDigest("sha1", "key", "The quick brown fox jumps over the lazy dog"),
  sha512: hmacDigest("sha512", "key", "The quick brown fox jumps over the lazy dog"),
  // The same three algorithms as PRFs. A `false` here would be a silently
  // wrong MAC rather than a refusal, so it is worth a differential row of
  // its own per size class.
  sha3_224: hmacDigest("sha3-224", "key", "The quick brown fox jumps over the lazy dog"),
  sha3_256: hmacDigest("sha3-256", "key", "The quick brown fox jumps over the lazy dog"),
  sha3_512: hmacDigest("sha3-512", "key", "The quick brown fox jumps over the lazy dog"),
  sha3_long_key: hmacDigest("sha3-256", Buffer.alloc(200, 0x0b), "abc"),
  // A sponge has no fixed block size, so a MAC over one is refused — at
  // `createHmac`, not at `digest`, and with no `code`.
  shake128: cap(() => hmacDigest("shake128", "key", "abc")),
  shake256: cap(() => hmacDigest("shake256", "key", "abc")),
  chained: createHmac("sha256", "key").update("a").update("bc").digest("hex"),
  returns_self: seenHmac.update("a") === seenHmac,
  buffer_key: hmacDigest("sha256", Buffer.from("key"), "abc"),
  hex_key: hex(createHmac("sha256", "6b6579", { encoding: "hex" }).update("abc").digest()),
  view_key: hmacDigest("sha256", new Uint8Array([0x6b, 0x65, 0x79]), "abc"),
  base64: createHmac("sha256", "key").update("abc").digest("base64"),
  digest_is_buffer: isBuffer(createHmac("sha256", "key").update("a").digest()),
  empty_data: hmacDigest("sha256", "key", ""),
  missing_key: cap(() => createHmac("sha256")),
  null_key: cap(() => createHmac("sha256", null)),
  number_key: cap(() => createHmac("sha256", 42)),
  unknown_algorithm: cap(() => hmacDigest("nope", "key", "abc")),
  md5: cap(() => hmacDigest("md5", "key", "abc")),
  number_algorithm: cap(() => createHmac(256, "key")),
  unknown_encoding: cap(() => createHmac("sha256", "key").update("a", "nope").digest("hex")),
  key_unknown_encoding: cap(() => createHmac("sha256", "key", { encoding: "nope" }).update("a").digest("hex")),
  options_number: cap(() => isBuffer(createHmac("sha256", "key", 5).update("a").digest())),
  options_string: cap(() => isBuffer(createHmac("sha256", "key", "hex").update("a").digest())),
  reused: cap(() => {
    const hmac = createHmac("sha256", "key");
    hmac.update("a").digest();
    hmac.update("b");
  }),
  reused_digest: cap(() => {
    const hmac = createHmac("sha256", "key");
    hmac.update("a").digest();
    return hmac.digest("hex");
  }),
};

// -- pbkdf2 ----------------------------------------------------------------
// `pbkdf2Sync` and `pbkdf2` take their five arguments positionally, and
// every one of the five is gated. The digest has **no** default in v24 —
// the docs say sha1, and passing nothing is `ERR_INVALID_ARG_TYPE` naming
// `"digest"`, which is one of the two places this host's contract is
// written from measurement rather than from the documentation.
out.pbkdf2 = {
  sha256_1000_32: pbkdf2Sync("password", "salt", 1000, 32, "sha256").toString("hex"),
  sha1_1000_20: pbkdf2Sync("password", "salt", 1000, 20, "sha1").toString("hex"),
  sha512_1000_64: pbkdf2Sync("password", "salt", 1000, 64, "sha512").toString("hex"),
  // v24 takes a SHA-3 PRF here even though RFC 8018 only requires "a PRF",
  // and even though `createHash` reaching it took a second crate generation.
  sha3_256_1000_32: pbkdf2Sync("password", "salt", 1000, 32, "sha3-256").toString("hex"),
  sha3_512_1000_64: pbkdf2Sync("password", "salt", 1000, 64, "sha3-512").toString("hex"),
  sha3_multi_block: pbkdf2Sync("password", "salt", 1000, 100, "sha3-256").toString("hex"),
  sha3_iter_one: pbkdf2Sync("pw", "salt", 1, 32, "sha3-256").toString("hex"),
  // A SHAKE PRF is an accepted *name* and a failed derivation, so it reports
  // the bare `Deriving bits failed` rather than an invalid-digest error — and
  // the checks above the derivation still run first.
  shake128: cap(() => pbkdf2Sync("pw", "salt", 1000, 32, "shake128").toString("hex")),
  shake256: cap(() => pbkdf2Sync("pw", "salt", 1000, 32, "shake256").toString("hex")),
  shake256_bad_iterations: cap(() => pbkdf2Sync("pw", "salt", 0, 32, "shake256").toString("hex")),
  buffer_password: pbkdf2Sync(Buffer.from("password"), Buffer.from("salt"), 1000, 32, "sha256").toString("hex"),
  uint8_salt: pbkdf2Sync("password", new Uint8Array([115, 97, 108, 116]), 1000, 32, "sha256").toString("hex"),
  is_buffer: Buffer.isBuffer(pbkdf2Sync("pw", "salt", 10, 8, "sha256")),
  short_output: Array.from(pbkdf2Sync("pw", "salt", 1000, 4, "sha256")),
  iter_one: pbkdf2Sync("pw", "salt", 1, 32, "sha256").toString("hex"),
  no_digest: cap(() => pbkdf2Sync("pw", "salt", 1000, 32)),
  no_iterations: cap(() => pbkdf2Sync("pw", "salt", undefined, 32, "sha256")),
  no_keylen: cap(() => pbkdf2Sync("pw", "salt", 1000, undefined, "sha256")),
  keylen_misread_as_digest: cap(() => pbkdf2Sync("pw", "salt", 1000, "sha256")),
  bad_digest: cap(() => pbkdf2Sync("pw", "salt", 1000, 32, "nope")),
  zero_iterations: cap(() => pbkdf2Sync("pw", "salt", 0, 32, "sha256")),
  negative_iterations: cap(() => pbkdf2Sync("pw", "salt", -1, 32, "sha256")),
  huge_iterations: cap(() => pbkdf2Sync("pw", "salt", 2 ** 31, 32, "sha256")),
  bare_array_password: cap(() => pbkdf2Sync([1, 2, 3], "salt", 1000, 32, "sha256")),
  number_password: cap(() => pbkdf2Sync(5, "salt", 1000, 32, "sha256")),
  no_salt: cap(() => pbkdf2Sync("pw", undefined, 1000, 32, "sha256")),
  async_shape: cap(() => typeof pbkdf2("pw", "salt", 1000, 32, "sha256", () => 0).then),
};

// -- hkdf ------------------------------------------------------------------
// `hkdfSync` returns an **ArrayBuffer**, where `pbkdf2Sync` and
// `scryptSync` return a Buffer. That asymmetry is Node's, and the host
// reproduces it: an extension that does `hkdfSync(...).toString("hex")`
// gets "[object ArrayBuffer]" on both sides.
out.hkdf = {
  sha256_42: hex(hkdfSync("sha256", Buffer.alloc(22, 0x0b), Buffer.from("salt"), Buffer.from("info"), 42)),
  sha256_empty_info: hex(hkdfSync("sha256", Buffer.alloc(22, 0x0b), Buffer.from("salt"), "", 42)),
  sha1_42: hex(hkdfSync("sha1", Buffer.from("ikm"), Buffer.from("salt"), Buffer.from("info"), 42)),
  sha512_64: hex(hkdfSync("sha512", Buffer.from("ikm"), Buffer.from("salt"), Buffer.from("info"), 64)),
  // A SHAKE-derived digest is accepted as the HKDF digest for the same
  // reason it is accepted by `createHash`: it is a `digest` 0.11 core.
  sha3_256_42: hex(hkdfSync("sha3-256", Buffer.from("ikm"), Buffer.from("salt"), Buffer.from("info"), 42)),
  sha3_224_64: hex(hkdfSync("sha3-224", Buffer.from("ikm"), Buffer.from("salt"), Buffer.from("info"), 64)),
  // The XOF refusal, and the boundary that fixes which `HashLen` Node
  // substitutes for it: `255 * 32` gets as far as OpenSSL for `shake256`
  // while `255 * 32 + 1` is already `ERR_CRYPTO_INVALID_KEYLEN`.
  shake256: cap(() => hex(hkdfSync("shake256", Buffer.from("ikm"), Buffer.from("salt"), Buffer.from("info"), 42))),
  shake128: cap(() => hex(hkdfSync("shake128", Buffer.from("ikm"), Buffer.from("salt"), Buffer.from("info"), 42))),
  shake256_at_max_length: cap(() => hkdfSync("shake256", Buffer.alloc(22, 0x0b), Buffer.from("salt"), "", 255 * 32).byteLength),
  shake256_over_max_length: cap(() => hkdfSync("shake256", Buffer.alloc(22, 0x0b), Buffer.from("salt"), "", 255 * 32 + 1).byteLength),
  shake128_at_max_length: cap(() => hkdfSync("shake128", Buffer.alloc(22, 0x0b), Buffer.from("salt"), "", 255 * 16).byteLength),
  shake128_over_max_length: cap(() => hkdfSync("shake128", Buffer.alloc(22, 0x0b), Buffer.from("salt"), "", 255 * 16 + 1).byteLength),
  all_strings: hex(hkdfSync("sha256", "ikm-value-1234567890", "salt", "info", 42)),
  empty_ikm: hex(hkdfSync("sha256", Buffer.alloc(0), Buffer.from("salt"), "", 8)),
  is_array_buffer: hkdfSync("sha256", Buffer.alloc(22, 0x0b), Buffer.from("salt"), "", 8) instanceof ArrayBuffer,
  is_buffer: Buffer.isBuffer(hkdfSync("sha256", Buffer.alloc(22, 0x0b), Buffer.from("salt"), "", 8)),
  short_output: Array.from(new Uint8Array(hkdfSync("sha256", Buffer.alloc(22, 0x0b), Buffer.from("salt"), "", 4))),
  // RFC 5869's ceiling: 255 blocks of the hash output.
  at_max_length: hkdfSync("sha256", Buffer.alloc(22, 0x0b), Buffer.from("salt"), "", 255 * 32).byteLength,
  no_digest: cap(() => hkdfSync(undefined, Buffer.alloc(22, 0x0b), Buffer.from("salt"), "", 42)),
  bad_digest: cap(() => hkdfSync("nope", Buffer.alloc(22, 0x0b), Buffer.from("salt"), "", 42)),
  no_salt: cap(() => hkdfSync("sha256", Buffer.alloc(22, 0x0b), undefined, "", 42)),
  no_info: cap(() => hkdfSync("sha256", Buffer.alloc(22, 0x0b), Buffer.from("salt"), undefined, 42)),
  no_length: cap(() => hkdfSync("sha256", Buffer.alloc(22, 0x0b), Buffer.from("salt"), "")),
  string_length: cap(() => hkdfSync("sha256", Buffer.alloc(22, 0x0b), Buffer.from("salt"), "", "42")),
  zero_length: cap(() => hkdfSync("sha256", Buffer.alloc(22, 0x0b), Buffer.from("salt"), "", 0)),
  negative_length: cap(() => hkdfSync("sha256", Buffer.alloc(22, 0x0b), Buffer.from("salt"), "", -1)),
  over_max_length: cap(() => hkdfSync("sha256", Buffer.alloc(22, 0x0b), Buffer.from("salt"), "", 255 * 32 + 1)),
  bare_array_ikm: cap(() => hkdfSync("sha256", [1, 2, 3], Buffer.from("salt"), "", 8)),
  async_shape: cap(() => typeof hkdf("sha256", Buffer.alloc(22, 0x0b), "salt", "info", 42, () => 0).then),
};

// -- scrypt ----------------------------------------------------------------
// `N` is the work factor itself, not its base-2 logarithm, and it must be a
// power of two greater than one. A `0` for any of `N` / `r` / `p` is not
// rejected — it falls back to the default, which is why `{N: 0}` and a bare
// call agree. Both are reproduced rather than tidied: a caller relying on
// "0 means default" works, and a caller expecting a rejection does not get
// one it was promised by this host rather than by Node.
out.scrypt = {
  explicit: hex(scryptSync("pw", Buffer.alloc(16), 64, { N: 16, r: 8, p: 1 })),
  defaults: hex(scryptSync("pw", Buffer.alloc(16), 64)),
  n_16384_equals_default: hex(scryptSync("pw", Buffer.alloc(16), 64, { N: 16384 })),
  n_zero_falls_back: hex(scryptSync("pw", Buffer.alloc(16), 64, { N: 0 })),
  r_zero_falls_back: hex(scryptSync("pw", Buffer.alloc(16), 64, { N: 16, r: 0 })),
  p_zero_falls_back: hex(scryptSync("pw", Buffer.alloc(16), 64, { N: 16, p: 0 })),
  n_two: hex(scryptSync("pw", Buffer.alloc(16), 64, { N: 2 })),
  r_one: hex(scryptSync("pw", Buffer.alloc(16), 64, { N: 16, r: 1 })),
  p_two: hex(scryptSync("pw", Buffer.alloc(16), 64, { N: 16, r: 8, p: 2 })),
  n_4096: hex(scryptSync("pw", Buffer.alloc(16), 64, { N: 4096 })),
  is_buffer: Buffer.isBuffer(scryptSync("pw", Buffer.alloc(16), 64)),
  no_keylen: cap(() => scryptSync("pw", Buffer.alloc(16))),
  no_password: cap(() => scryptSync(undefined, Buffer.alloc(16), 64)),
  no_salt: cap(() => scryptSync("pw", undefined, 64)),
  n_one: cap(() => scryptSync("pw", Buffer.alloc(16), 64, { N: 1 })),
  n_three: cap(() => scryptSync("pw", Buffer.alloc(16), 64, { N: 3 })),
  n_14_is_not_a_power_of_two: cap(() => scryptSync("pw", Buffer.alloc(16), 64, { N: 14 })),
  maxmem_too_small: cap(() => hex(scryptSync("pw", Buffer.alloc(16), 64, { N: 16, maxmem: 16 }))),
  maxmem_sufficient: hex(scryptSync("pw", Buffer.alloc(16), 64, { N: 4096, maxmem: 100 * 1024 * 1024 })),
};

// -- checkPrime ------------------------------------------------------------
// Node's `checkPrime` takes a bigint or a byte buffer, **never a number** —
// `checkPrimeSync(7)` is `ERR_INVALID_ARG_TYPE`. The host's op channel is
// JSON, which has no bigint, so the value crosses as a decimal string; that
// is invisible to the caller but is why the argument gate lives in JS.
const primeBig = (value) => {
  const bytes = Buffer.alloc(8);
  bytes.writeBigUInt64BE(BigInt(value));
  return bytes;
};
out.checkPrime = {
  small: [2n, 3n, 4n, 5n, 7n, 9n, 11n, 13n].map((n) => checkPrimeSync(n)),
  // The Carmichael numbers: composites that pass a Fermat test to every
  // base, and the reason a trial-division check is not enough.
  carmichael: [561n, 1105n, 1729n, 2465n, 2821n, 6601n, 8911n, 10585n, 15841n].map((n) => checkPrimeSync(n)),
  just_under_2_32: [3215031750n, 3215031751n].map((n) => checkPrimeSync(n)),
  zero_and_one: [checkPrimeSync(0n), checkPrimeSync(1n)],
  negative: cap(() => checkPrimeSync(-7n)),
  buffer_prime: checkPrimeSync(primeBig(7)),
  buffer_composite: checkPrimeSync(primeBig(8)),
  // Beyond `u64`: the reason the primality test is arbitrary-precision
  // rather than the 128-bit one a `u64` host could get away with. All
  // three of these are Mersenne primes.
  mersenne_61: checkPrimeSync(2n ** 61n - 1n),
  mersenne_89: checkPrimeSync(2n ** 89n - 1n),
  mersenne_107: checkPrimeSync(2n ** 107n - 1n),
  mersenne_127: checkPrimeSync(2n ** 127n - 1n),
  mersenne_521: checkPrimeSync(2n ** 521n - 1n),
  // A Fermat prime, and a composite of the same shape one higher.
  fermat_5: checkPrimeSync(2n ** 32n + 1n),
  fermat_5_plus_2: checkPrimeSync(2n ** 32n + 3n),
  fermat_6: checkPrimeSync(2n ** 64n + 1n),
  no_arg: cap(() => checkPrimeSync()),
  number: cap(() => checkPrimeSync(7)),
  float: cap(() => checkPrimeSync(2.5)),
  string: cap(() => checkPrimeSync("7")),
  bare_array: cap(() => checkPrimeSync([1, 2, 3])),
  async_shape: cap(() => typeof checkPrime(7n, () => 0).then),
};

// -- hash / randomFill / timingSafeEqual ------------------------------------
out.newExports = {
  hash_sha256: hash("sha256", Buffer.from("abc"), "hex"),
  hash_sha512_prefix: hash("sha512", Buffer.from("abc"), "hex").slice(0, 32),
  hash_sha1: hash("sha1", Buffer.from("abc"), "hex"),
  hash_sha3: cap(() => hash("sha3-256", Buffer.from("abc"), "hex")),
  hash_string_input: hash("sha256", "abc", "hex"),
  hash_base64: hash("sha256", Buffer.from("abc"), "base64"),
  // Omitting the encoding yields hex, not a Buffer.
  hash_default_encoding: hash("sha256", Buffer.from("abc")),
  hash_bad_encoding: cap(() => hash("sha256", Buffer.from("abc"), "nope")),
  hash_no_digest: cap(() => hash(undefined, Buffer.from("abc"), "hex")),
  hash_no_data: cap(() => hash("sha256", undefined, "hex")),
  hash_number_digest: cap(() => hash(256, Buffer.from("abc"), "hex")),
  random_fill_returns_input: (() => {
    const target = Buffer.alloc(8);
    return randomFillSync(target) === target;
  })(),
  random_fill_is_buffer: Buffer.isBuffer(randomFillSync(Buffer.alloc(8))),
  random_fill_uint8array: (() => {
    const target = new Uint8Array(4);
    randomFillSync(target);
    return target.length;
  })(),
  random_fill_fills: (() => {
    const target = Buffer.alloc(64);
    randomFillSync(target);
    return new Set(target).size > 1;
  })(),
  random_fill_bare_array: cap(() => randomFillSync([1, 2, 3])),
  random_fill_no_arg: cap(() => randomFillSync()),
  random_fill_async_shape: cap(() => typeof randomFill(Buffer.alloc(4), () => 0).then),
  timing_safe_equal_same: timingSafeEqual(Buffer.alloc(4, 1), Buffer.alloc(4, 1)),
  timing_safe_equal_differs: timingSafeEqual(Buffer.alloc(4, 1), Buffer.alloc(4, 2)),
  timing_safe_equal_length_mismatch: cap(() => timingSafeEqual(Buffer.alloc(4), Buffer.alloc(3))),
  timing_safe_equal_no_arg: cap(() => timingSafeEqual()),
  get_fips: getFips(),
  set_fips_true: cap(() => setFips(true)),
  set_fips_false: cap(() => setFips(false)),
  secure_heap_used: secureHeapUsed(),
};

// -- randomUUIDv7 ----------------------------------------------------------
// RFC 9562 section 5.7. The timestamp is not recorded — it is the clock —
// but the version nibble, the variant bits, the text shape and the fact
// that twenty draws are twenty identifiers all are.
const v7 = randomUUIDv7();
const v7Hex = v7.replace(/-/g, "");
out.uuidV7 = {
  length: v7.length,
  version: v7Hex[12],
  // The 16th nibble is *random*, one of `89ab` (RFC 4122 variant 10) — so
  // recording the value itself would make the baseline fail on every run
  // that happened to draw the other three. What is asserted is the class.
  variant_is_rfc4122: "89ab".includes(v7Hex[16]),
  shape: /^[0-9a-f]{8}-[0-9a-f]{4}-7[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/.test(v7),
  distinct: randomUUIDv7() !== v7,
  twenty_distinct: new Set(Array.from({ length: 20 }, () => randomUUIDv7())).size,
  // RFC 9562 puts a 48-bit `unix_ts_ms` in the leading bits, which in the
  // hyphenated form is the first 12 hex digits — `xxxxxxxx-xxxx` — with the
  // version nibble *after* them, not inside them. The previous
  // `timestamp_is_prefix` regex expected `…-7`, i.e. it treated the third
  // group as a continuation of the first, so it could only ever be false.
  // Checked against the wall clock rather than recorded, because a recorded
  // timestamp differs on every run.
  timestamp_is_epoch_ms: (() => {
    const ms = parseInt(v7.slice(0, 8) + v7.slice(9, 13), 16);
    return ms <= Date.now() + 1000;
  })(),
  webcrypto_has_v7: typeof webcrypto.randomUUIDv7,
};

// -- subtle ----------------------------------------------------------------
// WebCrypto is promise-shaped, so these are awaited before the differential
// is returned.
out.subtle = {
  sha1_abc: hex(new Uint8Array(await subtle.digest("SHA-1", Buffer.from("abc")))),
  sha256_abc: hex(new Uint8Array(await subtle.digest("SHA-256", Buffer.from("abc")))),
  sha384_abc: hex(new Uint8Array(await subtle.digest("SHA-384", Buffer.from("abc")))),
  sha512_abc: hex(new Uint8Array(await subtle.digest("SHA-512", Buffer.from("abc")))),
  lowercase_name: hex(new Uint8Array(await subtle.digest("sha-256", Buffer.from("abc")))),
  name_object: hex(new Uint8Array(await subtle.digest({ name: "SHA-256" }, Buffer.from("abc")))),
  view_data: createHash("sha1").update(new Uint8Array([1, 2, 3])).digest("hex"),
  subtle_view: hex(new Uint8Array(await subtle.digest("SHA-256", new Uint8Array([1, 2, 3])))),
  array_buffer: hex(new Uint8Array(await subtle.digest("SHA-256", new Uint8Array([1, 2, 3]).buffer))),
  result_is_array_buffer: (await subtle.digest("SHA-256", Buffer.from("abc"))) instanceof ArrayBuffer,
  result_byte_length: (await subtle.digest("SHA-256", Buffer.from("abc"))).byteLength,
  unknown_algorithm: await asyncCap(() => subtle.digest("MD5", Buffer.from("abc"))),
  // The WebCrypto registry is narrower than `getHashes()`, and it spells
  // names the other way. Measured: `md5` and `sha224` are `createHash`
  // names WebCrypto refuses, and the hyphen is required here where
  // `createHash` does not care.
  md5_rejected: await asyncCap(() => subtle.digest("md5", Buffer.from("abc"))),
  sha224_rejected: await asyncCap(() => subtle.digest("SHA-224", Buffer.from("abc"))),
  unhyphenated_rejected: await asyncCap(() => subtle.digest("sha256", Buffer.from("abc"))),
  hyphenated_lowercase: hex(new Uint8Array(await subtle.digest("sha-256", Buffer.from("abc")))),
  number_algorithm: await asyncCap(() => subtle.digest(256, Buffer.from("abc"))),
  string_data: await asyncCap(() => subtle.digest("SHA-256", "abc")),
  array_data: await asyncCap(() => subtle.digest("SHA-256", [1, 2, 3])),
  number_data: await asyncCap(() => subtle.digest("SHA-256", 42)),
};

export async function __pi_crypto_differential() {
  return out;
}

__pi_crypto_differential().then(
  (recording) => console.log(JSON.stringify(recording, null, 1)),
  (error) => {
    console.error(error);
  },
);
