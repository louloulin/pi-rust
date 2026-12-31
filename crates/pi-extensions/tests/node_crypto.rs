//! `node:crypto` differential against real Node.
//!
//! The ninth `node:*` module to move out of `runtime/prelude.mjs` into Rust.
//! The three byte-producing ops were already Rust (`getrandom`, and the
//! RustCrypto `sha1` / `sha2` / `hmac` crates); what the prelude owned was
//! the module object and the argument contract in front of them, and the
//! contract is where it was wrong.
//!
//! `fixtures/crypto_probe.mjs` runs verbatim here and under `node`
//! v24.16.0, which recorded `fixtures/crypto_node.json`. Entropy is never
//! recorded, only its structure: the length
//! of a draw, that it is a `Buffer`, and that two draws differ.
//!
//! # What the probe found
//!
//! It was written first and the module written to it, so this list is also
//! the list of bugs no other test could see:
//!
//! * `randomBytes(size)` coerced with `Number(size) >>> 0`: `"5"` was five
//!   bytes, `-1` was `4294967295` bytes, and `NaN` was zero. Node's
//!   `assertSize` is a *type* check, then a `0..=2147483647` range check,
//!   and only then truncation.
//! * `randomInt` sampled 32 bits where Node's `RAND_MAX` is `2^48 - 1`, and
//!   its two error messages were the prelude's own rather than Node's
//!   `ERR_OUT_OF_RANGE` prose.
//! * `createHash("nope")` threw at `digest()`; Node throws at construction,
//!   and with an `Error` — not a `TypeError` — reading "Digest method not
//!   supported", while `createHmac("nope", key)` is a `TypeError` with
//!   `ERR_CRYPTO_INVALID_DIGEST`.
//! * `Hmac.digest()` after finalization returns an empty digest in Node
//!   where `Hash.digest()` throws `ERR_CRYPTO_HASH_FINALIZED`.
//! * `getRandomValues` threw plain `Error`s; Node throws
//!   `TypeMismatchError` (17) and `QuotaExceededError` (22).
//! * `createHash("sha512")` was unsupported even though `sha2` — already a
//!   dependency — computes it. The sha2 family is now published whole.
//!
//! # The accepted divergences
//!
//! [`accepted_divergence`] names ten rules, and every one is a deliberate
//! boundary rather than unfinished work:
//!
//! * `/shape/node_only/*` — the Node names this host does not publish
//!   (key objects, curve / prime generation, `X509Certificate`). Each needs
//!   a backend the offline registry does not have; the row is in
//!   `docs/NODE_BUILTINS.md`. The AES ciphers, RSA PKCS#1 v1.5 signing and
//!   the KDFs left this set as `cipher.rs` / `signing.rs` / `kdf.rs` landed.
//! * `/hash/copy_type` — Node's `Hash.prototype.copy` clones the streaming
//!   state. This host digests the buffered message once, so there is no
//!   state to clone and the method is absent rather than faked.
//! * `/shape/default_is_module` — the host-wide convention every
//!   Rust-owned module follows: `default` is the module object itself,
//!   where Node's CJS `module.exports` has no `default` at all.
//! * `*async_shape/message` — the engine's `TypeError` prose. The two
//!   engines raise this before any shim code runs, and the *shape* (a
//!   `TypeError` at the same call) is the same.
//! * `/newExports/set_fips_*` — the host links no FIPS provider, so
//!   `setFips(true)` is refused rather than answered Node's silent way. The
//!   refusal is the whole point: an extension that believes FIPS is on is
//!   wrong about something it cannot check.
//! * `/scrypt/maxmem_too_small/message` — the OpenSSL suffix on the same
//!   budget Node rejects, absent because there is no provider string.
//!
//! # The two that were bugs, not boundaries
//!
//! Both are recorded because the shape of the mistake is the reusable part:
//! `createHash("sha3224")` passed the shim's name gate (which stripped
//! hyphens from both sides) and was refused by the Rust op with `EINVAL`
//! instead of Node's `Digest method not supported` — the naming rule has to
//! come from the same table `parse` uses, not be re-decided in JS. And
//! `createHash`'s new `options.outputLength` had to be validated *before*
//! the digest name, because that is the order Node reports them in.
//!
//! `getRandomValues` no longer diverges on the error class: the engine
//! provides `DOMException` (quickjs-ng installs it alongside `atob`), so
//! `TypeMismatchError` / `QuotaExceededError` are the same class Node
//! throws, `instanceof` included. The `/grv/*/code` rows stay equal to
//! Node's numeric codes because `DOMException` computes them from the name.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use pi_extensions::{ExtensionEntry, HostOptions, JsExtensionHost, ToolContext};
use serde_json::{json, Value};

static SCRATCH_COUNTER: AtomicU32 = AtomicU32::new(0);

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build tokio runtime")
}

struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let unique = SCRATCH_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "pi_node_crypto/{}-{name}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create scratch dir");
        Self(dir)
    }

    fn as_str(&self) -> String {
        self.0.to_string_lossy().into_owned()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn host_in(cwd: &str) -> JsExtensionHost {
    JsExtensionHost::with_options(HostOptions {
        tool_context: ToolContext {
            mode: "print".to_string(),
            has_ui: false,
            cwd: cwd.to_string(),
            project_trusted: true,
        },
        // The probe computes real key derivations at module scope — a
        // 100k-iteration PBKDF2 and a `N = 16384` scrypt, 16 MiB of it —
        // and `cargo test` runs the RustCrypto reference implementations
        // unoptimized. Under the default 5s this fails as `Timeout` before
        // the first assertion, which is a property of the build profile
        // rather than of the module. Release builds finish this in well
        // under a second.
        timeout: Some(Duration::from_secs(600)),
        ..HostOptions::default()
    })
    .await
    .expect("host")
}

/// The probe, plus the tool the test drives it through. The differential is
/// async — `subtle.digest` and the two callback forms are promises — so the
/// tool awaits it, which is also how a real extension would call one.
fn probe_source(probe_body: &str) -> String {
    format!(
        r#"{probe_body}
export default function (pi) {{
    pi.registerTool({{
        name: "crypto_diff",
        label: "node:crypto differential",
        description: "runs the node:crypto differential probe",
        parameters: {{ type: "object", properties: {{}} }},
        execute: async (_toolCallId, _params, _signal, _onUpdate, _ctx) => ({{
            content: [{{ type: "text", text: "ok" }}],
            details: await __pi_crypto_differential(),
        }}),
    }});
}}
"#
    )
}

async fn probe(name: &str, source: &str) -> Value {
    let scratch = Scratch::new(name);
    let host = host_in(&scratch.as_str()).await;
    host.load(
        ExtensionEntry {
            source: PathBuf::from(format!("/tmp/pi_node_crypto/{name}.mjs")),
            id: name.to_string(),
            label: None,
            package_root: None,
        },
        source,
    )
    .await
    .expect("load probe extension");

    let outcome = host
        .execute_tool(name, &json!({}).to_string())
        .await
        .expect("execute probe");
    assert!(!outcome.is_error, "{outcome:?}");
    outcome.details.expect("details")
}

/// Every leaf where `got` differs from `want`, as `(path, want, got)`.
fn collect_differences(
    want: &Value,
    got: &Value,
    path: &str,
    out: &mut Vec<(String, Value, Value)>,
) {
    match (want, got) {
        (Value::Object(a), Value::Object(b)) => {
            for (key, value) in a {
                match b.get(key) {
                    Some(other) => collect_differences(value, other, &format!("{path}/{key}"), out),
                    None => out.push((format!("{path}/{key}"), value.clone(), Value::Null)),
                }
            }
            for key in b.keys() {
                if !a.contains_key(key) {
                    out.push((format!("{path}/{key}"), Value::Null, b[key].clone()));
                }
            }
        }
        (Value::Array(a), Value::Array(b)) => {
            if a.len() != b.len() {
                out.push((format!("{path}/length"), json!(a.len()), json!(b.len())));
                return;
            }
            for (i, (x, y)) in a.iter().zip(b).enumerate() {
                collect_differences(x, y, &format!("{path}/{i}"), out);
            }
        }
        (x, y) if x != y => out.push((path.to_string(), x.clone(), y.clone())),
        _ => {}
    }
}

/// The five paths this host does not match Node on, each with a cause. A
/// rule that stops describing reality fails the assertion below, so the
/// list cannot quietly grow.
///
/// `md5` is deliberately *not* here any more. It was, on the grounds that
/// no MD5 crate was in the offline registry; that was false — `md-5`
/// resolves from the cache and brought one package with it — and refusing a
/// name Node honours is a compatibility bug, not a boundary. The rule
/// survives here only as a note about how it was removed.
fn accepted_divergence(path: &str) -> Option<&'static str> {
    // 1. The Node surface that needs a backend this host does not have. The
    //    KDFs left this set when the RustCrypto crates behind `kdf.rs` went
    //    in, and the AES ciphers and RSA PKCS#1 v1.5 signing left it when
    //    `cipher.rs` / `signing.rs` went in; what remains is a key-object
    //    model, the curve / prime generators, and X.509. A name still listed
    //    here after catching up would be a rule hiding a regression behind
    //    itself.
    if path.starts_with("/shape/node_only/") {
        return Some(
            "no key-object / curve / prime-generation / X.509 backend in the offline registry",
        );
    }
    // 2. (retired) `subtle` used to be `digest`-only, and every
    //    `/shape/subtle_sample/*` case was an accepted divergence. The
    //    WebCrypto object model landed (`Crypto` / `SubtleCrypto` /
    //    `CryptoKey` with HMAC, AES-GCM/CBC/CTR and the two KDFs), so all
    //    eight members are functions now and the rule was removed rather
    //    than narrowed. The guard below is what made that mandatory.
    // 5. `Hash.prototype.copy`, absent rather than faked.
    if path == "/hash/copy_type" {
        return Some("`copy` needs streamed hash state, which a one-shot digest does not keep");
    }
    // 6. `default` on the module object: the host-wide convention.
    if path == "/shape/default_is_module" || path == "/shape/default_is_buffer" {
        return Some("`default === mod`, the host-wide convention");
    }
    // 7. The engine's TypeError prose. QuickJS-ng words a property read on
    //    `undefined` the ES5 way; V8 words it the ES2015 way. The engine
    //    raises this before the shim's own code runs, so no message the shim
    //    writes can make the two agree — and the *shape* (a `TypeError` at the
    //    same call) does match.
    if path.ends_with("async_shape/message") {
        return Some("quickjs-ng and V8 word a read on `undefined` differently");
    }
    // 8. Enabling a mode the host does not have. `setFips(true)` links no
    //    FIPS provider here; answering it the way Node's default build does
    //    (silently) would let an extension believe its keys are in a
    //    validated module, which is the one answer that would be a confident
    //    wrong one.
    if path.starts_with("/newExports/set_fips_true/") {
        return Some("no FIPS provider linked, so FIPS mode cannot be enabled");
    }
    // 9. ...and its counterpart: v24's own `setFips(false)` throws
    //    `Error: Ok`, an OpenSSL status string Node mistakes for prose. The
    //    host disables nothing and reports success.
    if path.starts_with("/newExports/set_fips_false/") {
        return Some("v24 answers `setFips(false)` with `Error: Ok`; the host succeeds");
    }
    // 10. The OpenSSL suffix on a scrypt refusal. Node appends the provider's
    //     error string after the parameter message; the host checks the same
    //     `128 * N * r + 128 * r * p + 256` budget first and reports the
    //     message alone.
    if path == "/scrypt/maxmem_too_small/message" {
        return Some("no OpenSSL provider string to append to the scrypt refusal");
    }
    None
}

fn recorded() -> Value {
    serde_json::from_str(include_str!("fixtures/crypto_node.json")).expect("baseline parses")
}

#[test]
fn node_crypto_matches_node_on_every_recorded_case() {
    let expected = recorded();
    let source = probe_source(include_str!("fixtures/crypto_probe.mjs"));
    let got = rt().block_on(probe("crypto_diff", &source));

    let mut all = Vec::new();
    collect_differences(&expected, &got, "", &mut all);
    let mut differences = Vec::new();
    let mut accepted: Vec<(String, &'static str)> = Vec::new();
    for (path, want, value) in all {
        match accepted_divergence(&path) {
            Some(reason) => accepted.push((path, reason)),
            None => differences.push((path, want, value)),
        }
    }

    // Every rule above has to still describe a real divergence, and — the
    // other half — the rows that are *supposed* to match have to actually
    // match, or a rule would be able to hide a regression behind itself.
    for (rule, path) in [
        (
            "no key-object / curve / prime-generation / X.509 backend in the offline registry",
            "/shape/node_only/createPrivateKey",
        ),
        (
            "`copy` needs streamed hash state, which a one-shot digest does not keep",
            "/hash/copy_type",
        ),
        (
            "`default === mod`, the host-wide convention",
            "/shape/default_is_module",
        ),
        (
            "quickjs-ng and V8 word a read on `undefined` differently",
            "/pbkdf2/async_shape/message",
        ),
        (
            "no FIPS provider linked, so FIPS mode cannot be enabled",
            "/newExports/set_fips_true/code",
        ),
        (
            "v24 answers `setFips(false)` with `Error: Ok`; the host succeeds",
            "/newExports/set_fips_false/ok",
        ),
        (
            "no OpenSSL provider string to append to the scrypt refusal",
            "/scrypt/maxmem_too_small/message",
        ),
    ] {
        assert!(
            accepted
                .iter()
                .any(|(seen, reason)| *reason == rule && seen == path),
            "the accepted divergence `{rule}` no longer covers `{path}`: either Node \
             changed or this host caught up, and the rule should be revisited"
        );
    }

    assert!(
        differences.is_empty(),
        "node:crypto diverges from Node at {} path(s):\n{}",
        differences.len(),
        differences
            .iter()
            .map(|(path, want, got)| format!("  {path}\n    node: {want}\n    host: {got}"))
            .collect::<Vec<_>>()
            .join("\n")
    );
}
