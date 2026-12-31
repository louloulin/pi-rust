//! Web platform globals in the extension host — `atob` / `btoa` /
//! `crypto` (WebCrypto subset) / `URLSearchParams`. (`URL` is the fourth
//! sibling global, but its probe lives with the builtin-surface tests in
//! `tests/node_builtins.rs` because the frontier table there names it.)
//!
//! QuickJS ships none of them, but upstream extensions treat them as
//! ambient: `packages/coding-agent/examples/extensions/custom-provider-anthropic/index.ts`
//! runs an OAuth PKCE exchange whose only inputs are `crypto.getRandomValues`,
//! `btoa` / `atob`, `crypto.subtle.digest("SHA-256", …)` and
//! `new URLSearchParams({…})`. These tests drive that surface through the
//! real host (`JsExtensionHost::load` + `execute_tool`) so the shim, the
//! `crypto.digest` / `crypto.hmac` bridge ops and the Rust digest module are
//! all covered end to end.
//!
//! `console` is here for the same reason rather than for the Web-platform
//! connection: it is a global every JS runtime has, upstream runs extensions
//! in Node, and 7 of the 69 upstream examples plus 898 installed-package
//! files reference it. Its sink is `host_log` (`RUST_LOG=pi_extension=info`),
//! not stdout, which is why these tests record it by replacing `host_log`
//! rather than by capturing a terminal.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use pi_extensions::{ExtensionEntry, HostOptions, JsExtensionHost, ToolContext};
use serde_json::json;

static SCRATCH_COUNTER: AtomicU32 = AtomicU32::new(0);

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build tokio runtime")
}

/// A unique scratch directory, removed when the test ends.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let unique = SCRATCH_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "pi_web_globals/{}-{name}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create scratch dir");
        Self(dir)
    }

    fn as_str(&self) -> String {
        self.0.to_string_lossy().into_owned()
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn entry_at(id: &str, path: &str) -> ExtensionEntry {
    ExtensionEntry {
        source: PathBuf::from(path),
        id: id.to_string(),
        label: None,
        package_root: None,
    }
}

async fn host_with_cwd(cwd: &str) -> JsExtensionHost {
    JsExtensionHost::with_options(HostOptions {
        tool_context: ToolContext {
            mode: "print".to_string(),
            has_ui: false,
            cwd: cwd.to_string(),
            project_trusted: true,
        },
        ..HostOptions::default()
    })
    .await
    .expect("host")
}

/// Run one probe extension and return its `details` object.
async fn probe(name: &str, source: &str) -> serde_json::Value {
    let scratch = Scratch::new(name);
    let host = host_with_cwd(&scratch.as_str()).await;
    host.load(
        entry_at(name, &format!("/tmp/pi_web_globals/{name}.mjs")),
        source,
    )
    .await
    .expect("load probe extension");

    let outcome = host
        .execute_tool(name, &json!({ "dir": scratch.as_str() }).to_string())
        .await
        .expect("execute probe");
    assert!(!outcome.is_error, "{outcome:?}");
    outcome.details.expect("details")
}

/// `atob` / `btoa` — the Latin-1 binary-string contract, including the
/// errors the spec requires.
#[test]
fn base64_globals_follow_the_binary_string_contract() {
    let details = rt().block_on(probe(
        "base64_globals",
        r#"
            export default function (pi) {
                pi.registerTool({
                    name: "base64_globals",
                    label: "base64 globals",
                    description: "exercises atob / btoa",
                    parameters: { type: "object", properties: {} },
                    execute: (_toolCallId, params, _signal, _onUpdate, _ctx) => {
                        const bytes = new Uint8Array([0, 1, 254, 255]);
                        const binary = String.fromCharCode(...bytes);
                        const encoded = btoa(binary);
                        const decoded = atob(encoded);
                        const errorName = (fn) => {
                            try {
                                fn();
                                return "no-throw";
                            } catch (error) {
                                return error.name;
                            }
                        };
                        return {
                            content: [{ type: "text", text: encoded }],
                            details: {
                                encoded,
                                decodedCodes: [...decoded].map((c) => c.charCodeAt(0)),
                                decodedLength: decoded.length,
                                roundTrip: btoa(decoded) === encoded,
                                hello: atob("aGVsbG8="),
                                whitespaceTolerant: atob("aGVs\nbG8=") === "hello",
                                latin1UpperBound: btoa("\u00ff") === "/w==",
                                unicodeThrows: errorName(() => btoa("\u20ac")),
                                // Node v24.16.0's own answers, recorded. An
                                // unpadded tail is *not* an error in the
                                // forgiving-base64 decode both engines are
                                // specified against: `atob("aGVsbG8")` is
                                // `"hello"` and `atob("YQ")` is `"a"`. A
                                // hand-written `atob` here used to reject both
                                // on a length-is-not-a-multiple-of-four rule
                                // Node does not have.
                                unpaddedAccepted: atob("aGVsbG8"),
                                oneCharTailAccepted: atob("YQ"),
                                paddedAccepted: atob("YQ=="),
                                mismatchedPadThrows: errorName(() => atob("YQ=")),
                                badAlphabetThrows: errorName(() => atob("aGVsbG8*")),
                            },
                        };
                    },
                });
            }
        "#,
    ));

    assert_eq!(details["encoded"], "AAH+/w==");
    assert_eq!(details["decodedCodes"], json!([0, 1, 254, 255]));
    assert_eq!(details["decodedLength"], 4);
    assert_eq!(details["roundTrip"], true);
    assert_eq!(details["hello"], "hello");
    assert_eq!(details["whitespaceTolerant"], true);
    // 0xFF is the top of the Latin-1 range `btoa` accepts; a code point above
    // it has no single byte to encode and must fail loudly.
    assert_eq!(details["latin1UpperBound"], true);
    assert_eq!(details["unicodeThrows"], "InvalidCharacterError");
    assert_eq!(details["unpaddedAccepted"], "hello");
    assert_eq!(details["oneCharTailAccepted"], "a");
    assert_eq!(details["paddedAccepted"], "a");
    assert_eq!(details["mismatchedPadThrows"], "InvalidCharacterError");
    assert_eq!(details["badAlphabetThrows"], "InvalidCharacterError");
}

/// `crypto` — `getRandomValues`, `randomUUID`, `subtle.digest` and the Node
/// `createHash` form, all through the host's `crypto.digest` bridge.
///
/// The PKCE assertion is the RFC 7636 appendix B vector, which is the exact
/// computation `custom-provider-anthropic/index.ts` performs before it can
/// build an authorize URL.
#[test]
fn crypto_globals_hash_and_fill_typed_arrays() {
    let details = rt().block_on(probe(
        "crypto_globals",
        r#"
            import { createHash } from "node:crypto";

            export default function (pi) {
                pi.registerTool({
                    name: "crypto_globals",
                    label: "crypto globals",
                    description: "exercises the WebCrypto globals",
                    parameters: { type: "object", properties: {} },
                    execute: async (_toolCallId, params, _signal, _onUpdate, _ctx) => {
                        const challengeMap = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
                        const toBase64Url = (bytes) =>
                            btoa(String.fromCharCode(...new Uint8Array(bytes)))
                                .replace(/\+/g, "-")
                                .replace(/\//g, "_")
                                .replace(/=+$/, "");

                        const verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
                        const data = new TextEncoder().encode(verifier);
                        const hash = await crypto.subtle.digest("SHA-256", data);
                        const challenge = toBase64Url(hash);

                        const random = new Uint8Array(32);
                        const filled = crypto.getRandomValues(random);
                        const distinct = new Set(random).size > 1;

                        const errorName = (fn) => {
                            try {
                                fn();
                                return "no-throw";
                            } catch (error) {
                                return error.name + ": " + error.message.slice(0, 40);
                            }
                        };
                        // `subtle.digest` is async, so its argument validation
                        // only surfaces through the rejected promise.
                        const asyncErrorName = async (fn) => {
                            try {
                                await fn();
                                return "no-throw";
                            } catch (error) {
                                return error.name + ": " + error.message.slice(0, 40);
                            }
                        };

                        const digestView = new DataView(new ArrayBuffer(8));
                        return {
                            content: [{ type: "text", text: challenge }],
                            details: {
                                challenge,
                                challengeLength: challenge.length,
                                challengeAlphabet: [...challenge].every((c) => challengeMap.includes(c)),
                                algorithmObject: toBase64Url(
                                    await crypto.subtle.digest({ name: "SHA-256" }, data),
                                ),
                                sha1: toBase64Url(await crypto.subtle.digest("SHA-1", data)),
                                digestIsArrayBuffer: hash instanceof ArrayBuffer,
                                hashByteLength: hash.byteLength,
                                filledInPlace: filled === random,
                                randomLength: random.length,
                                randomLooksRandom: distinct,
                                uuidShape: /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/.test(
                                    crypto.randomUUID(),
                                ),
                                scopeIsGlobal: typeof crypto === "object" && crypto === globalThis.crypto,
                                createHashHex: createHash("sha256").update("abc").digest("hex"),
                                createHashBuffer: Buffer.isBuffer(createHash("sha256").update("abc").digest()),
                                createHashChained: createHash("SHA-256")
                                    .update("a")
                                    .update(Buffer.from("b"))
                                    .update(new TextEncoder().encode("c"))
                                    .digest("hex"),
                                createHashBase64: createHash("sha256").update("abc").digest("base64"),
                                sha1Hex: createHash("sha1").update("abc").digest("hex"),
                                // MD5 is broken for collisions and Node still
                                // ships it, so the host answers with the real
                                // bytes rather than refusing the name. The
                                // vector is RFC 1321 appendix A.5.
                                md5Hex: createHash("md5").update("abc").digest("hex"),
                                quotaExceeded: errorName(() =>
                                    crypto.getRandomValues(new Uint8Array(65537)),
                                ),
                                floatViewRejected: errorName(() =>
                                    crypto.getRandomValues(new Float64Array(1)),
                                ),
                                dataViewRejected: errorName(() => crypto.getRandomValues(digestView)),
                                stringDataRejected: await asyncErrorName(() =>
                                    crypto.subtle.digest("SHA-256", "abc"),
                                ),
                            },
                        };
                    },
                });
            }
        "#,
    ));

    // RFC 7636 appendix B.
    assert_eq!(
        details["challenge"],
        "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
    );
    assert_eq!(details["challengeLength"], 43);
    assert_eq!(details["challengeAlphabet"], true);
    assert_eq!(details["algorithmObject"], details["challenge"]);
    assert_eq!(details["digestIsArrayBuffer"], true);
    assert_eq!(details["hashByteLength"], 32);
    assert_eq!(details["filledInPlace"], true);
    assert_eq!(details["randomLength"], 32);
    assert_eq!(details["randomLooksRandom"], true);
    assert_eq!(
        details["sha1"].as_str().unwrap().len(),
        27,
        "20 SHA-1 bytes render as 27 unpadded base64url characters"
    );
    assert_eq!(details["uuidShape"], true);
    assert_eq!(details["scopeIsGlobal"], true);

    assert_eq!(
        details["createHashHex"],
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(details["createHashBuffer"], true);
    assert_eq!(details["createHashChained"], details["createHashHex"]);
    assert_eq!(
        details["createHashBase64"],
        "ungWv48Bz+pBQUDeXa4iI7ADYaOWF3qctBD/YfIAFa0="
    );
    assert_eq!(
        details["sha1Hex"],
        "a9993e364706816aba3e25717850c26c9cd0d89d"
    );
    // MD5 is reachable: `md-5` is a real dependency, and the answer is the
    // RFC 1321 vector.
    assert_eq!(details["md5Hex"], "900150983cd24fb0d6963f7d28e17f72");
    // The probe truncates messages at 40 characters; the fixed 65,536-byte
    // quota is the part that has to match Node.
    assert!(
        details["quotaExceeded"]
            .as_str()
            .unwrap()
            .starts_with("QuotaExceededError: The requested length exceeds 65,536 byte"),
        "{details}"
    );
    // Same 40-character truncation as `quotaExceeded`; the DOMException
    // name and the leading clause are the parts that have to match.
    assert!(
        details["floatViewRejected"]
            .as_str()
            .unwrap()
            .starts_with("TypeMismatchError: The data argument must be an integer-typ"),
        "{details}"
    );
    assert!(
        details["dataViewRejected"]
            .as_str()
            .unwrap()
            .starts_with("TypeMismatchError: The data argument must be an integer-typ"),
        "{details}"
    );
    assert!(
        details["stringDataRejected"]
            .as_str()
            .unwrap()
            .starts_with("TypeError: Failed to execute 'digest' on 'SubtleCry"),
        "{details}"
    );
}

/// `URLSearchParams` — construction from string / record / sequence, the
/// `application/x-www-form-urlencoded` codec, and the accessor set the
/// standard defines.
#[test]
fn url_search_params_implements_the_urlencoded_codec() {
    let details = rt().block_on(probe(
        "url_search_params",
        r#"
            export default function (pi) {
                pi.registerTool({
                    name: "url_search_params",
                    label: "url search params",
                    description: "exercises URLSearchParams",
                    parameters: { type: "object", properties: {} },
                    execute: (_toolCallId, params, _signal, _onUpdate, _ctx) => {
                        const fromRecord = new URLSearchParams({
                            code: "true",
                            client_id: "abc",
                            scope: "org:create_api_key user:profile",
                        });
                        const authorizeUrl = "https://claude.ai/oauth/authorize?" + fromRecord.toString();

                        const parsed = new URLSearchParams("?a=1&a=2&b=x%20y&c&d=1+2&e=%E6%97%A5");
                        const collect = (iterable) => [...iterable];
                        const seen = [];
                        parsed.forEach((value, name) => seen.push(name + "=" + value));

                        const mutable = new URLSearchParams([["b", "2"], ["a", "1"], ["b", "1"]]);
                        mutable.sort();
                        const sorted = mutable.toString();
                        mutable.set("b", "9");
                        const afterSet = mutable.toString();
                        mutable.delete("b");
                        const afterDelete = mutable.toString();
                        mutable.append("b", "1");
                        mutable.append("b", "2");
                        mutable.delete("b", "1");
                        const afterSelectiveDelete = mutable.toString();

                        const unicode = new URLSearchParams([["q", "日本語 & ~ +=/"]]);
                        const unicodeRoundTrip = new URLSearchParams(unicode.toString()).get("q");
                        const missing = parsed.get("zzz");

                        return {
                            content: [{ type: "text", text: authorizeUrl }],
                            details: {
                                authorizeUrl,
                                toStringTag: Object.prototype.toString.call(fromRecord),
                                getAllA: parsed.getAll("a"),
                                getB: parsed.get("b"),
                                missingIsNull: missing === null,
                                getDPlusDecoded: parsed.get("d"),
                                getEUtf8Decoded: parsed.get("e"),
                                bareKey: parsed.get("c"),
                                hasValue: parsed.has("a", "2") && !parsed.has("a", "3"),
                                size: parsed.size,
                                keys: collect(parsed.keys()),
                                values: collect(parsed.values()),
                                entries: collect(parsed.entries()),
                                forEach: seen,
                                sorted,
                                afterSet,
                                afterDelete,
                                afterSelectiveDelete,
                                unicodeString: unicode.toString(),
                                unicodeRoundTrip,
                                empty: new URLSearchParams().toString(),
                                emptySize: new URLSearchParams().size,
                            },
                        };
                    },
                });
            }
        "#,
    ));

    assert_eq!(
        details["authorizeUrl"],
        "https://claude.ai/oauth/authorize?code=true&client_id=abc&scope=org%3Acreate_api_key+user%3Aprofile"
    );
    assert_eq!(details["toStringTag"], "[object URLSearchParams]");
    assert_eq!(details["getAllA"], json!(["1", "2"]));
    assert_eq!(details["getB"], "x y");
    assert_eq!(details["missingIsNull"], true);
    assert_eq!(details["getDPlusDecoded"], "1 2");
    assert_eq!(details["getEUtf8Decoded"], "日");
    assert_eq!(details["bareKey"], "");
    assert_eq!(details["hasValue"], true);
    assert_eq!(details["size"], 6);
    assert_eq!(details["keys"], json!(["a", "a", "b", "c", "d", "e"]));
    assert_eq!(details["values"], json!(["1", "2", "x y", "", "1 2", "日"]));
    assert_eq!(
        details["entries"],
        json!([
            ["a", "1"],
            ["a", "2"],
            ["b", "x y"],
            ["c", ""],
            ["d", "1 2"],
            ["e", "日"]
        ])
    );
    assert_eq!(
        details["forEach"],
        json!(["a=1", "a=2", "b=x y", "c=", "d=1 2", "e=日"])
    );
    assert_eq!(details["sorted"], "a=1&b=2&b=1");
    assert_eq!(details["afterSet"], "a=1&b=9");
    assert_eq!(details["afterDelete"], "a=1");
    assert_eq!(details["afterSelectiveDelete"], "a=1&b=2");
    assert_eq!(
        details["unicodeString"],
        "q=%E6%97%A5%E6%9C%AC%E8%AA%9E+%26+%7E+%2B%3D%2F"
    );
    assert_eq!(details["unicodeRoundTrip"], "日本語 & ~ +=/");
    assert_eq!(details["empty"], "");
    assert_eq!(details["emptySize"], 0);
}

/// The globals must not shadow an implementation the engine already provides,
/// and the shim must be safe to evaluate twice (the host installs it per
/// runtime). A second `load` in the same host re-runs the shim.
#[test]
fn globals_survive_a_second_extension_load() {
    let runtime = rt();
    runtime.block_on(async {
        let scratch = Scratch::new("double-load");
        let host = host_with_cwd(&scratch.as_str()).await;
        let source = r#"
            export default function (pi) {
                pi.registerTool({
                    name: "double_load",
                    label: "double load",
                    description: "reads the web globals",
                    parameters: { type: "object", properties: {} },
                    execute: (_toolCallId, params, _signal, _onUpdate, _ctx) => ({
                        content: [{ type: "text", text: "ok" }],
                        details: {
                            atob: atob("aGk="),
                            params: new URLSearchParams({ a: "1" }).get("a"),
                            cryptoDigest: typeof crypto.subtle.digest,
                        },
                    }),
                });
            }
        "#;

        for index in 0..2 {
            host.load(
                entry_at(
                    &format!("double_load_{index}"),
                    "/tmp/pi_web_globals/double.mjs",
                ),
                source,
            )
            .await
            .expect("load probe extension");

            let outcome = host
                .execute_tool(
                    "double_load",
                    &json!({ "dir": scratch.as_str() }).to_string(),
                )
                .await
                .expect("execute probe");
            assert!(!outcome.is_error, "{outcome:?}");
            let details = outcome.details.expect("details");
            assert_eq!(details["atob"], "hi");
            assert_eq!(details["params"], "1");
            assert_eq!(details["cryptoDigest"], "function");
        }

        assert_eq!(
            std::fs::read_dir(scratch.path()).unwrap().count(),
            0,
            "the probes must not write files"
        );
    });
}

/// `crypto.createHmac` — the RFC 2104 contract behind the host's
/// `crypto.hmac` op, for both supported algorithms.
///
/// The vectors are RFC 4231 (SHA-256 cases 1, 2, 3 and 6) and RFC 2202
/// (SHA-1 cases 2 and 6); case 6 covers the `key > block size` branch where
/// the key must be replaced by its own digest first.
#[test]
fn crypto_create_hmac_matches_rfc_vectors() {
    let details = rt().block_on(probe(
        "crypto_hmac",
        r#"
            import { createHash, createHmac } from "node:crypto";

            export default function (pi) {
                pi.registerTool({
                    name: "crypto_hmac",
                    label: "crypto hmac",
                    description: "exercises createHmac",
                    parameters: { type: "object", properties: {} },
                    execute: (_toolCallId, params, _signal, _onUpdate, _ctx) => {
                        const errorName = (fn) => {
                            try {
                                fn();
                                return "no-throw";
                            } catch (error) {
                                return error.name + ": " + error.message.slice(0, 40);
                            }
                        };
                        const key20 = Buffer.alloc(20, 0x0b);
                        const key20aa = Buffer.alloc(20, 0xaa);
                        const key80aa = Buffer.alloc(80, 0xaa);

                        const hmac = createHmac("sha256", key20);
                        return {
                            content: [{ type: "text", text: "hmac" }],
                            details: {
                                // RFC 4231 case 1.
                                case1: createHmac("sha256", key20)
                                    .update("Hi There")
                                    .digest("hex"),
                                // RFC 4231 case 2 — string key, default UTF-8.
                                case2: createHmac("sha256", "Jefe")
                                    .update("what do ya want for nothing?")
                                    .digest("hex"),
                                // RFC 4231 case 3 — binary message.
                                case3: createHmac("sha256", key20aa)
                                    .update(Buffer.alloc(50, 0xdd))
                                    .digest("hex"),
                                // RFC 4231 case 6 — 131-byte key is hashed first.
                                case6: createHmac("SHA-256", Buffer.alloc(131, 0xaa))
                                    .update("Test Using Larger Than Block-Size Key - Hash Key First")
                                    .digest("hex"),
                                // RFC 2202 case 2 with SHA-1.
                                sha1Case2: createHmac("sha1", "Jefe")
                                    .update("what do ya want for nothing?")
                                    .digest("hex"),
                                // RFC 2202 case 6 with SHA-1.
                                sha1Case6: createHmac("sha1", key80aa)
                                    .update("Test Using Larger Than Block-Size Key - Hash Key First")
                                    .digest("hex"),
                                // `update` may be called repeatedly, mixing types.
                                chained: createHmac("sha256", key20)
                                    .update("Hi")
                                    .update(Buffer.from(" "))
                                    .update(new TextEncoder().encode("There"))
                                    .digest("hex"),
                                updateReturnsThis: (() => {
                                    const h = createHmac("sha256", "k");
                                    return h.update("a") === h;
                                })(),
                                bufferDigest: Buffer.isBuffer(
                                    createHmac("sha256", key20).update("Hi There").digest(),
                                ),
                                digestLength: createHmac("sha256", key20)
                                    .update("Hi There")
                                    .digest().length,
                                base64: createHmac("sha256", key20)
                                    .update("Hi There")
                                    .digest("base64"),
                                // Node's `{ encoding }` third argument applies to
                                // string keys: "6b6579" (hex) is the key "key".
                                keyEncoding: createHmac("sha256", "6b6579", { encoding: "hex" })
                                    .update("msg")
                                    .digest("hex"),
                                emptyKeyAndMessage: createHmac("sha256", Buffer.alloc(0))
                                    .update("")
                                    .digest("hex"),
                                // RFC 2104 section 3's worked example is MD5, so
                                // this is the vector the standard itself prints.
                                md5: createHmac("md5", Buffer.alloc(16, 0x0b))
                                    .update("Hi There")
                                    .digest("hex"),
                                unknownAlgorithm: errorName(() =>
                                    createHmac("nope", "k").update("x").digest("hex"),
                                ),
                                missingKey: errorName(() => createHmac("sha256")),
                                badKeyType: errorName(() => createHmac("sha256", 42)),
                                badData: errorName(() =>
                                    createHmac("sha256", "k").update(42).digest("hex"),
                                ),
                                distinctCalls: (() => {
                                    const a = createHmac("sha256", "k").update("a");
                                    const b = createHmac("sha256", "k").update("b");
                                    return a.digest("hex") !== b.digest("hex");
                                })(),
                                // Node raises ERR_CRYPTO_HASH_FINALIZED; both the
                                // HMAC and the hash share the finalized guard.
                                hmacDigestTwice: errorName(() => {
                                    const h = createHmac("sha256", "k").update("a");
                                    h.digest("hex");
                                    h.digest("hex");
                                }),
                                hmacUpdateAfterDigest: errorName(() => {
                                    const h = createHmac("sha256", "k").update("a");
                                    h.digest();
                                    h.update("b");
                                }),
                                hashDigestTwice: errorName(() => {
                                    const h = createHash("sha256").update("a");
                                    h.digest("hex");
                                    h.digest("hex");
                                }),
                                hashUpdateAfterDigest: errorName(() => {
                                    const h = createHash("sha256").update("a");
                                    h.digest();
                                    h.update("b");
                                }),
                            },
                        };
                    },
                });
            }
        "#,
    ));

    assert_eq!(
        details["case1"],
        "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
    );
    assert_eq!(
        details["case2"],
        "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
    );
    assert_eq!(
        details["case3"],
        "773ea91e36800e46854db8ebd09181a72959098b3ef8c122d9635514ced565fe"
    );
    assert_eq!(
        details["case6"],
        "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
    );
    assert_eq!(
        details["sha1Case2"],
        "effcdf6ae5eb2fa2d27416d5f184df9c259a7c79"
    );
    assert_eq!(
        details["sha1Case6"],
        "aa4ae5e15272d00e95705637ce8a3b55ed402112"
    );
    // Chunked `update` must equal the one-shot digest.
    assert_eq!(details["chained"], details["case1"]);
    assert_eq!(details["updateReturnsThis"], true);
    assert_eq!(details["bufferDigest"], true);
    assert_eq!(details["digestLength"], 32);
    assert_eq!(
        details["base64"],
        "sDRMYdjbOFNcqK/OrwvxK4gdwgDJgz2nJuk3bC4yz/c="
    );
    assert_eq!(
        details["keyEncoding"],
        "2d93cbc1be167bcb1637a4a23cbff01a7878f0c50ee833954ea5221bb1b8c628"
    );
    assert_eq!(
        details["emptyKeyAndMessage"],
        "b613679a0814d9ec772f95d778c35fc5ff1697c493715653c6c712144292c5ad"
    );
    // RFC 2104 section 3's own example is MD5 — the usable one now that
    // `md-5` is a dependency.
    assert_eq!(details["md5"], "9294727a3638bb1c13f48ef8158bfc9d");
    assert_eq!(
        details["unknownAlgorithm"],
        "TypeError: Invalid digest: nope"
    );
    assert!(
        details["missingKey"]
            .as_str()
            .unwrap()
            .starts_with("TypeError: The \"key\" argument must be of type str"),
        "{details}"
    );
    assert!(
        details["badKeyType"]
            .as_str()
            .unwrap()
            .starts_with("TypeError: The \"key\" argument must be of type str"),
        "{details}"
    );
    assert!(
        details["badData"]
            .as_str()
            .unwrap()
            .starts_with("TypeError: The \"data\" argument must be of type str"),
        "{details}"
    );
    assert_eq!(details["distinctCalls"], true);
    // The one place Node's two classes disagree: a finalized `Hmac` answers
    // an empty digest where a finalized `Hash` throws.
    assert_eq!(details["hmacDigestTwice"], "no-throw");
    assert_eq!(
        details["hmacUpdateAfterDigest"],
        "Error: Digest already called"
    );
    assert_eq!(details["hashDigestTwice"], "Error: Digest already called");
    assert_eq!(
        details["hashUpdateAfterDigest"],
        "Error: Digest already called"
    );
}

/// The regression `console` itself: a `console.error` inside a `catch` that
/// runs while the factory is being evaluated.
///
/// The failure mode is worse than a missing global. Upstream runs extensions
/// in Node, where `console` is ambient, so this code loads there. In a shim
/// with no `console`, `console.error` throws `ReferenceError` *from inside the
/// error handler*, which destroys the diagnostic the handler was written to
/// report and fails the load with a message that names neither the extension's
/// bug nor `console`.
///
/// So the assertion is not "load succeeds" — it is that the entry written
/// *after* the console call is in the log. Restoring the `ReferenceError`
/// would make `load` fail outright, but an implementation that merely logged
/// nothing would pass a `load`-only assertion, and this is exactly the shape
/// the plan's `buildCtx` gap work rejected: a no-op that reads like a working
/// feature.
#[test]
fn a_console_call_in_a_catch_does_not_destroy_the_diagnostic() {
    let runtime = rt();
    runtime.block_on(async {
        let scratch = Scratch::new("console-catch");
        let host = host_with_cwd(&scratch.as_str()).await;
        let source = r#"
            export default function (pi) {
                try {
                    throw new Error("boom");
                } catch (error) {
                    console.error("load-time catch reached:", error.message);
                    // Written after the console call, so it exists only if that
                    // call returned.
                    pi.appendEntry("console_probe", JSON.stringify({ after: "console" }));
                }
                pi.registerTool({
                    name: "console_catch",
                    label: "console catch",
                    description: "proves the catch handler completed",
                    parameters: { type: "object", properties: {} },
                    execute: () => ({ content: [{ type: "text", text: "ok" }], details: {} }),
                });
            }
        "#;

        host.load(
            entry_at("console_catch", "/tmp/pi_web_globals/catch.mjs"),
            source,
        )
        .await
        .expect("a console call in a catch must not fail the load");

        let entries = host.log().entries;
        assert!(
            entries
                .iter()
                .any(|entry| entry.custom_type == "console_probe"
                    && entry.data == r#"{"after":"console"}"#),
            "the entry appended after the console call is missing: {entries:?}"
        );
    });
}

/// The sink contract: level mapping, `util.format` substitution, and the fact
/// that an `Error` argument renders as its stack rather than `String(err)`.
///
/// `host_log` is replaced with a recorder so the assertions read what the
/// console actually emitted rather than what `console.log` returned — every
/// level method returns `undefined`, so asserting on the return value would
/// prove nothing at all. The recorder is also the only way to see the
/// `group`/`groupEnd` prefix, which is not observable any other way.
#[test]
fn console_output_is_formatted_and_routed_by_level() {
    let details = rt().block_on(probe(
        "console_sink",
        r#"
            export default function (pi) {
                pi.registerTool({
                    name: "console_sink",
                    label: "console sink",
                    description: "exercises the console global",
                    parameters: { type: "object", properties: {} },
                    execute: (_toolCallId, params, _signal, _onUpdate, _ctx) => {
                        const records = [];
                        globalThis.host_log = (level, message) => records.push({ level, message });

                        console.log("plain", 1, { a: 2 });
                        console.info("substituted %s and %d", "str", 7);
                        console.warn("warned");
                        console.error(new Error("boom"));
                        console.debug("debugged");
                        console.trace("traced");
                        console.group("grouped");
                        console.log("indented");
                        console.groupEnd();
                        console.log("unindented");
                        console.dir({ nested: { deep: true } });
                        console.assert(false, "assertion %s", "detail");
                        console.assert(true, "never reported");

                        const sample = new Error("boom");
                        return {
                            content: [{ type: "text", text: "ok" }],
                            details: {
                                records,
                                hasConsoleConstructor: typeof console.Console,
                                errorStackType: typeof sample.stack,
                                errorStack: sample.stack,
                            },
                        };
                    },
                });
            }
        "#,
    ));

    let records = details["records"].as_array().expect("records array");
    let level_of = |message: &str| -> Option<&str> {
        records
            .iter()
            .find(|record| {
                record["message"]
                    .as_str()
                    .unwrap_or_default()
                    .contains(message)
            })
            .and_then(|record| record["level"].as_str())
    };
    let message_of = |message: &str| -> String {
        records
            .iter()
            .find(|record| {
                record["message"]
                    .as_str()
                    .unwrap_or_default()
                    .contains(message)
            })
            .and_then(|record| record["message"].as_str())
            .unwrap_or_default()
            .to_string()
    };

    // `log` and `info` share the host's `info` arm; the other four each have
    // their own `tracing` level, which is what `RUST_LOG=pi_extension=info`
    // filters on.
    assert_eq!(level_of("plain"), Some("info"), "{records:?}");
    assert_eq!(level_of("warned"), Some("warn"), "{records:?}");
    assert_eq!(level_of("debugged"), Some("debug"), "{records:?}");
    assert_eq!(level_of("traced"), Some("trace"), "{records:?}");
    assert_eq!(
        message_of("substituted"),
        "substituted str and 7",
        "util.format substitution did not run: {records:?}"
    );

    // `util.inspect` renders an Error as `name: message` followed by the
    // frames. Node's `err.stack` already opens with the head; QuickJS's starts
    // at the first frame, so an implementation that emits the raw stack drops
    // the message — a reader gets frames and no idea what failed. Both halves
    // are asserted, and `errorStack` is reported so a regression shows the
    // engine's own shape next to what the console rendered.
    let err = message_of("Error: boom");
    assert!(err.starts_with("Error: boom"), "{details}");
    assert!(
        err.contains("at "),
        "an Error must render its frames, not just the message: {details}"
    );

    // `group` indents what follows until `groupEnd`.
    assert!(
        message_of("indented").starts_with("  "),
        "group must indent its body: {records:?}"
    );
    assert!(
        !message_of("unindented").starts_with("  "),
        "groupEnd must un-indent again: {records:?}"
    );

    // `dir` inspects; on a nested object `log` would stringify it.
    assert!(message_of("nested").contains("deep: true"), "{records:?}");

    // `assert` reports a falsy condition at error level, and stays silent on a
    // truthy one.
    assert_eq!(level_of("Assertion failed"), Some("error"), "{records:?}");
    assert!(
        !message_of("never reported").contains("Assertion failed"),
        "a truthy assertion must not report: {records:?}"
    );

    assert_eq!(details["hasConsoleConstructor"], "function");
}

/// The reverse non-empty proof: a method this shim does not implement must
/// throw `TypeError`, not be a silent no-op.
///
/// Without this, "make `console.table` a no-op" and "implement `console.table`"
/// are indistinguishable from the outside — which is the same fake-signal
/// shape the plan rejected for the `buildCtx` stubs. The method list is a
/// measured one: every `table` call site in the 898-file corpus is inside a
/// vendored library's tests or benchmarks, so the honest answer is "not
/// implemented", and the honest way to say that is to fail loudly.
#[test]
fn an_unimplemented_console_method_throws_instead_of_silently_doing_nothing() {
    let details = rt().block_on(probe(
        "console_missing",
        r#"
            export default function (pi) {
                pi.registerTool({
                    name: "console_missing",
                    label: "console missing",
                    description: "proves the omissions are loud",
                    parameters: { type: "object", properties: {} },
                    execute: (_toolCallId, params, _signal, _onUpdate, _ctx) => {
                        const errorName = (fn) => {
                            try {
                                fn();
                                return "no-throw";
                            } catch (error) {
                                return error.name;
                            }
                        };
                        return {
                            content: [{ type: "text", text: "ok" }],
                            details: {
                                table: errorName(() => console.table([1, 2])),
                                count: errorName(() => console.count()),
                                timeEnd: errorName(() => console.timeEnd("x")),
                                profile: errorName(() => console.profile("x")),
                                context: errorName(() => console.context("x")),
                            },
                        };
                    },
                });
            }
        "#,
    ));

    for method in ["table", "count", "timeEnd", "profile", "context"] {
        assert_eq!(
            details[method], "TypeError",
            "console.{method} must throw rather than silently do nothing: {details}"
        );
    }
}

// ---------------------------------------------------------------------------
// `Intl`
//
// `Intl` is not a "web global" in the usual sense — it is the one ambient
// namespace four separate installed packages touch at module top level, and
// one of them (`pi-subagents`) does it inside a module body, so a missing
// `Intl` is a *load-fatal* error rather than a call-time one. QuickJS has no
// `Intl` intrinsic (upstream compiles it only with ICU), so the shim supplies
// `Segmenter` / `PluralRules` / `NumberFormat` and the host computes UAX #29
// boundaries in Rust (`src/intl.rs`, op `intl.segment`).
//
// The test is a **differential**: `fixtures/intl_probe.mjs` is run verbatim
// inside the host, and every value it produces is compared against
// `fixtures/intl_node.json`, which was recorded by running those same bytes
// under Node v24.16.0. A restatement of expected values inside this file
// would be a second source of truth that can drift; the fixture cannot.
// ---------------------------------------------------------------------------

/// Every path where the host's `Intl` answers differently from Node, with
/// the value this shim produces.
///
/// A divergence that is not on this list fails the test. That is the whole
/// point of writing it out: the alternative — comparing only the subset that
/// matches — is how a host ends up silently wrong about `fr-FR` separators
/// while every one of its own tests is green.
///
/// Entries are matched on the **exact** path, never a prefix, so adding a
/// locale to the probe surfaces as a new failure rather than being absorbed
/// by an existing family entry.
///
/// The 21 entries below fall into four groups, and the grouping is the
/// argument: each one is a place where the alternative was either
/// unavailable, or a value that would have been plausible and wrong.
///
/// The list has shrunk twice as data moved into the host — 33 to 32 when
/// `Intl.Segmenter` adopted ICU4X, then 32 to 21 when `Intl.PluralRules`
/// adopted CLDR plural rules. Both rounds closed entries and added none,
/// which is the only shape a shrinking list can have if it is still
/// measuring something.
///
/// 1. **Non-English locales for `NumberFormat` (10 paths).**
///    These throw a `RangeError` naming the host; Node formats. English
///    separators applied to `fr` produce output that looks right —
///    `"1 234,5"` vs `"1,234.5"` is a comma and a dot apart — and a French
///    caller cannot tell a host that guessed from one that answered, so the
///    failure surfaces in a rendered number rather than in an error.
///    Refusing is the only honest answer without CLDR **separator and
///    symbol** data, which this host still does not carry.
///    `Intl.Segmenter` and `Intl.PluralRules` are **not** in this group and
///    have no such entry: the former's boundaries are language-independent,
///    the latter's rules are in the host. Both serve every well-formed tag,
///    and the 16 probe tags match Node exactly for all three.
///
/// 2. **`supportedLocalesOf` for `NumberFormat` (1 path).**
///    `["en", "fr"] → ["en"]` where Node answers `["en", "fr"]`. The method
///    is defined as the intersection of *requested* and *supported*, and
///    this host still has formatting data for one language. Reporting `fr`
///    here would be the method's whole purpose inverted. The `PluralRules`
///    half of this entry was deleted in the eleventh round: plural data is
///    CLDR's and covers every language, so the honest answer there is every
///    well-formed tag.
///
/// 3. **Options that need per-power or per-unit CLDR patterns (6 paths).**
///    `notation: compact`, `notation: scientific` and `style: unit` throw a
///    `RangeError`; Node abbreviates. The substitution available without
///    that data is standard notation, which prints `1234` for a caller who
///    asked for `1.2K` — a number that is simply not the one requested.
///
/// 4. **Range APIs (4 paths).** `formatRangeToParts` and `selectRange`
///    throw a named error. `formatRange` **is** served and matches, because
///    it is the two-end form of formatting that already exists; the
///    `…ToParts` and plural-range forms need CLDR's spanning patterns.
///
/// 5. **The eight unimplemented `Intl` constructors (1 path).** They are
///    `undefined` here and `function` in Node — absent, not stubbed, so
///    `typeof Intl.Collator === "function"` feature detection takes the
///    fallback path instead of calling something that throws.
const INTL_ACCEPTED_DIVERGENCES: &[(&str, &str)] = &[
    // Everything below is a *data* or *library* limit, named as one. There is
    // no entry left for anything the host chose to do differently: every
    // locale in the probe list, both `resolvedOptions` shapes, all five
    // `signDisplay` values, all four `currencyDisplay` values, the digit
    // options and both `format` and `formatToParts` agree with Node.

    // 1. `unitDisplay` is not distinguished by `icu_experimental` 0.6: its
    //    `Width` has three values and all three render the same abbreviation.
    (
        "numberFormat.formats.{\"style\":\"unit\",\"unit\":\"meter\",\"unitDisplay\":\"long\"}",
        "`0 m` where Node has `0 meters` — `Width::Long` is not honoured",
    ),
    (
        "numberFormat.formats.{\"style\":\"unit\",\"unit\":\"meter\",\"unitDisplay\":\"narrow\"}",
        "`0 m` where Node has `0m` — `Width::Narrow` is not honoured",
    ),
    // 2. `compactDisplay: "long"` reaches `CompactDecimalFormatter::try_new_long`,
    //    whose CLDR data is the short table in the locales that differ, and
    //    which Serbian spells in one form where CLDR has a plural.
    (
        "numberFormat.extended.sr-latn-rs|compactLong.ok",
        "`1,2 hiljada` where Node has `1,2 hiljade` — the long compact marker is not pluralized",
    ),
    // 3. `style: "unit"` renders the measurement's own symbol, which is a
    //    single form: Node pluralizes the *name* and spaces it (`1 234,5 m`,
    //    `أمتار` for 2 in Arabic), and the unit formatter has neither the
    //    plural categories nor the pattern's literal.
    (
        "locales.number-unit|fr.ok",
        "`1 234,5m` where Node has `1 234,5 m` — the French pattern has no literal",
    ),
    (
        "locales.number-unit|fr-FR.ok",
        "`1 234,5m` where Node has `1 234,5 m` — the French pattern has no literal",
    ),
    (
        "numberFormat.extended.fr|unit.ok",
        "no space before the unit, for the same reason",
    ),
    (
        "numberFormat.extended.hi|unit.ok",
        "no plural form: `1,234.5 मीटर` for every value",
    ),
    (
        "numberFormat.extended.ar-EG|unit.ok",
        "`أمتار` where Node has `متر` for 1 — the singular form is not selected",
    ),
    // 4. `currencyDisplay: "name"` is served by
    //    `CurrencyFormatter::try_new_name`, whose data is a currency *pattern*
    //    rather than CLDR's display names: it adds a space where the pattern
    //    has none (`1,234.50 美元`), and it has no plural category, so `fr`
    //    says `dollars des États-Unis` for 0 where Node says `dollar`.
    (
        "numberFormat.extended.ja|currencyName.ok",
        "`1,234.50 米ドル` where Node has `1,234.50米ドル` — the pattern adds a space",
    ),
    (
        "numberFormat.extended.zh-hans-cn|currencyName.ok",
        "`1,234.50 美元` where Node has `1,234.50美元` — the pattern adds a space",
    ),
    (
        "numberFormat.extended.fr|currencyName.ok",
        "no plural category: `dollars` for 0 where Node has `dollar`",
    ),
    // 5. ISO 4217's exponent is not in the currency data. `CurrencyEssentials`
    //    carries patterns, and CLDR writes `ar`'s as `#,##0.##0 ¤US$` — an
    //    *optional* fraction — so the two digits `USD` has in every other
    //    locale are not recoverable from it. The host reads the exponent back
    //    out of a rendering, which is right wherever the pattern fixes the
    //    width and answers 0 where it does not.
    (
        "numberFormat.extended.ar-EG|currency.ok",
        "no fraction digits where Node has two — see above",
    ),
    (
        "numberFormat.extended.ar-EG|currencyName.ok",
        "no fraction digits where Node has two, and the ASCII `NaN`",
    ),
    // 6. `NaN` and `Infinity` are spelled by the locale in CLDR
    //    (`ليس رقمًا` in Arabic) and `DecimalSymbols` has no field for either,
    //    so both are written as the ASCII spellings every locale agrees on for
    //    `Infinity` and most do not for `NaN`.
    (
        "numberFormat.extended.ar-EG|compact.ok",
        "`NaN` where Node has `ليس رقمًا`",
    ),
    (
        "numberFormat.extended.ar-EG|compactLong.ok",
        "`NaN` where Node has `ليس رقمًا`",
    ),
    // 7. `icu_experimental`'s percent formatter writes the ASCII `%` with
    //    directional marks around it, where CLDR's `ar` pattern is `٪؜`.
    (
        "numberFormat.extended.ar-EG|percent.ok",
        "`‎%‎` where Node has `٪؜`",
    ),
    // 8. CLDR gives `NaN` and `Infinity` their own patterns, and some of them
    //    drop the space the positive pattern has between the affix and the
    //    number (`$NaN`, `USDNaN`). The host derives the affix from a probe of
    //    a real number, so it keeps the space — except for a name, whose
    //    affix is a phrase and is therefore split around its own two literal
    //    runs, which is why `currencyDisplay: "name"` is absent here. A
    //    currency pattern is the only thing that decides this, and it is not
    //    one ICU4X exposes.
    (
        "numberFormat.formats.{\"style\":\"currency\",\"currency\":\"USD\",\"currencyDisplay\":\"code\"}",
        "`USD NaN` where Node has `USDNaN` — three values of the nine",
    ),
    (
        "numberFormat.formats.{\"style\":\"currency\",\"currency\":\"XYZ\"}",
        "`XYZ NaN` where Node has `XYZNaN` — three values of the thirty",
    ),
    // 9. `kilometer-per-hour` is a sanctioned ECMA-402 identifier, but
    //    `icu_experimental::dimension` composes units from a measure and a
    //    single constructor, and a compound has no constructor. `per` is the
    //    one sanctioned form with no library behind it.
    (
        "numberFormat.formats.{\"style\":\"unit\",\"unit\":\"kilometer-per-hour\"}",
        "`intlUnsupported` where Node has `0 km/h` — thirty values of the thirty",
    ),
    // 10. `notation: "scientific"` needs an exponent separator, a minimum
    //     exponent digit count and an exponent sign, none of which
    //     `icu_decimal` formats: it has a `Scientific` *notation* enum value
    //     and no formatter for it. Every other notation is served.
    (
        "numberFormat.formats.{\"notation\":\"scientific\"}",
        "`intlUnsupported` where Node has `0E0` — thirty values of the thirty",
    ),
    // 11. The two range APIs that need CLDR's spanning patterns.
    //     `formatRange` itself is served and matches; only the two that need
    //     more than formatting each end independently are absent.
    (
        "numberFormat.formatRangeToParts.err",
        "intlUnsupported (Node: the startRange/shared/endRange parts)",
    ),
    (
        "numberFormat.formatRangeToParts.ok",
        "`null` (Node: startRange/shared/endRange parts)",
    ),
    (
        "pluralRules.selectRange.err",
        "intlUnsupported (Node: `other`)",
    ),
    ("pluralRules.selectRange.ok", "`null` (Node: `other`)"),
    (
        "numberFormat.scientific.err",
        "intlUnsupported (Node: no error)",
    ),
    ("numberFormat.scientific.ok", "`null` (Node: `1.234E3`)"),
    // 12. `DecimalSymbolsV1` is keyed by locale, not by numbering system, so a
    //     `-u-nu-` changes which digits are written without changing which
    //     separators go with them. `en-US-u-nu-arab` therefore writes
    //     Arabic-Indic digits in Latin separators. The digits and the reported
    //     `numberingSystem` both match Node; only the two separator code
    //     points differ, and they are the ones CLDR hangs off the numbering
    //     system rather than the locale.
    (
        "locales.numberingDigits|en-US-u-nu-arab.ok",
        "`\u{066C}\u{066B}` where Node has `,` and `.` — symbols are keyed by locale, not by numbering system",
    ),
    // 13. The unimplemented constructors are absent rather than stubbed.
    //     `Intl.Locale` and `Intl.ListFormat` are implemented now, so this is
    //     the six still absent (`DateTimeFormat`, `Collator`,
    //     `RelativeTimeFormat`, `DisplayNames`, `DurationFormat`,
    //     `supportedValuesOf`) where Node has all eight as `function`.
    (
        "shapes.absent",
        "six `undefined` (Node: eight `function`) — `Locale` and `ListFormat` are implemented",
    ),
    // 14. `minimize` is ECMA-402's "maximize, then remove likely subtags", and
    //     V8 and ICU4X implement the maximize step differently for a
    //     *script-only* `und`. This host maximizes `und-Hant` to CLDR's
    //     `zh-Hant-TW` and then removes to `zh-TW`; V8 will not move the
    //     language off the unknown `und` while the script has to stay, and
    //     answers `und-Hant`. Both are two subtags, so neither is "more
    //     minimal" — this is one engine choice, not a missing table. The other
    //     five `und*` rows in this corpus agree with Node.
    (
        "localeGetters.und-Hant.ok",
        "`zh-TW` (last element) where Node has `und-Hant` — maximize-then-remove resolves the unknown language where V8 keeps it",
    ),
];

/// Collect `(path, expected, actual)` for every leaf that differs.
fn intl_diverge(
    expected: &serde_json::Value,
    actual: &serde_json::Value,
    path: &str,
    out: &mut Vec<(String, serde_json::Value, serde_json::Value)>,
) {
    match (expected, actual) {
        (serde_json::Value::Object(e), serde_json::Value::Object(a)) => {
            // A `BTreeSet` over the union of both key sets, so a key present on
            // only one side is walked too: the asymmetry is the whole reason
            // this walks keys instead of zipping the two objects.
            let keys: std::collections::BTreeSet<&String> = e.keys().chain(a.keys()).collect();
            for key in keys {
                let child = if path.is_empty() {
                    key.clone()
                } else {
                    format!("{path}.{key}")
                };
                match (e.get(key), a.get(key)) {
                    (Some(ev), Some(av)) => intl_diverge(ev, av, &child, out),
                    (Some(ev), None) => out.push((child, ev.clone(), serde_json::Value::Null)),
                    (None, Some(av)) => out.push((child, serde_json::Value::Null, av.clone())),
                    (None, None) => {}
                }
            }
        }
        (e, a) if e != a => out.push((path.to_string(), e.clone(), a.clone())),
        _ => {}
    }
}

#[test]
fn intl_matches_node_except_where_this_file_names_the_divergence() {
    let expected: serde_json::Value = serde_json::from_str(include_str!("fixtures/intl_node.json"))
        .expect("the recorded Node baseline parses");

    let probe_body = include_str!("fixtures/intl_probe.mjs");
    let source = format!(
        r#"
        {probe_body}

        export default function (pi) {{
            pi.registerTool({{
                name: "intl_diff",
                label: "intl differential",
                description: "runs the Intl differential probe",
                parameters: {{ type: "object", properties: {{}} }},
                execute: (_toolCallId, _params, _signal, _onUpdate, _ctx) => ({{
                    content: [{{ type: "text", text: "ok" }}],
                    details: __pi_intl_differential(),
                }}),
            }});
        }}
        "#
    );

    let details = rt().block_on(probe("intl_diff", &source));
    let mut diverged = Vec::new();
    intl_diverge(&expected, &details, "", &mut diverged);

    let unlisted: Vec<&(String, serde_json::Value, serde_json::Value)> = diverged
        .iter()
        .filter(|(path, _, _)| {
            !INTL_ACCEPTED_DIVERGENCES
                .iter()
                .any(|(accepted, _)| accepted == path)
        })
        .collect();
    assert!(
        unlisted.is_empty(),
        "Intl diverges from Node at {} unlisted path(s):\n{}",
        unlisted.len(),
        unlisted
            .iter()
            .map(|(path, want, got)| format!("  {path}\n    node: {want}\n    host: {got}"))
            .collect::<Vec<_>>()
            .join("\n")
    );

    // The list is only meaningful if it is not quietly growing: re-stating
    // it here as a count makes an added divergence a test change rather than
    // a silent widening of what "correct" means.
    assert_eq!(
        diverged.len(),
        INTL_ACCEPTED_DIVERGENCES.len(),
        "the accepted-divergence list and the observed divergences disagree: {diverged:?}"
    );
}

/// `global` is Node's other name for `globalThis`, and bundled dependencies
/// reach for it at module scope without importing anything.
///
/// `@hono/node-server/dist/globals.js` opens with
/// `if (typeof global.crypto === "undefined") global.crypto = …` and undici
/// reads `global` while its own module body runs, so the name's absence is a
/// ReferenceError raised before a single line of the importing package's own
/// logic — which is why it takes out two `@llmgates_api` entries rather than
/// degrading them. The probe assigns through it at top level, in the position
/// the failure occurred, because a name that is merely defined later would
/// pass a check that only reads it from inside a tool call.
#[test]
fn global_is_an_alias_for_global_this_not_a_copy() {
    let details = rt().block_on(probe(
        "global_alias",
        r#"
            const seenAtModuleScope = typeof global;
            global.__pi_probe_marker = "set-through-global";
            globalThis.__pi_probe_counter = (globalThis.__pi_probe_counter || 0) + 1;
            export default function (pi) {
                pi.registerTool({
                    name: "global_alias",
                    label: "global alias",
                    description: "exercises the `global` global",
                    parameters: { type: "object", properties: {} },
                    execute: (_toolCallId, _params, _signal, _onUpdate, _ctx) => ({
                        content: [{ type: "text", text: "ok" }],
                        details: {
                            seenAtModuleScope,
                            isGlobalThis: global === globalThis,
                            viaGlobal: global.__pi_probe_marker,
                            viaGlobalThis: globalThis.__pi_probe_marker,
                            counterReachedFromGlobal: global.__pi_probe_counter,
                        },
                    }),
                });
            }
        "#,
    ));

    assert_eq!(details["seenAtModuleScope"], json!("object"));
    assert_eq!(
        details["isGlobalThis"],
        json!(true),
        "`global` must be an alias, so `global === globalThis` as in Node"
    );
    assert_eq!(details["viaGlobal"], json!("set-through-global"));
    assert_eq!(
        details["viaGlobalThis"],
        json!("set-through-global"),
        "assigning through `global` must be visible on `globalThis`; a copy \
         would hide it and silently fork every global a package installs"
    );
    assert_eq!(
        details["counterReachedFromGlobal"],
        json!(1),
        "the assignment made through `globalThis` must be readable through \
         `global`, which is the same object"
    );
}

/// `MessageChannel` / `MessagePort` (batch W8) — the entangled pair an
/// extension uses to hand a value across a task boundary with clone
/// semantics rather than reference semantics.
///
/// Every assertion here is a property a real extension depends on: the
/// clone (so a mutation after `postMessage` is invisible), the asynchronous
/// delivery (so a posted value cannot arrive before the statement after the
/// call), the start gate, and a close that neither throws nor leaks.
#[test]
fn message_ports_clone_deliver_asynchronously_and_queue_until_started() {
    let details = rt().block_on(probe(
        "message_channel",
        r#"
            export default function (pi) {
                pi.registerTool({
                    name: "message_channel",
                    label: "message channel",
                    description: "exercises MessageChannel",
                    parameters: { type: "object", properties: {} },
                    execute: async () => {
                        const tick = () => new Promise((resolve) => setTimeout(resolve, 5));

                        // 1. Entangled, and delivered as a task: the
                        //    synchronous `false` is what proves the ordering.
                        const channel = new MessageChannel();
                        const seen = [];
                        channel.port2.onmessage = (event) => seen.push(event.data);
                        const payload = { n: 1 };
                        channel.port1.postMessage(payload);
                        payload.n = 2;
                        const synchronous = seen.length;
                        await tick();

                        // 2. Structured clone: the receiver holds the value
                        //    the object had at post time.
                        const cloned = seen.length === 1 ? seen[0].n : null;

                        // 3. A port that is neither started nor handled
                        //    queues; `start()` drains.
                        const queued = new MessageChannel();
                        let started = [];
                        queued.port1.postMessage("before-start");
                        await tick();
                        const beforeStart = started.length;
                        queued.port2.onmessage = (event) => started.push(event.data);
                        await tick();

                        // 4. Close: nothing arrives afterwards, and posting
                        //    to the closed port is silent.
                        const closing = new MessageChannel();
                        let afterClose = [];
                        closing.port2.onmessage = (event) => afterClose.push(event.data);
                        closing.port2.close();
                        let postThrew = false;
                        try {
                            closing.port1.postMessage("dropped");
                        } catch (_error) {
                            postThrew = true;
                        }
                        await tick();

                        // 5. The illegal constructor, the tag, and the
                        //    listener path (not just the handler attribute).
                        let ctorError = "no-throw";
                        try {
                            new MessagePort();
                        } catch (error) {
                            ctorError = { name: error.name, message: error.message };
                        }
                        const listened = new MessageChannel();
                        const viaListener = [];
                        listened.port2.addEventListener("message", (event) => viaListener.push(event.data));
                        listened.port1.postMessage("listener");
                        await tick();
                        // A listener alone does not activate a port: the spec
                        // puts that on `start()` and on the `onmessage`
                        // setter, so this is node's "you must call start()"
                        // rule, not a missing feature.
                        const listenerWithoutStart = viaListener.length;
                        listened.port2.start();
                        await tick();

                        return {
                            content: [{ type: "text", text: "ok" }],
                            details: {
                                synchronous,
                                cloned,
                                beforeStart,
                                started,
                                afterClose,
                                postThrew,
                                ctorError,
                                viaListener,
                                listenerWithoutStart,
                                tag: Object.prototype.toString.call(new MessageChannel().port1),
                                channelTag: Object.prototype.toString.call(new MessageChannel()),
                                isEventTarget: new MessageChannel().port1 instanceof EventTarget,
                                portNames: [channel.port1.constructor.name, channel.port2.constructor.name],
                            },
                        };
                    },
                });
            }
        "#,
    ));

    assert_eq!(
        details["synchronous"],
        json!(0),
        "delivery must not happen inside `postMessage`: {details}"
    );
    assert_eq!(
        details["cloned"],
        json!(1),
        "the receiver sees the value as it was at post time: {details}"
    );
    assert_eq!(
        details["beforeStart"],
        json!(0),
        "an unstarted port queues instead of dispatching: {details}"
    );
    assert_eq!(details["started"], json!(["before-start"]), "{details}");
    assert_eq!(
        details["afterClose"],
        json!([]),
        "a closed port drops what its peer posted: {details}"
    );
    assert_eq!(
        details["postThrew"],
        json!(false),
        "posting to a closed port is silent, as in node: {details}"
    );
    assert_eq!(
        details["ctorError"]["name"],
        json!("TypeError"),
        "{details}"
    );
    assert_eq!(
        details["ctorError"]["message"],
        json!("Illegal constructor"),
        "{details}"
    );
    assert_eq!(
        details["listenerWithoutStart"],
        json!(0),
        "a listener alone does not start the port: {details}"
    );
    assert_eq!(
        details["viaListener"],
        json!(["listener"]),
        "after `start()` the queued message reaches the listener: {details}"
    );
    assert_eq!(details["tag"], json!("[object MessagePort]"), "{details}");
    assert_eq!(
        details["channelTag"],
        json!("[object MessageChannel]"),
        "{details}"
    );
    assert_eq!(details["isEventTarget"], json!(true), "{details}");
    assert_eq!(
        details["portNames"],
        json!(["MessagePort", "MessagePort"]),
        "{details}"
    );
}

/// A port can be handed to the other side through the transfer list, which
/// is the shape `worker_threads` and every MCP transport use to move a
/// channel rather than copy it.
#[test]
fn a_port_is_transferred_rather_than_copied() {
    let details = rt().block_on(probe(
        "message_channel_transfer",
        r#"
            export default function (pi) {
                pi.registerTool({
                    name: "message_channel_transfer",
                    label: "message channel transfer",
                    description: "transfers a port",
                    parameters: { type: "object", properties: {} },
                    execute: async () => {
                        const tick = () => new Promise((resolve) => setTimeout(resolve, 5));
                        const outer = new MessageChannel();
                        const inner = new MessageChannel();

                        let receivedPorts = null;
                        outer.port2.onmessage = (event) => {
                            receivedPorts = event.ports;
                        };
                        inner.port1.onmessage = () => {};
                        outer.port1.postMessage({ hello: "ports" }, [inner.port2]);
                        await tick();

                        const transferred = receivedPorts !== null && receivedPorts.length === 1;
                        // The transferred port answers from its new home:
                        // posting on it reaches `inner.port1`, whose peer
                        // relationship survived the move.
                        let echoed = null;
                        inner.port1.onmessage = (event) => { echoed = event.data; };
                        if (transferred) receivedPorts[0].postMessage("from-the-far-side");
                        await tick();

                        // And the sender's copy is spent: posting on it goes
                        // nowhere, without throwing.
                        let emptyPorts = null;
                        {
                            const plain = new MessageChannel();
                            plain.port2.onmessage = (event) => { emptyPorts = event.ports; };
                            plain.port1.postMessage("no transfer");
                        }
                        await tick();

                        let senderPostThrew = false;
                        try {
                            inner.port2.postMessage("should-not-arrive");
                        } catch (_error) {
                            senderPostThrew = true;
                        }
                        await tick();

                        return {
                            content: [{ type: "text", text: "ok" }],
                            details: {
                                transferred,
                                echoed,
                                senderPostThrew,
                                emptyPorts,
                            },
                        };
                    },
                });
            }
        "#,
    ));

    assert_eq!(details["transferred"], json!(true), "{details}");
    assert_eq!(
        details["echoed"],
        json!("from-the-far-side"),
        "a transferred port still reaches its original peer: {details}"
    );
    assert_eq!(
        details["senderPostThrew"],
        json!(false),
        "the sender's spent copy is silent, as in node: {details}"
    );
    assert_eq!(
        details["emptyPorts"],
        json!([]),
        "an untransferred message carries an empty `ports`: {details}"
    );
}

/// The WebCrypto object model: the three classes, and the symmetric
/// operations the extension corpus actually reaches for.
///
/// The round trips alone would only prove self-consistency, so each
/// operation is cross-checked against `node:crypto`'s own primitive for the
/// same input — a MAC this host signs has to verify under `createHmac`, and
/// a key this host derives has to equal `pbkdf2Sync`'s bytes.
#[test]
fn webcrypto_classes_and_symmetric_operations_match_node() {
    let details = rt().block_on(probe(
        "webcrypto_model",
        r#"
            export default function (pi) {
                pi.registerTool({
                    name: "webcrypto_model",
                    label: "webcrypto model",
                    description: "exercises Crypto / SubtleCrypto / CryptoKey",
                    parameters: { type: "object", properties: {} },
                    execute: async () => {
                        const nodeCrypto = await import("node:crypto");
                        const enc = new TextEncoder();
                        const body = enc.encode("pi webcrypto " + "x".repeat(40));

                        // 1. Class identity.
                        const identity = {
                            cryptoIsCrypto: crypto instanceof Crypto,
                            subtleIsSubtle: crypto.subtle instanceof SubtleCrypto,
                            keysEmpty: Object.keys(crypto).length === 0,
                            subtleKeysEmpty: Object.keys(crypto.subtle).length === 0,
                            ctorError: (() => {
                                try { new Crypto(); return "no-throw"; }
                                catch (error) { return { name: error.name, message: error.message }; }
                            })(),
                            keyCtorError: (() => {
                                try { new CryptoKey(); return "no-throw"; }
                                catch (error) { return { name: error.name, message: error.message }; }
                            })(),
                        };

                        // 2. HMAC: sign here, verify with node:crypto's MAC.
                        const hmacKey = await crypto.subtle.generateKey(
                            { name: "HMAC", hash: "SHA-256" }, true, ["sign", "verify"],
                        );
                        const mac = new Uint8Array(await crypto.subtle.sign("HMAC", hmacKey, body));
                        const raw = new Uint8Array(await crypto.subtle.exportKey("raw", hmacKey));
                        const expected = new Uint8Array(nodeCrypto.createHmac("sha256", raw).update(body).digest());
                        let macEqual = mac.length === expected.length;
                        for (let i = 0; macEqual && i < mac.length; i++) {
                            if (mac[i] !== expected[i]) macEqual = false;
                        }
                        const verified = await crypto.subtle.verify("HMAC", hmacKey, mac, body);
                        const tampered = mac.slice();
                        tampered[0] ^= 0xff;
                        const rejected = await crypto.subtle.verify("HMAC", hmacKey, tampered, body);

                        // 3. AES-GCM through the stream-free path, then a
                        //    tampered ciphertext.
                        const aesKey = await crypto.subtle.importKey(
                            "raw",
                            nodeCrypto.randomBytes(32),
                            { name: "AES-GCM", length: 256 },
                            true,
                            ["encrypt", "decrypt"],
                        );
                        const iv = nodeCrypto.randomBytes(12);
                        const sealed = new Uint8Array(
                            await crypto.subtle.encrypt({ name: "AES-GCM", iv }, aesKey, body),
                        );
                        const opened = new Uint8Array(
                            await crypto.subtle.decrypt({ name: "AES-GCM", iv }, aesKey, sealed),
                        );
                        let gcmRoundTrip = opened.length === body.length;
                        for (let i = 0; gcmRoundTrip && i < opened.length; i++) {
                            if (opened[i] !== body[i]) gcmRoundTrip = false;
                        }
                        // The tag is the last 16 bytes, which is where the
                        // WebCrypto contract puts it.
                        const tagLength = sealed.length - body.length;
                        const broken = sealed.slice();
                        broken[0] ^= 0x01;
                        let tamperError = "no-throw";
                        try {
                            await crypto.subtle.decrypt({ name: "AES-GCM", iv }, aesKey, broken);
                        } catch (error) {
                            tamperError = { name: error.name };
                        }

                        // 4. AES-CBC keeps its own block contract: a
                        //    plaintext that is not a multiple of 16 is
                        //    PKCS#7-padded rather than rejected.
                        const cbcKey = await crypto.subtle.importKey(
                            "raw", nodeCrypto.randomBytes(16), { name: "AES-CBC", length: 128 }, true, ["encrypt", "decrypt"],
                        );
                        const cbcIv = nodeCrypto.randomBytes(16);
                        const cbcSealed = new Uint8Array(
                            await crypto.subtle.encrypt({ name: "AES-CBC", iv: cbcIv }, cbcKey, body),
                        );
                        const cbcOpened = new Uint8Array(
                            await crypto.subtle.decrypt({ name: "AES-CBC", iv: cbcIv }, cbcKey, cbcSealed),
                        );
                        let cbcRoundTrip = cbcOpened.length === body.length;
                        for (let i = 0; cbcRoundTrip && i < cbcOpened.length; i++) {
                            if (cbcOpened[i] !== body[i]) cbcRoundTrip = false;
                        }

                        // 5. Key descriptions, and the jwk/raw round trip.
                        const jwk = await crypto.subtle.exportKey("jwk", hmacKey);
                        const reimported = await crypto.subtle.importKey(
                            "jwk", jwk, { name: "HMAC", hash: "SHA-256" }, true, ["sign"],
                        );
                        const reimportedRaw = new Uint8Array(await crypto.subtle.exportKey("raw", reimported));
                        let jwkRoundTrip = reimportedRaw.length === raw.length;
                        for (let i = 0; jwkRoundTrip && i < raw.length; i++) {
                            if (reimportedRaw[i] !== raw[i]) jwkRoundTrip = false;
                        }

                        // 6. The two KDFs, checked against node:crypto's.
                        const baseKey = await crypto.subtle.importKey(
                            "raw", enc.encode("password"), { name: "PBKDF2" }, false, ["deriveBits"],
                        );
                        const derived = new Uint8Array(
                            await crypto.subtle.deriveBits(
                                { name: "PBKDF2", salt: enc.encode("salt"), iterations: 1000, hash: "SHA-256" },
                                baseKey,
                                256,
                            ),
                        );
                        const expectedPkcs = new Uint8Array(
                            nodeCrypto.pbkdf2Sync("password", "salt", 1000, 32, "sha256"),
                        );
                        let pbkdf2Equal = derived.length === expectedPkcs.length;
                        for (let i = 0; pbkdf2Equal && i < derived.length; i++) {
                            if (derived[i] !== expectedPkcs[i]) pbkdf2Equal = false;
                        }
                        const hkdfBase = await crypto.subtle.importKey(
                            "raw", enc.encode("ikm-bytes"), { name: "HKDF" }, false, ["deriveBits"],
                        );
                        const hkdfBits = new Uint8Array(
                            await crypto.subtle.deriveBits(
                                { name: "HKDF", hash: "SHA-256", salt: enc.encode("salt"), info: enc.encode("info") },
                                hkdfBase,
                                128,
                            ),
                        );
                        const expectedHkdf = new Uint8Array(
                            nodeCrypto.hkdfSync("sha256", "ikm-bytes", "salt", "info", 16),
                        );
                        let hkdfEqual = hkdfBits.length === expectedHkdf.length;
                        for (let i = 0; hkdfEqual && i < hkdfBits.length; i++) {
                            if (hkdfBits[i] !== expectedHkdf[i]) hkdfEqual = false;
                        }

                        // 7. The refusals: an unknown algorithm, an
                        //    asymmetric format, and a key used outside its
                        //    declared usages.
                        const unknownAlgorithm = await (async () => {
                            try {
                                await crypto.subtle.importKey("raw", enc.encode("k"), { name: "RC4" }, true, ["encrypt"]);
                                return "no-throw";
                            } catch (error) { return { name: error.name }; }
                        })();
                        const spki = await (async () => {
                            try {
                                await crypto.subtle.importKey("spki", enc.encode("k"), { name: "HMAC", hash: "SHA-256" }, true, ["sign"]);
                                return "no-throw";
                            } catch (error) { return { name: error.name }; }
                        })();
                        const badUsage = await (async () => {
                            try {
                                await crypto.subtle.encrypt({ name: "AES-GCM", iv }, hmacKey, body);
                                return "no-throw";
                            } catch (error) { return { name: error.name }; }
                        })();

                        return {
                            content: [{ type: "text", text: "ok" }],
                            details: {
                                identity,
                                macEqual,
                                macLength: mac.length,
                                verified,
                                rejected,
                                gcmRoundTrip,
                                tagLength,
                                tamperError,
                                cbcRoundTrip,
                                cbcPadding: cbcSealed.length - body.length,
                                keyShape: {
                                    keys: Object.keys(hmacKey).length,
                                    type: hmacKey.type,
                                    extractable: hmacKey.extractable,
                                    algorithm: hmacKey.algorithm,
                                    usages: hmacKey.usages,
                                    isCryptoKey: hmacKey instanceof CryptoKey,
                                    tag: Object.prototype.toString.call(hmacKey),
                                },
                                jwkKty: jwk.kty,
                                jwkRoundTrip,
                                pbkdf2Equal,
                                hkdfEqual,
                                unknownAlgorithm,
                                spki,
                                badUsage,
                            },
                        };
                    },
                });
            }
        "#,
    ));

    assert_eq!(
        details["identity"]["cryptoIsCrypto"],
        json!(true),
        "{details}"
    );
    assert_eq!(
        details["identity"]["subtleIsSubtle"],
        json!(true),
        "{details}"
    );
    assert_eq!(details["identity"]["keysEmpty"], json!(true), "{details}");
    assert_eq!(
        details["identity"]["subtleKeysEmpty"],
        json!(true),
        "{details}"
    );
    assert_eq!(
        details["identity"]["ctorError"],
        json!({"name": "TypeError", "message": "Illegal constructor"}),
        "{details}"
    );
    assert_eq!(
        details["identity"]["keyCtorError"],
        json!({"name": "TypeError", "message": "Illegal constructor"}),
        "{details}"
    );

    assert_eq!(
        details["macEqual"],
        json!(true),
        "HMAC must equal createHmac: {details}"
    );
    assert_eq!(details["macLength"], json!(32), "{details}");
    assert_eq!(details["verified"], json!(true), "{details}");
    assert_eq!(details["rejected"], json!(false), "{details}");

    assert_eq!(details["gcmRoundTrip"], json!(true), "{details}");
    assert_eq!(
        details["tagLength"],
        json!(16),
        "the GCM tag is appended to the ciphertext: {details}"
    );
    assert_eq!(
        details["tamperError"]["name"],
        json!("OperationError"),
        "a bad tag is WebCrypto's OperationError: {details}"
    );
    assert_eq!(details["cbcRoundTrip"], json!(true), "{details}");
    // The body is 53 bytes ("pi webcrypto " + 40), so PKCS#7 adds 11 to
    // reach the next 16-byte block — the padding is what makes CBC
    // round-trip a body that is not block-aligned at all.
    assert_eq!(
        details["cbcPadding"],
        json!(11),
        "a 53-byte body pads to the next block: {details}"
    );

    assert_eq!(details["keyShape"]["keys"], json!(0), "{details}");
    assert_eq!(details["keyShape"]["type"], json!("secret"), "{details}");
    assert_eq!(details["keyShape"]["extractable"], json!(true), "{details}");
    assert_eq!(details["keyShape"]["isCryptoKey"], json!(true), "{details}");
    assert_eq!(
        details["keyShape"]["tag"],
        json!("[object CryptoKey]"),
        "{details}"
    );
    assert_eq!(
        details["keyShape"]["algorithm"],
        json!({"name": "HMAC", "hash": {"name": "SHA-256"}}),
        "{details}"
    );
    assert_eq!(
        details["keyShape"]["usages"],
        json!(["sign", "verify"]),
        "{details}"
    );
    assert_eq!(details["jwkKty"], json!("oct"), "{details}");
    assert_eq!(details["jwkRoundTrip"], json!(true), "{details}");

    assert_eq!(
        details["pbkdf2Equal"],
        json!(true),
        "deriveBits must equal pbkdf2Sync: {details}"
    );
    assert_eq!(
        details["hkdfEqual"],
        json!(true),
        "deriveBits must equal hkdfSync: {details}"
    );

    assert_eq!(
        details["unknownAlgorithm"]["name"],
        json!("NotSupportedError"),
        "{details}"
    );
    assert_eq!(
        details["spki"]["name"],
        json!("NotSupportedError"),
        "{details}"
    );
    assert_eq!(
        details["badUsage"]["name"],
        json!("InvalidAccessError"),
        "{details}"
    );
}
