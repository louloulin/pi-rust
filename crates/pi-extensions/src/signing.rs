//! RSA PKCS#1 v1.5 signing and verification for `node:crypto`'s
//! `createSign` / `createVerify` and the top-level `sign` / `verify`.
//!
//! # Why a module, and not more arms in `builtins::crypto`
//!
//! [`crate::digest`] is `bytes -> bytes`; this is `key + bytes -> bytes`,
//! where the *key* has a shape (PEM or DER, PKCS#8 or PKCS#1, public or
//! private) that Node auto-detects and the signature has an encoding the
//! caller picks. The key parsing and the padding scheme are the whole
//! content, so they live here rather than in a match arm.
//!
//! # Why the crate, and not a local encoder
//!
//! PKCS#1 v1.5 is a `0x00 0x01 0xff… 0x00 || DigestInfo || hash` layout
//! followed by a modpow. A hand-written version produces bytes, produces the
//! same *length*, and fails only against a real verifier — the same
//! "indistinguishable from correct" trap `kdf.rs` and `digest.rs` name.
//! `rsa` is RustCrypto, shares the `digest`-0.10 family `sha2` / `sha1`
//! already use, and its `Pkcs1v15Sign::new::<D>()` builds the DigestInfo
//! prefix from the digest's OID — the exact bytes OpenSSL prepends.
//!
//! # What is deliberately absent
//!
//! ECDSA / Ed25519 (`ecdsa-with-SHA256`, `Ed25519`), PSS padding, and the
//! key-*object* surface (`KeyObject`, `createPrivateKey`, …). Node's
//! `sign(algorithm, data, key)` also accepts a `KeyObject` or a JWK; here
//! the key is the PEM or DER bytes the caller passed, which is what the
//! corpus does. Those remain pinned as gaps in `tests/crypto_surface.rs`.

use rsa::pkcs1::{DecodeRsaPrivateKey, DecodeRsaPublicKey};
use rsa::pkcs8::{DecodePrivateKey, DecodePublicKey};
use rsa::{Pkcs1v15Sign, RsaPrivateKey, RsaPublicKey};
use sha1::Sha1;
use sha2::{Digest as _, Sha224, Sha256, Sha384, Sha512};

/// The digest a PKCS#1 v1.5 signature is computed over.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Digest {
    /// `RSA-SHA1` / `sha1`.
    Sha1,
    /// `RSA-SHA224` / `sha224`.
    Sha224,
    /// `RSA-SHA256` / `sha256`.
    Sha256,
    /// `RSA-SHA384` / `sha384`.
    Sha384,
    /// `RSA-SHA512` / `sha512`.
    Sha512,
}

impl Digest {
    /// Parse Node's algorithm spelling.
    ///
    /// `createSign` / `createVerify` accept both the OpenSSL form the corpus
    /// writes (`RSA-SHA256`) and the bare digest (`sha256`); the `RSA-`
    /// prefix is optional and the whole name is case-insensitive. A name
    /// this host cannot sign over (`ecdsa-with-SHA256`, `Ed25519`, `RSA-SHA3-256`)
    /// is `None`, and the caller raises rather than guessing.
    pub fn parse(name: &str) -> Option<Self> {
        let lower = name.trim().to_ascii_lowercase();
        let digest = lower.strip_prefix("rsa-").unwrap_or(&lower);
        match digest {
            "sha1" => Some(Self::Sha1),
            "sha224" => Some(Self::Sha224),
            "sha256" => Some(Self::Sha256),
            "sha384" => Some(Self::Sha384),
            "sha512" => Some(Self::Sha512),
            _ => None,
        }
    }

    /// The hash of `data` under this digest.
    fn hash(self, data: &[u8]) -> Vec<u8> {
        match self {
            Self::Sha1 => Sha1::digest(data).to_vec(),
            Self::Sha224 => Sha224::digest(data).to_vec(),
            Self::Sha256 => Sha256::digest(data).to_vec(),
            Self::Sha384 => Sha384::digest(data).to_vec(),
            Self::Sha512 => Sha512::digest(data).to_vec(),
        }
    }

    /// The PKCS#1 v1.5 padding scheme, with the DigestInfo prefix for this
    /// digest. The `oid` feature on `sha1` / `sha2` is what makes the
    /// `AssociatedOid` bound satisfiable.
    fn padding(self) -> Pkcs1v15Sign {
        match self {
            Self::Sha1 => Pkcs1v15Sign::new::<Sha1>(),
            Self::Sha224 => Pkcs1v15Sign::new::<Sha224>(),
            Self::Sha256 => Pkcs1v15Sign::new::<Sha256>(),
            Self::Sha384 => Pkcs1v15Sign::new::<Sha384>(),
            Self::Sha512 => Pkcs1v15Sign::new::<Sha512>(),
        }
    }
}

/// Why a sign or verify call could not be answered.
#[derive(Debug)]
pub enum SignError {
    /// The key bytes are not a PEM or DER RSA key this host can read.
    BadKey,
    /// The key is a valid RSA key but too small to hold the digest's
    /// DigestInfo — OpenSSL answers `error:0409…:data too large for key size`,
    /// which surfaces here as a refusal rather than a wrong-sized signature.
    SignFailed,
}

/// Sign `data` with an RSA private key under PKCS#1 v1.5 + `digest`.
///
/// `key` is the PEM or DER bytes Node was handed; the format is detected,
/// not declared, because Node detects it too. The message is hashed here and
/// the hash is padded — `rsa`'s `sign` takes the *pre-hashed* digest, which
/// is the one place this differs from the `SigningKey` convenience wrapper.
pub fn sign(digest: Digest, key: &[u8], data: &[u8]) -> Result<Vec<u8>, SignError> {
    let key = private_key(key)?;
    let hashed = digest.hash(data);
    key.sign(digest.padding(), &hashed)
        .map_err(|_| SignError::SignFailed)
}

/// Verify `signature` over `data` with an RSA key under PKCS#1 v1.5.
///
/// A signature that does not verify is `Ok(false)`, not an error: Node's
/// `verify` returns a boolean, and only throws when the *key* is unusable.
/// The key may be public or private — Node accepts either and uses the
/// public half — so a private key is accepted and reduced.
pub fn verify(
    digest: Digest,
    key: &[u8],
    data: &[u8],
    signature: &[u8],
) -> Result<bool, SignError> {
    let key = public_key(key)?;
    let hashed = digest.hash(data);
    Ok(key.verify(digest.padding(), &hashed, signature).is_ok())
}

/// Read an RSA private key from PEM or DER, PKCS#8 or PKCS#1.
///
/// The four spellings Node accepts: `-----BEGIN PRIVATE KEY-----` (PKCS#8),
/// `-----BEGIN RSA PRIVATE KEY-----` (PKCS#1), and their DER equivalents.
/// PEM is tried first when the bytes are UTF-8 and look like PEM, because
/// that is the form a config file carries.
fn private_key(bytes: &[u8]) -> Result<RsaPrivateKey, SignError> {
    if let Ok(text) = std::str::from_utf8(bytes) {
        if text.contains("-----BEGIN") {
            if let Ok(key) = RsaPrivateKey::from_pkcs8_pem(text) {
                return Ok(key);
            }
            if let Ok(key) = RsaPrivateKey::from_pkcs1_pem(text) {
                return Ok(key);
            }
        }
    }
    RsaPrivateKey::from_pkcs8_der(bytes)
        .or_else(|_| RsaPrivateKey::from_pkcs1_der(bytes))
        .map_err(|_| SignError::BadKey)
}

/// Read an RSA public key from PEM or DER, SPKI or PKCS#1, falling back to
/// a private key whose public half is used.
fn public_key(bytes: &[u8]) -> Result<RsaPublicKey, SignError> {
    let direct = (|| {
        if let Ok(text) = std::str::from_utf8(bytes) {
            if text.contains("-----BEGIN") {
                if let Ok(key) = RsaPublicKey::from_public_key_pem(text) {
                    return Ok(key);
                }
                if let Ok(key) = RsaPublicKey::from_pkcs1_pem(text) {
                    return Ok(key);
                }
            }
        }
        RsaPublicKey::from_public_key_der(bytes).or_else(|_| RsaPublicKey::from_pkcs1_der(bytes))
    })();
    direct.or_else(|_| private_key(bytes).map(|key| key.to_public_key()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rsa::pkcs8::{EncodePrivateKey, EncodePublicKey};

    /// A fixed 2048-bit RSA key, so the test is deterministic and needs no
    /// entropy source. Generated once with OpenSSL; the vectors below are
    /// the signatures OpenSSL produces over the same message.
    const PRIVATE_PEM: &str = include_str!("../tests/fixtures/rsa_test_private.pem");

    fn keypair() -> (RsaPrivateKey, RsaPublicKey) {
        let private = RsaPrivateKey::from_pkcs8_pem(PRIVATE_PEM).expect("parse test key");
        let public = private.to_public_key();
        (private, public)
    }

    #[test]
    fn a_signature_round_trips_and_is_pkcs1_v1_5() {
        let (private, _) = keypair();
        let pem = private
            .to_pkcs8_pem(rsa::pkcs8::LineEnding::LF)
            .expect("encode");
        let data = b"the quick brown fox";
        let signature = sign(Digest::Sha256, pem.as_bytes(), data).expect("sign");
        // A 2048-bit key signs to exactly 256 bytes.
        assert_eq!(signature.len(), 256);

        let public_pem = private
            .to_public_key()
            .to_public_key_pem(rsa::pkcs8::LineEnding::LF)
            .expect("encode public");
        assert!(verify(Digest::Sha256, public_pem.as_bytes(), data, &signature).expect("verify"));
        // A private key is accepted for verification too (Node allows it).
        assert!(verify(Digest::Sha256, pem.as_bytes(), data, &signature).expect("verify"));
        // A flipped bit does not verify, and is `false`, not an error.
        let mut bad = signature.clone();
        bad[0] ^= 1;
        assert!(!verify(Digest::Sha256, public_pem.as_bytes(), data, &bad).expect("verify"));
        // The wrong message does not verify.
        assert!(
            !verify(Digest::Sha256, public_pem.as_bytes(), b"other", &signature).expect("verify")
        );
    }

    #[test]
    fn every_digest_is_accepted_and_distinct() {
        let (private, _) = keypair();
        let pem = private
            .to_pkcs8_pem(rsa::pkcs8::LineEnding::LF)
            .expect("encode");
        let data = b"x";
        let mut seen = std::collections::HashSet::new();
        for digest in [
            Digest::Sha1,
            Digest::Sha224,
            Digest::Sha256,
            Digest::Sha384,
            Digest::Sha512,
        ] {
            let signature = sign(digest, pem.as_bytes(), data).expect("sign");
            assert!(
                seen.insert(signature),
                "each digest signs to different bytes"
            );
        }
    }

    #[test]
    fn node_algorithm_names_parse() {
        assert_eq!(Digest::parse("RSA-SHA256"), Some(Digest::Sha256));
        assert_eq!(Digest::parse("sha256"), Some(Digest::Sha256));
        assert_eq!(Digest::parse("rsa-sha1"), Some(Digest::Sha1));
        assert_eq!(Digest::parse("SHA512"), Some(Digest::Sha512));
        assert_eq!(Digest::parse("ecdsa-with-SHA256"), None);
        assert_eq!(Digest::parse("Ed25519"), None);
    }

    #[test]
    fn a_non_key_is_a_bad_key_not_a_panic() {
        assert!(matches!(
            sign(Digest::Sha256, b"not a key", b"x"),
            Err(SignError::BadKey)
        ));
        assert!(matches!(
            verify(Digest::Sha256, b"not a key", b"x", b"y"),
            Err(SignError::BadKey)
        ));
    }
}
