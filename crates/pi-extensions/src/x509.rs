//! `crypto.X509Certificate` — the certificate parser behind the class.
//!
//! # Why this is Rust, and why it is not a new ASN.1 stack
//!
//! Parsing a certificate is a DER walk, and `x509-cert` (RustCrypto) already
//! does it over the same `der` family `rsa` pulls in — so this is one crate
//! added to the workspace rather than a second parser written by hand. The
//! frontier row said the gap "needs an X.509 backend" while the backend was
//! in the offline registry the whole time.
//!
//! # What is computed, and against what
//!
//! Every field here was recorded from node v24.16.0's own `X509Certificate`
//! over one fixed certificate (`tests/fixtures/x509_fixture.pem`), and the
//! tests compare field for field. That matters for the two fields whose
//! format is not obvious:
//!
//!   * `subject` / `issuer` are the RDN sequence rendered **one attribute per
//!     line**, `C=US\nST=CA\nO=Pi Test\nCN=pi.example.test` — not the RFC 2253
//!     comma form, and not the legacy `/C=US/...` form.
//!   * `validFrom` / `validTo` are OpenSSL's `ASN1_TIME_print` rendering
//!     (`Oct 11 07:38:30 2026 GMT`), down to the space-padded day.
//!
//! # What is not here
//!
//! `publicKey` (node answers a `KeyObject`, which is the key-object model
//! this host does not have) and `verify` (it needs a signature check against
//! a public key). `checkHost` / `checkEmail` / `checkIP` **are** here: they
//! match against the subjectAltName the parser already extracted.

use sha1::Digest as _;

/// One `subjectAltName` entry, in the form the three `check*` methods match.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AltName {
    Dns(String),
    Email(String),
    Ip(String),
}

/// Everything node's `X509Certificate` answers from the certificate alone.
#[derive(Debug, Clone)]
pub(crate) struct CertificateInfo {
    pub(crate) subject: String,
    pub(crate) issuer: String,
    pub(crate) valid_from: String,
    pub(crate) valid_to: String,
    pub(crate) serial_number: String,
    pub(crate) fingerprint: String,
    pub(crate) fingerprint256: String,
    pub(crate) fingerprint512: String,
    /// `basicConstraints: CA` — node answers `false` for a certificate that
    /// does not carry the extension at all, which is the common case.
    pub(crate) ca: bool,
    /// The rendered list, or `None` when the certificate has no SAN.
    pub(crate) subject_alt_name: Option<String>,
    pub(crate) alt_names: Vec<AltName>,
    /// The DER bytes, so `.raw` answers a copy of exactly what was parsed.
    pub(crate) raw: Vec<u8>,
}

/// A parse failure, as node reports it.
#[derive(Debug)]
pub(crate) struct X509Error(pub(crate) String);

/// Parse a certificate from PEM or DER.
///
/// The two are told apart by the PEM armour rather than by trying one and
/// then the other: a DER body that happens to parse as PEM would be a
/// different certificate, and node's own detection is the same "does it
/// start with `-----BEGIN`" question.
pub(crate) fn parse(input: &[u8]) -> Result<CertificateInfo, X509Error> {
    use x509_cert::der::{Decode, DecodePem, Encode};
    use x509_cert::Certificate;

    let certificate = if looks_like_pem(input) {
        let text = std::str::from_utf8(input)
            .map_err(|_| X509Error("The certificate could not be decoded: not UTF-8 PEM".into()))?;
        Certificate::from_pem(text)
            .map_err(|error| X509Error(format!("Failed to parse certificate: {error}")))?
    } else {
        Certificate::from_der(input)
            .map_err(|error| X509Error(format!("Failed to parse certificate: {error}")))?
    };

    let tbs = &certificate.tbs_certificate;
    let subject = render_name(&tbs.subject)?;
    let issuer = render_name(&tbs.issuer)?;
    let valid_from = render_time(&tbs.validity.not_before);
    let valid_to = render_time(&tbs.validity.not_after);
    let serial_number = render_serial(&tbs.serial_number);

    // The fingerprints are over the whole certificate, which is what node
    // hashes: `new X509Certificate(pem).raw` is these same bytes.
    let raw = certificate
        .to_der()
        .map_err(|error| X509Error(format!("Failed to re-encode certificate: {error}")))?;
    let fingerprint = colon_hex(&sha1::Sha1::digest(&raw));
    let fingerprint256 = colon_hex(&sha2::Sha256::digest(&raw));
    let fingerprint512 = colon_hex(&sha2::Sha512::digest(&raw));

    let mut ca = false;
    let mut alt_names = Vec::new();
    if let Some(extensions) = tbs.extensions.as_ref() {
        for extension in extensions {
            if extension.extn_id.to_string() == "2.5.29.19" {
                // basicConstraints. `cA` defaults to false when absent.
                // `extn_value` is an OCTET STRING whose *contents* are the
                // extension's DER — so the value is decoded from the bytes,
                // not from the wrapper.
                if let Ok(constraints) = x509_cert::ext::pkix::BasicConstraints::from_der(
                    extension.extn_value.as_bytes(),
                ) {
                    ca = constraints.ca;
                }
            } else if extension.extn_id.to_string() == "2.5.29.17" {
                if let Ok(san) =
                    x509_cert::ext::pkix::SubjectAltName::from_der(extension.extn_value.as_bytes())
                {
                    for name in san.0.iter() {
                        match name {
                            x509_cert::ext::pkix::name::GeneralName::DnsName(name) => {
                                alt_names.push(AltName::Dns(name.to_string()));
                            }
                            x509_cert::ext::pkix::name::GeneralName::Rfc822Name(name) => {
                                alt_names.push(AltName::Email(name.to_string()));
                            }
                            x509_cert::ext::pkix::name::GeneralName::IpAddress(bytes) => {
                                if let Some(text) = render_ip(bytes.as_bytes()) {
                                    alt_names.push(AltName::Ip(text));
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
        }
    }

    let subject_alt_name = if alt_names.is_empty() {
        None
    } else {
        Some(
            alt_names
                .iter()
                .map(|name| match name {
                    AltName::Dns(value) => format!("DNS:{value}"),
                    AltName::Email(value) => format!("email:{value}"),
                    AltName::Ip(value) => format!("IP Address:{value}"),
                })
                .collect::<Vec<_>>()
                .join(", "),
        )
    };

    Ok(CertificateInfo {
        subject,
        issuer,
        valid_from,
        valid_to,
        serial_number,
        fingerprint,
        fingerprint256,
        fingerprint512,
        ca,
        subject_alt_name,
        alt_names,
        raw,
    })
}

/// Whether the bytes open with the PEM armour node looks for.
fn looks_like_pem(input: &[u8]) -> bool {
    let head = &input[..input.len().min(16)];
    head.starts_with(b"-----BEGIN")
}

/// A distinguished name as node renders it: one `TYPE=value` per line.
///
/// The short names are the ones OpenSSL uses, and they are what node prints —
/// `CN` rather than `2.5.4.3`, and `emailAddress` for the PKCS#9 OID.
fn render_name(name: &x509_cert::name::Name) -> Result<String, X509Error> {
    let mut lines = Vec::new();
    for rdn in name.0.iter() {
        for attribute in rdn.0.iter() {
            let oid = attribute.oid.to_string();
            let label = short_name(&oid);
            let value = attribute_value(&attribute.value)?;
            lines.push(format!("{label}={value}"));
        }
    }
    Ok(lines.join("\n"))
}

/// The attribute OID's OpenSSL short name, or the dotted OID when unknown.
fn short_name(oid: &str) -> String {
    match oid {
        "2.5.4.3" => "CN".to_string(),
        "2.5.4.4" => "SN".to_string(),
        "2.5.4.5" => "serialNumber".to_string(),
        "2.5.4.6" => "C".to_string(),
        "2.5.4.7" => "L".to_string(),
        "2.5.4.8" => "ST".to_string(),
        "2.5.4.9" => "street".to_string(),
        "2.5.4.10" => "O".to_string(),
        "2.5.4.11" => "OU".to_string(),
        "2.5.4.12" => "title".to_string(),
        "2.5.4.42" => "GN".to_string(),
        "1.2.840.113549.1.9.1" => "emailAddress".to_string(),
        other => other.to_string(),
    }
}

/// An attribute's value as text.
///
/// A DN attribute is a `DirectoryString`, which is one of four string types,
/// plus the IA5 case for `emailAddress`. Each is tried in turn rather than
/// matching on the tag, because the tag only distinguishes some of them and a
/// value that decodes as one of the string types is a string either way.
fn attribute_value(value: &x509_cert::der::Any) -> Result<String, X509Error> {
    // The `DirectoryString` alternatives (UTF8String, PrintableString,
    // IA5String, TeletexString, BMPString) differ in their tag and agree in
    // being text, so the bytes are read directly rather than matching five
    // types whose only difference here is which one a CA chose. A BMPString
    // (UTF-16) would be the exception and is refused by the `from_utf8`.
    String::from_utf8(value.value().to_vec())
        .map_err(|_| X509Error("a distinguished-name attribute is not UTF-8 text".into()))
}

/// OpenSSL's `ASN1_TIME_print`, which is what node's `validFrom` is.
///
/// `%b %e %H:%M:%S %Y GMT` — the day is space-padded rather than
/// zero-padded, which is why node prints `Oct  8 07:38:30 2036 GMT` with two
/// spaces and why this cannot be a `%d`.
///
/// The components come from `der`'s own `DateTime` rather than a date
/// library: both ASN.1 time forms carry one, and the two-digit year is
/// already resolved there by RFC 5280's window (50-99 → 19xx, 00-49 → 20xx),
/// which is the one rule a hand-rolled parser would have to re-derive.
fn render_time(time: &x509_cert::time::Time) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let datetime = match time {
        x509_cert::time::Time::UtcTime(utc) => utc.to_date_time(),
        x509_cert::time::Time::GeneralTime(general) => general.to_date_time(),
    };
    let month_name = MONTHS
        .get(usize::from(datetime.month()).saturating_sub(1))
        .copied()
        .unwrap_or("???");
    format!(
        "{month_name} {:>2} {:02}:{:02}:{:02} {} GMT",
        datetime.day(),
        datetime.hour(),
        datetime.minutes(),
        datetime.seconds(),
        datetime.year()
    )
}

/// The serial number as node prints it: uppercase hex, no separators.
fn render_serial(serial: &x509_cert::serial_number::SerialNumber) -> String {
    let bytes = serial.as_bytes();
    // A DER INTEGER is signed, so a leading 0x00 is padding rather than part
    // of the value — `0x0102030405` serialised with the pad byte is what
    // node prints as `0102030405`.
    let trimmed = match bytes.first() {
        Some(0) => &bytes[1..],
        _ => bytes,
    };
    trimmed
        .iter()
        .map(|byte| format!("{byte:02X}"))
        .collect::<String>()
}

/// A `GeneralName::IpAddress` (4 or 16 raw bytes) as its dotted / colon form.
fn render_ip(bytes: &[u8]) -> Option<String> {
    match bytes.len() {
        4 => Some(format!(
            "{}.{}.{}.{}",
            bytes[0], bytes[1], bytes[2], bytes[3]
        )),
        16 => {
            let groups: Vec<String> = bytes
                .chunks(2)
                .map(|pair| format!("{:x}", (u16::from(pair[0]) << 8) | u16::from(pair[1])))
                .collect();
            Some(groups.join(":"))
        }
        _ => None,
    }
}

/// A digest as node prints fingerprints: uppercase hex, colon-separated.
fn colon_hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|byte| format!("{byte:02X}"))
        .collect::<Vec<_>>()
        .join(":")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The fixture, and node v24.16.0's own answers for it.
    ///
    /// Recorded by constructing `new X509Certificate(fs.readFileSync(...))`
    /// on node v24.16.0 and printing each field — the test asserts the host
    /// agrees field for field, which is the only way to be sure the two
    /// non-obvious renderings (`subject`'s newlines, `validFrom`'s
    /// space-padded day) are the ones node produces.
    const FIXTURE: &str = include_str!("../tests/fixtures/x509_fixture.pem");

    #[test]
    fn every_field_matches_the_recorded_node_output() {
        let info = parse(FIXTURE.as_bytes()).expect("the fixture parses");
        assert_eq!(
            info.subject, "C=US\nST=CA\nO=Pi Test\nCN=pi.example.test",
            "one attribute per line, OpenSSL short names"
        );
        assert_eq!(info.issuer, info.subject, "self-signed");
        assert_eq!(info.serial_number, "0102030405");
        assert_eq!(info.valid_from, "Oct 11 07:38:30 2026 GMT");
        assert_eq!(info.valid_to, "Oct  8 07:38:30 2036 GMT");
        assert_eq!(
            info.fingerprint,
            "E3:76:A0:37:99:00:25:B7:F7:DE:40:EF:3F:12:A0:D7:EA:55:BD:82"
        );
        assert_eq!(
            info.fingerprint256,
            "E6:6E:DD:C1:84:C8:E6:02:43:00:FE:4B:D3:AA:9A:DE:44:27:B8:D3:FD:82:07:A4:33:F0:50:56:52:D6:1F:1E"
        );
        assert!(!info.ca, "the fixture is not a CA certificate");
        assert_eq!(
            info.subject_alt_name.as_deref(),
            Some("DNS:pi.example.test, DNS:alt.example.test, IP Address:127.0.0.1, email:dev@example.test")
        );
        assert_eq!(info.raw.len(), 868, "the DER re-encodes to node's length");
    }

    #[test]
    fn the_der_form_parses_to_the_same_certificate() {
        let from_pem = parse(FIXTURE.as_bytes()).expect("pem");
        let from_der = parse(&from_pem.raw).expect("der");
        assert_eq!(from_der.subject, from_pem.subject);
        assert_eq!(from_der.fingerprint256, from_pem.fingerprint256);
    }

    #[test]
    fn garbage_is_refused_rather_than_guessed_at() {
        let error = parse(b"not a certificate").expect_err("must refuse");
        assert!(
            error.0.contains("Failed to parse certificate"),
            "{}",
            error.0
        );
    }
}
