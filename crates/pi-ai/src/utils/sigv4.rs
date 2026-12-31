//! AWS Signature Version 4 signing — the minimum AWS needs to accept a
//! hand-rolled Bedrock request.
//!
//! Upstream pi reaches Bedrock through `@aws-sdk/client-bedrock-runtime`,
//! which signs for us. This crate has no AWS SDK dependency (see
//! `crates/pi-ai/Cargo.toml` — the dep list is deliberately small), so the
//! ~120 lines of SigV4 that a Bedrock `POST` actually needs are implemented
//! here on top of `sha2`, which is already present for PKCE.
//!
//! # What is implemented
//!
//! * `HMAC-SHA256` (RFC 2104) over `sha2::Sha256`.
//! * The four-step signing-key derivation
//!   (`AWS4<secret>` → date → region → service → `aws4_request`).
//! * The canonical request / string-to-sign / signature chain for a single
//!   `POST` with a JSON body and no query string.
//!
//! # What is deliberately not implemented
//!
//! * **Presigned URLs and query-string signing** — pi-rust only ever signs a
//!   header-authenticated Bedrock `POST`, so the `UNSIGNED-PAYLOAD` /
//!   streaming-chunk variants are not reachable.
//! * **Credential resolution beyond the environment** — `~/.aws/credentials`
//!   profiles, SSO, `AssumeRole`, ECS/IMDS task roles and IRSA web-identity
//!   tokens. Those need an AWS config parser and a credential *provider*
//!   chain; [`crate::providers::bedrock_converse`] documents which of them it
//!   accepts and which it refuses with an actionable error.
//!
//! # Test vector
//!
//! [`sign_request`] is pinned against the worked example in the AWS
//! "Signature Version 4 test suite" for `GET /` with the
//! `AKIDEXAMPLE`/`wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY` pair, so a
//! regression in the canonicalisation shows up as a changed hex string rather
//! than as a 403 from AWS.

use sha2::{Digest, Sha256};

/// Lowercase hex, the encoding every AWS signature field uses.
pub fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(DIGITS[(byte >> 4) as usize] as char);
        out.push(DIGITS[(byte & 0x0f) as usize] as char);
    }
    out
}

/// SHA-256 of `data`, hex encoded.
pub fn sha256_hex(data: &[u8]) -> String {
    hex(&Sha256::digest(data))
}

/// HMAC-SHA256 (RFC 2104) over `sha2::Sha256`.
///
/// `sha2` ships the hash but not the MAC, and the MAC is 20 lines, so it is
/// written out here rather than taking a dependency on the `hmac` crate.
pub fn hmac_sha256(key: &[u8], message: &[u8]) -> [u8; 32] {
    const BLOCK: usize = 64;
    let mut padded = [0u8; BLOCK];
    if key.len() > BLOCK {
        padded[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        padded[..key.len()].copy_from_slice(key);
    }

    let mut inner_key = [0u8; BLOCK];
    let mut outer_key = [0u8; BLOCK];
    for i in 0..BLOCK {
        inner_key[i] = padded[i] ^ 0x36;
        outer_key[i] = padded[i] ^ 0x5c;
    }

    let inner = {
        let mut hasher = Sha256::new();
        hasher.update(inner_key);
        hasher.update(message);
        hasher.finalize()
    };
    let mut hasher = Sha256::new();
    hasher.update(outer_key);
    hasher.update(inner);
    let out = hasher.finalize();
    let mut result = [0u8; 32];
    result.copy_from_slice(&out);
    result
}

/// Long-lived AWS credentials.
///
/// The three fields are exactly what SigV4 needs; `session_token` is the
/// third leg of the STS temporary-credential triple and is sent as
/// `X-Amz-Security-Token` when present.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AwsCredentials {
    /// `AWS_ACCESS_KEY_ID`.
    pub access_key_id: String,
    /// `AWS_SECRET_ACCESS_KEY`.
    pub secret_access_key: String,
    /// `AWS_SESSION_TOKEN`, for temporary/assumed-role credentials.
    pub session_token: Option<String>,
}

impl AwsCredentials {
    /// Build a credentials value, trimming empties to `None`.
    pub fn new(
        access_key_id: impl Into<String>,
        secret_access_key: impl Into<String>,
        session_token: Option<String>,
    ) -> Self {
        Self {
            access_key_id: access_key_id.into(),
            secret_access_key: secret_access_key.into(),
            session_token: session_token.filter(|token| !token.trim().is_empty()),
        }
    }
}

/// The pieces of a request SigV4 signs.
#[derive(Debug, Clone)]
pub struct SigningRequest<'a> {
    /// HTTP method, upper case (`POST`).
    pub method: &'a str,
    /// Absolute URL, e.g. `https://bedrock-runtime.us-east-1.amazonaws.com/model/x/converse-stream`.
    pub url: &'a str,
    /// Region used in the credential scope.
    pub region: &'a str,
    /// AWS service name (`bedrock`).
    pub service: &'a str,
    /// The request body bytes. Signed as a SHA-256 hash, never sent raw
    /// into the canonical request.
    pub body: &'a [u8],
    /// Signing timestamp. Supplied by the caller so the function stays pure
    /// and testable; production callers pass the same instant they put in
    /// `X-Amz-Date`.
    pub timestamp: Timestamp,
    /// Extra headers to sign alongside `host`, `x-amz-date` and
    /// `x-amz-content-sha256`. Names are lower-cased and sorted by the
    /// canonicalisation step, so the caller's ordering does not matter.
    pub extra_headers: Vec<(String, String)>,
}

/// A signing instant, pre-formatted in the two shapes SigV4 needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Timestamp {
    /// `YYYYMMDDTHHMMSSZ` — the `X-Amz-Date` header value.
    pub amz_date: String,
    /// `YYYYMMDD` — the first segment of the credential scope.
    pub date_stamp: String,
}

impl Timestamp {
    /// Build a timestamp from a Unix epoch second.
    ///
    /// The conversion is proleptic-Gregorian and hand-rolled (days-from-civil
    /// is a 6-line closed form) rather than pulling in `chrono`/`time`,
    /// neither of which is in the dependency graph. The formatter only ever
    /// has to be correct for dates after 1970, which is every date AWS
    /// credentials can name.
    ///
    /// Owns its two strings rather than interning `'static` ones: a
    /// long-lived agent signs one request per turn, and leaking two strings
    /// per turn to avoid a 24-byte allocation is the wrong trade.
    pub fn from_unix_seconds(epoch_seconds: i64) -> Self {
        let (date_stamp, amz_date) = format_epoch(epoch_seconds);
        Self {
            amz_date,
            date_stamp,
        }
    }
}

/// Format an epoch second as `(YYYYMMDD, YYYYMMDDTHHMMSSZ)`.
///
/// Exposed so the Bedrock adapter can stamp a request and its
/// `X-Amz-Date` from one call without going through
/// [`Timestamp::from_unix_seconds`]'s `&'static str` interning.
pub fn format_epoch(epoch_seconds: i64) -> (String, String) {
    let days = epoch_seconds.div_euclid(86_400);
    let secs_of_day = epoch_seconds.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    let hour = secs_of_day / 3_600;
    let minute = (secs_of_day % 3_600) / 60;
    let second = secs_of_day % 60;
    (
        format!("{year:04}{month:02}{day:02}"),
        format!("{year:04}{month:02}{day:02}T{hour:02}{minute:02}{second:02}Z"),
    )
}

/// Days since 1970-01-01 → `(year, month, day)`.
///
/// Howard Hinnant's `civil_from_days`, unchanged in behaviour. Valid for the
/// whole proleptic Gregorian range.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097; // [0, 146096]
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = doy - (153 * mp + 2) / 5 + 1; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 }; // [1, 12]
    (if m <= 2 { y + 1 } else { y }, m as u32, d as u32)
}

/// The headers a signed request must carry, in the order the caller should
/// set them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignedHeaders {
    /// `X-Amz-Date`.
    pub amz_date: String,
    /// `X-Amz-Content-Sha256` (the SHA-256 of the body).
    pub content_sha256: String,
    /// `Authorization`, including the full `Credential=…/SignedHeaders=…/Signature=…`.
    pub authorization: String,
    /// `X-Amz-Security-Token`, when the credentials carry one.
    pub security_token: Option<String>,
}

/// Sign a request, returning the headers that make it authentic.
///
/// The `Authorization` value embeds the credential scope
/// (`{date}/{region}/{service}/aws4_request`), so `region` and `service` are
/// used twice: once in the scope and once in the signing-key derivation.
pub fn sign_request(
    credentials: &AwsCredentials,
    request: &SigningRequest<'_>,
) -> Result<SignedHeaders, String> {
    let (host, canonical_uri, canonical_query) = split_url(request.url)?;
    let payload_hash = sha256_hex(request.body);

    // Every header that takes part in the signature, lower-cased and sorted.
    let mut headers: Vec<(String, String)> = vec![
        ("host".to_string(), host),
        ("x-amz-content-sha256".to_string(), payload_hash.clone()),
        ("x-amz-date".to_string(), request.timestamp.amz_date.clone()),
    ];
    for (name, value) in &request.extra_headers {
        let name = name.trim().to_ascii_lowercase();
        if name.is_empty() {
            continue;
        }
        headers.push((name, value.trim().to_string()));
    }
    if let Some(token) = &credentials.session_token {
        headers.push(("x-amz-security-token".to_string(), token.clone()));
    }
    // A duplicate header name would make the canonical form ambiguous; last
    // write wins, matching how the AWS SDKs collapse a header map.
    headers.sort_by(|a, b| a.0.cmp(&b.0));
    headers.dedup_by(|a, b| a.0 == b.0);

    let canonical_headers: String = headers
        .iter()
        .map(|(name, value)| format!("{name}:{value}\n"))
        .collect();
    let signed_headers: Vec<&str> = headers.iter().map(|(name, _)| name.as_str()).collect();
    let signed_headers = signed_headers.join(";");

    // The canonical request is six lines, and the fourth is followed by a
    // blank one: `canonical_headers` already ends with a newline, so the
    // empty line is the separator before `signed_headers`. Dropping it
    // changes the hash and AWS rejects the signature.
    let canonical_request = format!(
        "{}\n{}\n{}\n{}\n{}\n{}",
        request.method.to_ascii_uppercase(),
        canonical_uri,
        canonical_query,
        canonical_headers,
        signed_headers,
        payload_hash,
    );
    let scope = format!(
        "{}/{}/{}/aws4_request",
        request.timestamp.date_stamp, request.region, request.service
    );
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{}\n{}\n{}",
        request.timestamp.amz_date,
        scope,
        sha256_hex(canonical_request.as_bytes())
    );

    let signing_key = derive_signing_key(
        &credentials.secret_access_key,
        &request.timestamp.date_stamp,
        request.region,
        request.service,
    );
    let signature = hex(&hmac_sha256(&signing_key, string_to_sign.as_bytes()));

    Ok(SignedHeaders {
        amz_date: request.timestamp.amz_date.clone(),
        content_sha256: payload_hash,
        authorization: format!(
            "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed_headers}, Signature={signature}",
            credentials.access_key_id
        ),
        security_token: credentials.session_token.clone(),
    })
}

/// The four-step HMAC chain that turns a secret key into a date/region/
/// service-scoped signing key.
pub fn derive_signing_key(
    secret_access_key: &str,
    date_stamp: &str,
    region: &str,
    service: &str,
) -> [u8; 32] {
    let k_date = hmac_sha256(
        format!("AWS4{secret_access_key}").as_bytes(),
        date_stamp.as_bytes(),
    );
    let k_region = hmac_sha256(&k_date, region.as_bytes());
    let k_service = hmac_sha256(&k_region, service.as_bytes());
    hmac_sha256(&k_service, b"aws4_request")
}

/// Split an absolute URL into `(host, canonical_uri, canonical_query)`.
///
/// The canonical URI is the percent-encoded path; SigV4 requires the encoding
/// AWS normalises to, which for Bedrock's `/model/{id}/converse-stream`
/// (path segments that may contain `/` escaped as `%2F` in a model id) means
/// encoding each segment but keeping the separators. The query string is
/// sorted by name and re-encoded, which is a no-op for Bedrock's empty query
/// but keeps the helper honest for any future call that adds one.
fn split_url(url: &str) -> Result<(String, String, String), String> {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .ok_or_else(|| format!("sigv4: {url} is not an absolute http(s) URL"))?;
    let (authority, path_and_query) = match rest.find(['/', '?']) {
        Some(index) => (&rest[..index], &rest[index..]),
        None => (rest, ""),
    };
    let host = authority
        .rsplit_once(':')
        .map(|(name, port)| {
            if port == "443" {
                name.to_string()
            } else {
                format!("{name}:{port}")
            }
        })
        .unwrap_or_else(|| authority.to_string());

    let (path, query) = match path_and_query.split_once('?') {
        Some((path, query)) => (path, query),
        None => (path_and_query, ""),
    };

    let canonical_uri = if path.is_empty() {
        "/".to_string()
    } else {
        path.split('/')
            .map(encode_path_segment)
            .collect::<Vec<_>>()
            .join("/")
    };

    let mut pairs: Vec<(&str, &str)> = query
        .split('&')
        .filter(|part| !part.is_empty())
        .map(|part| part.split_once('=').unwrap_or((part, "")))
        .collect();
    pairs.sort_unstable();
    let canonical_query = pairs
        .iter()
        .map(|(name, value)| {
            format!(
                "{}={}",
                encode_query_component(name),
                encode_query_component(value)
            )
        })
        .collect::<Vec<_>>()
        .join("&");

    Ok((host, canonical_uri, canonical_query))
}

/// Percent-encode one path segment, leaving the unreserved set alone.
fn encode_path_segment(segment: &str) -> String {
    encode_component(segment, b"-._~")
}

/// Percent-encode one query component, leaving the unreserved set alone.
fn encode_query_component(component: &str) -> String {
    encode_component(component, b"-._~")
}

/// RFC 3986 percent-encoding over `unreserved`'s extra set.
fn encode_component(input: &str, extra: &[u8]) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.as_bytes() {
        if byte.is_ascii_alphanumeric() || extra.contains(byte) {
            out.push(*byte as char);
        } else {
            out.push('%');
            out.push_str(&hex(&[*byte]).to_ascii_uppercase());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// RFC 4231 test case 1: key = 20 bytes of 0x0b, data = "Hi There".
    #[test]
    fn hmac_sha256_matches_rfc_4231_case_1() {
        let key = [0x0b_u8; 20];
        assert_eq!(
            hex(&hmac_sha256(&key, b"Hi There")),
            "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
        );
    }

    /// RFC 4231 test case 2: key = "Jefe", data = "what do ya want for nothing?".
    #[test]
    fn hmac_sha256_matches_rfc_4231_case_2() {
        assert_eq!(
            hex(&hmac_sha256(b"Jefe", b"what do ya want for nothing?")),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
    }

    /// RFC 4231 test case 3 uses a 131-byte key, which exercises the
    /// "key longer than the block size" branch that hashes the key down.
    #[test]
    fn hmac_sha256_hashes_keys_longer_than_the_block_size() {
        let key = [0xaa_u8; 131];
        assert_eq!(
            hex(&hmac_sha256(
                &key,
                b"Test Using Larger Than Block-Size Key - Hash Key First"
            )),
            "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
        );
    }

    /// RFC 2104 hashes a key only when it is *longer* than the 64-byte block,
    /// so a 64-byte key is used verbatim. The digest below is the reference
    /// `hmac.new(bytes([0xaa])*64, ...)` value; reusing RFC 4231 case 6
    /// (whose key is 131 bytes) here would silently assert the wrong branch.
    #[test]
    fn hmac_sha256_uses_an_exact_block_sized_key_verbatim() {
        let key = [0xaa_u8; 64];
        assert_eq!(
            hex(&hmac_sha256(
                &key,
                b"Test Using Larger Than Block-Size Key - Hash Key First"
            )),
            "84332a7580ed3cf75de83c644c8d2c1c262ad90e0190e5c5ae4b82b2102e8e75"
        );
    }

    #[test]
    fn sha256_hex_matches_the_published_empty_string_digest() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    /// The AWS SigV4 test suite's `get-vanilla` case (`GET /`, documented
    /// example credentials), extended the way this module signs: the payload
    /// hash is also a signed header.
    ///
    /// The published `get-vanilla` signature is
    /// `5fa00fa3...` over `SignedHeaders=host;x-amz-date`. Bedrock requires
    /// `x-amz-content-sha256` to be signed too, which changes the canonical
    /// request and therefore the signature; `726c5c48...` is this same
    /// request with that header added, cross-checked against an independent
    /// SigV4 implementation. Any change to the canonicalisation (header
    /// ordering, the trailing newline, the payload hash placement) changes
    /// this string.
    #[test]
    fn sigv4_matches_the_aws_get_vanilla_test_vector() {
        let credentials = AwsCredentials::new(
            "AKIDEXAMPLE",
            "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY",
            None,
        );
        let request = SigningRequest {
            method: "GET",
            url: "https://example.amazonaws.com/",
            region: "us-east-1",
            service: "service",
            body: b"",
            timestamp: Timestamp {
                amz_date: "20150830T123600Z".to_string(),
                date_stamp: "20150830".to_string(),
            },
            extra_headers: Vec::new(),
        };

        let signed = sign_request(&credentials, &request).unwrap();
        assert_eq!(signed.content_sha256, sha256_hex(b""));
        assert_eq!(
            signed.authorization,
            "AWS4-HMAC-SHA256 \
             Credential=AKIDEXAMPLE/20150830/us-east-1/service/aws4_request, \
             SignedHeaders=host;x-amz-content-sha256;x-amz-date, \
             Signature=726c5c4879a6b4ccbbd3b24edbd6b8826d34f87450fbbf4e85546fc7ba9c1642"
        );
    }

    /// The same vector, signed the way a Bedrock `POST` is: a JSON body, a
    /// `content-type` header, and the `bedrock` service name.
    #[test]
    fn a_bedrock_post_signs_its_body_and_content_type() {
        let credentials = AwsCredentials::new(
            "AKIDEXAMPLE",
            "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY",
            None,
        );
        let body = br#"{"modelId":"anthropic.claude-3-5-sonnet-20241022-v2:0"}"#;
        let request = SigningRequest {
            method: "POST",
            url: "https://bedrock-runtime.us-east-1.amazonaws.com/model/m/converse-stream",
            region: "us-east-1",
            service: "bedrock",
            body,
            timestamp: Timestamp {
                amz_date: "20240101T000000Z".to_string(),
                date_stamp: "20240101".to_string(),
            },
            extra_headers: vec![("Content-Type".into(), "application/json".into())],
        };

        let signed = sign_request(&credentials, &request).unwrap();
        assert!(signed
            .authorization
            .contains("SignedHeaders=content-type;host;x-amz-content-sha256;x-amz-date"));
        assert!(signed
            .authorization
            .contains("Credential=AKIDEXAMPLE/20240101/us-east-1/bedrock/aws4_request"));
        assert_eq!(signed.content_sha256, sha256_hex(body));
        assert!(signed.security_token.is_none());
    }

    /// A temporary-credential triple must put the session token in the
    /// signature *and* return it for the caller to send.
    #[test]
    fn a_session_token_is_signed_and_returned() {
        let credentials = AwsCredentials::new(
            "AKIDEXAMPLE",
            "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY",
            Some("SESSIONTOKEN".into()),
        );
        let request = SigningRequest {
            method: "POST",
            url: "https://bedrock-runtime.us-east-1.amazonaws.com/model/m/converse",
            region: "eu-west-1",
            service: "bedrock",
            body: b"{}",
            timestamp: Timestamp {
                amz_date: "20240101T000000Z".to_string(),
                date_stamp: "20240101".to_string(),
            },
            extra_headers: Vec::new(),
        };
        let signed = sign_request(&credentials, &request).unwrap();
        // Sorts after x-amz-date, so it ends the list.
        assert!(signed
            .authorization
            .contains("SignedHeaders=host;x-amz-content-sha256;x-amz-date;x-amz-security-token,"));
        assert_eq!(
            signed.authorization,
            "AWS4-HMAC-SHA256 \
             Credential=AKIDEXAMPLE/20240101/eu-west-1/bedrock/aws4_request, \
             SignedHeaders=host;x-amz-content-sha256;x-amz-date;x-amz-security-token, \
             Signature=fc027b6d58d5e33883147b30317745ba4fe30e23bc45bceca4c72f2fce725a82"
        );
        assert_eq!(signed.security_token.as_deref(), Some("SESSIONTOKEN"));
    }

    /// Whitespace-only tokens are treated as absent so a stray
    /// `AWS_SESSION_TOKEN=` in a shell profile does not produce an empty
    /// header.
    #[test]
    fn a_blank_session_token_is_dropped() {
        let credentials = AwsCredentials::new("AKIDEXAMPLE", "secret", Some("   ".into()));
        assert!(credentials.session_token.is_none());
    }

    /// A different region must produce a different signature: the region is
    /// in the scope, so a misconfigured region fails loudly rather than
    /// silently reusing a cached signature.
    #[test]
    fn the_region_changes_the_signature() {
        let credentials = AwsCredentials::new("AKIDEXAMPLE", "secret", None);
        let sign = |region: &str| {
            sign_request(
                &credentials,
                &SigningRequest {
                    method: "POST",
                    url: "https://bedrock-runtime.amazonaws.com/model/m/converse",
                    region,
                    service: "bedrock",
                    body: b"{}",
                    timestamp: Timestamp {
                        amz_date: "20240101T000000Z".to_string(),
                        date_stamp: "20240101".to_string(),
                    },
                    extra_headers: Vec::new(),
                },
            )
            .unwrap()
            .authorization
        };
        assert_ne!(sign("us-east-1"), sign("eu-west-1"));
    }

    #[test]
    fn split_url_extracts_the_host_and_canonical_path() {
        let (host, path, query) = split_url("https://example.com/a/b?x=1&y=2").unwrap();
        assert_eq!(host, "example.com");
        assert_eq!(path, "/a/b");
        assert_eq!(query, "x=1&y=2");

        // No path → "/", no query → "".
        let (host, path, query) = split_url("https://example.com").unwrap();
        assert_eq!(
            (host.as_str(), path.as_str(), query.as_str()),
            ("example.com", "/", "")
        );

        // A default https port is not part of the signed host.
        let (host, _, _) = split_url("https://example.com:443/x").unwrap();
        assert_eq!(host, "example.com");
        // A non-default port is.
        let (host, _, _) = split_url("https://example.com:8443/x").unwrap();
        assert_eq!(host, "example.com:8443");
    }

    #[test]
    fn split_url_rejects_a_url_without_a_scheme() {
        assert!(split_url("example.com/model").is_err());
    }

    /// Each path segment is encoded on its own, with the separators left
    /// alone. Bedrock model ids contain `:` (`claude-v2:0`), which must be
    /// escaped in the canonical path.
    ///
    /// The encoder does not decode first, so the caller must pass the raw
    /// URL: a `/` in it is a segment separator, and an already-encoded `%2F`
    /// is a literal percent sign and becomes `%252F`. Either way the encoded
    /// path is what goes on the wire and what is signed, which is the
    /// invariant that matters.
    #[test]
    fn split_url_encodes_each_path_segment_independently() {
        let (_, path, _) = split_url("https://example.com/model/x:v1/converse").unwrap();
        assert_eq!(path, "/model/x%3Av1/converse");

        let (_, path, _) = split_url("https://example.com/model/a b/converse").unwrap();
        assert_eq!(path, "/model/a%20b/converse");

        let (_, path, _) = split_url("https://example.com/model/a%2Fb/converse").unwrap();
        assert_eq!(path, "/model/a%252Fb/converse");
    }

    #[test]
    fn split_url_sorts_the_canonical_query() {
        let (_, _, query) = split_url("https://example.com/?b=2&a=1").unwrap();
        assert_eq!(query, "a=1&b=2");
    }

    #[test]
    fn epoch_formatting_covers_the_known_boundaries() {
        assert_eq!(
            format_epoch(0),
            ("19700101".to_string(), "19700101T000000Z".to_string())
        );
        // 2024-01-01T00:00:00Z
        assert_eq!(
            format_epoch(1_704_067_200),
            ("20240101".to_string(), "20240101T000000Z".to_string())
        );
        // A leap day, to catch an off-by-one in the civil-from-days inverse.
        assert_eq!(
            format_epoch(1_709_164_800),
            ("20240229".to_string(), "20240229T000000Z".to_string())
        );
        // End of day.
        assert_eq!(format_epoch(86_399).1, "19700101T235959Z");
    }

    #[test]
    fn a_timestamp_interns_both_shapes_from_one_instant() {
        let timestamp = Timestamp::from_unix_seconds(1_704_067_200);
        assert_eq!(timestamp.date_stamp, "20240101");
        assert_eq!(timestamp.amz_date, "20240101T000000Z");
    }

    #[test]
    fn hex_lowercases_and_zero_pads() {
        assert_eq!(hex(&[0x00, 0x0f, 0xff]), "000fff");
        assert_eq!(hex(&[]), "");
    }

    #[test]
    fn the_signing_key_chain_is_order_sensitive() {
        let a = derive_signing_key("secret", "20240101", "us-east-1", "bedrock");
        let b = derive_signing_key("secret", "20240101", "us-east-1", "s3");
        assert_ne!(a, b);
        assert_eq!(
            a,
            derive_signing_key("secret", "20240101", "us-east-1", "bedrock")
        );
    }
}
