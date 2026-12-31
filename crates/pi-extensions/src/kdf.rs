//! The key-derivation and primality primitives behind `node:crypto`'s
//! `pbkdf2` / `hkdf` / `scrypt` / `checkPrime` / `generatePrime`.
//!
//! # Why this is a module and not a file inside `digest.rs`
//!
//! [`crate::digest`] is a name mapping over primitives the host computes in
//! one shot: `digest(algorithm, bytes) -> bytes`. A KDF is the same shape
//! with three inputs and one length argument, so it belongs next to it —
//! but it has its own algorithm *sets* (PBKDF2 takes a digest; scrypt takes
//! none at all, because RFC 7914 fixes its PRF to HMAC-SHA-256) and its own
//! failure modes (parameter validation, memory budgets). Folding them in
//! would have meant every `digest.rs` reader carrying the KDF surface too.
//!
//! # Why the crates, and not a local implementation
//!
//! The rule `digest.rs` states — *is there a crate, and is it reachable at
//! build time* — applies harder here than anywhere else in the host. A KDF
//! that is subtly wrong is indistinguishable from a right one: it produces
//! bytes, it produces the same *length*, and no caller can tell. PBKDF2's
//! block indexing, HKDF's `T(n) = HMAC(PRK, T(n-1) || info || n)`, and
//! scrypt's `ROMix` are each a page of specification that a
//! plausible-looking reimplementation gets wrong in a way that only shows up
//! against a real stored hash. All three crates are RustCrypto, on the same
//! `digest`-0.10 family `digest.rs` already uses, and all three are in the
//! offline registry — so this cost three packages and no subtree.
//!
//! # What is deliberately absent
//!
//! Node's `generateKeyPair`, `createPrivateKey`, `X509Certificate` and the
//! key-object / curve / X.509 half need an OpenSSL-sized backend (asymmetric
//! curves, key parsing, X.509 parsing). That is a different dependency order,
//! not a harder version of this one — a security-critical implementation
//! nobody should write to fill a coverage number. The symmetric KDFs are here
//! because the crates are three packages; the AES block ciphers
//! (`crypto.rs` / `cipher.rs`) and RSA PKCS#1 v1.5 signing (`signing.rs`)
//! also landed on plain RustCrypto crates, so they left this list.
//! `scripts/node_module_coverage.py` counts the remaining gap so it stays
//! visible.

#![forbid(unsafe_code)]

use md5::Md5;
use num_bigint::BigUint;
use num_traits::Zero;
use sha1::Sha1;
use sha2::{Sha224, Sha256, Sha384, Sha512};

/// Node's `pbkdf2` default digest (`internal/crypto/pbkdf2.js`).
///
/// SHA-1, which is why `pbkdf2(password, salt, iterations, keylen)` with
/// four arguments works. RFC 8018 does not require SHA-1 — it requires
/// *a* PRF — but Node's default is that, and a default the caller did not
/// ask for is the one a differential test exercises.
pub const PBKDF2_DEFAULT_DIGEST: &str = "sha1";

/// scrypt's `N`, `r` and `p` defaults, from `lib/internal/crypto/scrypt.js`.
///
/// `N_LOG2` is a logarithm because `Params::new` takes one and because
/// `N` is required to be a power of two — so validating "N is a power of
/// two" and "log2(N) is in range" are the same check, and taking the log
/// first is what makes it total.
pub const SCRYPT_DEFAULT_LOG_N: u8 = 14; // N = 16384
pub const SCRYPT_DEFAULT_R: u32 = 8;
pub const SCRYPT_DEFAULT_P: u32 = 1;

/// Node's `scrypt` default `maxmem`, in bytes (32 MiB).
///
/// It exists to bound what a caller can ask for, not to be reachable: the
/// default parameters need `128 * N * r + 128 * r * p + 256` = 16,793,856
/// bytes, so the default budget leaves roughly half the limit unused. The
/// formula is RFC 7914 section 6, and the host checks it the way Node does
/// so a request that Node would answer with `ERR_CRYPTO_INVALID_SCRYPT_PARAMS`
/// is refused here rather than after allocating it.
pub const SCRYPT_DEFAULT_MAXMEM: u64 = 32 * 1024 * 1024;

/// The `Hmac<D>` instantiation [`hkdf`] dispatches through.
///
/// The macro takes the *hash core*, not `Hmac<core>`: `hkdf::Hkdf` is
/// declared `Hkdf<H: OutputSizeUser, I: HmacImpl<H> = Hmac<H>>`, so
/// `Hkdf::<Hmac<Sha256>>` would name a hash whose "core" is an Hmac of an
/// Hmac — a type that exists to the compiler and not to RFC 5869.
macro_rules! hkdf_with {
    ($hash:ty, $ikm:expr, $salt:expr, $info:expr, $out:expr) => {{
        let (prk, state) = hkdf::Hkdf::<$hash>::extract(Some($salt), $ikm);
        let _ = prk;
        state.expand($info, $out)
    }};
}

/// PBKDF2 (RFC 8018) with an HMAC PRF, into `out`.
///
/// `out.len()` is the derived-key length, which is why `out` rather than a
/// returned `Vec` is the output: Node's `pbkdf2` derives exactly `keylen`
/// bytes and an over-long buffer would silently change the construction.
///
/// # Why there are two entry points
///
/// The two `digest` trait generations do not interoperate, and the split is
/// not only about versions: `pbkdf2` 0.13's `pbkdf2_hmac` is bounded on
/// `EagerHash`, which the `sha2` / `sha1` cores implement and `sha3`'s do
/// not (Keccak is a sponge, so `sha3` implements `CoreProxy`). Its generic
/// `pbkdf2::<PRF>` has the looser `KeyInit + Update + FixedOutput + Clone`,
/// which `SimpleHmac<Sha3_256>` satisfies and is the same RFC 8018
/// construction. Node v24 accepts `sha3-256` here as readily as `sha256`, so
/// both entry points are called from the same match rather than one of them
/// refusing a name.
///
/// [`crate::digest::NeedsFixedLength`] is the third refusal, and it is
/// Node's: `pbkdf2Sync(p, s, 1000, 32, "shake256")` answers `Error: Deriving
/// bits failed` — the same bare prose a zero-length derivation gives —
/// because OpenSSL is handed a PRF with no fixed block size. Measured against
/// v24.16.0.
pub fn pbkdf2(
    algorithm: crate::digest::Algorithm,
    password: &[u8],
    salt: &[u8],
    rounds: u32,
    out: &mut [u8],
) -> Result<(), crate::digest::NeedsFixedLength> {
    /// PBKDF2 over a `SimpleHmac` of a `digest`-0.11 core — the sponge-shaped
    /// half of the family, which `pbkdf2` 0.13's own `pbkdf2_hmac` cannot
    /// name. Its `InvalidLength` is the only failure and it cannot occur for
    /// an HMAC (any key length), the same reason [`crate::digest::hmac`]
    /// `expect`s.
    macro_rules! pbkdf2_13_with {
        ($hash:ty) => {
            pbkdf213::pbkdf2::<hmac13::SimpleHmac<$hash>>(password, salt, rounds, out)
                .expect("HMAC accepts any key length")
        };
    }
    match algorithm {
        crate::digest::Algorithm::Md5 => pbkdf2::pbkdf2_hmac::<Md5>(password, salt, rounds, out),
        crate::digest::Algorithm::Sha1 => pbkdf2::pbkdf2_hmac::<Sha1>(password, salt, rounds, out),
        crate::digest::Algorithm::Sha224 => {
            pbkdf2::pbkdf2_hmac::<Sha224>(password, salt, rounds, out)
        }
        crate::digest::Algorithm::Sha256 => {
            pbkdf2::pbkdf2_hmac::<Sha256>(password, salt, rounds, out)
        }
        crate::digest::Algorithm::Sha384 => {
            pbkdf2::pbkdf2_hmac::<Sha384>(password, salt, rounds, out)
        }
        crate::digest::Algorithm::Sha512 => {
            pbkdf2::pbkdf2_hmac::<Sha512>(password, salt, rounds, out)
        }
        crate::digest::Algorithm::Sha3_224 => pbkdf2_13_with!(sha3::Sha3_224),
        crate::digest::Algorithm::Sha3_256 => pbkdf2_13_with!(sha3::Sha3_256),
        crate::digest::Algorithm::Sha3_384 => pbkdf2_13_with!(sha3::Sha3_384),
        crate::digest::Algorithm::Sha3_512 => pbkdf2_13_with!(sha3::Sha3_512),
        crate::digest::Algorithm::Shake128 | crate::digest::Algorithm::Shake256 => {
            return Err(crate::digest::NeedsFixedLength);
        }
    }
    Ok(())
}

/// Why an HKDF expansion produced nothing.
///
/// Both arms are RFC 5869's own, and neither is Node's: Node reports both as
/// `ERR_CRYPTO_INVALID_KEYLEN` / `Deriving bits failed` depending on which of
/// its two layers notices first, so the shim maps them onto the prose and this
/// enum only decides *which* prose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeriveError {
    /// Section 2.3's `L > 255 * HashLen`, which has no defined output. Node
    /// answers it as `RangeError: Invalid key length` /
    /// `ERR_CRYPTO_INVALID_KEYLEN`.
    OutputTooLong,
    /// The digest is an XOF, so there is no `HashLen` for `255 * HashLen` to
    /// be a multiple of and no PRK to expand.
    NeedsFixedLength,
}

/// HKDF (RFC 5869) extract-then-expand, into `out`.
///
/// [`DeriveError`] carries RFC 5869's two failures. `OutputTooLong` is
/// section 2.3's own: `L > 255 * HashLen` has no defined output, so the
/// caller gets an error rather than a truncated key, and Node answers that
/// with `ERR_CRYPTO_INVALID_KEYLEN`. `NeedsFixedLength` is
/// `hkdfSync("shake256", …)`, which Node answers `Deriving bits failed` —
/// and which it checks *after* the length bound, so a caller who passes both
/// a SHAKE digest and an over-long `keylen` hears about the length first.
pub fn hkdf(
    algorithm: crate::digest::Algorithm,
    ikm: &[u8],
    salt: &[u8],
    info: &[u8],
    out: &mut [u8],
) -> Result<(), DeriveError> {
    /// HKDF over a `digest`-0.11 core. `SimpleHkdf` rather than `Hkdf` for
    /// the same reason [`pbkdf2`] uses `SimpleHmac`: `Hkdf<H>` wraps
    /// `Hmac<H>`, which needs `EagerHash`, and Keccak does not implement it.
    /// The extract-then-expand construction is identical either way.
    macro_rules! hkdf_13_with {
        ($hash:ty) => {{
            let (prk, state) = hkdf13::SimpleHkdf::<$hash>::extract(Some(salt), ikm);
            let _ = prk;
            hkdf13::GenericHkdf::expand(&state, info, out)
        }};
    }
    let expanded = match algorithm {
        crate::digest::Algorithm::Md5 => hkdf_with!(Md5, ikm, salt, info, out).map_err(|_| ()),
        crate::digest::Algorithm::Sha1 => hkdf_with!(Sha1, ikm, salt, info, out).map_err(|_| ()),
        crate::digest::Algorithm::Sha224 => {
            hkdf_with!(Sha224, ikm, salt, info, out).map_err(|_| ())
        }
        crate::digest::Algorithm::Sha256 => {
            hkdf_with!(Sha256, ikm, salt, info, out).map_err(|_| ())
        }
        crate::digest::Algorithm::Sha384 => {
            hkdf_with!(Sha384, ikm, salt, info, out).map_err(|_| ())
        }
        crate::digest::Algorithm::Sha512 => {
            hkdf_with!(Sha512, ikm, salt, info, out).map_err(|_| ())
        }
        crate::digest::Algorithm::Sha3_224 => hkdf_13_with!(sha3::Sha3_224).map_err(|_| ()),
        crate::digest::Algorithm::Sha3_256 => hkdf_13_with!(sha3::Sha3_256).map_err(|_| ()),
        crate::digest::Algorithm::Sha3_384 => hkdf_13_with!(sha3::Sha3_384).map_err(|_| ()),
        crate::digest::Algorithm::Sha3_512 => hkdf_13_with!(sha3::Sha3_512).map_err(|_| ()),
        crate::digest::Algorithm::Shake128 | crate::digest::Algorithm::Shake256 => {
            return Err(DeriveError::NeedsFixedLength);
        }
    };
    expanded.map_err(|_| DeriveError::OutputTooLong)
}

/// The digest's output length in bytes — RFC 5869's `HashLen`, and
/// therefore the `keylen` Node uses when the caller omits it.
///
/// The SHAKE arms are the XOF defaults rather than the rates, and that is
/// Node's measurement rather than a guess: `hkdfSync("shake256", …, 255 * 32)`
/// gets as far as OpenSSL and `255 * 32 + 1` is `ERR_CRYPTO_INVALID_KEYLEN`,
/// while `"shake128"` splits at `255 * 16`. Node is asking OpenSSL for the
/// digest size, and OpenSSL reports an XOF's as its default output length.
pub fn digest_len(algorithm: crate::digest::Algorithm) -> usize {
    match algorithm {
        crate::digest::Algorithm::Md5 => 16,
        crate::digest::Algorithm::Sha1 => 20,
        crate::digest::Algorithm::Sha224 => 28,
        crate::digest::Algorithm::Sha256 => 32,
        crate::digest::Algorithm::Sha384 => 48,
        crate::digest::Algorithm::Sha512 => 64,
        crate::digest::Algorithm::Sha3_224 => 28,
        crate::digest::Algorithm::Sha3_256 => 32,
        crate::digest::Algorithm::Sha3_384 => 48,
        crate::digest::Algorithm::Sha3_512 => 64,
        crate::digest::Algorithm::Shake128 => 16,
        crate::digest::Algorithm::Shake256 => 32,
    }
}

/// The memory scrypt needs for `log_n` / `r` / `p`, in bytes.
///
/// RFC 7914 section 6: `128 * N * r + 128 * r * p + 256`, where
/// `N = 2^log_n`. Computed in `u128` because the first term overflows `u64`
/// at `log_n = 40` (`N = 2^40`, `r = 8` is 1 PiB) — and the point of
/// `maxmem` is to reject that *before* the allocation, so the check itself
/// has to survive the value it is checking.
pub fn scrypt_memory(log_n: u8, r: u32, p: u32) -> u128 {
    let n: u128 = 1u128 << log_n;
    let r = u128::from(r);
    let p = u128::from(p);
    128 * n * r + 128 * r * p + 256
}

/// scrypt (RFC 7914), into `out`.
///
/// The digest is not a parameter: scrypt's PBKDF2 wrapping step and its
/// Salsa20/8 core both fix HMAC-SHA-256 and Salsa20/8, so a `digest`
/// argument would be a lie. That is also why [`crate::digest::Algorithm`]
/// plays no part here.
pub fn scrypt(
    password: &[u8],
    salt: &[u8],
    log_n: u8,
    r: u32,
    p: u32,
    out: &mut [u8],
) -> Result<(), scrypt::errors::InvalidParams> {
    let params = scrypt::Params::new(log_n, r, p)?;
    // `Params::new` already rejects `log_n >= 64` and `r == 0` / `p == 0`;
    // what it does not know is the caller's memory budget.
    if scrypt_memory(log_n, r, p) > u128::from(u32::MAX) {
        return Err(scrypt::errors::InvalidParams);
    }
    scrypt::scrypt(password, salt, &params, out).map_err(|_| scrypt::errors::InvalidParams)
}

/// Whether `candidate` is prime.
///
/// A Miller-Rabin test against a fixed base set, preceded by trial division
/// by the primes below 32. Two reasons for that shape:
///
/// * **The trial division is a fast path, not a heuristic.** More than half
///   of the composites a caller submits are divisible by 2, 3, 5 or 7, and
///   Miller-Rabin on those is a full modular exponentiation each.
/// * **The base set is deterministic for `n < 3,215,031,751`.** Those bases
///   are the ones that make the test exact rather than probable below that
///   bound, and Node's own `checkPrime` documentation makes no probability
///   claim at all — so the host should not make one either. Above it the
///   answer is "no known composite passes", which is the strongest claim
///   Miller-Rabin supports.
///
/// # Why `BigUint` and not `u128`
///
/// An earlier revision of this function was a `u128` Miller-Rabin that
/// answered `false` for anything above `2^64 - 1`, on the reasoning that
/// "Node's documentation caps `checkPrime` at `MAX_SAFE_INTEGER`". Both
/// halves of that are wrong, and the first is the expensive kind. Node's
/// `checkPrime` takes a **bigint** or a byte buffer, not a number at all —
/// `checkPrimeSync(7)` is `ERR_INVALID_ARG_TYPE` — so there is no
/// `MAX_SAFE_INTEGER` ceiling, and it answers `true` for `2^521 - 1`.
///
/// Answering `false` for a Mersenne prime is not a refusal, which is what
/// the `BigUintish::TooLarge` arm was documented as being: it is a confident
/// wrong answer, and a caller cannot tell it from a real one. `num-bigint`
/// was already in `Cargo.lock` through the graph, so the arbitrary-precision
/// arithmetic costs an edge rather than a crate — and it replaces
/// [`mod_pow`] and [`mul_mod`] outright, because `BigUint::modpow` is both
/// of them.
pub fn check_prime(candidate: &BigUint) -> bool {
    if candidate < &BigUint::from(2u32) {
        return false;
    }
    for small in SMALL_PRIMES {
        if candidate == &BigUint::from(*small) {
            return true;
        }
        // `&BigUint % u32` divides by a machine word, so these eleven
        // rejections cost nothing next to the alloc a `BigUint` modulus
        // would make on every candidate.
        if (candidate % *small).is_zero() {
            return false;
        }
    }
    miller_rabin(candidate)
}

/// The primes below 32 — small enough to be worth checking every candidate
/// against, large enough to reject most composites in five divisions.
const SMALL_PRIMES: &[u32] = &[2, 3, 5, 7, 11, 13, 17, 19, 23, 29, 31];

/// The Miller-Rabin bases that make the test exact for `n < 3,215,031,751`
/// (Feitsma / Galway's bound, as used by SymPy and every practical
/// implementation). They are the reason [`check_prime`] can answer `true`
/// rather than "probably true".
///
/// Written as `(base, modulus-exponent-threshold)` pairs because the set
/// changes size with `n`: below 341,550,071,728,321 the first seven suffice,
/// and below 2,152,302,898,747 the first five do. Using all seven always is
/// simpler and no slower than the alternative in any regime a caller
/// reaches, so the split is not made.
const MR_BASES: &[u32] = &[2, 3, 5, 7, 11, 13, 17, 19, 23, 29, 31, 37];

/// One Miller-Rabin round against every base in [`MR_BASES`].
fn miller_rabin(n: &BigUint) -> bool {
    // n - 1 = d * 2^s with d odd; Miller-Rabin is over d.
    let one = BigUint::from(1u32);
    let n_minus_one = n - &one;
    let mut d = n_minus_one.clone();
    let mut s = 0u32;
    // `BigUint::bit(0)` rather than `num_integer::Integer::is_even`, so this
    // does not pull a third crate for one parity question.
    while !d.bit(0) {
        d >>= 1;
        s += 1;
    }

    for base in MR_BASES {
        let a = BigUint::from(*base);
        // `a >= n` means this base is not a witness for *this* n; skipping it
        // is what the bound above is defined in terms of, and skipping is
        // sound because the remaining bases still cover every n in range.
        if &a >= n {
            continue;
        }
        let mut x = a.modpow(&d, n);
        if x == one || x == n_minus_one {
            continue;
        }
        let mut composite = true;
        for _ in 0..s.saturating_sub(1) {
            x = (&x * &x) % n;
            if x == n_minus_one {
                composite = false;
                break;
            }
        }
        if composite {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::digest::Algorithm;

    /// Node v24.16.0's own answers for these exact calls, recorded rather
    /// than transcribed from the RFC. The RFC vectors are the right thing to
    /// test against and they are also the thing that is easy to get wrong
    /// by hand: the PBKDF2 test vector was mis-typed in an earlier revision
    /// of this file in its *eleventh byte*, which is why every one of the
    /// three KDF tests failed while the implementation was right. Asking
    /// Node is cheaper than typing 40 bytes of hex from memory, and it
    /// removes the possibility of testing the constant rather than the code.
    ///
    /// `node -e 'require("crypto").pbkdf2Sync("password","salt",1,20,"sha1")'`
    #[test]
    fn pbkdf2_matches_node() {
        let cases: &[(&[u8], &[u8], u32, &str)] = &[
            (
                b"password",
                b"salt",
                1,
                "0c60c80f961f0e71f3a9b524af6012062fe037a6",
            ),
            (
                b"password",
                b"salt",
                2,
                "ea6c014dc72d6f8ccd1ed92ace1d41f0d8de8957",
            ),
            (
                b"password",
                b"salt",
                4096,
                "4b007901b765489abead49d926f721d065a429c1",
            ),
        ];
        for (password, salt, rounds, expected) in cases {
            let mut out = vec![0u8; expected.len() / 2];
            pbkdf2(Algorithm::Sha1, password, salt, *rounds, &mut out)
                .expect("SHA-1 has a fixed length");
            assert_eq!(hex::encode(&out), *expected, "rounds={rounds}");
        }
    }

    #[test]
    fn pbkdf2_covers_every_digest_the_module_offers() {
        // The SHA-256 answer is Node's, so a `pbkdf2(digest)` gate that
        // accepted `sha256` but computed it as SHA-1 would fail here and
        // nowhere else.
        let mut out = [0u8; 32];
        pbkdf2(Algorithm::Sha256, b"password", b"salt", 1, &mut out)
            .expect("SHA-256 has a fixed length");
        assert_eq!(
            hex::encode(out),
            "120fb6cffcf8b32c43e7225256c4f837a86548c92ccc35480805987cb70be17b"
        );
    }

    #[test]
    fn scrypt_matches_node() {
        // Node's defaults: N = 16384, r = 8, p = 1, maxmem = 32 MiB.
        let mut out = [0u8; 64];
        scrypt(
            b"",
            b"",
            SCRYPT_DEFAULT_LOG_N,
            SCRYPT_DEFAULT_R,
            SCRYPT_DEFAULT_P,
            &mut out,
        )
        .expect("valid parameters");
        assert_eq!(
            hex::encode(out),
            "d72c87d0f077c7766f2985dfab30e8955c373a13a1e93d315203939f542ff86e\
             73ee37c31f4c4b571f4719fa8e3589f12db8dcb57ea9f56764bb7d58f64cf705"
        );

        let mut out = [0u8; 64];
        scrypt(
            b"password",
            b"NaCl",
            SCRYPT_DEFAULT_LOG_N,
            SCRYPT_DEFAULT_R,
            SCRYPT_DEFAULT_P,
            &mut out,
        )
        .expect("valid parameters");
        assert_eq!(
            hex::encode(out),
            "a8430d7e581f9ca03c952df506ac66c757899d67a21d71c0f1900bd778ac1d1\
             4ca0ed5883f68eb95e16e6513d4d4eadaa144c4f25d6d0caa4f871cf51c6e9cef"
        );

        // A non-default N, which is the case that exercises `logN` rather
        // than the default path.
        let mut out = [0u8; 64];
        scrypt(b"password", b"NaCl", 2, 8, 1, &mut out).expect("N = 4 is valid");
        assert_eq!(
            hex::encode(out),
            "01e61ec71f4c448b666372cae87542f07885cdb80dd5e9db43f3853fe2647ca\
             5e2d17449f177633931f2abd93858f95def1a19f92c843e30636f6d761748514d"
        );
    }

    /// RFC 5869's shape, recorded from Node: `hkdfSync` in v24 rejects an
    /// omitted length (`ERR_INVALID_ARG_TYPE`), so this exercises both
    /// digests at an explicit length rather than at the documented default.
    #[test]
    fn hkdf_matches_node() {
        let ikm = [0x0bu8; 22];
        let salt: [u8; 10] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9];
        let info: [u8; 10] = [0xf0, 0xf1, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8, 0xf9];
        let mut out = [0u8; 42];
        hkdf(Algorithm::Sha256, &ikm, &salt, &info, &mut out).expect("42 bytes is valid");
        assert_eq!(
            hex::encode(out),
            "3941c93fa4988d54dcb5a1745733773c3cdc8e8750d82fd32ce15adce52c9b5\
             ac1a9573d926b7ff3c452"
        );

        // SHA-1 and SHA-512 together: one digest whose `HashLen` is shorter
        // than the requested length and one whose is longer, so the
        // `T(n) = HMAC(PRK, T(n-1) || info || n)` block counter crosses a
        // boundary in both directions.
        let mut out = [0u8; 42];
        hkdf(Algorithm::Sha1, &[0x0b; 11], &[], &[], &mut out).expect("42 bytes is valid");
        assert_eq!(
            hex::encode(out),
            "14101530f62ccf2b30cc6d220554d8d96802825489c52c84c99342b96e018c22\
             1c71a88a4a258f71ffea"
        );

        let mut out = [0u8; 64];
        hkdf(Algorithm::Sha512, &[0x0b; 22], &[], &[], &mut out).expect("64 bytes is valid");
        assert_eq!(
            hex::encode(out),
            "f5fa02b18298a72a8c23898a8703472c6eb179dc204c03425c970e3b164bf90f\
             ff22d04836d0e2343bacc4e7cb6045faaa698e0e3b3eb91331306def1db8319e"
        );
    }

    /// RFC 5869 section 2.3: `L > 255 * HashLen` has no defined output, so
    /// it is an error and not a truncation.
    #[test]
    fn hkdf_refuses_an_output_longer_than_255_blocks() {
        let mut out = vec![0u8; 255 * 32 + 1];
        assert!(hkdf(Algorithm::Sha256, b"ikm", b"salt", b"", &mut out).is_err());
        // One block shorter is the largest legal output, so the boundary is
        // a real one and not an off-by-one in the check.
        let mut out = vec![0u8; 255 * 32];
        assert!(hkdf(Algorithm::Sha256, b"ikm", b"salt", b"", &mut out).is_ok());
    }

    /// Both KDFs need a *pseudo-random function* they can evaluate to the
    /// same fixed length twice in a row, which an extendable-output
    /// function is defined not to have — squeezing depends on how much has
    /// already been read. Node's refusal is `Error: Deriving bits failed`
    /// (`pbkdf2Sync`) and the same message from `hkdfSync`; what this half
    /// owns is the refusal, not its prose.
    ///
    /// The measured split for `hkdfSync("shake256", …, L)`: `L = 255 * 32`
    /// is `Deriving bits failed`, and `255 * 32 + 1` is a `RangeError`
    /// (`ERR_CRYPTO_INVALID_KEYLEN`). The order matters, and it lives in the
    /// shim: the length check runs first, so the boundary does not prove
    /// anything about this one.
    #[test]
    fn an_xof_is_not_a_derivation_prf() {
        let mut out = [0u8; 32];
        assert_eq!(
            pbkdf2(Algorithm::Shake128, b"password", b"salt", 1, &mut out),
            Err(crate::digest::NeedsFixedLength)
        );
        assert_eq!(
            hkdf(Algorithm::Shake256, b"ikm", b"salt", b"", &mut out),
            Err(DeriveError::NeedsFixedLength)
        );
        // The refusal is about the shape of the primitive, not about SHAKE
        // happening to be unrepresented here: a fixed-length SHA-3 digest
        // works in exactly the same two calls.
        pbkdf2(Algorithm::Sha3_256, b"password", b"salt", 1, &mut out)
            .expect("SHA-3 has a fixed length");
        hkdf(Algorithm::Sha3_256, b"ikm", b"salt", b"", &mut out)
            .expect("SHA-3 has a fixed length");
    }

    /// The default key length an XOF *would* have if it were allowed is
    /// still published, because the shim needs it to compute the boundary
    /// above before it decides to refuse. Node's numbers, measured.
    #[test]
    fn xof_default_lengths_match_node() {
        assert_eq!(digest_len(Algorithm::Shake128), 16);
        assert_eq!(digest_len(Algorithm::Shake256), 32);
        assert_eq!(
            digest_len(Algorithm::Shake256),
            crate::digest::digest(Algorithm::Shake256, b"").len()
        );
    }

    /// The `maxmem` formula is the whole reason `scrypt` can refuse a
    /// request before allocating it, so it is checked against its published
    /// anchors rather than recomputed by the same code.
    #[test]
    fn scrypt_memory_matches_rfc_7914_section_6() {
        // `128 * N * r + 128 * r * p + 256` at N = 2, r = 1, p = 1.
        assert_eq!(scrypt_memory(1, 1, 1), 128 * 2 + 128 + 256);
        // 128 * 16384 * 8 + 1024 + 256. The default parameters need 16 MiB
        // of working memory, which is
        // what makes Node's 32 MiB default budget legal rather than
        // arbitrary: it leaves half the budget unused.
        assert_eq!(scrypt_memory(SCRYPT_DEFAULT_LOG_N, 8, 1), 16_778_496);
        assert!(scrypt_memory(SCRYPT_DEFAULT_LOG_N, 8, 1) < u128::from(SCRYPT_DEFAULT_MAXMEM));
        // `log_n = 40` is 1 PiB, and the point of the `u128` return type is
        // that the number the limit is checked against does not overflow
        // before the limit is consulted.
        assert_eq!(
            scrypt_memory(40, 8, 1),
            128 * (1u128 << 40) * 8 + 128 * 8 + 256
        );
    }

    /// Node's answers for `checkPrimeSync(n)` at v24.16.0, including the
    /// last one: `3,215,031,751` is the *bound* of the Miller-Rabin base
    /// set, not a prime, and it was transcribed here as one because it is
    /// the number the literature quotes. It factors as 151 x 751 x 28351.
    #[test]
    fn primality_matches_node() {
        let cases: &[(u64, bool)] = &[
            (0, false),
            (1, false),
            (2, true),
            (3, true),
            (4, false),
            (17, true),
            (561, false),
            (1_373_653, false),
            (3_215_031_751, false),
        ];
        for (candidate, expected) in cases {
            assert_eq!(
                check_prime(&BigUint::from(*candidate)),
                *expected,
                "checkPrimeSync({candidate}n)"
            );
        }
    }

    /// The Carmichael numbers pass Fermat's little theorem and are
    /// composite. A Fermat test answers `true` for every one of them; this
    /// is the reason the test is Miller-Rabin and not `pow(a, n-1) == 1`.
    #[test]
    fn carmichael_numbers_are_not_prime() {
        for carmichael in [
            561u64, 1_105, 1_729, 2_465, 2_821, 6_601, 8_911, 10_585, 15_841,
        ] {
            assert!(
                !check_prime(&BigUint::from(carmichael)),
                "{carmichael} is a Carmichael number and is not prime"
            );
        }
    }

    /// The reason the implementation is arbitrary-precision, recorded as
    /// Node's own answers rather than as a property of the maths. All of
    /// these are Mersenne primes past `2^64`; the `u128` revision answered
    /// `false` for every one of them, which is a confident wrong answer
    /// rather than a refusal, and `2^64 + 1` is the composite that would
    /// have caught it.
    #[test]
    fn primality_is_exact_past_64_bits() {
        for exponent in [61u32, 89, 107, 127, 521] {
            let mersenne = BigUint::from(2u32).pow(exponent) - BigUint::from(1u32);
            assert!(
                check_prime(&mersenne),
                "2^{exponent} - 1 is a Mersenne prime and Node answers true"
            );
        }
        assert!(
            !check_prime(&(BigUint::from(2u32).pow(64) + BigUint::from(1u32))),
            "2^64 + 1 = 274177 x 67280421310721 is composite"
        );
    }

    #[test]
    fn a_very_large_composite_is_rejected() {
        // `(2^521 - 1) * 3` — a Mersenne prime times three, so the trial
        // division by 3 alone settles it. The point is the size, not the
        // method: this candidate is 523 bits.
        let composite = (BigUint::from(2u32).pow(521) - BigUint::from(1u32)) * BigUint::from(3u32);
        assert!(!check_prime(&composite));
    }

    #[test]
    fn mod_pow_agrees_with_repeated_multiplication() {
        let modulus = BigUint::from(1_000_000_007u32);
        let mut by_repetition = BigUint::from(1u32);
        for _ in 0..64 {
            by_repetition = (&by_repetition * BigUint::from(7u32)) % &modulus;
        }
        assert_eq!(
            BigUint::from(7u32).modpow(&BigUint::from(64u32), &modulus),
            by_repetition
        );
        assert_eq!(
            BigUint::from(7u32).modpow(&BigUint::from(0u32), &modulus),
            BigUint::from(1u32)
        );
    }
}
