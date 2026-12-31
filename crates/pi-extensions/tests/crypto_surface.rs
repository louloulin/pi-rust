//! The `node:crypto` surface gate: the bridged set is pinned *and* the
//! unbridged set is pinned, so the gap cannot drift silently.
//!
//! `tests/module_fingerprint.rs` already pins what the host *publishes* — a
//! new export, a dropped one, fails there. What it cannot see is the other
//! half: which of Node's exports the host deliberately does **not** bridge.
//! That half lived only in `docs/NODE_BUILTINS.md` as a row of prose, which
//! is exactly the failure this test exists to close — a documented decision
//! with no executable form drifts the moment someone edits one side.
//!
//! So this test makes the decision executable. It records Node v24.16.0's
//! own `Object.keys(require('node:crypto'))` (70 names, no `_`-prefixed
//! noise — Node leaks none on `crypto`), subtracts the host's live export
//! table, and asserts the difference is *exactly* [`UNBRIDGED`]. Adding an
//! export, or bridging one of these, fails here until the list is updated on
//! purpose — which puts the compatibility decision in the diff where a
//! reviewer sees it.
//!
//! # Why these 34 and not the whole thing
//!
//! What remains is the rest of the asymmetric surface: key objects
//! (`KeyObject`, `createPrivateKey` / `createPublicKey` / `createSecretKey`),
//! X.509 (`Certificate`, `X509Certificate`), the Diffie-Hellman / ECDH
//! families, key and prime generation, the public/private key encryption
//! pair, ML-KEM, and `argon2`. RSA PKCS#1 v1.5 signatures and the AES block
//! ciphers have *left* this list — they are bridged now, on the `rsa` and
//! `aes` / `cbc` / `ctr` / `aes-gcm` crates — so the gap is smaller than it
//! was and this test records the progress.
//!
//! The offline registry **does** carry the primitives to build the rest
//! (`p256` / `p384` / `ecdsa` / `ed25519`, `argon2`, `pkcs8` / `spki` /
//! `der`), so this is a scope decision, not a dependency one: a key-object
//! model is a large slice where a subtly wrong answer — an ECDSA signature
//! that does not verify against OpenSSL, PEM parsed with the wrong padding —
//! is worse than a clear failure. The host therefore fails these names loudly
//! and this test keeps the failure list honest. When a slice is built, delete
//! the names it bridges from [`UNBRIDGED`] and the test records the progress.

use std::collections::BTreeSet;

/// Node v24.16.0's `node:crypto` export names, recorded verbatim.
const NODE_EXPORTS: &str = include_str!("fixtures/crypto_exports_node.json");

/// The `node:crypto` names this host deliberately does not bridge.
///
/// Sorted, and asserted equal to `Node − host`, so this is the whole gap and
/// nothing else. Grouped by the family each name belongs to only for a
/// reader; the order the assertion uses is the sorted one.
const UNBRIDGED: &[&str] = &[
    // X.509 / certificates.
    "Certificate",
    "constants",
    // The remaining cipher surface. `createCipheriv` / `createDecipheriv` /
    // `Cipheriv` / `Decipheriv` / `getCiphers` are bridged for the AES modes
    // the host implements; these three are the parts that are not.
    "getCipherInfo",
    "setEngine",
    // Key objects. The `sign` / `verify` pair, `Sign` / `Verify` and
    // `createSign` / `createVerify` are bridged for RSA PKCS#1 v1.5; these
    // are the key-object half they still need.
    "KeyObject",
    "createPrivateKey",
    "createPublicKey",
    "createSecretKey",
    // Key and prime generation.
    "generateKey",
    "generateKeyPair",
    "generateKeyPairSync",
    "generateKeySync",
    "generatePrime",
    "generatePrimeSync",
    // Public / private key encryption.
    "privateDecrypt",
    "privateEncrypt",
    "publicDecrypt",
    "publicEncrypt",
    // Diffie-Hellman / ECDH.
    "DiffieHellman",
    "DiffieHellmanGroup",
    "ECDH",
    "createDiffieHellman",
    "createDiffieHellmanGroup",
    "createECDH",
    "diffieHellman",
    "getCurves",
    "getDiffieHellman",
    // Key encapsulation (ML-KEM).
    "decapsulate",
    "encapsulate",
    // Argon2 KDF.
    "argon2",
    "argon2Sync",
    // Class targets for hashes the host *does* return: `createHash()`
    // answers a Hash-shaped object, but the constructor the corpus reads it
    // back against (`x instanceof crypto.Hash`) is not published. Closing
    // these two is a small, separate slice.
    "Hash",
    "Hmac",
];

/// The host's live `node:crypto` export names, from the same registry the
/// boot installs.
fn host_exports() -> BTreeSet<String> {
    let fingerprint = pi_extensions::runtime::virtual_module_fingerprint();
    let line = fingerprint
        .lines()
        .find(|line| line.starts_with("node:crypto"))
        .expect("the fingerprint must list node:crypto");
    let names = line
        .split("exports: ")
        .nth(1)
        .expect("the node:crypto line must list exports");
    names
        .split(',')
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .collect()
}

#[test]
fn the_unbridged_crypto_surface_is_exactly_the_pinned_list() {
    let node: BTreeSet<String> =
        serde_json::from_str(NODE_EXPORTS).expect("the recorded Node export list must parse");
    let host = host_exports();

    let missing: Vec<String> = node.difference(&host).cloned().collect();
    let mut pinned: Vec<String> = UNBRIDGED.iter().map(|name| name.to_string()).collect();
    pinned.sort();
    pinned.dedup();

    assert_eq!(
        missing, pinned,
        "the node:crypto gap changed.\n\
         If a name was bridged on purpose, remove it from UNBRIDGED.\n\
         If an export was added or dropped, check module_fingerprint first.\n\
         --- missing ---\n{missing:#?}\n--- pinned ---\n{pinned:#?}"
    );

    // The host must not publish a name Node's crypto does not have: an
    // invented export is as much a compatibility failure as a missing one.
    let ours_only: Vec<String> = host.difference(&node).cloned().collect();
    assert!(
        ours_only.is_empty(),
        "node:crypto publishes names Node does not have: {ours_only:?}"
    );
}
