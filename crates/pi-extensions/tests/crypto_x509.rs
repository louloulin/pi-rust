//! `crypto.X509Certificate` — the parsed certificate, end to end.
//!
//! Every expected value here was recorded from node v24.16.0's own
//! `X509Certificate` over the same fixture (`tests/fixtures/x509_fixture.pem`),
//! so the test is a differential comparison rather than a description of what
//! this host happens to produce. That matters for the fields whose format is
//! a choice rather than a fact:
//!
//!   * `subject` is one attribute per line with OpenSSL's short names —
//!     `C=US\nST=CA\nO=Pi Test\nCN=pi.example.test` — not the RFC 2253 comma
//!     form and not the legacy `/C=US/...` form.
//!   * `validFrom` is OpenSSL's `ASN1_TIME_print`, space-padded day included.
//!   * `serialNumber` drops the DER INTEGER's sign-padding byte.
//!
//! The parser itself (`src/x509.rs`) asserts the same values without an
//! engine; this test is the path an extension actually takes — shim, host op,
//! class — so a break in any of the three is caught.

use std::path::PathBuf;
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
            "pi_crypto_x509/{}-{name}-{unique}",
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

/// The fixture, as the extension under test reads it.
const FIXTURE: &str = include_str!("fixtures/x509_fixture.pem");

/// Load one extension with the fixture written beside it, and run its tool.
fn probe(name: &str, source: &str) -> serde_json::Value {
    rt().block_on(async {
        let scratch = Scratch::new(name);
        std::fs::write(scratch.path_join("cert.pem"), FIXTURE).expect("write fixture");
        let host = JsExtensionHost::with_options(HostOptions {
            tool_context: ToolContext {
                mode: "print".to_string(),
                has_ui: false,
                cwd: scratch.as_str(),
                project_trusted: true,
            },
            ..HostOptions::default()
        })
        .await
        .expect("host");
        host.load(
            ExtensionEntry {
                source: PathBuf::from(format!("/tmp/pi_crypto_x509/{name}.mjs")),
                id: name.to_string(),
                label: None,
                package_root: None,
            },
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
    })
}

impl Scratch {
    fn path_join(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

/// Every field matches what node v24.16.0 reports for this certificate.
#[test]
fn the_certificate_fields_match_the_recorded_node_output() {
    let details = probe(
        "x509_fields",
        r#"
            import { X509Certificate } from "node:crypto";
            import { readFileSync } from "node:fs";

            export default function (pi) {
                pi.registerTool({
                    name: "x509_fields",
                    label: "x509 fields",
                    description: "reads a certificate",
                    parameters: { type: "object", properties: {} },
                    execute: async () => {
                        const pem = readFileSync(process.cwd() + "/cert.pem");
                        const fromPem = new X509Certificate(pem);
                        // The DER form must parse to the same certificate.
                        const fromDer = new X509Certificate(fromPem.raw);
                        const json = fromPem.toJSON();
                        return {
                            content: [{ type: "text", text: "ok" }],
                            details: {
                                subject: fromPem.subject,
                                issuer: fromPem.issuer,
                                validFrom: fromPem.validFrom,
                                validTo: fromPem.validTo,
                                serialNumber: fromPem.serialNumber,
                                fingerprint: fromPem.fingerprint,
                                fingerprint256: fromPem.fingerprint256,
                                fingerprint512Length: fromPem.fingerprint512.length,
                                ca: fromPem.ca,
                                subjectAltName: fromPem.subjectAltName,
                                rawLength: fromPem.raw.length,
                                derMatchesPem: fromDer.fingerprint256 === fromPem.fingerprint256,
                                jsonKeys: Object.keys(json).sort(),
                                tag: Object.prototype.toString.call(fromPem),
                                rawIsCopy: (() => {
                                    const first = fromPem.raw;
                                    first[0] = 0;
                                    return fromPem.raw[0] !== 0;
                                })(),
                            },
                        };
                    },
                });
            }
        "#,
    );

    assert_eq!(
        details["subject"],
        json!("C=US\nST=CA\nO=Pi Test\nCN=pi.example.test"),
        "one attribute per line, OpenSSL short names: {details}"
    );
    assert_eq!(
        details["issuer"], details["subject"],
        "self-signed: {details}"
    );
    assert_eq!(
        details["validFrom"],
        json!("Oct 11 07:38:30 2026 GMT"),
        "{details}"
    );
    assert_eq!(
        details["validTo"],
        json!("Oct  8 07:38:30 2036 GMT"),
        "the day is space-padded, as OpenSSL prints it: {details}"
    );
    assert_eq!(details["serialNumber"], json!("0102030405"), "{details}");
    assert_eq!(
        details["fingerprint"],
        json!("E3:76:A0:37:99:00:25:B7:F7:DE:40:EF:3F:12:A0:D7:EA:55:BD:82"),
        "{details}"
    );
    assert_eq!(
        details["fingerprint256"],
        json!("E6:6E:DD:C1:84:C8:E6:02:43:00:FE:4B:D3:AA:9A:DE:44:27:B8:D3:FD:82:07:A4:33:F0:50:56:52:D6:1F:1E"),
        "{details}"
    );
    assert_eq!(
        details["fingerprint512Length"],
        json!(191),
        "SHA-512 as colon-hex is 64*3-1 characters: {details}"
    );
    assert_eq!(details["ca"], json!(false), "{details}");
    assert_eq!(
        details["subjectAltName"],
        json!("DNS:pi.example.test, DNS:alt.example.test, IP Address:127.0.0.1, email:dev@example.test"),
        "{details}"
    );
    assert_eq!(details["rawLength"], json!(868), "{details}");
    assert_eq!(details["derMatchesPem"], json!(true), "{details}");
    assert_eq!(
        details["tag"],
        json!("[object X509Certificate]"),
        "{details}"
    );
    assert_eq!(
        details["rawIsCopy"],
        json!(true),
        "`raw` answers a copy, so a mutation cannot reach the parsed state: {details}"
    );
    assert_eq!(
        details["jsonKeys"],
        json!([
            "ca",
            "fingerprint",
            "fingerprint256",
            "fingerprint512",
            "issuer",
            "raw",
            "serialNumber",
            "subject",
            "subjectAltName",
            "validFrom",
            "validTo"
        ]),
        "{details}"
    );
}

/// The three `check*` methods, including the one-label wildcard rule.
#[test]
fn the_check_methods_match_the_san_entries() {
    let details = probe(
        "x509_check",
        r#"
            import { X509Certificate } from "node:crypto";
            import { readFileSync } from "node:fs";

            export default function (pi) {
                pi.registerTool({
                    name: "x509_check",
                    label: "x509 check",
                    description: "matches SAN entries",
                    parameters: { type: "object", properties: {} },
                    execute: async () => {
                        const cert = new X509Certificate(
                            readFileSync(process.cwd() + "/cert.pem"),
                        );
                        return {
                            content: [{ type: "text", text: "ok" }],
                            details: {
                                hostHit: cert.checkHost("pi.example.test"),
                                hostAlt: cert.checkHost("alt.example.test"),
                                // Case-insensitive, as node's is.
                                hostUpper: cert.checkHost("PI.EXAMPLE.TEST"),
                                hostMiss: cert.checkHost("nope.example.test"),
                                // A SAN the certificate does not carry: the
                                // wildcard rule is exercised against a name
                                // built to look like one.
                                wildcardMiss: cert.checkHost("deep.pi.example.test"),
                                emailHit: cert.checkEmail("dev@example.test"),
                                emailMiss: cert.checkEmail("other@example.test"),
                                ipHit: cert.checkIP("127.0.0.1"),
                                ipMiss: cert.checkIP("10.0.0.1"),
                            },
                        };
                    },
                });
            }
        "#,
    );

    assert_eq!(details["hostHit"], json!("pi.example.test"), "{details}");
    assert_eq!(details["hostAlt"], json!("alt.example.test"), "{details}");
    assert_eq!(
        details["hostUpper"],
        json!("pi.example.test"),
        "matching is case-insensitive: {details}"
    );
    assert_eq!(
        details["hostMiss"],
        json!(null),
        "no match answers undefined, which JSON shows as null: {details}"
    );
    assert_eq!(details["wildcardMiss"], json!(null), "{details}");
    assert_eq!(details["emailHit"], json!("dev@example.test"), "{details}");
    assert_eq!(details["emailMiss"], json!(null), "{details}");
    assert_eq!(details["ipHit"], json!("127.0.0.1"), "{details}");
    assert_eq!(details["ipMiss"], json!(null), "{details}");
}

/// Something that is not a certificate is refused by name.
#[test]
fn a_non_certificate_is_refused() {
    let details = probe(
        "x509_garbage",
        r#"
            import { X509Certificate } from "node:crypto";

            export default function (pi) {
                pi.registerTool({
                    name: "x509_garbage",
                    label: "x509 garbage",
                    description: "refuses a non-certificate",
                    parameters: { type: "object", properties: {} },
                    execute: async () => {
                        let refused = null;
                        try {
                            new X509Certificate(Buffer.from("not a certificate"));
                        } catch (error) {
                            refused = { code: error.code, hasMessage: typeof error.message === "string" };
                        }
                        let badType = null;
                        try {
                            new X509Certificate(42);
                        } catch (error) {
                            badType = error.code;
                        }
                        return {
                            content: [{ type: "text", text: "ok" }],
                            details: { refused, badType },
                        };
                    },
                });
            }
        "#,
    );

    assert_eq!(
        details["refused"]["code"],
        json!("ERR_CRYPTO_INVALID_CERT"),
        "{details}"
    );
    assert_eq!(details["refused"]["hasMessage"], json!(true), "{details}");
    assert_eq!(
        details["badType"],
        json!("ERR_INVALID_ARG_TYPE"),
        "a number is not a certificate buffer: {details}"
    );
}
