//! `node:crypto` — the hashing, MAC and entropy surface the extension
//! corpus calls.
//!
//! # Why this file exists when the ops already did
//!
//! `crypto.randomBytes`, `crypto.digest` and `crypto.hmac` were already
//! Rust: `getrandom` behind the first, the RustCrypto `sha1` / `sha2` /
//! `hmac` crates behind the other two. What the prelude still owned was the
//! *module object* and every scrap of the argument contract in front of
//! those ops — and that contract is where the bugs were.
//!
//! # What the differential found
//!
//! `tests/fixtures/crypto_probe.mjs` runs verbatim here and under Node
//! v24.16.0, which recorded `tests/fixtures/crypto_node.json`. The recording
//! is the argument for every rule in the
//! install script, and it found the prelude wrong in ways no other test
//! could see:
//!
//! * **`randomBytes(size)` coerced its argument.** `Number(size) >>> 0`
//!   accepted `"5"` where Node answers `ERR_INVALID_ARG_TYPE`, turned `-1`
//!   into `4294967295` where Node answers `ERR_OUT_OF_RANGE`, and made
//!   `randomBytes(NaN)` mean `randomBytes(0)`. Node's `assertSize` is: of
//!   *type* number, not NaN, in `0..=2147483647`, and only then truncated
//!   toward zero — `randomBytes(1.5)` is a one-byte buffer.
//! * **`randomInt` sampled 32 bits.** Node's `RAND_MAX` is `2^48 - 1`, so
//!   `randomInt(0, 2 ** 40)` works there and did not here, and
//!   `randomInt(5, 5)` raised a message that was not Node's
//!   `ERR_OUT_OF_RANGE`. The sampling now lives in Rust
//!   (`crypto.randomInt`) as a direct transcription of Node's algorithm:
//!   six bytes read as a 48-bit integer, redrawn while it sits above the
//!   largest multiple of the range.
//! * **`createHash` accepted an unknown algorithm until `digest()`.** Node
//!   raises at *construction*: `createHash("nope")` is
//!   `Error: Digest method not supported` with no `code`, while
//!   `createHmac("nope", key)` is a `TypeError` with
//!   `ERR_CRYPTO_INVALID_DIGEST`. One cause, two errors, so both are
//!   written out.
//! * **`Hmac.digest()` after finalization returns an empty digest** where
//!   `Hash.digest()` throws `ERR_CRYPTO_HASH_FINALIZED`. The prelude made
//!   both throw.
//! * **`getRandomValues` did not reject like a `DOMException`.** Node
//!   throws `TypeMismatchError` (code 17) / `QuotaExceededError` (code 22);
//!   the prelude threw plain `Error`s.
//! * **`crypto.getHashes()` was missing entirely.** It is now generated
//!   from the Rust algorithm table, so it cannot drift from what the host
//!   can actually compute.
//! * **`subtle` and `createHash` shared one algorithm list, and they must
//!   not.** WebCrypto's registry is narrower — `md5` and `sha224` are
//!   `NotSupportedError` there though `createHash` takes them — and it
//!   spells names the other way: the hyphen is required, so
//!   `subtle.digest("sha256", …)` is rejected where
//!   `createHash("sha256")` is fine. The host answered both, which is a
//!   compatibility failure in the direction that matters.
//!
//! # The algorithm set is the library's
//!
//! `sha1` / `sha2` / `md-5` / `hmac` are the backends; `sha2` carries
//! SHA-224/384/512, so the whole Node sha2 family is published where the
//! prelude answered "unsupported digest" for half of it. MD5 landed last,
//! and its history is the module's design rule — see `crate::digest`'s
//! header: it was refused as "no crate available" when `md-5` resolved
//! offline the whole time.
//!
//! The entropy ops are the host's too: `randomUUID` fixes the RFC 4122
//! version and variant bits and renders the canonical text in Rust, and
//! `randomInt` does the rejection sampling there.

use serde_json::{json, Value};

use super::VirtualModule;

/// The module this file implements.
pub(crate) const MODULE: VirtualModule = VirtualModule {
    specifier: "node:crypto",
    aliases: &["crypto"],
    exports: EXPORTS,
    install_script: INSTALL_SCRIPT,
};

/// Every name the module publishes, in published order.
///
/// Node publishes sixty-odd names — ciphers, signatures, key generation,
/// KDFs, `X509Certificate`. This host ships the symmetric and derivation
/// half: everything reachable from a hash, a MAC or a KDF, plus the entropy
/// surface, plus RSA PKCS#1 v1.5 signatures (`Sign` / `Verify` /
/// `createSign` / `createVerify` / `sign` / `verify`) and the AES block
/// ciphers (`Cipheriv` / `Decipheriv` / `createCipheriv` /
/// `createDecipheriv` / `getCiphers`). What is still absent needs the rest of
/// an asymmetric backend (ECDSA, Ed25519, X.509, key objects, key
/// generation) and is listed as a row in `docs/NODE_BUILTINS.md` rather than
/// being an accident. `scripts/node_module_coverage.py` counts the
/// remainder.
pub(crate) const EXPORTS: &[&str] = &[
    "randomBytes",
    "randomInt",
    "randomUUID",
    "randomUUIDv7",
    "randomFill",
    "randomFillSync",
    "getRandomValues",
    "createHash",
    // The certificate parser: `x509-cert` over the same `der` family `rsa`
    // already pulls in, with every field recorded from node v24.16.0's own
    // class over one fixed certificate.
    "X509Certificate",
    "createHmac",
    "timingSafeEqual",
    "getHashes",
    "hash",
    "pbkdf2",
    "pbkdf2Sync",
    "hkdf",
    "hkdfSync",
    "scrypt",
    "scryptSync",
    "checkPrime",
    "checkPrimeSync",
    "getFips",
    "setFips",
    "secureHeapUsed",
    "subtle",
    "webcrypto",
    "Sign",
    "Verify",
    "createSign",
    "createVerify",
    "sign",
    "verify",
    "Cipheriv",
    "Decipheriv",
    "createCipheriv",
    "createDecipheriv",
    "getCiphers",
];

/// Node's byte ceiling for `randomBytes`, spelled exactly once.
///
/// `assertSize` gates on `min(kMaxLength, kMaxInt32)`, which is
/// `2147483647` on every platform Node ships — the same number its error
/// message prints. Read here rather than typed into the script so the
/// message and the op behind it cannot drift.
pub(crate) const MAX_RANDOM_BYTES: i64 = 2_147_483_647;

/// Node's `RAND_MAX` from `internal/crypto/random.js`: the largest integer
/// `randomInt` will span, and the largest value six bytes can hold.
pub(crate) const RANDOM_INT_MAX: i64 = 281_474_976_710_655;

/// The data the install script reads once at boot.
///
/// The published algorithm list is *generated* from
/// [`crate::digest::Algorithm::ALL`] through
/// [`crate::digest::Algorithm::node_name`] rather than copied from
/// [`crate::digest::NAMES`], so it cannot advertise a hash the host cannot
/// compute or hide one it can. `the_names_cover_every_algorithm` checks the
/// two views against each other, which is what makes the difference a
/// checked invariant rather than a second copy.
pub(crate) fn params() -> Value {
    let hashes = crate::digest::names();
    json!({
        "hashes": hashes,
        // The same twelve names under the two predicates `digest.rs::parse`
        // actually uses. `P.hashes` alone is not enough: it is a list, and a
        // list does not say which entries tolerate a missing hyphen. Matching
        // the hyphen-optional half against a stripped argument is what let
        // `createHash("sha3224")` through to an op that then refused it with
        // the wrong prose (`EINVAL` rather than `Digest method not
        // supported`) — see `digest.rs::Algorithm::is_exact_only`.
        "exactHashes": crate::digest::exact_names(),
        "hyphenOptionalHashes": crate::digest::hyphen_optional_names(),
        "webcryptoHashes": crate::digest::WEBCRYPTO_NAMES,
        // The XOF half of `hashes`, split out because the *behaviour* splits
        // with it. `createHash` honours these and takes an `outputLength`;
        // `createHmac` refuses them with OpenSSL's uninitialised-reason error
        // and the KDFs accept the name only to fail the derivation. Generated
        // from the same `Algorithm` table `is_xof` reads, so a seventh variant
        // cannot be added to one view and not the other.
        "xofHashes": crate::digest::Algorithm::ALL
            .iter()
            .filter(|algorithm| algorithm.is_xof())
            .map(|algorithm| algorithm.node_name())
            .collect::<Vec<_>>(),
        "maxRandomBytes": MAX_RANDOM_BYTES,
        "randomIntMax": RANDOM_INT_MAX,
        // RFC 5869's `L = HashLen` default, per algorithm. Generated from
        // the same `Algorithm` table `digest` dispatches through, so a
        // fourth entry cannot be added to one and not the other.
        "hkdfDefaultKeylen": crate::digest::Algorithm::ALL
            .iter()
            .map(|algorithm| {
                (
                    algorithm.node_name().to_string(),
                    json!(crate::kdf::digest_len(*algorithm)),
                )
            })
            .collect::<serde_json::Map<String, serde_json::Value>>(),
        // scrypt's `N` as Node publishes it: the work factor itself, whose
        // default is 16384. It is NOT `log2` of it — an earlier revision
        // shipped the exponent, which made `{ N: 16 }` mean 2^16.
        "scryptN": 1u64 << crate::kdf::SCRYPT_DEFAULT_LOG_N,
        "scryptR": crate::kdf::SCRYPT_DEFAULT_R,
        "scryptP": crate::kdf::SCRYPT_DEFAULT_P,
        "scryptMaxmem": crate::kdf::SCRYPT_DEFAULT_MAXMEM,
        // Node's `crypto.constants.SECURE_HEAP_MIN`, the size below which an
        // OpenSSL secure-heap allocation is refused. The host has no secure
        // heap to allocate from, so the number is published as a constant
        // and nothing reads it — but `secureHeapUsed().min` reports it, and
        // an extension that compares the two is reading Node's shape rather
        // than a host invention.
        "secureHeapMin": 2,
        // The block ciphers `createCipheriv` can run, read off the Rust
        // `cipher` module's own list so `getCiphers()` cannot advertise one
        // the host would refuse. A subset of Node's ninety-odd names, and
        // deliberately so — see `cipher::CIPHER_NAMES`.
        "ciphers": crate::cipher::CIPHER_NAMES,
    })
}

/// RFC 4122 version 4, in place: the version nibble of byte 6 is fixed to
/// `4` and the two variant bits of byte 8 to `10`, so the 122 bits that
/// remain are the caller-visible entropy.
pub(crate) fn fix_uuid_v4_bits(bytes: &mut [u8; 16]) {
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
}

/// RFC 9562 version 7, in place: the top 48 bits of `bytes` are the Unix
/// millisecond timestamp, byte 6's high nibble is `7`, byte 8's top two
/// bits are `10`, and the low 62 bits are entropy.
///
/// The version-4 helper above sets a version nibble in byte 6 and leaves the
/// timestamp alone, so the two cannot be folded together: v4 has no
/// timestamp field at all, and putting one there would make the identifiers
/// ordered by a field that is not required to be meaningful.
pub(crate) fn fix_uuid_v7_bits(bytes: &mut [u8; 16], unix_millis: u64) {
    let millis = unix_millis.to_be_bytes();
    bytes[..6].copy_from_slice(&millis[2..8]);
    bytes[6] = (bytes[6] & 0x0f) | 0x70;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
}

/// The canonical `xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx` text Node returns,
/// lowercase and hyphenated at 4/6/8/10.
pub(crate) fn uuid_text(bytes: &[u8; 16]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(36);
    for (index, byte) in bytes.iter().enumerate() {
        if matches!(index, 4 | 6 | 8 | 10) {
            out.push('-');
        }
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

/// The object the host publishes at boot.
///
/// Validation stays in JavaScript for the reason `zlib`'s script records:
/// the prose names the *value* (`Received type string ('5')`), and a Rust
/// op only ever sees JSON, where `"5"` and `5` have already collapsed.
/// The bytes cross the bridge; the judgement stays where the value is.
///
/// The `randomUUID` and `randomInt` bodies, by contrast, are Rust ops:
/// both are pure functions of OS entropy, and both are algorithms
/// (RFC 4122 bit-fixing, 48-bit rejection sampling) rather than rendering.
const INSTALL_SCRIPT: &str = concat!(
    "(() => {\n",
    include_str!("../../../runtime/node-errors.js"),
    r#"
  const call = (op, args) => globalThis.__pi_node_call(op, args);
  const BufferCtor = globalThis.__pi_virtual_modules["node:buffer"].Buffer;
  const P = call("crypto.params", {});

  // Node's `RAND_MAX` (internal/crypto/random.js) and the byte ceiling its
  // `assertSize` enforces, both published by the Rust half.
  const RAND_MAX = P.randomIntMax;
  const MAX_BYTES = P.maxRandomBytes;

  // -- validators ------------------------------------------------------------
  // The subset of internal/validators.js this module calls, rendering the
  // received value through `describe` so the message matches Node's.

  function validateNumber(value, name) {
    if (typeof value !== "number") {
      throw invalidArgType('The "' + name + '" argument must be of type number. Received ' + describe(value));
    }
  }

  function validateString(value, name) {
    if (typeof value !== "string") {
      throw invalidArgType('The "' + name + '" argument must be of type string. Received ' + describe(value));
    }
  }

  function validateFunction(value, name) {
    if (typeof value !== "function") {
      throw invalidArgType('The "' + name + '" argument must be of type function. Received ' + describe(value));
    }
  }

  function validateObject(value, name) {
    if (value === null || Array.isArray(value) || typeof value !== "object") {
      throw invalidArgType('The "' + name + '" argument must be of type object. Received ' + describe(value));
    }
  }

  function validateBoolean(value, name) {
    if (typeof value !== "boolean") {
      throw invalidArgType('The "' + name + '" property must be of type boolean. Received ' + describe(value));
    }
  }

  // Node's gate for `randomInt`'s bounds: `Number.isSafeInteger`, which is
  // why `randomInt(2 ** 53)` is a *type* error there and not a range one.
  function validateSafeInteger(value, name) {
    if (!Number.isSafeInteger(value)) {
      throw invalidArgType('The "' + name + '" argument must be a safe integer. Received ' + describe(value));
    }
  }

  // Node's `validateInteger` + range check, as `internal/validators` splits
  // them: a non-integer is a RangeError that says "must be an integer", and
  // an integer outside the bounds is a RangeError that prints both bounds.
  // The order matters — `1.5` is out of bounds for a `>= 2` check and Node
  // reports the integrality, not the bound.
  //
  // This is also the check that stops `pbkdf2Sync(pw, salt, 2 ** 31, ...)`
  // reaching the op at all. `2 ** 31` is a perfectly safe integer, so
  // `validateSafeInteger` waves it through and the RustCrypto `pbkdf2`
  // crate then spends the better part of ten minutes on it. Node's own
  // ceiling is `2147483647`, one below the value the probe passes.
  function validateIntegerRange(value, min, max, name) {
    if (typeof value !== "number") {
      throw invalidArgType('The "' + name + '" argument must be of type number. Received ' + describe(value));
    }
    if (!Number.isInteger(value)) {
      throw errorWith(RangeError, 'The value of "' + name + '" is out of range. It must be an integer. Received ' + value, "ERR_OUT_OF_RANGE");
    }
    if (value < min || value > max) {
      throw errorWith(
        RangeError,
        'The value of "' + name + '" is out of range. It must be >= ' + min + " && <= " + max + ". Received " + value,
        "ERR_OUT_OF_RANGE",
      );
    }
  }

  // Node reports a zero-length derivation as a bare `Error` with this exact
  // prose — it comes from the OpenSSL wrapper, and it is the *same* string
  // for `pbkdf2` and `hkdf`, which is why it is one helper.
  function zeroLengthDerivation() {
    throw new Error("Deriving bits failed");
  }

  // Node's normalization for algorithm names: case is always optional and the
  // hyphen usually is, so `SHA-256` and `sha256` reach the same primitive.
  // Which names exist is the Rust table's answer.
  function normalizedName(name) {
    return String(name).toLowerCase().split("-").join("");
  }

  // Two predicates, not one, because `digest.rs::parse` has two: the FIPS 202
  // names are matched on the lowercased spelling with the hyphen required —
  // Node answers `Digest method not supported` for `createHash("sha3224")`
  // while computing `sha224` for `createHash("SHA-224")` — and the other six
  // tolerate a missing hyphen. Matching everything against the stripped
  // argument is what this used to do, and it let `sha3224` past the gate into
  // an op that then refused it with the wrong prose (`EINVAL` rather than
  // `Digest method not supported`). See `Algorithm::is_exact_only`.
  function isSupportedHash(name) {
    const lower = String(name).toLowerCase();
    if (P.exactHashes.indexOf(lower) !== -1) return true;
    return P.hyphenOptionalHashes.indexOf(normalizedName(name)) !== -1;
  }

  // An XOF is in `P.hashes` — `getHashes()` lists `shake128` / `shake256`,
  // measured — but it is not a digest in the sense the MAC and KDF paths
  // mean: they need a fixed `HashLen`, and a sponge has none. Both spellings
  // are tried because neither `shake128` nor `shake-128` is in the published
  // list under both forms, and `isSupportedHash` has already established that
  // the name is *some* accepted spelling by the time this runs.
  function isXofHash(name) {
    const lower = String(name).toLowerCase();
    return P.xofHashes.indexOf(lower) !== -1 || P.xofHashes.indexOf(normalizedName(name)) !== -1;
  }

  // Node's OpenSSL failure for a MAC over an XOF, raised at *construction*
  // — `createHmac("shake256", k)` throws before `update` is reachable — and
  // carrying no `code`, because OpenSSL's error queue reports an empty
  // library, function and reason for it.
  function notAFixedLengthDigest() {
    throw new Error("error:00000000:lib(0)::reason(0)");
  }

  // The KDF half of the same split is *not* symmetrical: Node accepts a SHAKE
  // digest as a PRF name — `pbkdf2Sync(p, s, 1000, 32, "shake256")` gets all
  // the way to the derivation and comes back `Deriving bits failed`, the same
  // bare prose a zero-length key gives — so `kdfDigest` checks the name like
  // any other and only the derivation itself fails, at
  // `zeroLengthDerivation`.

  // `subtle`'s registry is its own, and it is narrower: `md5` and `sha224`
  // are `createHash` names that WebCrypto refuses (`NotSupportedError`).
  // The list comes from Rust so it cannot drift from the backend, and it is
  // matched case-insensitively *without* dropping hyphens, because Node
  // requires the hyphen here — `subtle.digest("sha256", …)` is rejected
  // where `createHash("sha256")` is fine (measured).
  function isSupportedWebcryptoHash(name) {
    return P.webcryptoHashes.indexOf(String(name).toLowerCase()) !== -1;
  }

  // -- entropy ---------------------------------------------------------------

  // `assertSize` for `randomBytes`: a number (not a string that looks like
  // one), not NaN, within `0..=2147483647`, and only then truncated toward
  // zero — `randomBytes(1.5)` is a one-byte buffer in Node.
  function assertSize(size) {
    validateNumber(size, "size");
    if (Number.isNaN(size) || size > MAX_BYTES || size < 0) {
      throw outOfRange(
        'The value of "size" is out of range. It must be >= 0 && <= ' +
          MAX_BYTES +
          ". Received " +
          numberText(size),
      );
    }
    return size >>> 0;
  }

  function randomBuffer(count) {
    return BufferCtor.from(call("crypto.randomBytes", { count: count }).base64, "base64");
  }

  function randomBytes(size, callback) {
    const count = assertSize(size);
    if (callback !== undefined) validateFunction(callback, "callback");
    const buffer = randomBuffer(count);
    if (callback === undefined) return buffer;
    globalThis.__pi_schedule(function () {
      callback(null, buffer);
    });
    return undefined;
  }

  // `randomInt([min,] max[, callback])`. The sampling is the host's op —
  // Node's own algorithm, six bytes read as a 48-bit integer and rejected
  // while it sits above the largest multiple of the range — so the uniform
  // draw is written once, in Rust, and the argument shifting stays where
  // the arguments are.
  function randomInt(min, max, callback) {
    const minNotSpecified = typeof max === "undefined" || typeof max === "function";
    if (minNotSpecified) {
      callback = max;
      max = min;
      min = 0;
    }
    const isSync = typeof callback === "undefined";
    if (!isSync) validateFunction(callback, "callback");
    validateSafeInteger(min, "min");
    validateSafeInteger(max, "max");
    if (max <= min) {
      throw outOfRange(
        'The value of "max" is out of range. It must be greater than the value of "min" (' +
          min +
          "). Received " +
          numberText(max),
      );
    }
    const range = max - min;
    if (!(range <= RAND_MAX)) {
      throw outOfRange(
        'The value of "' +
          (minNotSpecified ? "max" : "max - min") +
          '" is out of range. It must be <= ' +
          RAND_MAX +
          ". Received " +
          numberText(range),
      );
    }
    const value = call("crypto.randomInt", { min: min, range: range }).value;
    if (isSync) return value;
    globalThis.__pi_schedule(function () {
      callback(undefined, value);
    });
    return undefined;
  }

  // `randomUUID([options])`. The 16 bytes, the version/variant bits and the
  // canonical text are the host's op, so RFC 4122 is implemented once.
  // `disableEntropyCache` selects Node's batching strategy; this host draws
  // from the OS on every call, which is what the flag asks for either way.
  function randomUUID(options) {
    if (options !== undefined) validateObject(options, "options");
    const disableEntropyCache =
      !options || options.disableEntropyCache === undefined ? false : options.disableEntropyCache;
    validateBoolean(disableEntropyCache, "options.disableEntropyCache");
    return call("crypto.randomUUID", {}).uuid;
  }

  // `getRandomValues` — WebCrypto's view and quota rules, thrown as the
  // `DOMException`s Node throws. `DOMException` is an engine global
  // (quickjs-ng installs it together with `atob`), so `instanceof` holds
  // here exactly as it does in Node; the `Error` branch is a fallback for
  // an engine that ever stops providing the class, and keeps the same
  // `name` / numeric `code` / message the differential asserts.
  function domException(name, code, message) {
    if (typeof globalThis.DOMException === "function") {
      return new globalThis.DOMException(message, name);
    }
    const error = errorWith(Error, message);
    error.name = name;
    error.code = code;
    return error;
  }

  function typeMismatch() {
    return domException("TypeMismatchError", 17, "The data argument must be an integer-type TypedArray");
  }

  function quotaExceeded() {
    return domException("QuotaExceededError", 22, "The requested length exceeds 65,536 bytes");
  }

  function isIntegerTypedArray(value) {
    return (
      ArrayBuffer.isView(value) &&
      !(value instanceof DataView) &&
      !(value instanceof Float32Array) &&
      !(value instanceof Float64Array) &&
      (typeof Float16Array === "undefined" || !(value instanceof Float16Array))
    );
  }

  function getRandomValues(array) {
    if (!isIntegerTypedArray(array)) throw typeMismatch();
    if (array.byteLength > 65536) throw quotaExceeded();
    if (array.byteLength > 0) {
      // Filled through a `Uint8Array` view of the same `ArrayBuffer`, so
      // every integer view — including `BigInt64Array` — is filled in place
      // and the caller's own instance comes back.
      const bytes = randomBuffer(array.byteLength);
      new Uint8Array(array.buffer, array.byteOffset, array.byteLength).set(bytes);
    }
    return array;
  }

  // -- digests and MACs ------------------------------------------------------

  // Node checks the type first and the name second, and answers two
  // different errors for one unknown name: `createHash` gets an `Error`
  // reading "Digest method not supported" with no `code`, `createHmac` a
  // `TypeError` with `ERR_CRYPTO_INVALID_DIGEST`. Both are measured, so
  // both are written out rather than shared.
  function assertDigestName(algorithm) {
    validateString(algorithm, "algorithm");
    if (!isSupportedHash(algorithm)) {
      throw errorWith(Error, "Digest method not supported");
    }
    return algorithm;
  }

  function assertHmacName(algorithm) {
    validateString(algorithm, "hmac");
    if (!isSupportedHash(algorithm)) {
      throw errorWith(TypeError, "Invalid digest: " + algorithm, "ERR_CRYPTO_INVALID_DIGEST");
    }
    // Checked after the name, so `createHmac("nope")` is still the
    // `ERR_CRYPTO_INVALID_DIGEST` TypeError and only a *known* name that is
    // the wrong kind reaches OpenSSL's error.
    if (isXofHash(algorithm)) notAFixedLengthDigest();
    return algorithm;
  }

  // The data gate `Hash.prototype.update` and `Hmac.prototype.update`
  // share: a string, or any `ArrayBufferView`. A raw `ArrayBuffer` is *not*
  // accepted here, unlike in a hmac key.
  function sourceBytes(data, encoding) {
    if (typeof data === "string") {
      if (encoding !== undefined && BufferCtor.isEncoding(encoding)) {
        if (normalizedName(encoding) === "hex" && data.length % 2 !== 0) {
          throw invalidArgValue("encoding", encoding, "is invalid for data of length " + data.length);
        }
        return BufferCtor.from(data, encoding);
      }
      // An encoding Node's `normalizeEncoding` does not know is handed to
      // the C++ layer, which decodes it as UTF-8 rather than raising —
      // measured, and the reason this is not `Buffer.from(data, encoding)`.
      return BufferCtor.from(data, "utf8");
    }
    if (ArrayBuffer.isView(data)) {
      return BufferCtor.from(new Uint8Array(data.buffer, data.byteOffset, data.byteLength));
    }
    throw invalidArgType(
      'The "data" argument must be of type string or an instance of Buffer, TypedArray, or DataView. Received ' +
        describe(data),
    );
  }

  // Node's `Hash.prototype.digest` encoding rule, measured: a missing
  // encoding answers the `Buffer`, and so does an encoding Node does not
  // know — `digest("nope")` is a Buffer, not an `ERR_UNKNOWN_ENCODING`.
  // `hash()` disagrees on both counts, and passes `fallback` for them.
  function finishDigest(digest, encoding, fallback) {
    if (encoding === undefined) {
      return fallback === undefined ? digest : digest.toString(fallback);
    }
    if (encoding === "buffer") return digest;
    if (!BufferCtor.isEncoding(encoding)) return digest;
    return digest.toString(String(encoding));
  }

  function hashFinalized() {
    return errorWith(Error, "Digest already called", "ERR_CRYPTO_HASH_FINALIZED");
  }

  function digestBytes(algorithm, bytes, outputLength) {
    const request = {
      algorithm: String(algorithm),
      base64: BufferCtor.from(bytes).toString("base64"),
    };
    if (outputLength !== undefined) request.outputLength = outputLength;
    const result = call("crypto.digest", request);
    return BufferCtor.from(result.base64, "base64");
  }

  function hmacBytes(algorithm, key, bytes) {
    const result = call("crypto.hmac", {
      algorithm: String(algorithm),
      keyBase64: BufferCtor.from(key).toString("base64"),
      base64: BufferCtor.from(bytes).toString("base64"),
    });
    return BufferCtor.from(result.base64, "base64");
  }

  // `createHash(algorithm[, options])`. `options` exists for one reason:
// `outputLength`, the length an XOF squeezes. Node reads it at
// *construction*, not at `digest()`, and it is read off the prototype chain
// like any other property (`Object.create({ outputLength: 8 })` works) —
// but a non-object `options` is ignored rather than rejected, so
// `createHash("shake256", 5)` is a 32-byte digest and not a TypeError.
//
// A non-object is distinguishable from an object here without `instanceof`,
// which is what makes the rule total: Node's own check is a WebIDL
// dictionary conversion that silently passes primitives through.
function hashOptions(options) {
    if (options === null || typeof options !== "object") return undefined;
    const length = options.outputLength;
    if (length === undefined) return undefined;
    if (typeof length !== "number") {
      throw invalidArgType(
        'The "options.outputLength" property must be of type number. Received ' + describe(length),
      );
    }
    // Node's `validateInteger` then its range check, in that order and with
    // the same two messages `validateIntegerRange` writes for `iterations`:
    // a non-integer is reported as integrality even when it is also out of
    // bounds, so `2.5` says "must be an integer" and not the range.
    if (!Number.isInteger(length)) {
      throw errorWith(
        RangeError,
        'The value of "options.outputLength" is out of range. It must be an integer. Received ' + length,
        "ERR_OUT_OF_RANGE",
      );
    }
    if (length < 0 || length > 4294967295) {
      throw errorWith(
        RangeError,
        'The value of "options.outputLength" is out of range. It must be >= 0 && <= 4294967295. Received ' + length,
        "ERR_OUT_OF_RANGE",
      );
    }
    return length;
  }

  // Buffering, not streaming: the host digests the message once, which is
  // invisible to a caller that only sees `update` / `digest` / `copy`. The
  // one Node method with no counterpart here is `copy` — cloning the
  // streaming state — so it is absent rather than faked.
  function createHash(algorithm, options) {
    // Node's order, measured: the `algorithm` type, then `outputLength`,
    // then the digest name. `createHash("nope", { outputLength: -1 })` is
    // the RangeError, not `Digest method not supported`.
    validateString(algorithm, "algorithm");
    const outputLength = hashOptions(options);
    const name = assertDigestName(algorithm);
    // Naming a length for a fixed-output digest is an OpenSSL failure at
    // construction — there is no message yet, and the error is about the
    // algorithm rather than the message, so it cannot wait for `digest()`.
    if (outputLength !== undefined && !isXofHash(name)) {
      throw errorWith(
        Error,
        "error:030000B2:digital envelope routines::not XOF or invalid length",
        "ERR_OSSL_EVP_NOT_XOF_OR_INVALID_LENGTH",
      );
    }
    const chunks = [];
    let finalized = false;
    const hash = {
      update(data, encoding) {
        if (finalized) throw hashFinalized();
        chunks.push(sourceBytes(data, encoding));
        return hash;
      },
      digest(encoding) {
        if (finalized) throw hashFinalized();
        finalized = true;
        return finishDigest(digestBytes(name, BufferCtor.concat(chunks), outputLength), encoding);
      },
    };
    return hash;
  }

  // `prepareSecretKey`: a string decoded with `options.encoding` — which
  // *is* validated here, an unknown name raising `ERR_UNKNOWN_ENCODING`,
  // unlike `update`'s — an `ArrayBuffer`, or any `ArrayBufferView`. The key
  // is copied now, so later mutation of the caller's buffer cannot change
  // the MAC.
  function secretKey(key, options) {
    const encoding = options && typeof options === "object" ? options.encoding : undefined;
    if (typeof key === "string") {
      return BufferCtor.from(key, encoding === undefined ? "utf8" : encoding);
    }
    if (key instanceof ArrayBuffer) return BufferCtor.from(new Uint8Array(key));
    if (ArrayBuffer.isView(key)) {
      return BufferCtor.from(new Uint8Array(key.buffer, key.byteOffset, key.byteLength));
    }
    throw invalidArgType(
      'The "key" argument must be of type string or an instance of ArrayBuffer, Buffer, TypedArray, DataView, KeyObject, or CryptoKey. Received ' +
        describe(key),
    );
  }

  function createHmac(algorithm, key, options) {
    const name = assertHmacName(algorithm);
    const keyBytes = secretKey(key, options);
    const chunks = [];
    let finalized = false;
    const hmac = {
      update(data, encoding) {
        if (finalized) throw hashFinalized();
        chunks.push(sourceBytes(data, encoding));
        return hmac;
      },
      digest(encoding) {
        // The one place the two classes disagree: Node's `Hmac` answers an
        // empty digest once finalized where `Hash` throws. Measured, and
        // reproduced.
        if (finalized) return finishDigest(BufferCtor.from(""), encoding);
        finalized = true;
        return finishDigest(hmacBytes(name, keyBytes, BufferCtor.concat(chunks)), encoding);
      },
    };
    return hmac;
  }

  // `timingSafeEqual(a, b)` — the constant-time compare behind PKCE verifier
  // checks and webhook signature verification (`jose`, `hono`, and every
  // OAuth extension reach for it). Node's two gates are reproduced exactly:
  // both arguments must be Buffer/TypedArray/DataView — a bare `ArrayBuffer`
  // is refused — and their byte lengths must match. The comparison then
  // accumulates the XOR of every byte and returns on the accumulator, so no
  // branch reveals where the first difference was. This is pure JavaScript:
  // the property being checked is the absence of a short-circuit, not a
  // primitive the host owns, so there is nothing for a Rust op to do.
  // Node's message here is the one place in the module with no `Received`
  // clause at all — measured, and worth matching because a caller that
  // matched on the text would otherwise fail to recognise its own error.
  // A bare `ArrayBuffer` is accepted as well as a view, which the earlier
  // revision's `ArrayBuffer.isView` gate refused.
  function timingSafeBytes(value, name) {
    if (value instanceof ArrayBuffer) return new Uint8Array(value);
    if (ArrayBuffer.isView(value)) {
      return new Uint8Array(value.buffer, value.byteOffset, value.byteLength);
    }
    throw invalidArgType(
      'The "' + name + '" argument must be an instance of ArrayBuffer, Buffer, TypedArray, or DataView.',
    );
  }

  function timingSafeEqual(buf1, buf2) {
    const left = timingSafeBytes(buf1, "buf1");
    const right = timingSafeBytes(buf2, "buf2");
    if (left.length !== right.length) {
      throw errorWith(
        RangeError,
        "Input buffers must have the same byte length",
        "ERR_CRYPTO_TIMING_SAFE_EQUAL_LENGTH",
      );
    }
    let diff = 0;
    for (let i = 0; i < left.length; i++) diff |= left[i] ^ right[i];
    return diff === 0;
  }

  // `getHashes()` — the names the host can compute, read off the Rust
  // algorithm table so it cannot drift from what `digest` runs. A copy:
  // Node hands out a fresh array every call and a caller may sort it.
  function getHashes() {
    return P.hashes.slice();
  }

  // -- the WebCrypto object model --------------------------------------------
  //
  // Node's `crypto.subtle` is a `SubtleCrypto` instance and the keys it
  // hands back are `CryptoKey` objects: an extension that does
  // `key instanceof CryptoKey`, reads `key.algorithm.name` or branches on
  // `key.usages` is reading the *class*, not the maths. The maths is already
  // here — `crypto.digest` / `crypto.hmac` / `crypto.cipher` / `crypto.pbkdf2`
  // / `crypto.hkdf` / `crypto.sign` / `crypto.verify` all back `node:crypto`
  // — so what this section adds is the object layer over those ops.
  //
  // Supported (the symmetric half, which is what the extension corpus uses):
  //
  //   HMAC      SHA-1 / SHA-256 / SHA-384 / SHA-512   sign, verify
  //   AES-GCM   ｜ AES-CBC ｜ AES-CTR  128 / 192 / 256   encrypt, decrypt
  //   PBKDF2    SHA-1 / SHA-256 / …                   deriveBits, deriveKey
  //   HKDF      SHA-256 / …                           deriveBits, deriveKey
  //
  // with `raw` and `jwk` import/export for all four.
  //
  // `spki` / `pkcs8` (the asymmetric formats) are deliberately absent: they
  // need a DER walk and an RSA/EC key model, and the row is tracked in
  // docs/NODE_BUILTINS.md rather than half-implemented here. A caller that
  // asks for one gets `NotSupportedError`, which is the same answer Node
  // gives for an algorithm it does not know — and it is an answer, not a
  // silent wrong key.

  /** The private key slot: raw material plus the fields the getters expose. */
  const KEY_SLOT = Symbol("pi.cryptoKey");
  /** Constructor tokens — the three classes are illegal to build directly. */
  const CRYPTO_TOKEN = Symbol("pi.crypto");
  const SUBTLE_TOKEN = Symbol("pi.subtle");

  /**
   * A `BufferSource` as bytes, with the error Node's `digest` raises.
   *
   * The message names the call, because a caller that passes a number to
   * `subtle.digest` is told which argument of which method it got wrong —
   * and the prose is a fixed sentence rather than a rendered one, which is
   * what tells a reader it came from WebIDL and not from this host.
   */
  function viewBytes(data) {
    if (data instanceof ArrayBuffer) return new Uint8Array(data);
    if (ArrayBuffer.isView(data)) {
      return new Uint8Array(data.buffer, data.byteOffset, data.byteLength);
    }
    throw invalidArgType(
      "Failed to execute 'digest' on 'SubtleCrypto': 2nd argument is not instance of ArrayBuffer, Buffer, TypedArray, or DataView.",
    );
  }

  /** `digest`'s algorithm argument, where only the hash names are legal. */
  function algorithmName(algorithm) {
    let name;
    if (typeof algorithm === "string") name = algorithm;
    else if (algorithm && typeof algorithm === "object" && algorithm.name !== undefined) {
      name = String(algorithm.name);
    } else throw notSupported("Unrecognized algorithm name");
    if (!isSupportedWebcryptoHash(name)) throw notSupported("Unrecognized algorithm name");
    return name;
  }

  /** WebCrypto's `NotSupportedError`, which is what an unknown name gets. */
  function notSupported(message) {
    return domException("NotSupportedError", 9, message);
  }

  /** The `{name}` of a string-or-dictionary algorithm argument. */
  function algorithmOf(algorithm) {
    if (typeof algorithm === "string") return { name: algorithm };
    if (algorithm !== null && typeof algorithm === "object") {
      if (algorithm.name === undefined) throw new TypeError("Algorithm: name is required");
      const out = { name: String(algorithm.name) };
      for (const key of Object.keys(algorithm)) {
        if (key !== "name") out[key] = algorithm[key];
      }
      return out;
    }
    throw new TypeError("Algorithm: Not an object");
  }

  /** A `BufferSource` as bytes, the way every WebCrypto data argument wants. */
  function keyBytes(data, what) {
    if (data instanceof ArrayBuffer) return new Uint8Array(data);
    if (ArrayBuffer.isView(data)) {
      return new Uint8Array(data.buffer, data.byteOffset, data.byteLength);
    }
    throw invalidArgType(
      "Failed to execute 'importKey' on 'SubtleCrypto': The provided value is not of type '(ArrayBuffer or ArrayBufferView)', received " +
        what,
    );
  }

  /**
   * The `hash` field's digest name, validated against WebCrypto's own list.
   *
   * WebCrypto's registry is narrower than `node:crypto`'s and *requires* the
   * hyphen — `crypto.subtle.importKey(…, {name: "HMAC", hash: "sha256"})`
   * is a `NotSupportedError` on node where `createHmac("sha256", …)` is
   * fine. The list itself comes from Rust so it cannot drift from the
   * backend.
   */
  function hashAlgorithmName(hash) {
    const name =
      typeof hash === "string"
        ? hash
        : hash && hash.name !== undefined
          ? String(hash.name)
          : null;
    if (name === null || !isSupportedWebcryptoHash(name)) {
      throw notSupported("Unrecognized algorithm name");
    }
    return name;
  }

  /**
   * The key algorithm's length, and the `node:crypto` cipher name it maps to.
   *
   * WebCrypto spells AES `{name: "AES-GCM", length: 256}`; the host's cipher
   * op takes node's name for the same construction (`aes-256-gcm`), so the
   * mapping is a string join and not a second table.
   */
  function aesLength(algorithm) {
    const length = algorithm.length === undefined ? null : Number(algorithm.length);
    if (length !== 128 && length !== 192 && length !== 256) {
      // Length is a required member for AES-GCM; a missing one is not
      // "default to 256", it is a caller that has not said which key it
      // wants.
      throw new TypeError("AES-GCM: length is required");
    }
    return length;
  }

  function cipherName(algorithm) {
    const suffix = String(algorithm.name).slice(4).toLowerCase();
    return "aes-" + aesLength(algorithm) + "-" + suffix;
  }

  /** A secret key's algorithm dictionary, as `CryptoKey.algorithm` reports it. */
  function secretAlgorithm(algorithm) {
    const name = String(algorithm.name);
    if (name === "HMAC") {
      return { name: "HMAC", hash: { name: canonicalHashName(algorithm.hash) } };
    }
    if (name === "AES-GCM" || name === "AES-CBC" || name === "AES-CTR") {
      return { name: name, length: aesLength(algorithm) };
    }
    if (name === "PBKDF2") {
      return { name: "PBKDF2" };
    }
    if (name === "HKDF") {
      return { name: "HKDF" };
    }
    throw notSupported("Unrecognized algorithm name");
  }

  /**
   * The canonical spelling `CryptoKey.algorithm.hash.name` reports.
   *
   * Node always answers the hyphenated uppercase form (`"SHA-256"`),
   * whatever spelling the caller used, so a key built from `"sha-256"` and
   * one built from `"SHA-256"` report the same dictionary.
   */
  function canonicalHashName(hash) {
    return hashAlgorithmName(hash).toUpperCase();
  }

  /** The `CryptoKey` Node hands back: the fields are prototype getters. */
  class CryptoKey {
    constructor(token, fields) {
      if (token !== KEY_SLOT) throw new TypeError("Illegal constructor");
      Object.defineProperty(this, KEY_SLOT, {
        value: fields,
        enumerable: false,
        writable: false,
        configurable: false,
      });
    }

    get type() {
      return this[KEY_SLOT].type;
    }

    get extractable() {
      return this[KEY_SLOT].extractable;
    }

    get algorithm() {
      return this[KEY_SLOT].algorithm;
    }

    get usages() {
      return this[KEY_SLOT].usages;
    }
  }
  Object.defineProperty(CryptoKey.prototype, Symbol.toStringTag, {
    value: "CryptoKey",
    configurable: true,
  });

  function newKey(fields) {
    return new CryptoKey(KEY_SLOT, fields);
  }

  /** The key a `key` argument must be, and the usages it must be allowed for. */
  function assertKey(key, usage) {
    if (!(key instanceof CryptoKey)) {
      throw new TypeError("Failed to execute 'importKey': parameter 2 is not of type 'CryptoKey'");
    }
    if (usage !== undefined && key[KEY_SLOT].usages.indexOf(usage) === -1) {
      throw domException(
        "InvalidAccessError",
        15,
        "The key does not support the " + usage + " operation",
      );
    }
    return key[KEY_SLOT];
  }

  /** A usage list, validated as WebCrypto validates it. */
  function usageList(usages) {
    if (!Array.isArray(usages)) {
      throw new TypeError("Failed to execute 'importKey': usages is not an Array");
    }
    return usages.map((usage) => String(usage));
  }

  /** The raw bytes of a key, refusing an unextractable one. */
  function exportedMaterial(key) {
    if (!key[KEY_SLOT].extractable) {
      throw domException(
        "InvalidAccessError",
        15,
        "The key is not extractable",
      );
    }
    return key[KEY_SLOT].material;
  }

  /** `raw` material for a WebCrypto algorithm, as the key object stores it. */
  function materialFromJWK(jwk, algorithm) {
    const k = jwk && jwk.k;
    if (typeof k !== "string") {
      throw new TypeError("The JWK is missing the 'k' (key) member");
    }
    const bytes = BufferCtor.from(k, "base64url");
    const name = String(algorithm.name);
    if (name.startsWith("AES")) {
      const expected = aesLength(algorithm) / 8;
      if (bytes.length !== expected) {
        throw domException(
          "DataError",
          24,
          "The JWK's 'k' (key) member is not the length the algorithm requires",
        );
      }
    }
    return bytes;
  }

  function jwkFromMaterial(material, algorithm) {
    const out = {
      kty: "oct",
      k: BufferCtor.from(material).toString("base64url"),
    };
    const name = String(algorithm.name);
    if (name === "HMAC") {
      out.alg = String(algorithm.hash.name).replace("-", "");
    } else if (name.startsWith("AES")) {
      out.alg = "A" + aesLength(algorithm) + name.slice(4);
    }
    return out;
  }

  /** The bytes a `CryptoKey`'s algorithm needs for a per-call parameter. */
  function ivBytes(iv, what) {
    if (iv === undefined) {
      throw new TypeError("Failed to execute 'encrypt': required member iv is undefined");
    }
    return keyBytes(iv, what);
  }

  function aadBytes(algorithm) {
    return algorithm.additionalData === undefined
      ? new Uint8Array(0)
      : keyBytes(algorithm.additionalData, "additionalData");
  }

  /**
   * One symmetric cipher call, whole-buffer.
   *
   * WebCrypto's `encrypt` / `decrypt` are single-shot by definition — the
   * caller has the whole plaintext — so this drives the host's streaming
   * cipher op with one final step instead of keeping a cipher object alive.
   */
  function cipherOnce(algorithm, fields, data, encrypt) {
    // The cipher name comes off the **key's** algorithm, not the call's:
    // `length` is a property of the key (`{name: "AES-GCM", length: 256}`),
    // while the call carries only the parameters (`{name: "AES-GCM", iv}`).
    // Reading it from the call is how a correct key ends up refused for
    // "missing length", which is exactly what this did first.
    const gcm = String(fields.algorithm.name) === "AES-GCM";
    // WebCrypto counts the tag in *bits* and defaults it to 128; the host op
    // takes bytes and reports the tag as its own field, the way
    // `node:crypto` does.
    const tagBytes = algorithm.tagLength === undefined ? 16 : Number(algorithm.tagLength) / 8;
    let payload = keyBytes(data, "data");
    let tag = null;
    if (gcm && !encrypt) {
      // The WebCrypto contract appends the tag to the ciphertext; the op
      // wants it separately and *verifies* it, so a decrypt that hands the
      // whole buffer over as ciphertext fails authentication rather than
      // returning the wrong plaintext. That failure is the loud half of a
      // silent bug, which is why it was worth splitting here.
      if (payload.length < tagBytes) {
        throw domException(
          "OperationError",
          25,
          "The operation failed for an operation-specific reason",
        );
      }
      tag = payload.slice(payload.length - tagBytes);
      payload = payload.slice(0, payload.length - tagBytes);
    }
    const request = {
      algorithm: cipherName(fields.algorithm),
      encrypt: encrypt,
      keyBase64: BufferCtor.from(fields.material).toString("base64"),
      ivBase64: BufferCtor.from(ivBytes(algorithm.iv, "iv")).toString("base64"),
      base64: BufferCtor.from(payload).toString("base64"),
      aadBase64: BufferCtor.from(aadBytes(algorithm)).toString("base64"),
      final: true,
      autoPadding: true,
    };
    if (tag !== null) {
      request.tagBase64 = BufferCtor.from(tag).toString("base64");
    }
    if (algorithm.tagLength !== undefined) {
      request.tagLength = tagBytes;
    }
    let result;
    try {
      result = call("crypto.cipher", request);
    } catch (error) {
      if (error && error.code === "ERR_CRYPTO_INVALID_AUTH_TAG") {
        throw domException(
          "OperationError",
          25,
          "The operation failed for an operation-specific reason",
        );
      }
      throw error;
    }
    const out = BufferCtor.from(result.base64, "base64");
    if (encrypt && algorithm.name === "AES-GCM" && result.tagBase64 !== undefined) {
      // GCM appends the tag to the ciphertext, which is the WebCrypto
      // contract; `node:crypto` keeps it separate.
      return BufferCtor.concat([out, BufferCtor.from(result.tagBase64, "base64")]);
    }
    return out;
  }

  class SubtleCrypto {
    constructor(token) {
      if (token !== SUBTLE_TOKEN) throw new TypeError("Illegal constructor");
    }

    async digest(algorithm, data) {
      // WebIDL converts the arguments before the algorithm is looked at,
      // which is why a bad `data` and an unknown algorithm together report
      // the `data` (measured).
      const bytes = viewBytes(data);
      const name = algorithmName(algorithm);
      const digest = digestBytes(name, bytes);
      // A standalone `ArrayBuffer`, as the WebCrypto contract promises:
      // handing back `Buffer`'s pool view would expose neighbouring bytes.
      return digest.buffer.slice(digest.byteOffset, digest.byteOffset + digest.byteLength);
    }

    /**
     * `importKey(format, keyData, algorithm, extractable, usages)`.
     *
     * `raw` and `jwk` only: the two formats the symmetric algorithms are
     * expressed in. `spki` / `pkcs8` raise `NotSupportedError`.
     */
    async importKey(format, keyData, algorithm, extractable, usages) {
      const spec = algorithmOf(algorithm);
      const name = String(format);
      if (name !== "raw" && name !== "jwk") {
        throw notSupported("Unrecognized key format");
      }
      const secret = secretAlgorithm(spec);
      const material =
        name === "raw"
          ? keyBytes(keyData, "keyData")
          : materialFromJWK(keyData, spec);
      // The length check is WebCrypto's own: a raw AES key that is not
      // 128 / 192 / 256 bits is a `DataError`, not a silently short key.
      if (secret.name.indexOf("AES") === 0) {
        const expected = secret.length / 8;
        if (material.length !== expected) {
          throw domException(
            "DataError",
            24,
            "The provided key data is not the length the algorithm requires",
          );
        }
      }
      return newKey({
        type: "secret",
        extractable: extractable === true,
        algorithm: secret,
        usages: usageList(usages),
        material: BufferCtor.from(material),
      });
    }

    async exportKey(format, key) {
      const fields = assertKey(key);
      const name = String(format);
      if (name === "raw") {
        const material = exportedMaterial(key);
        return material.buffer.slice(material.byteOffset, material.byteOffset + material.byteLength);
      }
      if (name === "jwk") {
        return jwkFromMaterial(exportedMaterial(key), fields.algorithm);
      }
      throw notSupported("Unrecognized key format");
    }

    /**
     * `generateKey(algorithm, extractable, usages)`.
     *
     * The key material is `crypto.randomBytes`, the same source
     * `getRandomValues` reads, so a generated key is as unpredictable as
     * anything else this host produces.
     */
    async generateKey(algorithm, extractable, usages) {
      const spec = algorithmOf(algorithm);
      const secret = secretAlgorithm(spec);
      const usagesList = usageList(usages);
      const length =
        secret.length !== undefined ? secret.length / 8 : defaultSecretLength(secret);
      const material = BufferCtor.from(call("crypto.randomBytes", { count: length }).base64, "base64");
      void usagesList;
      return newKey({
        type: "secret",
        extractable: extractable === true,
        algorithm: secret,
        usages: usagesList,
        material: material,
      });
    }

    /**
     * The default material length when the algorithm does not name one.
     *
     * WebCrypto derives the HMAC key size from the hash's block size the way
     * RFC 2104 recommends, and the KDFs' base keys are unsized inputs, so
     * there is nothing to default — both are documented in the row rather
     * than invented here.
     */
    _defaultSecretLength(secret) {
      return defaultSecretLength(secret);
    }

    async sign(algorithm, key, data) {
      const spec = algorithmOf(algorithm);
      const fields = assertKey(key, "sign");
      const bytes = keyBytes(data, "data");
      const name = String(fields.algorithm.name);
      if (name !== "HMAC") {
        throw notSupported("Unrecognized algorithm name");
      }
      // The call's own algorithm argument can narrow the hash; WebCrypto
      // requires it to match the key's, so the key's is the one used.
      void spec;
      const digest = nodeHashName(fields.algorithm.hash.name);
      const mac = hmacBytes(digest, fields.material, bytes);
      return mac.buffer.slice(mac.byteOffset, mac.byteOffset + mac.byteLength);
    }

    async verify(algorithm, key, signature, data) {
      const spec = algorithmOf(algorithm);
      const fields = assertKey(key, "verify");
      const bytes = keyBytes(data, "data");
      const signatureBytes = keyBytes(signature, "signature");
      if (String(fields.algorithm.name) !== "HMAC") {
        throw notSupported("Unrecognized algorithm name");
      }
      void spec;
      const digest = nodeHashName(fields.algorithm.hash.name);
      const expected = hmacBytes(digest, fields.material, bytes);
      // Constant-time comparison: a MAC check that leaks where it stopped is
      // the classic timing oracle, and `verify` is where it would live.
      if (expected.length !== signatureBytes.length) return false;
      let diff = 0;
      for (let i = 0; i < expected.length; i++) {
        diff |= expected[i] ^ signatureBytes[i];
      }
      return diff === 0;
    }

    async encrypt(algorithm, key, data) {
      const spec = algorithmOf(algorithm);
      const fields = assertKey(key, "encrypt");
      if (String(fields.algorithm.name).indexOf("AES") !== 0) {
        throw notSupported("Unrecognized algorithm name");
      }
      return cipherOnce(spec, fields, data, true);
    }

    async decrypt(algorithm, key, data) {
      const spec = algorithmOf(algorithm);
      const fields = assertKey(key, "decrypt");
      if (String(fields.algorithm.name).indexOf("AES") !== 0) {
        throw notSupported("Unrecognized algorithm name");
      }
      return cipherOnce(spec, fields, data, false);
    }

    /**
     * `deriveBits(algorithm, baseKey, length)`.
     *
     * `length` is in bits and must be a multiple of 8 — WebCrypto's own
     * rule, and the reason the host ops take bytes.
     */
    async deriveBits(algorithm, baseKey, length) {
      const spec = algorithmOf(algorithm);
      const fields = assertKey(baseKey, "deriveBits");
      const bits = Number(length);
      if (!Number.isInteger(bits) || bits <= 0 || bits % 8 !== 0) {
        throw new TypeError("length must be a multiple of 8");
      }
      const derived = deriveMaterial(spec, fields, bits / 8);
      return derived.buffer.slice(derived.byteOffset, derived.byteOffset + derived.byteLength);
    }

    async deriveKey(algorithm, baseKey, derivedKeyType, extractable, usages) {
      const spec = algorithmOf(algorithm);
      const fields = assertKey(baseKey, "deriveKey");
      const target = secretAlgorithm(algorithmOf(derivedKeyType));
      const length =
        target.length !== undefined ? target.length / 8 : defaultSecretLength(target);
      const material = deriveMaterial(spec, fields, length);
      return newKey({
        type: "secret",
        extractable: extractable === true,
        algorithm: target,
        usages: usageList(usages),
        material: material,
      });
    }

    async wrapKey(format, key, wrappingKey, wrapAlgorithm) {
      // WebCrypto's `wrapKey` is `exportKey` followed by `encrypt`, and it
      // is spelled that way here so the two cannot drift apart.
      const spec = algorithmOf(wrapAlgorithm);
      const exported = await this.exportKey(format === "jwk" ? "raw" : format, key);
      return cipherOnce(spec, assertKey(wrappingKey, "wrapKey"), exported, true);
    }

    async unwrapKey(format, wrappedKey, unwrappingKey, unwrapAlgorithm, unwrappedKeyAlgorithm, extractable, usages) {
      const spec = algorithmOf(unwrapAlgorithm);
      const material = cipherOnce(
        spec,
        assertKey(unwrappingKey, "unwrapKey"),
        wrappedKey,
        false,
      );
      return this.importKey(
        format === "jwk" ? "raw" : format,
        material,
        unwrappedKeyAlgorithm,
        extractable,
        usages,
      );
    }
  }
  Object.defineProperty(SubtleCrypto.prototype, Symbol.toStringTag, {
    value: "SubtleCrypto",
    configurable: true,
  });

  /**
   * The HMAC default key length: the hash's block size.
   *
   * RFC 2104 keys are the compression function's block size (64 bytes for
   * SHA-1 / SHA-256, 128 for SHA-384 / SHA-512), and that is the size a
   * WebCrypto `generateKey({name: "HMAC", hash})` produces on node.
   */
  function defaultSecretLength(algorithm) {
    if (String(algorithm.name) === "HMAC") {
      const digest = nodeHashName(algorithm.hash.name);
      if (digest === "sha384" || digest === "sha512") return 128;
      return 64;
    }
    // PBKDF2 / HKDF base keys carry no length of their own: the spec's
    // `generateKey` does not even define one for them, so there is nothing
    // to default and a caller that needs bits asks `deriveBits`.
    throw new TypeError("Unsupported key length for this algorithm");
  }

  /** `"SHA-256"` → `"sha256"`, the spelling the `node:crypto` ops take. */
  function nodeHashName(name) {
    return String(name).toLowerCase().replace(/-/g, "");
  }

  /** One KDF derivation, whole-buffer, over the host's `pbkdf2` / `hkdf` ops. */
  function deriveMaterial(spec, baseKey, byteLength) {
    const name = String(spec.name);
    const material = baseKey.material;
    if (name === "PBKDF2") {
      const iterations = Number(spec.iterations);
      if (!Number.isInteger(iterations) || iterations <= 0) {
        throw new TypeError("PBKDF2: iterations must be a positive integer");
      }
      const digest = nodeHashName(hashAlgorithmName(spec.hash));
      return BufferCtor.from(
        call("crypto.pbkdf2", {
          digest: digest,
          passwordBase64: BufferCtor.from(material).toString("base64"),
          saltBase64: BufferCtor.from(keyBytes(spec.salt, "salt")).toString("base64"),
          iterations: iterations,
          keylen: byteLength,
        }).base64,
        "base64",
      );
    }
    if (name === "HKDF") {
      const digest = nodeHashName(hashAlgorithmName(spec.hash));
      return BufferCtor.from(
        call("crypto.hkdf", {
          digest: digest,
          ikmBase64: BufferCtor.from(material).toString("base64"),
          saltBase64: BufferCtor.from(keyBytes(spec.salt, "salt")).toString("base64"),
          infoBase64: BufferCtor.from(keyBytes(spec.info, "info")).toString("base64"),
          keylen: byteLength,
        }).base64,
        "base64",
      );
    }
    throw notSupported("Unrecognized algorithm name");
  }

  /** The `SubtleCrypto` singleton `crypto.subtle` returns every time. */
  const subtle = new SubtleCrypto(SUBTLE_TOKEN);

  function invalidThis() {
    return errorWith(TypeError, 'Value of "this" must be of type Crypto', "ERR_INVALID_THIS");
  }

  /**
   * The `Crypto` class `globalThis.crypto` is an instance of.
   *
   * `crypto instanceof Crypto` is true on node, and an extension that
   * feature-detects the global that way is the reason this is a class and
   * not the object literal it used to be. The two methods keep the receiver
   * check node's have, and `subtle` is a prototype getter returning the one
   * instance, which is what makes `Object.keys(crypto)` empty on both hosts.
   */
  class Crypto {
    constructor(token) {
      if (token !== CRYPTO_TOKEN) throw new TypeError("Illegal constructor");
    }

    getRandomValues(array) {
      if (this !== webcrypto) throw invalidThis();
      return getRandomValues(array);
    }

    randomUUID(options) {
      if (this !== webcrypto) throw invalidThis();
      return randomUUID(options);
    }

    get subtle() {
      return subtle;
    }
  }
  Object.defineProperty(Crypto.prototype, Symbol.toStringTag, {
    value: "Crypto",
    configurable: true,
  });

  // `webcrypto` is what `node:crypto` exports as `webcrypto`, what
  // `globalThis.crypto` is set to, and the receiver the two methods above
  // demand — the same three roles Node's instance has.
  const webcrypto = Object.freeze(new Crypto(CRYPTO_TOKEN));

  // -- key derivation --------------------------------------------------------
  //
  // PBKDF2, HKDF and scrypt are the three KDFs Node publishes, and all
  // three are reference implementations on the Rust side (`crate::kdf` over
  // the RustCrypto `pbkdf2` / `hkdf` / `scrypt` crates). What stays here is
  // the part that cannot move: the argument contract, because a Rust op only
  // ever sees JSON, and each of these has a *different* contract from its
  // neighbours.
  //
  //   pbkdf2(password, salt, iterations, keylen, digest)
  //   hkdf(digest, key, salt, info, keylen)
  //   scrypt(password, salt, keylen[, options])
  //
  // Two of Node's documented defaults do not exist. `pbkdf2`'s digest is
  // documented as defaulting to `sha1` and `hkdf`'s length as defaulting to
  // the digest's output size, and v24.16.0 rejects both omissions:
  //
  //   > pbkdf2Sync("password", "salt", 1, 20)
  //   TypeError [ERR_INVALID_ARG_TYPE]: The "digest" argument must be of type
  //   string. Received undefined
  //   > hkdfSync("sha256", key, salt, info)
  //   TypeError [ERR_INVALID_ARG_TYPE]: The "length" argument must be of type
  //   number. Received undefined
  //
  // The documentation was carried over from the OpenSSL-era API; the
  // implementation never had the defaults. So there is no default here
  // either — a shim that supplied one would accept calls Node refuses, which
  // is the more expensive half of a compatibility gap than the other kind.

  function kdfDigest(algorithm, name) {
    validateString(algorithm, name);
    if (!isSupportedHash(algorithm)) {
      throw errorWith(TypeError, "Invalid digest: " + algorithm, "ERR_CRYPTO_INVALID_DIGEST");
    }
    return String(algorithm);
  }

  // Every KDF input accepts a string, a Buffer, or any TypedArray / DataView
  // view — Node's `getValidatedBuffer`, which rejects a bare ArrayBuffer
  // because it cannot see the intended window.
  //
  // The accepted-set prose is Node's, and it is **three different strings**,
  // one per parameter, which an earlier revision had collapsed into one:
  //
  //   pbkdf2 password / scrypt password, salt
  //     "…string or an instance of ArrayBuffer, Buffer, TypedArray, or DataView."
  //   hkdf salt, info
  //     "…string or an instance of ArrayBuffer, TypedArray, DataView, or Buffer."
  //   hkdf ikm
  //     "…string or an instance of SecretKeyObject, ArrayBuffer, TypedArray,
  //      DataView, or Buffer."
  //
  // `SecretKeyObject` is absent from the accepted set here because this host
  // has no `KeyObject`; the string is kept so a caller matching on it finds
  // the shape it expects, and the runtime check below is what actually
  // rejects.
  function kdfBytes(value, name, accepted) {
    if (typeof value === "string") return BufferCtor.from(value, "utf8");
    if (ArrayBuffer.isView(value)) {
      return BufferCtor.from(value.buffer, value.byteOffset, value.byteLength);
    }
    throw invalidArgType(
      'The "' +
        name +
        '" argument must be of type string or an instance of ' +
        (accepted || "ArrayBuffer, Buffer, TypedArray, or DataView") +
        ". Received " +
        describe(value),
    );
  }

  function pbkdf2Sync(password, salt, iterations, keylen, digest) {
    const name = kdfDigest(digest, "digest");
    // Node's bounds, in Node's order. `iterations` is `1..=2147483647`;
    // `keylen` is `0..=2147483647` but a zero is not an error — it is a
    // derivation of nothing, which OpenSSL reports as `Deriving bits
    // failed`.
    validateIntegerRange(iterations, 1, 2147483647, "iterations");
    validateIntegerRange(keylen, 0, 2147483647, "keylen");
    if (keylen === 0) zeroLengthDerivation();
    // After every check above, which is where Node puts it: a SHAKE PRF is a
    // valid *name* and an invalid derivation, so `pbkdf2Sync(p, s, 0, 32,
    // "shake256")` reports the iterations rather than the digest.
    if (isXofHash(name)) zeroLengthDerivation();
    return BufferCtor.from(
      call("crypto.pbkdf2", {
        digest: name,
        passwordBase64: kdfBytes(password, "password").toString("base64"),
        saltBase64: kdfBytes(salt, "salt").toString("base64"),
        iterations: iterations,
        keylen: keylen,
      }).base64,
      "base64",
    );
  }

  function pbkdf2(password, salt, iterations, keylen, digest, callback) {
    if (callback === undefined) callback = digest;
    validateFunction(callback, "callback");
    const result = pbkdf2Sync(password, salt, iterations, keylen, digest);
    globalThis.__pi_schedule(function () {
      callback(null, result);
    });
    return undefined;
  }

  // Node spells HKDF's second parameter `ikm`, not `key` — measured, and the
  // one place in this file where the shim's parameter name and Node's differ.
  const HKDF_SALT_INFO = "ArrayBuffer, TypedArray, DataView, or Buffer";
  const HKDF_IKM = "SecretKeyObject, ArrayBuffer, TypedArray, DataView, or Buffer";

  function hkdfSync(digest, key, salt, info, keylen) {
    const name = kdfDigest(digest, "digest");
    // `hkdf`'s bound is `MAX_SAFE_INTEGER`, not `2147483647` — the two
    // KDFs disagree, and the disagreement is Node's. The second, narrower
    // bound is RFC 5869's own: at most 255 blocks of the hash output.
    validateIntegerRange(keylen, 0, Number.MAX_SAFE_INTEGER, "length");
    if (keylen === 0) zeroLengthDerivation();
    if (keylen > 255 * P.hkdfDefaultKeylen[name]) {
      throw errorWith(RangeError, "Invalid key length", "ERR_CRYPTO_INVALID_KEYLEN");
    }
    // *After* the bound, which is the order Node reports them in: with a
    // SHAKE digest and an over-long `keylen`, the `HashLen` Node substitutes
    // is the XOF default (16 / 32, measured by where the boundary falls), so
    // the length is what the caller hears about.
    if (isXofHash(name)) zeroLengthDerivation();
    const bytes = BufferCtor.from(
      call("crypto.hkdf", {
        digest: name,
        ikmBase64: kdfBytes(key, "ikm", HKDF_IKM).toString("base64"),
        saltBase64: kdfBytes(salt, "salt", HKDF_SALT_INFO).toString("base64"),
        infoBase64: kdfBytes(info, "info", HKDF_SALT_INFO).toString("base64"),
        keylen: keylen,
      }).base64,
      "base64",
    );
    // An **ArrayBuffer**, not a Buffer — `pbkdf2Sync` and `scryptSync`
    // return Buffers and this one does not, which is the asymmetry Node
    // ships. The copy is deliberate: `bytes.buffer` is the whole pool
    // slice `Buffer.from(base64)` allocated, and handing that back would
    // make `byteLength` report the pool rather than `keylen`.
    return bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength);
  }

  function hkdf(digest, key, salt, info, keylen, callback) {
    const result = hkdfSync(digest, key, salt, info, keylen);
    if (callback === undefined) return result;
    validateFunction(callback, "callback");
    globalThis.__pi_schedule(function () {
      callback(null, result);
    });
    return undefined;
  }

  function scryptSync(password, salt, keylen, options) {
    // `options` is read, never validated. Node accepts `null`, an array and
    // even a string here and treats all three as "no options", because the
    // only thing it does with the value is index it — and indexing a
    // string by `"N"` is `undefined`, which is the same answer as indexing
    // an object that has no `N`. Rejecting the non-objects would be a
    // stricter contract than Node's, which is the expensive direction.
    validateIntegerRange(keylen, 0, 2147483647, "keylen");
    const setting = function (key, fallback) {
      if (options === null || typeof options !== "object") return fallback;
      const value = options[key];
      // A `0` is not "invalid", it is "the default" — Node resolves `N`,
      // `r` and `p` with an `||`-style fallback, so `{ N: 0 }` and a bare
      // call agree byte for byte. Reproducing that is the difference
      // between accepting the call a real extension makes and rejecting it
      // with a range error Node never raises.
      if (value === undefined || value === 0) return fallback;
      validateSafeInteger(value, "options." + key);
      return value;
    };
    // `N` is the work factor **itself** — its default is `16384`, not `14`.
    // Sending the exponent over the op boundary instead would make
    // `{ N: 16 }` mean 2^16, sixty-four mebibytes of working memory and a
    // request Node refuses as over budget, where Node means sixteen.
    //
    // The shape check on `N` is here rather than in Rust because the
    // *error* is part of the argument contract: Node raises a `RangeError`,
    // and an error whose name crossed the bridge as a plain `Error` would
    // slip past a caller's `instanceof RangeError`.
    const n = setting("N", P.scryptN);
    if (!Number.isInteger(n) || n < 2 || (n & (n - 1)) !== 0) {
      throw errorWith(RangeError, "Invalid scrypt params", "ERR_CRYPTO_INVALID_SCRYPT_PARAMS");
    }
    let derived;
    try {
      derived = call("crypto.scrypt", {
        passwordBase64: kdfBytes(password, "password").toString("base64"),
        saltBase64: kdfBytes(salt, "salt").toString("base64"),
        keylen: keylen,
        n: n,
        r: setting("r", P.scryptR),
        p: setting("p", P.scryptP),
        maxmem: setting("maxmem", P.scryptMaxmem),
      });
    } catch (error) {
      // The remaining rejection is `maxmem`: the request needs more working
      // memory than the caller allowed. Rust enforces the budget, because a
      // limit checked after the allocation bounds nothing — but the answer
      // is re-raised here under the same `RangeError` the shape check uses,
      // so a caller sees one error type for the whole parameter family.
      //
      // Node's message appends OpenSSL's `error:030000AC:…` text. This host
      // links no OpenSSL, and quoting a library's error string for a library
      // that never ran would be a false account of what happened; the `code`
      // and the `RangeError` are what a caller branches on, and both match.
      if (error && error.code === "ERR_CRYPTO_INVALID_SCRYPT_PARAMS") {
        throw errorWith(RangeError, "Invalid scrypt params", "ERR_CRYPTO_INVALID_SCRYPT_PARAMS");
      }
      throw error;
    }
    return BufferCtor.from(derived.base64, "base64");
  }

  function scrypt(password, salt, keylen, options, callback) {
    if (callback === undefined) callback = options;
    validateFunction(callback, "callback");
    const result = scryptSync(password, salt, keylen, options);
    globalThis.__pi_schedule(function () {
      callback(null, result);
    });
    return undefined;
  }

  // -- primality -------------------------------------------------------------
  //
  // `checkPrime` takes a **bigint** or a byte buffer, not a number. That is
  // not a detail: `checkPrimeSync(0)` is `ERR_INVALID_ARG_TYPE` in v24, and
  // the measured reason is that Node validates a bigint or a buffer and has
  // no numeric path at all. Accepting a number here would make the host more
  // permissive than Node on the exact call a test is most likely to make.
  //
  // There is no upper bound, and that is measured rather than assumed: Node
  // answers `true` for `2^521 - 1`. An earlier revision folded the argument
  // into a `u64` and refused above `2^64 - 1`, on the reasoning that a
  // bounded host should say so. But the ceiling sat below the Mersenne
  // primes, so it did not refuse — it answered `false`, which is a confident
  // wrong answer about a number the caller could verify themselves.
  // `host.rs` now parses into a `BigUint` and `kdf.rs` runs Miller-Rabin
  // on it, so `primeCandidate` only has to reject what Node rejects.

  function primeCandidate(candidate) {
    if (typeof candidate === "bigint") {
      if (candidate < 0n) {
        throw outOfRange('The value of "candidate" is out of range. It must be >= 0. Received ' + candidate + "n");
      }
      return candidate;
    }
    if (candidate !== null && ArrayBuffer.isView(candidate)) {
      // A big-endian byte buffer, which is how a caller passes a number it
      // read from a file. Leading zero bytes are fine; they do not change
      // the value.
      let value = 0n;
      for (let i = 0; i < candidate.byteLength; i++) {
        value = (value << 8n) | BigInt(candidate[i]);
      }
      return value;
    }
    throw invalidArgType(
      'The "candidate" argument must be of type bigint or an instance of ArrayBuffer, TypedArray, Buffer, or DataView. Received ' +
        describe(candidate),
    );
  }

  function checkPrimeSync(candidate, options) {
    if (options !== undefined) validateObject(options, "options");
    if (options && options.trialDivision !== undefined) {
      validateBoolean(options.trialDivision, "options.trialDivision");
    }
    const value = primeCandidate(candidate);
    return call("crypto.checkPrime", { candidate: value.toString() }).prime;
  }

  function checkPrime(candidate, options, callback) {
    // `checkPrime(7n, callback)` is legal in Node — the two-argument form
    // puts the callback in `options`' slot and Node reads it there. Handing
    // that function to `checkPrimeSync` as its `options` would raise
    // `options must be of type object`, which is the error this differential
    // found: the argument the caller did *not* pass was the one that failed.
    if (callback === undefined) {
      callback = options;
      options = undefined;
    }
    validateFunction(callback, "callback");
    const result = checkPrimeSync(candidate, options);
    globalThis.__pi_schedule(function () {
      callback(null, result);
    });
    return undefined;
  }

  // `generatePrime` needs a candidate search and a probable-prime generator
  // with Node's own round counts; the corpus does not call it, so it is
  // absent rather than approximated. `docs/NODE_BUILTINS.md` records the gap.

  // -- entropy and UUIDs -----------------------------------------------------

  // `randomFill(buffer[, offset[, size]])` returns the buffer itself, not a
  // `{ buffer, bytesWritten }` wrapper — `Object.keys(crypto.randomFillSync(b))`
  // is the buffer's own indices under Node. `docs/NODE_BUILTINS.md` used to
  // say otherwise; this is the measured shape.
  function randomFillSync(buf, offset, size) {
    // `buf`, not `buffer`, and the accepted set is `ArrayBuffer` *or*
    // `ArrayBufferView` — measured in v24.16.0, and the earlier revision had
    // both wrong: it named the parameter `buffer` and refused a bare
    // `ArrayBuffer`, which Node fills and hands back.
    let bytes;
    if (buf instanceof ArrayBuffer) {
      bytes = new Uint8Array(buf);
    } else if (ArrayBuffer.isView(buf)) {
      bytes = new Uint8Array(buf.buffer, buf.byteOffset, buf.byteLength);
    } else {
      throw invalidArgType(
        'The "buf" argument must be an instance of ArrayBuffer or ArrayBufferView. Received ' +
          describe(buf),
      );
    }
    if (typeof offset === "function") {
      offset = undefined;
      size = undefined;
    }
    if (offset === undefined) offset = 0;
    if (size === undefined) size = bytes.byteLength - offset;
    validateSafeInteger(offset, "offset");
    validateSafeInteger(size, "size");
    if (offset < 0 || size < 0 || offset + size > bytes.byteLength) {
      throw outOfRange(
        'The value of "offset" is out of range. It must be >= 0 and <= ' +
          Math.max(0, bytes.byteLength - size),
      );
    }
    if (size > 0) {
      // Through `bytes`, which is already the window `buf` exposes — a view
      // into a shared ArrayBuffer must fill its own slice, not the whole one.
      bytes.set(randomBuffer(size), offset);
    }
    return buf;
  }

  function randomFill(buffer, offset, size, callback) {
    if (typeof offset === "function") {
      callback = offset;
      offset = undefined;
      size = undefined;
    } else if (typeof size === "function") {
      callback = size;
      size = undefined;
    }
    const result = randomFillSync(buffer, offset, size);
    if (callback === undefined) return result;
    validateFunction(callback, "callback");
    globalThis.__pi_schedule(function () {
      callback(null, result);
    });
    return undefined;
  }

  // `randomUUIDv7` — RFC 9562's time-ordered form: 48 bits of Unix
  // milliseconds, then a version nibble, 62 random bits and the RFC 4122
  // variant. The two options Node accepts (`entropy`, `disableEntropyCache`)
  // only tune *how* the random bits are drawn; the host reads them fresh on
  // every call, which is the cache-disabled behaviour, and the cache exists
  // to avoid a syscall rather than to change the answer.
  function randomUUIDv7(options) {
    if (options !== undefined) validateObject(options, "options");
    if (options && options.entropy !== undefined) {
      validateSafeInteger(options.entropy, "options.entropy");
    }
    if (options && options.disableEntropyCache !== undefined) {
      validateBoolean(options.disableEntropyCache, "options.disableEntropyCache");
    }
    return call("crypto.randomUUIDv7", {}).uuid;
  }

  // `getFips()` / `setFips()` / `secureHeapUsed()`.
  //
  // All three are answered truthfully rather than bridged: the host links no
  // FIPS provider and allocates no secure heap, so "not in FIPS mode" and
  // "zero secure bytes" are the correct readings rather than refusals. Only
  // `setFips(true)` fails, because *enabling* a mode the host does not have
  // cannot be answered truthfully.
  //
  // `secureHeapUsed()` returns an object, not a number — the measured shape
  // is `{ total, used, utilization, min }`, and `utilization` is `NaN`
  // precisely because it is `used / total` and `total` is 0.
  function getFips() {
    return 0;
  }

  function setFips(enable) {
    validateBoolean(enable, "enable");
    if (enable) {
      throw errorWith(Error, "FIPS mode is not supported", "ERR_FIPS_DISABLED");
    }
  }

  function secureHeapUsed() {
    return { total: 0, used: 0, utilization: 0 / 0, min: P.secureHeapMin };
  }

  // `hash(algorithm, data[, outputEncoding])` — Node's one-shot, added in
  // v21. It is `createHash(algorithm).update(data).digest(encoding)` without
  // the object, so it shares the digest gate and the encoding table rather
  // than growing a second copy of either.
  //
  // Two differences from `Hash.prototype.digest` are measured, and both are
  // Node's rather than the object's:
  //
  //   * the second parameter is named `input`, not `data`;
  //   * an unknown `outputEncoding` is `ERR_INVALID_ARG_VALUE` reading
  //     `The argument 'outputEncoding' is invalid. Received 'nope'`, where
  //     `digest("nope")` answers the *Buffer* instead — `digest` has no
  //     encoding to reject because an encoding it cannot decode just leaves
  //     the default in place.
  //
  // The parameter is spelled `input` only in the message; the shim reads it
  // positionally either way.
  function hash(algorithm, input, outputEncoding) {
    validateString(algorithm, "algorithm");
    if (outputEncoding !== undefined && !BufferCtor.isEncoding(outputEncoding)) {
      throw invalidArgValue("outputEncoding", outputEncoding, "is invalid");
    }
    // Omitting the encoding yields the hex *string*, not a Buffer — the same
    // default as `digest()`, and distinct from `digest()` only in that the
    // string is what comes back.
    //
    // `input` accepts a narrower set than every other KDF byte argument: no
    // bare `ArrayBuffer`, because `hash()` is the one of these surfaces whose
    // gate is `getArrayBufferView` and not `getValidatedBuffer` (measured —
    // the accepted-set prose really does omit `ArrayBuffer`).
    return finishDigest(
      digestBytes(algorithm, kdfBytes(input, "input", "Buffer, TypedArray, or DataView")),
      outputEncoding,
      "hex",
    );
  }


  // -- signatures (RSA PKCS#1 v1.5) ------------------------------------------
  //
  // The `Sign` / `Verify` classes and their one-shot forms, bridged to the
  // Rust `signing` module. A signature is a function of the *whole* message
  // plus the key, so the class buffers every `update` and signs once at
  // `sign()`. Only RSA PKCS#1 v1.5 is behind the op (`RSA-SHA1` through
  // `RSA-SHA512`); ECDSA and Ed25519 are a documented gap, and the shim
  // raises through the op rather than signing over the wrong scheme.

  // A key, a signature, an iv or any other byte material: a string (utf8), a
  // raw ArrayBuffer, or any ArrayBufferView. Node's key inputs are wider
  // (KeyObject, CryptoKey, JWK); those are absent here and refused rather
  // than mis-read as bytes.
  function material(value, name) {
    if (typeof value === "string") return BufferCtor.from(value, "utf8");
    if (value instanceof ArrayBuffer) return BufferCtor.from(new Uint8Array(value));
    if (ArrayBuffer.isView(value)) {
      return BufferCtor.from(new Uint8Array(value.buffer, value.byteOffset, value.byteLength));
    }
    throw invalidArgType(
      'The "' + name + '" argument must be of type string or an instance of ArrayBuffer, Buffer, TypedArray, or DataView. Received ' +
        describe(value),
    );
  }

  // A byte argument that must be a buffer and not a string — the shape of an
  // AAD buffer, which Node never reads as text.
  function cipherBytes(value, name) {
    if (value instanceof ArrayBuffer) return BufferCtor.from(new Uint8Array(value));
    if (ArrayBuffer.isView(value)) {
      return BufferCtor.from(new Uint8Array(value.buffer, value.byteOffset, value.byteLength));
    }
    throw invalidArgType(
      'The "' + name + '" argument must be an instance of ArrayBuffer, Buffer, TypedArray, or DataView. Received ' +
        describe(value),
    );
  }

  function signBytes(algorithm, key, bytes) {
    const result = call("crypto.sign", {
      algorithm: String(algorithm),
      keyBase64: key.toString("base64"),
      base64: BufferCtor.from(bytes).toString("base64"),
    });
    return BufferCtor.from(result.base64, "base64");
  }

  function verifyBytes(algorithm, key, bytes, signature) {
    const result = call("crypto.verify", {
      algorithm: String(algorithm),
      keyBase64: key.toString("base64"),
      base64: BufferCtor.from(bytes).toString("base64"),
      signatureBase64: BufferCtor.from(signature).toString("base64"),
    });
    return result.ok === true;
  }

  // `Sign.prototype.sign` accepts `sign(key[, encoding])` and
  // `sign({ key, encoding })`; the sole-argument object form is told apart by
  // shape — a plain object, not a Buffer or a typed array.
  function isKeyOptions(value) {
    return (
      value !== null &&
      typeof value === "object" &&
      !ArrayBuffer.isView(value) &&
      !(value instanceof ArrayBuffer)
    );
  }

  function createSign(algorithm) {
    validateString(algorithm, "algorithm");
    const chunks = [];
    let ended = false;
    const signer = {
      update(data, encoding) {
        if (ended) throw errorWith(Error, "Cannot call update after end", "ERR_STREAM_WRITE_AFTER_END");
        chunks.push(sourceBytes(data, encoding));
        return signer;
      },
      end(data, encoding) {
        if (data !== undefined) signer.update(data, encoding);
        ended = true;
        return signer;
      },
      sign(key, encoding) {
        const opts =
          arguments.length === 1 && isKeyOptions(key)
            ? { key: key.key, encoding: key.encoding }
            : { key: key, encoding: encoding };
        const signature = signBytes(algorithm, material(opts.key, "key"), BufferCtor.concat(chunks));
        return opts.encoding === undefined ? signature : signature.toString(String(opts.encoding));
      },
    };
    return signer;
  }

  function createVerify(algorithm) {
    validateString(algorithm, "algorithm");
    const chunks = [];
    let ended = false;
    const verifier = {
      update(data, encoding) {
        if (ended) throw errorWith(Error, "Cannot call update after end", "ERR_STREAM_WRITE_AFTER_END");
        chunks.push(sourceBytes(data, encoding));
        return verifier;
      },
      end(data, encoding) {
        if (data !== undefined) verifier.update(data, encoding);
        ended = true;
        return verifier;
      },
      verify(key, signature, encoding) {
        const opts =
          arguments.length === 1 && isKeyOptions(key)
            ? { key: key.key, signature: key.signature }
            : { key: key, signature: signature };
        return verifyBytes(
          algorithm,
          material(opts.key, "key"),
          BufferCtor.concat(chunks),
          material(opts.signature, "signature"),
        );
      },
    };
    return verifier;
  }

  // The one-shot forms hash the whole `data` and sign or verify in one call,
  // which is exactly `createSign(algorithm).update(data).sign(key)`.
  function sign(algorithm, data, key) {
    validateString(algorithm, "algorithm");
    return signBytes(algorithm, material(key, "key"), sourceBytes(data, undefined));
  }

  function verify(algorithm, data, key, signature) {
    validateString(algorithm, "algorithm");
    return verifyBytes(
      algorithm,
      material(key, "key"),
      sourceBytes(data, undefined),
      material(signature, "signature"),
    );
  }

  // -- ciphers (AES CBC / CTR / GCM) -----------------------------------------
  //
  // `createCipheriv` / `createDecipheriv` over the Rust `cipher` module. The
  // host op is a pure function of `(algorithm, encrypt, key, iv, whole-input,
  // aad, tag, final)`; this class keeps the `update`-fed bytes, asks the op
  // for the answer over everything seen so far, and returns only the slice
  // past what it has already handed back. CBC holds the last block back while
  // padding is on, CTR and GCM emit as they go, and a GCM tag surfaces at
  // `final` — all of which the op encodes, so the class stays a thin adapter.

  function makeCipher(algorithm, key, iv, encrypt) {
    validateString(algorithm, "algorithm");
    const keyBytes = material(key, "key");
    const ivBytes = material(iv, "iv");
    let pending = [];
    let aad = [];
    let emitted = 0;
    let autoPadding = true;
    let authTag = null;
    let setTag = null;
    let finalized = false;

    function step(final) {
      const request = {
        algorithm: String(algorithm),
        encrypt: encrypt,
        keyBase64: keyBytes.toString("base64"),
        ivBase64: ivBytes.toString("base64"),
        base64: BufferCtor.concat(pending).toString("base64"),
        aadBase64: BufferCtor.concat(aad).toString("base64"),
        final: final,
        autoPadding: autoPadding,
      };
      if (setTag !== null) request.tagBase64 = setTag.toString("base64");
      let result;
      try {
        result = call("crypto.cipher", request);
      } catch (error) {
        // Node's GCM tag refusal carries no `code` — a plain `Error` reading
        // "Unsupported state or unable to authenticate data". The op sends a
        // code so the shim can tell that failure apart from the others, and
        // it is dropped here so the error a caller sees is Node's.
        if (error && error.code === "ERR_CRYPTO_INVALID_AUTH_TAG") {
          throw errorWith(Error, error.message);
        }
        throw error;
      }
      const full = BufferCtor.from(result.base64, "base64");
      // The op answers over the whole input so far; everything before
      // `emitted` was already returned, so only the tail is new. `subarray`
      // of the full length is empty, which is the correct `update` answer for
      // a CBC call that has not yet filled a block.
      const delta = BufferCtor.from(full.subarray(emitted));
      emitted = full.length;
      if (result.tagBase64 !== undefined) authTag = BufferCtor.from(result.tagBase64, "base64");
      return delta;
    }

    const cipher = {
      update(data, inputEncoding, outputEncoding) {
        if (finalized) throw errorWith(Error, "Trying to update an already-finalised cipher", "ERR_CRYPTO_INVALID_STATE");
        pending.push(sourceBytes(data, inputEncoding));
        const out = step(false);
        return outputEncoding === undefined ? out : out.toString(String(outputEncoding));
      },
      final(outputEncoding) {
        if (finalized) throw errorWith(Error, "Trying to finalise an already-finalised cipher", "ERR_CRYPTO_INVALID_STATE");
        finalized = true;
        const out = step(true);
        return outputEncoding === undefined ? out : out.toString(String(outputEncoding));
      },
      setAutoPadding(value) {
        const resolved = value === undefined ? true : value;
        validateBoolean(resolved, "options.autoPadding");
        autoPadding = resolved;
        return cipher;
      },
      setAAD(buffer) {
        if (finalized) throw errorWith(Error, "Trying to set AAD after final", "ERR_CRYPTO_INVALID_STATE");
        aad.push(cipherBytes(buffer, "buffer"));
        return cipher;
      },
      getAuthTag() {
        if (authTag === null) {
          throw errorWith(Error, "Attempting to get auth tag in unsupported state", "ERR_CRYPTO_INVALID_STATE");
        }
        return authTag;
      },
      setAuthTag(buffer) {
        setTag = cipherBytes(buffer, "buffer");
        return cipher;
      },
    };
    return cipher;
  }

  function Cipheriv(algorithm, key, iv) {
    return makeCipher(algorithm, key, iv, true);
  }

  function Decipheriv(algorithm, key, iv) {
    return makeCipher(algorithm, key, iv, false);
  }

  // `getCiphers()` — the names the host can actually run, read off the Rust
  // `cipher` module's list in `P.ciphers`. `getCurves()` stays absent: the
  // host has no elliptic-curve backend, and an empty array would assert "no
  // curves" rather than "not reported". `docs/NODE_BUILTINS.md` records it.
  function getCiphers() {
    return P.ciphers.slice();
  }

  /**
   * `crypto.X509Certificate` — the parsed certificate.
   *
   * Every field comes from the `crypto.x509` op, whose values were recorded
   * from node v24.16.0's own class over one fixed certificate
   * (`tests/fixtures/x509_fixture.pem`) and are asserted field for field in
   * `src/x509.rs`'s tests. What is *not* here is `publicKey` (node answers a
   * `KeyObject`, which needs the key-object model this host does not have)
   * and `verify` (a signature check against a public key); both are absent
   * rather than wrong.
   */
  class X509Certificate {
    constructor(buffer) {
      // Node takes a PEM string, a Buffer or a TypedArray. The op takes
      // bytes either way, so a string is encoded once here.
      let bytes;
      if (typeof buffer === "string") {
        bytes = BufferCtor.from(buffer, "utf8");
      } else if (BufferCtor.isBuffer(buffer)) {
        bytes = buffer;
      } else if (buffer instanceof ArrayBuffer) {
        bytes = BufferCtor.from(new Uint8Array(buffer));
      } else if (ArrayBuffer.isView(buffer)) {
        bytes = BufferCtor.from(buffer.buffer, buffer.byteOffset, buffer.byteLength);
      } else {
        throw invalidArgType(
          'The "buffer" argument must be of type string or an instance of Buffer, TypedArray, or DataView. Received ' +
            describe(buffer),
        );
      }
      const info = call("crypto.x509", { base64: bytes.toString("base64") });
      this._subject = info.subject;
      this._issuer = info.issuer;
      this._validFrom = info.validFrom;
      this._validTo = info.validTo;
      this._serialNumber = info.serialNumber;
      this._fingerprint = info.fingerprint;
      this._fingerprint256 = info.fingerprint256;
      this._fingerprint512 = info.fingerprint512;
      this._ca = info.ca === true;
      this._subjectAltName = info.subjectAltName === undefined ? undefined : info.subjectAltName;
      this._altNames = Array.isArray(info.altNames) ? info.altNames : [];
      this._raw = BufferCtor.from(info.rawBase64, "base64");
    }

    get subject() {
      return this._subject;
    }

    get issuer() {
      return this._issuer;
    }

    get validFrom() {
      return this._validFrom;
    }

    get validTo() {
      return this._validTo;
    }

    get serialNumber() {
      return this._serialNumber;
    }

    get fingerprint() {
      return this._fingerprint;
    }

    get fingerprint256() {
      return this._fingerprint256;
    }

    get fingerprint512() {
      return this._fingerprint512;
    }

    get ca() {
      return this._ca;
    }

    get subjectAltName() {
      return this._subjectAltName;
    }

    /** A *copy*, so a caller that mutates the result cannot change this. */
    get raw() {
      return BufferCtor.from(this._raw);
    }

    /**
     * `checkHost(name)` — the matching SAN, or `undefined`.
     *
     * A leading `*.` in a DNS SAN matches exactly one label, which is the
     * rule a certificate's own wildcard follows: `*.example.com` matches
     * `a.example.com` and not `a.b.example.com`. The answer is the *name
     * from the certificate*, not the name the caller asked about — node
     * answers the matched entry, and a caller uses it to log what matched.
     */
    checkHost(name) {
      const wanted = String(name).toLowerCase();
      for (const entry of this._altNames) {
        if (entry.kind !== "dns") continue;
        const candidate = String(entry.value).toLowerCase();
        if (candidate === wanted) return entry.value;
        if (candidate.startsWith("*.")) {
          const suffix = candidate.slice(1);
          if (wanted.endsWith(suffix) && wanted.split(".").length === candidate.split(".").length) {
            return entry.value;
          }
        }
      }
      return undefined;
    }

    /** `checkEmail(email)` — the matching `email:` SAN, or `undefined`. */
    checkEmail(email) {
      const wanted = String(email).toLowerCase();
      for (const entry of this._altNames) {
        if (entry.kind === "email" && String(entry.value).toLowerCase() === wanted) {
          return entry.value;
        }
      }
      return undefined;
    }

    /** `checkIP(ip)` — the matching `IP Address:` SAN, or `undefined`. */
    checkIP(ip) {
      const wanted = String(ip);
      for (const entry of this._altNames) {
        if (entry.kind === "ip" && String(entry.value) === wanted) {
          return entry.value;
        }
      }
      return undefined;
    }

    toJSON() {
      const json = {
        subject: this._subject,
        issuer: this._issuer,
        subjectAltName: this._subjectAltName,
        ca: this._ca,
        validFrom: this._validFrom,
        validTo: this._validTo,
        serialNumber: this._serialNumber,
        fingerprint: this._fingerprint,
        fingerprint256: this._fingerprint256,
        fingerprint512: this._fingerprint512,
        raw: this.raw,
      };
      return json;
    }
  }
  Object.defineProperty(X509Certificate.prototype, Symbol.toStringTag, {
    value: "X509Certificate",
    configurable: true,
  });

  const mod = {
    randomBytes: randomBytes,
    randomInt: randomInt,
    randomUUID: randomUUID,
    randomUUIDv7: randomUUIDv7,
    randomFill: randomFill,
    randomFillSync: randomFillSync,
    getRandomValues: getRandomValues,
    createHash: createHash,
    X509Certificate: X509Certificate,
    createHmac: createHmac,
    timingSafeEqual: timingSafeEqual,
    getHashes: getHashes,
    hash: hash,
    pbkdf2: pbkdf2,
    pbkdf2Sync: pbkdf2Sync,
    hkdf: hkdf,
    hkdfSync: hkdfSync,
    scrypt: scrypt,
    scryptSync: scryptSync,
    checkPrime: checkPrime,
    checkPrimeSync: checkPrimeSync,
    getFips: getFips,
    setFips: setFips,
    secureHeapUsed: secureHeapUsed,
    subtle: subtle,
    webcrypto: webcrypto,
    Sign: createSign,
    Verify: createVerify,
    createSign: createSign,
    createVerify: createVerify,
    sign: sign,
    verify: verify,
    Cipheriv: Cipheriv,
    Decipheriv: Decipheriv,
    createCipheriv: Cipheriv,
    createDecipheriv: Decipheriv,
    getCiphers: getCiphers,
  };
  mod.default = mod;
  // Deliberately not frozen — see the note above `globalThis.__pi_virtual_modules`.
  globalThis.__pi_virtual_modules["node:crypto"] = mod;
  globalThis.__pi_virtual_modules["crypto"] = mod;

  // `crypto` is a Node global as well as a module export: the PKCE example
  // in `packages/coding-agent/examples` calls `crypto.subtle.digest` and
  // `crypto.getRandomValues` without importing anything, and the prelude
  // cannot install it any more now that this script owns the object. Only
  // when nothing else claimed the name.
  if (typeof globalThis.crypto === "undefined") {
    globalThis.crypto = webcrypto;
  }

  // The three classes are globals in their own right, not just exports:
  // `x instanceof CryptoKey` reads the constructor off `globalThis`, and
  // Node installs all three the same way (non-enumerable, so a `for…in`
  // over the global record does not list them).
  for (const [name, value] of [
    ["Crypto", Crypto],
    ["SubtleCrypto", SubtleCrypto],
    ["CryptoKey", CryptoKey],
  ]) {
    if (typeof globalThis[name] === "undefined") {
      Object.defineProperty(globalThis, name, {
        value: value,
        writable: true,
        configurable: true,
        enumerable: false,
      });
    }
  }
})();
"#
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_export_list_matches_the_script() {
        for name in EXPORTS {
            assert!(
                INSTALL_SCRIPT.contains(&format!("{name}:")),
                "`{name}` is exported but the install script does not publish it"
            );
        }
        // Written out rather than derived: adding a name is an API-surface
        // decision and should have to be made here too.
        assert_eq!(EXPORTS.len(), 37);
    }

    /// The gate in the script reads `P.hashes`, so the published list has to
    /// be exactly the algorithms `crate::digest` can compute, in the spelling
    /// `getHashes()` reports, and every one of them has to survive the name
    /// gate's own parser. The list is generated from the enum, so this is
    /// checking the *wiring* — that `params()` really carries it across the
    /// bridge — not re-deriving it.
    #[test]
    fn the_published_hashes_are_the_digest_modules() {
        let params = params();
        let hashes: Vec<&str> = params["hashes"]
            .as_array()
            .expect("hashes is an array")
            .iter()
            .map(|name| name.as_str().expect("every hash is a string"))
            .collect();
        assert_eq!(hashes, crate::digest::names());
        for name in &hashes {
            let algorithm = crate::digest::Algorithm::parse(name)
                .unwrap_or_else(|| panic!("`{name}` is published but not parseable"));
            assert_eq!(algorithm.node_name(), *name);
        }
    }

    /// The UUID the op builds is the one Node builds: the version and
    /// variant nibbles are fixed, every other bit is the entropy, and the
    /// text is canonical.
    #[test]
    fn a_version_four_uuid_is_built_from_the_entropy() {
        let mut bytes = [0xffu8; 16];
        fix_uuid_v4_bits(&mut bytes);
        assert_eq!(bytes[6], 0x4f);
        assert_eq!(bytes[8], 0xbf);
        // The bit fixing touches nothing else.
        assert_eq!(bytes[0], 0xff);
        assert_eq!(bytes[15], 0xff);

        let mut bytes = [0x00u8; 16];
        fix_uuid_v4_bits(&mut bytes);
        assert_eq!(uuid_text(&bytes), "00000000-0000-4000-8000-000000000000");
        assert_eq!(uuid_text(&bytes).len(), 36);

        let bytes = [
            0x12, 0x34, 0x56, 0x78, 0x9a, 0xbc, 0x4d, 0xef, 0x80, 0x12, 0x34, 0x56, 0x78, 0x9a,
            0xbc, 0xde,
        ];
        assert_eq!(uuid_text(&bytes), "12345678-9abc-4def-8012-3456789abcde");
    }

    /// The two ceilings are Node's, and they are the numbers its error
    /// messages print.
    #[test]
    fn the_ceilings_are_nodes() {
        assert_eq!(MAX_RANDOM_BYTES, 2_147_483_647);
        assert_eq!(RANDOM_INT_MAX, 281_474_976_710_655);
        assert_eq!(RANDOM_INT_MAX, (1i64 << 48) - 1);
        // `min(kMaxLength, kMaxInt32)`: the buffer ceiling cannot raise it.
        const _: () = assert!(MAX_RANDOM_BYTES <= crate::runtime::builtins::buffer::MAX_LENGTH);
    }
}
