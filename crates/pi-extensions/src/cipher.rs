//! AES block-cipher modes for `node:crypto`'s `createCipheriv` /
//! `createDecipheriv` (the `Cipheriv` / `Decipheriv` classes).
//!
//! # The three modes the corpus uses
//!
//! `aes-128/192/256-cbc`, `aes-128/192/256-ctr` and `aes-128/192/256-gcm`.
//! CBC and CTR are the RustCrypto `cbc` / `ctr` crates over `aes`; GCM is
//! `aes-gcm`, whose `setAuthTag` / `getAuthTag` map to the detached-tag API.
//! A hand-written AES is the same trap as a hand-written RSA: it produces
//! bytes of the right length and only a real verifier can tell it is wrong.
//!
//! # The streaming model: recompute, then slice
//!
//! Node's `update()` returns output before `final()` — CBC returns whole
//! blocks as they fill (holding the last back while padding is on), CTR and
//! GCM return everything. Rather than carry a live cipher across the JSON
//! boundary, `run` is a pure function of *the whole input so far* plus a
//! `final` flag, because every mode here is deterministic in
//! `(key, iv, prefix)`: the first N bytes of the final output are the N bytes
//! a partial call returns. So `update` computes the full output and the shim
//! emits only the slice past what it already returned. The holdback rule
//! (`auto_padding` holds back one block) is what makes the partial prefix a
//! *prefix* of the final answer rather than a shorter whole.
//!
//! GCM is the one mode where the byte stream and the tag are separate: the
//! stream is CTR keystream XOR (counter starts at `IV || 00000002`, which is
//! what GCM's `inc32(J0)` is), so it needs no tag to emit; the tag is
//! computed at `final` for encryption and *verified* at `final` for
//! decryption, which is why a bad tag surfaces at `final` and not before —
//! exactly where Node raises it.

use aes::cipher::generic_array::GenericArray;
use aes::{Aes128, Aes192, Aes256};

/// AES-192-GCM. `aes-gcm` only names the 128- and 256-bit aliases, so the
/// 192-bit AEAD is the same `AesGcm` at the `U12` nonce Node uses by default.
type Aes192Gcm = aes_gcm::AesGcm<Aes192, aes_gcm::aead::consts::U12>;

/// The whole CBC answer for one concrete cipher, padded or unpadded.
///
/// A macro rather than a generic function because the RustCrypto mode crates
/// bound their wrappers on the backend traits (`BlockEncryptMut` +
/// `BlockCipher`), which no single `where` clause over the raw `aes::Aes128`
/// spells. Monomorphising on the concrete type sidesteps the trait
/// archaeology and keeps the three bit sizes one arm each.
macro_rules! cbc_blocks {
    ($cipher:ty, $encrypt:expr, $key:expr, $iv:expr, $data:expr, $auto:expr) => {{
        use cbc::cipher::{block_padding::Pkcs7, BlockDecryptMut, BlockEncryptMut, KeyIvInit};
        if $encrypt {
            if $auto {
                // `encrypt_padded_mut` always adds PKCS#7, so the output is a
                // whole block longer than a block-aligned input — Node does
                // the same (encrypting 16 bytes under `aes-128-cbc` yields 32).
                let mut buffer = vec![0u8; $data.len() + 16];
                buffer[..$data.len()].copy_from_slice($data);
                let cipher = <cbc::Encryptor<$cipher>>::new_from_slices($key, $iv)
                    .map_err(|_| CipherError::BadKeyLength)?;
                let out = cipher
                    .encrypt_padded_mut::<Pkcs7>(&mut buffer, $data.len())
                    .map_err(|_| CipherError::BadPadding)?;
                Ok::<Vec<u8>, CipherError>(out.to_vec())
            } else {
                let mut buffer = $data.to_vec();
                let mut cipher = <cbc::Encryptor<$cipher>>::new_from_slices($key, $iv)
                    .map_err(|_| CipherError::BadKeyLength)?;
                for chunk in buffer.chunks_exact_mut(16) {
                    cipher.encrypt_block_mut(GenericArray::from_mut_slice(chunk));
                }
                Ok(buffer)
            }
        } else if $auto {
            let mut buffer = $data.to_vec();
            let cipher = <cbc::Decryptor<$cipher>>::new_from_slices($key, $iv)
                .map_err(|_| CipherError::BadKeyLength)?;
            let out = cipher
                .decrypt_padded_mut::<Pkcs7>(&mut buffer)
                .map_err(|_| CipherError::BadPadding)?;
            Ok(out.to_vec())
        } else {
            let mut buffer = $data.to_vec();
            let mut cipher = <cbc::Decryptor<$cipher>>::new_from_slices($key, $iv)
                .map_err(|_| CipherError::BadKeyLength)?;
            for chunk in buffer.chunks_exact_mut(16) {
                cipher.decrypt_block_mut(GenericArray::from_mut_slice(chunk));
            }
            Ok(buffer)
        }
    }};
}

/// One CTR pass (keystream XOR) over the whole input.
macro_rules! ctr_run {
    ($cipher:ty, $key:expr, $iv:expr, $data:expr) => {{
        use ctr::cipher::{KeyIvInit, StreamCipher};
        let mut buffer = $data.to_vec();
        let mut cipher = <ctr::Ctr128BE<$cipher>>::new_from_slices($key, $iv)
            .map_err(|_| CipherError::BadIvLength)?;
        cipher.apply_keystream(&mut buffer);
        Ok::<Vec<u8>, CipherError>(buffer)
    }};
}

/// GCM's byte stream, via CTR from the counter block `IV || 2`.
macro_rules! gcm_stream {
    ($cipher:ty, $key:expr, $counter:expr, $data:expr) => {{
        use ctr::cipher::{KeyIvInit, StreamCipher};
        let mut buffer = $data.to_vec();
        let mut cipher = <ctr::Ctr128BE<$cipher>>::new_from_slices($key, $counter)
            .map_err(|_| CipherError::BadIvLength)?;
        cipher.apply_keystream(&mut buffer);
        Ok::<Vec<u8>, CipherError>(buffer)
    }};
}

/// GCM's authentication tag, computed over the plaintext.
macro_rules! gcm_tag {
    ($aead:ty, $key:expr, $iv:expr, $aad:expr, $data:expr) => {{
        use aes_gcm::aead::AeadInPlace;
        use aes_gcm::KeyInit;
        let cipher = <$aead>::new_from_slice($key).map_err(|_| CipherError::BadKeyLength)?;
        let nonce = GenericArray::from_slice($iv);
        let mut buffer = $data.to_vec();
        let tag = cipher
            .encrypt_in_place_detached(nonce, $aad, &mut buffer)
            .map_err(|_| CipherError::AuthenticationFailed)?;
        Ok::<Vec<u8>, CipherError>(tag.to_vec())
    }};
}

/// GCM's tag check. A tag that does not verify is a refusal, not a `false`.
macro_rules! gcm_open {
    ($aead:ty, $key:expr, $iv:expr, $aad:expr, $data:expr, $tag:expr) => {{
        use aes_gcm::aead::AeadInPlace;
        use aes_gcm::KeyInit;
        let cipher = <$aead>::new_from_slice($key).map_err(|_| CipherError::BadKeyLength)?;
        let nonce = GenericArray::from_slice($iv);
        let tag = GenericArray::from_slice($tag);
        let mut buffer = $data.to_vec();
        cipher
            .decrypt_in_place_detached(nonce, $aad, &mut buffer, tag)
            .map_err(|_| CipherError::AuthenticationFailed)?;
        Ok::<(), CipherError>(())
    }};
}

/// The cipher names this host implements, in Node's `getCiphers()`
/// spelling. A subset of Node's list on purpose: `getCiphers()` answers
/// "which of these can I use", and returning a name the host cannot run
/// would be a false answer, while omitting names it *can* run would only be
/// an incomplete one.
pub const CIPHER_NAMES: &[&str] = &[
    "aes-128-cbc",
    "aes-192-cbc",
    "aes-256-cbc",
    "aes-128-ctr",
    "aes-192-ctr",
    "aes-256-ctr",
    "aes-128-gcm",
    "aes-192-gcm",
    "aes-256-gcm",
];

/// The AES key size, in bits, and the chaining mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Spec {
    /// 128, 192 or 256.
    pub bits: u16,
    /// The mode.
    pub mode: Mode,
}

/// One of the three AES modes the host bridges.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Cipher block chaining.
    Cbc,
    /// Counter mode (a stream cipher).
    Ctr,
    /// Galois/counter mode (an AEAD).
    Gcm,
}

impl Spec {
    /// Parse Node's cipher name (`aes-256-gcm`). `None` for anything the host
    /// does not implement (`aes-256-ccm`, `chacha20-poly1305`, the `des-*`
    /// family), so the shim raises rather than mis-ciphering.
    pub fn parse(algorithm: &str) -> Option<Self> {
        let lower = algorithm.trim().to_ascii_lowercase();
        let rest = lower.strip_prefix("aes-")?;
        let (bits, mode) = rest.split_once('-')?;
        let bits = bits.parse::<u16>().ok()?;
        if !matches!(bits, 128 | 192 | 256) {
            return None;
        }
        let mode = match mode {
            "cbc" => Mode::Cbc,
            "ctr" => Mode::Ctr,
            "gcm" => Mode::Gcm,
            _ => return None,
        };
        Some(Self { bits, mode })
    }

    /// The key length in bytes.
    pub fn key_len(self) -> usize {
        usize::from(self.bits) / 8
    }

    /// The IV length Node expects for this mode: 16 for CBC and CTR, 12 for
    /// GCM (Node's default and the only length whose counter is
    /// `IV || 00000002` without an extra GHASH).
    pub fn iv_len(self) -> usize {
        match self.mode {
            Mode::Cbc | Mode::Ctr => 16,
            Mode::Gcm => 12,
        }
    }
}

/// Why a cipher call could not be answered. Each maps to a Node error code in
/// the shim.
#[derive(Debug)]
pub enum CipherError {
    /// The key is not `key_len` bytes (`ERR_CRYPTO_INVALID_KEYLEN`).
    BadKeyLength,
    /// The IV is not `iv_len` bytes (`ERR_CRYPTO_INVALID_IV`).
    BadIvLength,
    /// The GCM tag is not 16 bytes (`ERR_CRYPTO_INVALID_AUTH_TAG`).
    BadTagLength,
    /// The input length is wrong for the mode with padding off — Node's
    /// `ERR_OSSL_WRONG_FINAL_BLOCK_LENGTH`.
    BadBlockLength,
    /// The final block is not valid PKCS#7 — Node's `ERR_OSSL_BAD_DECRYPT`
    /// (`error:1C800064:Provider routines::bad decrypt`).
    BadPadding,
    /// The GCM tag did not verify — Node's `Unsupported state or unable to
    /// authenticate data`, which carries no `code`.
    AuthenticationFailed,
}

/// The result of one `run`: the emittable bytes and, for GCM encryption, the
/// tag that `getAuthTag()` returns.
pub struct Output {
    /// Ciphertext (encrypting) or plaintext (decrypting), the prefix of the
    /// final answer that is available now.
    pub bytes: Vec<u8>,
    /// The GCM tag, present only on a `final` encryption pass.
    pub tag: Option<Vec<u8>>,
}

/// Encrypt or decrypt `data` up to `final`.
///
/// `data` is the whole message seen so far; the returned [`Output::bytes`] is
/// the emittable prefix. `tag` is required for a GCM `final` decryption and
/// ignored elsewhere. `aad` is GCM only.
#[allow(clippy::too_many_arguments)]
pub fn run(
    spec: Spec,
    encrypt: bool,
    key: &[u8],
    iv: &[u8],
    data: &[u8],
    aad: &[u8],
    tag: Option<&[u8]>,
    final_pass: bool,
    auto_padding: bool,
) -> Result<Output, CipherError> {
    if key.len() != spec.key_len() {
        return Err(CipherError::BadKeyLength);
    }
    if iv.len() != spec.iv_len() {
        return Err(CipherError::BadIvLength);
    }
    match spec.mode {
        Mode::Cbc => cbc(spec.bits, encrypt, key, iv, data, final_pass, auto_padding),
        Mode::Ctr => Ok(Output {
            bytes: ctr(spec.bits, key, iv, data)?,
            tag: None,
        }),
        Mode::Gcm => gcm(spec.bits, encrypt, key, iv, data, aad, tag, final_pass),
    }
}

/// CBC: whole blocks, with the last one held back while padding is on.
fn cbc(
    bits: u16,
    encrypt: bool,
    key: &[u8],
    iv: &[u8],
    data: &[u8],
    final_pass: bool,
    auto_padding: bool,
) -> Result<Output, CipherError> {
    let remainder = data.len() % 16;
    // With padding off, a trailing partial block is a refusal — but only at
    // `final`: `update` holds the remainder back rather than failing, which
    // is why this is not checked on every call.
    if final_pass && !auto_padding && remainder != 0 {
        return Err(CipherError::BadBlockLength);
    }
    let total_blocks = data.len() / 16;
    // Padding is added or removed only on the final pass; every earlier call
    // is whole blocks, and the block loop is the backend for that (it ignores
    // a trailing partial block, which the slice below also discards).
    let padded = auto_padding && final_pass;
    let full = match bits {
        128 => cbc_blocks!(Aes128, encrypt, key, iv, data, padded)?,
        192 => cbc_blocks!(Aes192, encrypt, key, iv, data, padded)?,
        256 => cbc_blocks!(Aes256, encrypt, key, iv, data, padded)?,
        _ => unreachable!("Spec::parse only admits 128/192/256"),
    };
    let bytes = if padded {
        full
    } else {
        // `update` holds one block back while padding is on, because that is
        // the block the padding will be added to (or found in) at `final`.
        let emit_blocks = if !final_pass && auto_padding {
            total_blocks.saturating_sub(1)
        } else {
            total_blocks
        };
        full[..emit_blocks * 16].to_vec()
    };
    Ok(Output { bytes, tag: None })
}

/// CTR: a stream cipher, so every byte is available immediately. Encryption
/// and decryption are the same keystream XOR.
fn ctr(bits: u16, key: &[u8], iv: &[u8], data: &[u8]) -> Result<Vec<u8>, CipherError> {
    match bits {
        128 => ctr_run!(Aes128, key, iv, data),
        192 => ctr_run!(Aes192, key, iv, data),
        256 => ctr_run!(Aes256, key, iv, data),
        _ => unreachable!("Spec::parse only admits 128/192/256"),
    }
}

/// GCM: the byte stream is CTR keystream XOR (available immediately); the tag
/// is produced at `final` for encryption and verified at `final` for
/// decryption.
#[allow(clippy::too_many_arguments)]
fn gcm(
    bits: u16,
    encrypt: bool,
    key: &[u8],
    iv: &[u8],
    data: &[u8],
    aad: &[u8],
    tag: Option<&[u8]>,
    final_pass: bool,
) -> Result<Output, CipherError> {
    // The byte stream: GCM's counter block for a 96-bit IV is `IV || 2`
    // (`inc32(IV || 1)`), which is a plain big-endian CTR.
    let mut counter = [0u8; 16];
    counter[..12].copy_from_slice(iv);
    counter[15] = 2;
    let stream = match bits {
        128 => gcm_stream!(Aes128, key, &counter, data)?,
        192 => gcm_stream!(Aes192, key, &counter, data)?,
        256 => gcm_stream!(Aes256, key, &counter, data)?,
        _ => unreachable!("Spec::parse only admits 128/192/256"),
    };
    if !final_pass {
        return Ok(Output {
            bytes: stream,
            tag: None,
        });
    }
    if encrypt {
        let computed = match bits {
            128 => gcm_tag!(aes_gcm::Aes128Gcm, key, iv, aad, data)?,
            192 => gcm_tag!(Aes192Gcm, key, iv, aad, data)?,
            256 => gcm_tag!(aes_gcm::Aes256Gcm, key, iv, aad, data)?,
            _ => unreachable!("Spec::parse only admits 128/192/256"),
        };
        Ok(Output {
            bytes: stream,
            tag: Some(computed),
        })
    } else {
        let tag = tag.ok_or(CipherError::BadTagLength)?;
        if tag.len() != 16 {
            return Err(CipherError::BadTagLength);
        }
        match bits {
            128 => gcm_open!(aes_gcm::Aes128Gcm, key, iv, aad, data, tag)?,
            192 => gcm_open!(Aes192Gcm, key, iv, aad, data, tag)?,
            256 => gcm_open!(aes_gcm::Aes256Gcm, key, iv, aad, data, tag)?,
            _ => unreachable!("Spec::parse only admits 128/192/256"),
        }
        Ok(Output {
            bytes: stream,
            tag: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The captured answers, produced by Node v24 and the OpenSSL it links —
    /// so a byte that differs here is a byte that differs from the corpus,
    /// not from another Rust implementation.
    const VECTORS: &str = include_str!("../tests/fixtures/cipher_vectors_node.json");

    fn vectors() -> serde_json::Value {
        serde_json::from_str(VECTORS).expect("the recorded vectors must parse")
    }

    /// Decode a hex string from the fixture.
    fn hex(text: &str) -> Vec<u8> {
        assert!(text.len() % 2 == 0, "hex must be even");
        (0..text.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&text[i..i + 2], 16).expect("hex"))
            .collect()
    }

    fn hex_to_hex(bytes: &[u8]) -> String {
        bytes.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    #[test]
    fn every_recorded_vector_matches_one_shot() {
        let all = vectors();
        let cases = all.as_object().expect("a map of cases");
        assert!(!cases.is_empty(), "the recording must not be empty");
        for (name, case) in cases {
            let spec = Spec::parse(name).unwrap_or_else(|| panic!("parse {name}"));
            let key = hex(case["key"].as_str().expect("key"));
            let iv = hex(case["iv"].as_str().expect("iv"));
            let plaintext = hex(case["plaintext"].as_str().expect("plaintext"));
            let ciphertext = hex(case["ciphertext"].as_str().expect("ciphertext"));

            let encrypted = run(spec, true, &key, &iv, &plaintext, &[], None, true, true)
                .unwrap_or_else(|_| panic!("encrypt {name}"));
            assert_eq!(encrypted.bytes, ciphertext, "ciphertext differs for {name}");
            if let Some(tag) = case["tag"].as_str() {
                assert_eq!(
                    encrypted.tag.as_deref().map(hex_to_hex).as_deref(),
                    Some(tag),
                    "tag differs for {name}"
                );
            }

            let tag_bytes = case["tag"].as_str().map(hex);
            let decrypted = run(
                spec,
                false,
                &key,
                &iv,
                &ciphertext,
                &[],
                tag_bytes.as_deref(),
                true,
                true,
            )
            .unwrap_or_else(|_| panic!("decrypt {name}"));
            assert_eq!(decrypted.bytes, plaintext, "plaintext differs for {name}");
        }
    }

    #[test]
    fn a_gcm_tag_that_does_not_verify_is_refused_at_final() {
        let all = vectors();
        let case = &all["aes-256-gcm"];
        let spec = Spec::parse("aes-256-gcm").expect("parse");
        let key = hex(case["key"].as_str().expect("key"));
        let iv = hex(case["iv"].as_str().expect("iv"));
        let ciphertext = hex(case["ciphertext"].as_str().expect("ciphertext"));
        let mut tag = hex(case["tag"].as_str().expect("tag"));
        tag[0] ^= 1;
        assert!(matches!(
            run(
                spec,
                false,
                &key,
                &iv,
                &ciphertext,
                &[],
                Some(&tag),
                true,
                true
            ),
            Err(CipherError::AuthenticationFailed)
        ));
    }

    #[test]
    fn a_partial_prefix_is_a_prefix_of_the_final_answer() {
        // The streaming contract: what `update` returns must be exactly the
        // first bytes of what `final` returns, or the shim's slicing would
        // emit the wrong ciphertext.
        for name in ["aes-128-cbc", "aes-256-ctr", "aes-256-gcm"] {
            let spec = Spec::parse(name).expect("parse");
            let key = vec![0x11u8; spec.key_len()];
            let iv = vec![0x22u8; spec.iv_len()];
            // Two full blocks plus a tail, so CBC has a block to hold back.
            let data: Vec<u8> = (0..40u8).collect();
            let partial =
                run(spec, true, &key, &iv, &data, &[], None, false, true).expect("partial");
            let full = run(spec, true, &key, &iv, &data, &[], None, true, true).expect("final");
            assert!(
                full.bytes.starts_with(&partial.bytes),
                "{name}: partial output must be a prefix of the final output"
            );
            assert!(
                partial.bytes.len() < full.bytes.len() || spec.mode != Mode::Cbc,
                "{name}: CBC holds the last block back until final"
            );
        }
    }

    #[test]
    fn cipher_names_parse() {
        assert_eq!(
            Spec::parse("AES-256-GCM"),
            Some(Spec {
                bits: 256,
                mode: Mode::Gcm
            })
        );
        assert_eq!(
            Spec::parse("aes-128-cbc"),
            Some(Spec {
                bits: 128,
                mode: Mode::Cbc
            })
        );
        assert_eq!(
            Spec::parse("aes-192-ctr"),
            Some(Spec {
                bits: 192,
                mode: Mode::Ctr
            })
        );
        assert_eq!(Spec::parse("aes-256-ccm"), None);
        assert_eq!(Spec::parse("chacha20-poly1305"), None);
        assert_eq!(Spec::parse("aes-64-cbc"), None);
    }

    #[test]
    fn every_advertised_cipher_name_round_trips() {
        // `getCiphers()` must not name a cipher the host cannot actually run:
        // each advertised name has to parse back to a `Spec`, and every
        // mode/bit combination the host implements has to be advertised.
        for name in CIPHER_NAMES {
            assert!(
                Spec::parse(name).is_some(),
                "{name} is advertised but unparsable"
            );
        }
        for mode in [Mode::Cbc, Mode::Ctr, Mode::Gcm] {
            let suffix = match mode {
                Mode::Cbc => "cbc",
                Mode::Ctr => "ctr",
                Mode::Gcm => "gcm",
            };
            for bits in [128u16, 192, 256] {
                let name = format!("aes-{bits}-{suffix}");
                assert!(
                    CIPHER_NAMES.contains(&name.as_str()),
                    "{name} is implemented but not advertised"
                );
            }
        }
    }
}
