//! The digest and MAC primitives behind the `node:crypto` bridges.
//!
//! Extensions reach hashing through two upstream surfaces: the Node API
//! (`createHash("sha256")` / `createHmac("sha256", key)`) and the Web Crypto
//! API (`crypto.subtle.digest("SHA-256", bytes)`). The latter is exercised by
//! `packages/coding-agent/examples/extensions/custom-provider-anthropic/index.ts`,
//! which derives a PKCE `code_challenge` from a SHA-256 digest before it can
//! complete the Anthropic OAuth flow.
//!
//! Every primitive is a RustCrypto crate, not a local implementation:
//!
//! * `sha2` — SHA-224 / 256 / 384 / 512. It was already a direct dependency
//!   (the persistent transpile cache keys on it in [`crate::module_cache`]).
//! * `sha1` — SHA-1, already in `Cargo.lock` through `wasmtime`.
//! * `md-5` — MD5, the one algorithm here that is not a SHA. See below.
//! * `hmac` — RFC 2104, generic over all four. It replaced a hand-written
//!   ipad/opad construction.
//!
//! # `md5` is here because Node has it, not because it is good
//!
//! MD5 is broken for collision resistance and Node still lists it in
//! `getHashes()`. Extensions pass the name — mostly to interoperate with a
//! service that predates that fact — so the host answers with the real MD5
//! bytes. The alternative, refusing the name, is what this module did
//! first, and it was wrong for a reason worth recording: the claim behind
//! the refusal ("there is no MD5 crate in the offline registry") was simply
//! false. `md-5` resolves from the cache, and every crate it needs
//! (`digest`, `crypto-common`, `block-buffer`, `generic-array`, `typenum`)
//! is already in `Cargo.lock` through `sha1` / `sha2`. It added one
//! package.
//!
//! The lesson is the module's design rule: before writing a primitive, the
//! question is not "can I write this" but "is there a crate, and is it
//! reachable at build time" — and that second half has to be *tested*, not
//! assumed from what the lockfile happened to list.
//!
//! # What is left to own: Node's naming
//!
//! The algorithm set is whatever the crates above can compute. The only
//! behaviour this module still owns is the name mapping: `createHash`
//! accepts `sha512`/`md5`, WebCrypto accepts `SHA-512`, and both spellings
//! have to reach the same primitive. [`names`] is the single source for
//! what `crypto.getHashes()` publishes, so it cannot drift from what the
//! host can actually compute.
//!
//! Layout:
//!
//! * [`Algorithm`] — the supported algorithm set, parsed from a
//!   Node/WebCrypto-style name.
//! * [`digest`] — one-shot digest for `crypto.subtle.digest` / `createHash`.
//! * [`hmac`] — one-shot MAC for `createHmac`.

#![forbid(unsafe_code)]

use hmac::{Hmac, Mac};
use md5::Md5;
use sha1::Sha1;
use sha2::{Digest as _, Sha224, Sha256, Sha384, Sha512};

/// Every algorithm name this module can compute, in the spelling
/// `crypto.getHashes()` reports.
///
/// Generated from [`Algorithm::ALL`] rather than typed out, so the published
/// list cannot name something the host cannot compute or omit something it
/// can. The install script's name gate and its `getHashes()` answer both read
/// this, and `the_names_cover_every_algorithm` checks that every variant
/// round-trips through [`Algorithm::parse`] under the name published here.
pub fn names() -> Vec<&'static str> {
    Algorithm::ALL
        .iter()
        .map(|algorithm| algorithm.node_name())
        .collect()
}

/// The names `parse` matches only after lowercasing, hyphen included.
///
/// Split out from [`names`] because it is a *different predicate*, not a
/// different subset: [`hyphen_optional_names`] is matched against the caller's
/// name with hyphens removed, and these against it unchanged. Keeping them in
/// one list would force the shim to strip first and re-admit the compact
/// `sha3224` that Node refuses.
pub fn exact_names() -> Vec<&'static str> {
    Algorithm::ALL
        .iter()
        .filter(|algorithm| algorithm.is_exact_only())
        .map(|algorithm| algorithm.node_name())
        .collect()
}

/// The names `parse` matches with the hyphen optional.
pub fn hyphen_optional_names() -> Vec<&'static str> {
    Algorithm::ALL
        .iter()
        .filter(|algorithm| !algorithm.is_exact_only())
        .map(|algorithm| algorithm.node_name())
        .collect()
}

/// The names `crypto.subtle.digest` accepts, which is a strictly *narrower*
/// set than [`names`].
///
/// This is not a duplicate of the list above and it is not an oversight:
/// WebCrypto's registry is its own, and it differs in two ways, both
/// measured against Node v24.16.0.
///
/// It is *narrower*: `createHash("md5")` and `createHash("sha224")` both
/// work, while `subtle.digest("MD5", …)` and `subtle.digest("SHA-224", …)`
/// both reject with `NotSupportedError: Unrecognized algorithm name`.
///
/// And it spells them differently: the hyphen is required. `sha-256` and
/// `SHA-256` are accepted, `sha256` and `SHA256` are not — the opposite of
/// `createHash`, which accepts all four. So these entries are compared
/// case-insensitively but *without* stripping hyphens, and the names here
/// carry the canonical hyphenated spelling.
///
/// Collapsing the two sets was a real bug: the host answered
/// `subtle.digest("MD5", …)` and `subtle.digest("sha256", …)`, both of
/// which Node refuses. `WEBCRYPTO_NAMES` is asserted to be a subset of
/// [`names`], so nothing can be reachable through `subtle` that the digest
/// backend cannot compute.
pub const WEBCRYPTO_NAMES: &[&str] = &["sha-1", "sha-256", "sha-384", "sha-512"];

/// A digest algorithm the host can compute.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Algorithm {
    /// MD5 (128-bit). Node name `md5`; WebCrypto has no name for it.
    ///
    /// Broken as a collision-resistant hash and still in Node's
    /// `getHashes()`. Extensions pass the name — mostly to talk to
    /// services that were built before that mattered — so the host
    /// answers with the real bytes rather than refusing a name Node
    /// honours.
    Md5,
    /// SHA-1 (160-bit). WebCrypto name `SHA-1`, Node name `sha1`.
    Sha1,
    /// SHA-224 (224-bit). WebCrypto has no name for it; Node's is `sha224`.
    Sha224,
    /// SHA-256 (256-bit). WebCrypto name `SHA-256`, Node name `sha256`.
    Sha256,
    /// SHA-384 (384-bit). WebCrypto name `SHA-384`, Node name `sha384`.
    Sha384,
    /// SHA-512 (512-bit). WebCrypto name `SHA-512`, Node name `sha512`.
    Sha512,
    /// SHA3-224 (224-bit). FIPS 202; WebCrypto has no name for it.
    Sha3_224,
    /// SHA3-256 (256-bit). FIPS 202; WebCrypto has no name for it.
    Sha3_256,
    /// SHA3-384 (384-bit). FIPS 202; WebCrypto has no name for it.
    Sha3_384,
    /// SHA3-512 (512-bit). FIPS 202; WebCrypto has no name for it.
    Sha3_512,
    /// SHAKE128 (128-bit *rate*). FIPS 202; WebCrypto has no name for it.
    ///
    /// An extendable-output function rather than a digest: the same sponge
    /// squeezes any number of bytes, and the output length is the caller's
    /// rather than the algorithm's. That difference reaches all the way
    /// through the host — [`Algorithm::is_xof`] decides which of the two
    /// digest entry points runs, and Node *refuses* a SHAKE name wherever
    /// a fixed-length digest is required (`createHmac("shake256")` is an
    /// OpenSSL error), so the MAC and KDF dispatchers here exclude it.
    Shake128,
    /// SHAKE256 (256-bit *rate*). FIPS 202; see [`Algorithm::Shake128`].
    Shake256,
}

impl Algorithm {
    /// Every algorithm the host can compute, in the order [`names`] lists
    /// them.
    pub const ALL: &'static [Algorithm] = &[
        Algorithm::Md5,
        Algorithm::Sha1,
        Algorithm::Sha224,
        Algorithm::Sha256,
        Algorithm::Sha384,
        Algorithm::Sha512,
        Algorithm::Sha3_224,
        Algorithm::Sha3_256,
        Algorithm::Sha3_384,
        Algorithm::Sha3_512,
        Algorithm::Shake128,
        Algorithm::Shake256,
    ];

    /// Parse a Node (`sha256`) or WebCrypto (`SHA-256`) algorithm name.
    ///
    /// Matching is case-insensitive and the hyphen is optional, which is how
    /// Node's `createHash` accepts both spellings.
    pub fn parse(name: &str) -> Option<Self> {
        let trimmed = name.trim().to_ascii_lowercase();
        // FIPS 202 is matched *before* the hyphen-stripping below, because
        // Node requires the hyphen there: `createHash("sha3-256")` and
        // `createHash("SHA3-256")` both work, and `createHash("sha3256")` is
        // `ERR_CRYPTO_...: Digest method not supported`. Accepting the
        // compact spelling because the other six names accept theirs would
        // be this host answering a question Node refuses — and an extension
        // that then computes a MAC over a name no other runtime accepts has
        // interoperability data derived from nothing.
        match trimmed.as_str() {
            "sha3-224" => return Some(Algorithm::Sha3_224),
            "sha3-256" => return Some(Algorithm::Sha3_256),
            "sha3-384" => return Some(Algorithm::Sha3_384),
            "sha3-512" => return Some(Algorithm::Sha3_512),
            // SHAKE is matched here for the same reason, and with one more:
            // its published spelling has no hyphen (`getHashes()` says
            // `shake128`), so hyphen-stripping would make `shake-128`
            // acceptable where Node refuses it.
            "shake128" => return Some(Algorithm::Shake128),
            "shake256" => return Some(Algorithm::Shake256),
            _ => {}
        }
        let normalized: String = trimmed
            .chars()
            .filter(|character| *character != '-')
            .collect();
        match normalized.as_str() {
            "md5" => Some(Algorithm::Md5),
            "sha1" => Some(Algorithm::Sha1),
            "sha224" => Some(Algorithm::Sha224),
            "sha256" => Some(Algorithm::Sha256),
            "sha384" => Some(Algorithm::Sha384),
            "sha512" => Some(Algorithm::Sha512),
            _ => None,
        }
    }

    /// Node's name for this algorithm, as `crypto.getHashes()` prints it.
    pub const fn node_name(self) -> &'static str {
        match self {
            Algorithm::Md5 => "md5",
            Algorithm::Sha1 => "sha1",
            Algorithm::Sha224 => "sha224",
            Algorithm::Sha256 => "sha256",
            Algorithm::Sha384 => "sha384",
            Algorithm::Sha512 => "sha512",
            Algorithm::Sha3_224 => "sha3-224",
            Algorithm::Sha3_256 => "sha3-256",
            Algorithm::Sha3_384 => "sha3-384",
            Algorithm::Sha3_512 => "sha3-512",
            Algorithm::Shake128 => "shake128",
            Algorithm::Shake256 => "shake256",
        }
    }

    /// Whether this is an extendable-output function, i.e. one whose output
    /// length is the caller's choice rather than the algorithm's.
    pub const fn is_xof(self) -> bool {
        matches!(self, Algorithm::Shake128 | Algorithm::Shake256)
    }

    /// Whether [`parse`] needs this algorithm's name spelled exactly.
    ///
    /// FIPS 202 only, and the split is not a convention: Node accepts
    /// `createHash("sha224")` and `createHash("SHA-224")` alike but refuses
    /// `createHash("sha3224")`, so a predicate that strips hyphens — which is
    /// what every other one of the twelve names needs — would wave the
    /// compact spelling through here and hand `parse` a name it refuses.
    /// The gate in the `node:crypto` shim has to answer the same question
    /// `parse` does, so it asks this rather than re-deciding.
    pub const fn is_exact_only(self) -> bool {
        matches!(
            self,
            Algorithm::Sha3_224
                | Algorithm::Sha3_256
                | Algorithm::Sha3_384
                | Algorithm::Sha3_512
                | Algorithm::Shake128
                | Algorithm::Shake256
        )
    }

    /// The length [`digest`] squeezes for an XOF when the caller names no
    /// `outputLength`.
    ///
    /// These are Node's numbers and not the standard's: FIPS 202 fixes
    /// SHAKE128's *rate* at 128 bits and SHAKE256's at 256, which say how
    /// fast the sponge absorbs, not how many bytes to hand back. Node
    /// defaults to 16 and 32, measured against v24.16.0, and an extension
    /// that omits `outputLength` gets those.
    pub const fn xof_default_len(self) -> usize {
        match self {
            Algorithm::Shake128 => 16,
            _ => 32,
        }
    }
}

/// Digest `data` with `algorithm`, using Node's default output length.
pub fn digest(algorithm: Algorithm, data: &[u8]) -> Vec<u8> {
    if algorithm.is_xof() {
        return digest_xof(algorithm, data, algorithm.xof_default_len());
    }
    digest_fixed(algorithm, data)
}

/// Squeeze `output_length` bytes out of `algorithm`, which must be an XOF.
///
/// A fixed-length algorithm answers the same bytes as [`digest`] rather than
/// failing, because the *shim* is what enforces Node's refusal
/// (`createHash("sha256", { outputLength: 16 })` is an OpenSSL
/// `not XOF or invalid length` error, raised in JS where the algorithm name
/// is known). Keeping that check out of here means this function has one
/// job, and the host op does not have to know which algorithms XOF is.
pub fn digest_xof(algorithm: Algorithm, data: &[u8], output_length: usize) -> Vec<u8> {
    /// Squeeze `out.len()` bytes and move them into a `Vec`, for the two
    /// SHAKE types — the only difference between their arms is the type name.
    macro_rules! shake_with {
        ($hasher:ty) => {{
            // `finalize_xof` takes `self` by value (it is the sponge's
            // permute-and-switch-to-reading transition) and hands back a
            // `Reader`, which is what `XofReader::read` squeezes the bytes
            // out of. Both traits are in scope for the `digest`-0.10
            // generation elsewhere in this file, so neither name is imported
            // globally.
            use sha3::digest::{ExtendableOutput, Update, XofReader};
            let mut hasher = <$hasher>::default();
            Update::update(&mut hasher, data);
            let mut reader = ExtendableOutput::finalize_xof(hasher);
            let mut out = vec![0u8; output_length];
            XofReader::read(&mut reader, &mut out);
            out
        }};
    }
    match algorithm {
        Algorithm::Shake128 => shake_with!(sha3::Shake128),
        Algorithm::Shake256 => shake_with!(sha3::Shake256),
        _ => digest_fixed(algorithm, data),
    }
}

/// Digest `data` with `algorithm`, for the fixed-output algorithms.
fn digest_fixed(algorithm: Algorithm, data: &[u8]) -> Vec<u8> {
    match algorithm {
        Algorithm::Md5 => Md5::digest(data).to_vec(),
        Algorithm::Sha1 => Sha1::digest(data).to_vec(),
        Algorithm::Sha224 => Sha224::digest(data).to_vec(),
        Algorithm::Sha256 => Sha256::digest(data).to_vec(),
        Algorithm::Sha384 => Sha384::digest(data).to_vec(),
        Algorithm::Sha512 => Sha512::digest(data).to_vec(),
        // SHA-3 is the other trait generation. `sha3` re-exports the
        // `digest` 0.11 `Digest`, and the associated function is reached
        // through that trait rather than imported directly, so both spellings
        // of `Digest` are in scope at this one arm and nowhere else.
        Algorithm::Sha3_224 => <sha3::Sha3_224 as sha3::Digest>::digest(data).to_vec(),
        Algorithm::Sha3_256 => <sha3::Sha3_256 as sha3::Digest>::digest(data).to_vec(),
        Algorithm::Sha3_384 => <sha3::Sha3_384 as sha3::Digest>::digest(data).to_vec(),
        Algorithm::Sha3_512 => <sha3::Sha3_512 as sha3::Digest>::digest(data).to_vec(),
        Algorithm::Shake128 | Algorithm::Shake256 => {
            unreachable!("an XOF has no fixed output; `digest_xof` owns it")
        }
    }
}

/// One RFC 2104 MAC, generic over the hash. A macro rather than a generic
/// function because the `Digest`/`CoreProxy` bounds a generic would need are
/// noise for five call sites that differ in exactly one type name.
macro_rules! hmac_with {
    ($hash:ty, $key:expr, $data:expr) => {{
        let mut mac = <Hmac<$hash>>::new_from_slice($key).expect("HMAC accepts any key length");
        mac.update($data);
        mac.finalize().into_bytes().to_vec()
    }};
}

/// The same macro over the `digest`-0.11 generation, for the SHA-3 hashes.
/// Separate rather than generalised because the two `Hmac` types are two
/// versions of one crate and share no trait, so a single generic would need
/// the very bounds this macro exists to avoid — twice.
///
/// Every method call is fully qualified rather than reached through a `use`:
/// `KeyInit`, `Mac` and `Update` are three names this file already has in
/// scope for the `hmac` 0.12 crate, and a bare `new_from_slice` here would
/// resolve to *that* crate's trait and report the bound as unsatisfied with
/// no mention of the version split — which is exactly the twenty-minute
/// detour this qualification avoids.
///
/// `SimpleHmac`, not `Hmac`: `Hmac<D>` needs `D: EagerHash`, which is the
/// "the block layer can hash a whole buffer in one call" bound that the
/// `sha2` / `sha1` cores have and `sha3`'s do not — Keccak's sponge is
/// sequential, so `sha3` implements `CoreProxy` instead. `SimpleHmac` is the
/// type over `CoreProxy`, and the two produce the same RFC 2104 bytes.
macro_rules! hmac13_with {
    ($hash:ty, $key:expr, $data:expr) => {{
        let mut mac = <hmac13::SimpleHmac<$hash> as hmac13::KeyInit>::new_from_slice($key)
            .expect("HMAC accepts any key length");
        hmac13::Mac::update(&mut mac, $data);
        hmac13::Mac::finalize(mac).into_bytes().to_vec()
    }};
}

/// HMAC of `data` under `key` (RFC 2104).
///
/// `Hmac::new_from_slice` only fails for MACs with a fixed key length, which
/// HMAC is not; the `expect` documents that rather than hiding it behind a
/// fallback that would silently change the MAC.
///
/// [`NeedsFixedLength`] is the XOF refusal: Node's `createHmac("shake256", k)`
/// fails at *construction* with OpenSSL's uninitialised-reason error
/// (`error:00000000:lib(0)::reason(0)`), because a MAC is defined over a
/// fixed-length block and a sponge has none. The error type carries no
/// message because the shim owns that prose — what it needs from here is only
/// the fact that the algorithm cannot serve as a MAC's hash.
pub fn hmac(algorithm: Algorithm, key: &[u8], data: &[u8]) -> Result<Vec<u8>, NeedsFixedLength> {
    Ok(match algorithm {
        Algorithm::Md5 => hmac_with!(Md5, key, data),
        Algorithm::Sha1 => hmac_with!(Sha1, key, data),
        Algorithm::Sha224 => hmac_with!(Sha224, key, data),
        Algorithm::Sha256 => hmac_with!(Sha256, key, data),
        Algorithm::Sha384 => hmac_with!(Sha384, key, data),
        Algorithm::Sha512 => hmac_with!(Sha512, key, data),
        Algorithm::Sha3_224 => hmac13_with!(sha3::Sha3_224, key, data),
        Algorithm::Sha3_256 => hmac13_with!(sha3::Sha3_256, key, data),
        Algorithm::Sha3_384 => hmac13_with!(sha3::Sha3_384, key, data),
        Algorithm::Sha3_512 => hmac13_with!(sha3::Sha3_512, key, data),
        Algorithm::Shake128 | Algorithm::Shake256 => return Err(NeedsFixedLength),
    })
}

/// The named algorithm is an XOF, which has no fixed-length output and so
/// cannot be a MAC's hash or a KDF's PRF.
///
/// One type for both refusals rather than one each, because the question the
/// caller is asking is the same one — "can this be a `HashLen`?" — and the
/// three call sites that answer it ([`hmac`], [`crate::kdf::pbkdf2`],
/// [`crate::kdf::hkdf`]) all render it as an OpenSSL failure whose exact
/// wording belongs to the JS shim.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NeedsFixedLength;

#[cfg(test)]
mod tests {
    use super::*;

    /// `hmac` returns a `Result` because SHAKE has no fixed-length MAC; every
    /// vector below is a fixed-length digest, so this is where that refusal
    /// stops being noise.
    fn mac(algorithm: Algorithm, key: &[u8], data: &[u8]) -> String {
        hex(&hmac(algorithm, key, data).expect("a fixed-length digest"))
    }

    /// Render bytes the way the FIPS / RFC vectors are written.
    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    #[test]
    fn parse_accepts_node_and_webcrypto_spellings() {
        assert_eq!(Algorithm::parse("sha256"), Some(Algorithm::Sha256));
        assert_eq!(Algorithm::parse("SHA-256"), Some(Algorithm::Sha256));
        assert_eq!(Algorithm::parse(" SHA-256 "), Some(Algorithm::Sha256));
        assert_eq!(Algorithm::parse("sha1"), Some(Algorithm::Sha1));
        assert_eq!(Algorithm::parse("SHA-1"), Some(Algorithm::Sha1));
        assert_eq!(Algorithm::parse("SHA-224"), Some(Algorithm::Sha224));
        assert_eq!(Algorithm::parse("sha512"), Some(Algorithm::Sha512));
        assert_eq!(Algorithm::parse(""), None);
    }

    #[test]
    fn sha256_matches_fips_180_4_vectors() {
        assert_eq!(
            hex(&digest(Algorithm::Sha256, b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            hex(&digest(Algorithm::Sha256, b"")),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            hex(&digest(
                Algorithm::Sha256,
                b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"
            )),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
        // Padding boundaries: 55/56/63/64 bytes straddle the length field.
        assert_eq!(
            hex(&digest(Algorithm::Sha256, &[b'a'; 55])),
            "9f4390f8d30c2dd92ec9f095b65e2b9ae9b0a925a5258e241c9f1e910f734318"
        );
        assert_eq!(
            hex(&digest(Algorithm::Sha256, &[b'a'; 56])),
            "b35439a4ac6f0948b6d6f9e3c6af0f5f590ce20f1bde7090ef7970686ec6738a"
        );
        assert_eq!(
            hex(&digest(Algorithm::Sha256, &[b'a'; 64])),
            "ffe054fe7ae0cb6dc65c3af9b61d5209f439851db43d0ba5997337df154668eb"
        );
    }

    #[test]
    fn sha1_matches_fips_180_4_vectors() {
        assert_eq!(
            hex(&digest(Algorithm::Sha1, b"abc")),
            "a9993e364706816aba3e25717850c26c9cd0d89d"
        );
        assert_eq!(
            hex(&digest(Algorithm::Sha1, b"")),
            "da39a3ee5e6b4b0d3255bfef95601890afd80709"
        );
        assert_eq!(
            hex(&digest(
                Algorithm::Sha1,
                b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"
            )),
            "84983e441c3bd26ebaae4aa1f95129e5e54670f1"
        );
        assert_eq!(
            hex(&digest(Algorithm::Sha1, &[b'a'; 56])),
            "c2db330f6083854c99d4b5bfb6e8f29f201be699"
        );
        assert_eq!(
            hex(&digest(Algorithm::Sha1, &[b'a'; 64])),
            "0098ba824b5c16427bd7a1122a5a442a25ec644d"
        );
    }

    #[test]
    fn hmac_matches_rfc_4231_and_rfc_2202_vectors() {
        // RFC 4231 cases 1-4, 6 (SHA-256) plus the SHA-1 cases from RFC 2202.
        assert_eq!(
            mac(Algorithm::Sha256, &[0x0b; 20], b"Hi There"),
            "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
        );
        assert_eq!(
            mac(Algorithm::Sha256, b"Jefe", b"what do ya want for nothing?"),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
        assert_eq!(
            mac(Algorithm::Sha256, &[0xaa; 20], &[0xdd; 50]),
            "773ea91e36800e46854db8ebd09181a72959098b3ef8c122d9635514ced565fe"
        );
        let short_key: Vec<u8> = (1u8..=25).collect();
        assert_eq!(
            mac(Algorithm::Sha256, &short_key, &[0xcd; 50]),
            "82558a389a443c0ea4cc819899f2083a85f0faa3e578f8077a2e3ff46729665b"
        );
        // 131-byte key > block size: the key must be hashed first (RFC 4231 §4.2).
        assert_eq!(
            mac(
                Algorithm::Sha256,
                &[0xaa; 131],
                b"Test Using Larger Than Block-Size Key - Hash Key First"
            ),
            "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
        );

        assert_eq!(
            mac(Algorithm::Sha1, &[0x0b; 20], b"Hi There"),
            "b617318655057264e28bc0b6fb378c8ef146be00"
        );
        assert_eq!(
            mac(Algorithm::Sha1, b"Jefe", b"what do ya want for nothing?"),
            "effcdf6ae5eb2fa2d27416d5f184df9c259a7c79"
        );
        assert_eq!(
            mac(Algorithm::Sha1, &[0xaa; 20], &[0xdd; 50]),
            "125d7342b9ac11cd91a39af48aa17b4f63f175d3"
        );
        assert_eq!(
            mac(
                Algorithm::Sha1,
                &[0xaa; 80],
                b"Test Using Larger Than Block-Size Key - Hash Key First"
            ),
            "aa4ae5e15272d00e95705637ce8a3b55ed402112"
        );
        assert_eq!(
            mac(
                Algorithm::Sha1,
                &[0xaa; 80],
                b"Test Using Larger Than Block-Size Key and Larger Than One Block-Size Data"
            ),
            "e8e99d0f45237d786d6bbaa7965c7808bbff1a91"
        );
    }

    #[test]
    fn hmac_handles_empty_key_and_message() {
        // 64 zero bytes of key material with an empty message: ipad = 0x36 x64,
        // opad = 0x5c x64. Values from Python `hmac.new(b"", b"", ...)`.
        assert_eq!(
            mac(Algorithm::Sha256, b"", b""),
            "b613679a0814d9ec772f95d778c35fc5ff1697c493715653c6c712144292c5ad"
        );
        assert_eq!(
            mac(Algorithm::Sha256, b"", b"data"),
            "e528c4d99e6177f5841f712a143b90843299a4aa181a06501422d9ca862bd2a5"
        );
        assert_eq!(
            mac(Algorithm::Sha1, b"", b""),
            "fbdb1d1b18aa6c08324b7d64b71fb76370690e1d"
        );
        // RFC 2104 section 3's own worked example, which is MD5.
        assert_eq!(
            mac(Algorithm::Md5, &[0x0b; 16], b"Hi There"),
            "9294727a3638bb1c13f48ef8158bfc9d"
        );
    }

    #[test]
    fn hmac_block_sized_key_is_not_rehashed() {
        // Exactly 64 bytes stays as-is; 65 bytes is digested first, which is
        // the RFC boundary a naive `key.len() >= block_size` gets wrong.
        let key64 = [0x0bu8; 64];
        assert_eq!(
            mac(Algorithm::Sha256, &key64, b"msg"),
            "9b252c2ac19c29ed62691647a7a6685413d786074621d3486bc8b5f8502b3d41"
        );
        // Re-hashing the 64-byte key must change the result: it did not get
        // folded into its own digest first.
        assert_ne!(
            mac(Algorithm::Sha256, &key64, b"msg"),
            mac(
                Algorithm::Sha256,
                &digest(Algorithm::Sha256, &key64),
                b"msg"
            ),
        );
        let mut key65 = [0x0bu8; 65];
        key65[64] = 0x0c;
        assert_eq!(
            mac(Algorithm::Sha256, &key65, b"msg"),
            // Python `hmac.new(bytes([0x0b]*64 + [0x0c]), b"msg", hashlib.sha256)`.
            "34acac58aab047653508ffffb1bae067a6fd8cd5b839ec193f9c5d97f1cc13e4"
        );
    }

    #[test]
    fn the_webcrypto_set_is_a_strict_subset_of_the_node_set() {
        // Every WebCrypto name has to be computable — that direction is a
        // hard requirement. The other direction is deliberately not equal:
        // `subtle` refuses `md5` and `sha224`, which `createHash` accepts.
        let names = names();
        for name in WEBCRYPTO_NAMES {
            assert!(
                names.contains(&name.replace('-', "").as_str()) || names.contains(name),
                "`{name}` is reachable through `subtle` but not through the digest backend"
            );
        }
        assert!(WEBCRYPTO_NAMES.len() < names.len());
        assert!(!WEBCRYPTO_NAMES.contains(&"md5"));
        assert!(!WEBCRYPTO_NAMES.contains(&"sha224"));
        // The hyphen is required, so a hyphen-free spelling would be a
        // silently wider gate.
        for name in WEBCRYPTO_NAMES {
            assert!(
                name.contains('-'),
                "`{name}` must carry the WebCrypto hyphen"
            );
        }
    }

    /// Node v24.16.0's own answers for `createHash("shake…").update("abc")`,
    /// recorded rather than taken from FIPS 202. The default lengths are the
    /// part worth pinning: they are Node's (16 and 32 bytes) and not the
    /// standard's, which fixes a *rate* and says nothing about how many
    /// bytes to hand back.
    #[test]
    fn shake_squeezes_node_s_default_lengths() {
        assert_eq!(
            hex(&digest(Algorithm::Shake128, b"abc")),
            "5881092dd818bf5cf8a3ddb793fbcba7"
        );
        assert_eq!(
            hex(&digest(Algorithm::Shake256, b"abc")),
            "483366601360a8771c6863080cc4114d8db44530f8f1e1ee4f94ea37e78b5739"
        );
    }

    /// The same sponge asked for a different number of bytes answers with a
    /// prefix of the longer one, which is what makes this an XOF rather than a
    /// digest with a configurable size. `0` is legal and gives nothing.
    #[test]
    fn shake_output_length_is_a_prefix_of_the_longer_one() {
        let full = digest_xof(Algorithm::Shake256, b"abc", 100);
        assert_eq!(full.len(), 100);
        assert_eq!(
            &digest_xof(Algorithm::Shake256, b"abc", 16)[..],
            &full[..16]
        );
        assert!(digest_xof(Algorithm::Shake256, b"abc", 0).is_empty());
        // Node's 100-byte answer, so the prefix property is checked against
        // the reference and not only against itself.
        assert_eq!(
            hex(&full),
            "483366601360a8771c6863080cc4114d8db44530f8f1e1ee4f94ea37e78b5739\
             d5a15bef186a5386c75744c0527e1faa9f8726e462a12a4feb06bd8801e751e4\
             1385141204f329979fd3047a13c5657724ada64d2470157b3cdc288620944d78dbcddbd9"
        );
        // The two SHAKE rates give different sponges, not one at two sizes.
        assert_ne!(
            digest_xof(Algorithm::Shake128, b"abc", 16),
            digest_xof(Algorithm::Shake256, b"abc", 16)
        );
    }

    /// The XOF refusal. Node's own message is OpenSSL's
    /// `error:00000000:lib(0)::reason(0)`, raised by `createHmac` at
    /// construction; what this half owns is the *fact*, and the shim renders
    /// the prose.
    #[test]
    fn an_xof_cannot_be_a_mac() {
        assert_eq!(
            hmac(Algorithm::Shake256, b"key", b"abc"),
            Err(NeedsFixedLength)
        );
        assert!(hmac(Algorithm::Sha3_256, b"key", b"abc").is_ok());
    }

    /// `parse` has two rules and the JS gate mirrors both, so the split has
    /// to be derivable from the table rather than re-decided in a script: the
    /// hyphen is optional for six names and required for the other six.
    #[test]
    fn the_two_name_predicates_partition_the_algorithm_set() {
        let exact = exact_names();
        let optional = hyphen_optional_names();
        assert_eq!(exact.len() + optional.len(), Algorithm::ALL.len());
        for name in &exact {
            assert!(
                Algorithm::parse(name).is_some(),
                "`{name}` is published as exact-only but does not parse"
            );
        }
        // The compact spellings Node refuses, and the hyphenated ones it
        // accepts — the whole reason the split exists.
        assert_eq!(Algorithm::parse("sha3224"), None);
        assert_eq!(Algorithm::parse("sha3-224"), Some(Algorithm::Sha3_224));
        assert_eq!(Algorithm::parse("SHA3-256"), Some(Algorithm::Sha3_256));
        assert_eq!(Algorithm::parse("SHA-256"), Some(Algorithm::Sha256));
        assert_eq!(Algorithm::parse("shake-128"), None);
        assert_eq!(Algorithm::parse("shake128"), Some(Algorithm::Shake128));
    }

    #[test]
    fn the_names_cover_every_algorithm() {
        // `names()` is what `crypto.getHashes()` publishes and what the name
        // gate matches against, so every variant has to appear and every
        // name has to parse back. A missing name makes the hash
        // unreachable; an extra one advertises something that cannot run.
        let names = names();
        assert_eq!(names.len(), Algorithm::ALL.len());
        for name in &names {
            let algorithm = Algorithm::parse(name)
                .unwrap_or_else(|| panic!("`{name}` is published but does not parse"));
            assert_eq!(algorithm.node_name(), *name);
        }
        for algorithm in Algorithm::ALL {
            assert!(
                names.contains(&algorithm.node_name()),
                "`{}` has no published name",
                algorithm.node_name()
            );
        }
    }

    /// The digest of `abc` under every algorithm, recorded from Node v24.
    /// The vectors are the point: a widened algorithm set is only honest if
    /// the bytes are the bytes.
    #[test]
    fn the_sha2_family_matches_nodes_recorded_digests() {
        for (algorithm, expected) in [
            (
                // `md5(abc)`, RFC 1321 appendix A.5.
                Algorithm::Md5,
                "900150983cd24fb0d6963f7d28e17f72",
            ),
            (
                Algorithm::Sha224,
                "23097d223405d8228642a477bda255b32aadbce4bda0b3f7e36c9da7",
            ),
            (
                Algorithm::Sha384,
                "cb00753f45a35e8bb5a03d699ac65007272c32ab0eded1631a8b605a43ff5bed\
                 8086072ba1e7cc2358baeca134c825a7",
            ),
            (
                Algorithm::Sha512,
                "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a\
                 2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f",
            ),
        ] {
            assert_eq!(hex(&digest(algorithm, b"abc")), expected);
        }
        // A widened HMAC, from the same recording: RFC 4231's SHA-512 case
        // with Node's own spelling of the key.
        let key = [0x0bu8; 20];
        assert_eq!(
            mac(Algorithm::Sha512, &key, b"Hi There"),
            "87aa7cdea5ef619d4ff0b4241a1d6cb02379f4e2ce4ec2787ad0b30545e17cde\
             daa833b7d6b8a702038b274eaea3f4e4be9d914eeb61f1702e696c203a126854"
        );
    }

    #[test]
    fn digest_lengths_are_the_algorithm_wide() {
        assert_eq!(digest(Algorithm::Sha256, b"abc").len(), 32);
        assert_eq!(hex(&digest(Algorithm::Sha256, b"abc")).len(), 64);
        assert_eq!(digest(Algorithm::Sha1, b"abc").len(), 20);
        assert_eq!(hex(&digest(Algorithm::Sha1, b"abc")).len(), 40);
        assert_eq!(digest(Algorithm::Sha224, b"abc").len(), 28);
        assert_eq!(digest(Algorithm::Sha384, b"abc").len(), 48);
        assert_eq!(digest(Algorithm::Sha512, b"abc").len(), 64);
    }
}
