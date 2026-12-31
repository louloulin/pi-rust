//! WHATWG `URL` and `URLSearchParams` — the URL Standard's parser, serializer,
//! resolver and form-urlencoded codec, over the `url` crate.
//!
//! # Why this file exists at all, given `url` is already a dependency
//!
//! Until this move the host carried ~690 lines of hand-written JavaScript in
//! `runtime/util-module.js`: its own scheme-state table, its own
//! `normalizePath`, its own authority splitter, its own relative resolver and
//! its own percent-encoder. All of it is the URL Standard, and the `url`
//! crate is that standard's reference Rust implementation — already compiled
//! into this binary for `WebSocket`'s one-line `Url::parse`. The hand-written
//! copy was a second implementation of a standard the host already had, which
//! is the failure mode this crate's dependency policy exists to prevent: it
//! can only ever agree with node on the cases its author happened to test.
//!
//! So the algorithm moves here, onto the crate. What stays in JavaScript is
//! the part the crate cannot own, and the reason is the same one
//! [`super::buffer`] and [`super::events`] give: rquickjs 0.14 cannot
//! register a Rust type as a JS class without `unsafe`, and this crate is
//! `#![forbid(unsafe_code)]`. A class is therefore a JS fragment, and each
//! fragment method is one bridge call into the functions below.
//!
//! # What `url` already gets right that a hand-written parser gets wrong
//!
//! Every rule in this file's differential fixture is node's, recorded on node
//! v24.16.0. The ones that are *not* obvious, and that the crate implements
//! as a consequence of tracking the spec rather than of having been told:
//!
//! * **A default port is dropped, a non-default one is not.**
//!   `new URL("https://x:443/").href` is `https://x/` while
//!   `https://x:80/` keeps `:80` — 80 is not https's default. `origin`
//!   follows the same rule.
//! * **`set_scheme` is a state machine, not a string replace.** Writing
//!   `"file"` onto an `http` URL is allowed (special to special) and yields
//!   `file://example.com/a`; writing `"foo"` or `"mailto"` is not (special to
//!   non-special), and the setter is then a silent no-op rather than a throw.
//! * **An empty host is a parse failure on a special scheme.** `u.host = ""`
//!   on `http://x/` leaves it alone; on `file:///a` it is already the state,
//!   so it is accepted.
//! * **`port` is a file scheme no-op**, and so is any port on a
//!   cannot-be-a-base URL.
//! * **Opaque origins serialise as `null`** — `mailto:`, `data:`, `about:`,
//!   `tel:`, `urn:` and `file:` all report `origin === "null"`.
//!
//! # The one setter rule `url` does not carry, and why it is here
//!
//! `Url::set_port` takes an `Option<u16>`, so the caller has to have already
//! decided what the string meant. The URL Standard's port state does not:
//! it buffers digits and **stops at the first non-digit**, so
//! `u.port = "8080abc"` is `http://x:8080/`, while `"abc"` (no digits) and
//! `"65536"` (out of range) are both no-ops. [`set_port`] reproduces that
//! rule; passing the string straight through would silently change behaviour
//! on exactly the inputs a hand-written version most often gets wrong.

use url::Url;

use super::url::{UrlError, INVALID_URL};

/// The message node reports for every parse failure, whatever went wrong.
///
/// node's `new URL(...)` throws `TypeError [ERR_INVALID_URL]: Invalid URL`
/// for a bad scheme, a bad host, an out-of-range port and a missing base
/// alike — the standard has one failure path, and reproducing that as one
/// message is more useful than inventing a reason per case.
const INVALID_URL_MESSAGE: &str = "Invalid URL";

/// The ten IDL getters WHATWG defines on `URL`, as one record.
///
/// A record rather than ten ops because every getter reads the same parsed
/// state: the class caches it, and one bridge call answers all ten. The
/// setters return a fresh record for the same reason — the class replaces
/// its cache wholesale rather than trying to patch ten fields in place.
pub(crate) fn record(url: &Url) -> serde_json::Value {
    // WHATWG's `host` is the host *and* the port; `hostname` is the host
    // alone. `url` splits them, so `host` is the join.
    let host = match (url.host_str(), url.port()) {
        (Some(host), Some(port)) => format!("{host}:{port}"),
        (Some(host), None) => host.to_string(),
        (None, _) => String::new(),
    };
    serde_json::json!({
        "href": url.as_str(),
        // `Origin::ascii_serialization` is the standard's own serializer,
        // and an opaque origin is the string `null` — the same answer node
        // gives for `file:`, `mailto:`, `data:`, `about:`, `tel:` and `urn:`.
        "origin": url.origin().ascii_serialization(),
        // node spells these with the trailing colon; `url` does not carry it.
        "protocol": format!("{}:", url.scheme()),
        "username": url.username(),
        "password": url.password().unwrap_or_default(),
        "host": host,
        "hostname": url.host_str().unwrap_or_default(),
        // A null port and a default port are both the empty string here, and
        // `url` has already collapsed a default port to `None`.
        "port": url.port().map(|port| port.to_string()).unwrap_or_default(),
        "pathname": url.path(),
        // An *empty but present* query or fragment reads as the empty string,
        // not as `"?"` / `"#"`: `new URL("http://x/?").search` is `""`, even
        // though the href keeps its `?`. The serialisation and the getter
        // therefore disagree on purpose, and the getter is the one that
        // follows node.
        "search": url
            .query()
            .filter(|query| !query.is_empty())
            .map(|query| format!("?{query}"))
            .unwrap_or_default(),
        "hash": url
            .fragment()
            .filter(|hash| !hash.is_empty())
            .map(|hash| format!("#{hash}"))
            .unwrap_or_default(),
    })
}

/// The URL Standard's basic URL parser, with optional base resolution.
pub(crate) fn parse(input: &str, base: Option<&str>) -> Result<serde_json::Value, UrlError> {
    let url = match base {
        // `join` *is* the standard's "relative resolution against a base
        // URL" algorithm, including the `..` clamping that keeps a relative
        // reference from walking above the base's root.
        Some(base) => base_url(base)?.join(input),
        None => Url::parse(input),
    };
    url.map(|url| record(&url)).map_err(|_| invalid_url())
}

/// One setter step. The href is the current serialisation, so the live state
/// is the string — which is also what makes the transfer list and
/// `structuredClone` of a `URL` behave without a second representation.
///
/// Every setter in the standard is a *silent* no-op on failure: assigning an
/// unparseable host or a malformed scheme leaves the URL exactly as it was
/// and does not throw. That is why this returns a record rather than a
/// `Result` for the setter failures, and why [`apply`] ignores the `Result`
/// the `url` crate returns.
pub(crate) fn set(
    href: &str,
    field: &str,
    value: Option<&str>,
) -> Result<serde_json::Value, UrlError> {
    let mut url = Url::parse(href).map_err(|_| invalid_url())?;
    apply(&mut url, field, value.unwrap_or_default());
    Ok(record(&url))
}

/// The setter table. The field names are the IDL attribute names, which is
/// what the JS fragment sends.
fn apply(url: &mut Url, field: &str, value: &str) {
    match field {
        // "If the given value ends with U+003A, remove it" — so both `https`
        // and `https:` name the same scheme.
        "protocol" => {
            let scheme = value.strip_suffix(':').unwrap_or(value);
            // `set_scheme` refuses to move *any* URL carrying an authority
            // onto `file:`, while the standard's condition is narrower: it
            // returns only when the URL has credentials or a non-null port.
            // node follows the standard, so the gap is closed underneath.
            if url.set_scheme(scheme).is_err() && scheme == "file" {
                set_scheme_to_file(url);
            }
        }
        "username" => {
            let _ = url.set_username(value);
        }
        "password" => {
            let _ = url.set_password(if value.is_empty() { None } else { Some(value) });
        }
        "host" => {
            // Writing an empty host onto a URL that has none is a no-op:
            // `non-spec:/p` has no authority to remove, and growing one would
            // turn it into `non-spec:///p`. A URL that *does* have a host can
            // lose it — `u.hostname = ""` on `foo://host/a` is `foo:///a`.
            if value.is_empty() && url.host_str().is_none() {
                return;
            }
            set_host(url, value);
        }
        "hostname" => {
            // The `hostname` setter takes a host *alone*, so a value carrying
            // a port separator is a host-parse failure. `Url::set_host` does
            // not check that it consumed the whole string: it would accept
            // the host and drop the port, which is a different URL than node
            // produces. `[::1]` is unaffected — its colons are bracketed, so
            // the split finds no port.
            if split_host_port(value).is_some_and(|(_, _, written)| written) {
                return;
            }
            if value.is_empty() && url.host_str().is_none() {
                return;
            }
            let _ = url.set_host(Some(value));
        }
        "port" => set_port(url, value),
        "pathname" => {
            // A cannot-be-a-base URL has no path state, so the setter has
            // nothing to write to and is a no-op: `new URL("about:blank")`
            // keeps its `blank` rather than growing a `%2Fx` segment.
            if url.cannot_be_a_base() {
                return;
            }
            // With no host to anchor it, an empty path is still one empty
            // segment and serialises as `/`: `u.pathname = ""` on
            // `non-spec:/p` is `non-spec:/`, not `non-spec:`. `url` models
            // that path as empty and drops the separator, so the segment is
            // spelled out here. A special URL always has a host and never
            // reaches this.
            let hostless = url.host_str().is_none();
            url.set_path(if value.is_empty() && hostless {
                "/"
            } else {
                value
            });
        }
        // The two delimiters are different from the empty string, and the
        // difference is visible in the href: `u.search = ""` drops the `?`,
        // while `u.search = "?"` leaves an empty query behind it. So the
        // *given* value decides, not the value after stripping.
        "search" => {
            if value.is_empty() {
                url.set_query(None);
            } else {
                url.set_query(Some(value.strip_prefix('?').unwrap_or(value)));
            }
        }
        "hash" => {
            if value.is_empty() {
                url.set_fragment(None);
            } else {
                url.set_fragment(Some(value.strip_prefix('#').unwrap_or(value)));
            }
        }
        // The class only ever sends the nine names above. An unknown one is
        // ignored rather than rejected, because a `Result` here would have to
        // become a throw and the standard has no such throw.
        _ => {}
    }
}

/// The `port` setter, which the standard defines by running the value
/// through the port state and writing the result — never by failing loudly.
///
/// The no-op cases fall out of the two guards: a value with no leading
/// digits never reaches [`parse_port`]'s `Some`, and a URL the standard
/// forbids a port on (`file:`, and any cannot-be-a-base URL) is refused by
/// `url` itself, which is checked by ignoring its `Result`.
fn set_port(url: &mut Url, value: &str) {
    if value.is_empty() {
        let _ = url.set_port(None);
        return;
    }
    if let Some(port) = parse_port(value) {
        let _ = url.set_port(Some(port));
    }
}

/// The `file` half of the scheme setter, for the one case `url` refuses that
/// the standard allows.
///
/// `Url::set_scheme` returns an error whenever the new scheme is `file` and
/// the URL has an authority — and it reads "has an authority" as "the
/// serialisation contains `://`", i.e. "has a host at all". The standard's
/// scheme state is narrower: it returns only when the URL *includes
/// credentials or has a non-null port*, and only when the host is null. node
/// agrees with the standard, so `u.protocol = "file"` on `http://x/a` is
/// `file://x/a` there and a silent no-op here without this.
///
/// The rewrite is the state machine's own answer rather than a patch over
/// one: a successful scheme state hands the *unchanged* host, port, path,
/// query and fragment to the states after it, and re-parsing the same URL
/// with a different scheme is what those states produce.
fn set_scheme_to_file(url: &mut Url) {
    let scheme = url.scheme();
    // A non-special URL cannot become special, and `file` onto `file` is a
    // no-op rather than a re-parse. Both are refusals the standard asks for.
    if scheme == "file" || !is_special(scheme) {
        return;
    }
    // The standard's own conditions, restated: credentials, a port, or no
    // host at all all mean "return" without changing anything.
    if !url.username().is_empty() || url.password().is_some() || url.port().is_some() {
        return;
    }
    if url.host_str().is_none() {
        return;
    }
    let href = url.as_str();
    let Some(colon) = href.find(':') else {
        return;
    };
    if let Ok(reparsed) = Url::parse(&format!("file{}", &href[colon..])) {
        *url = reparsed;
    }
}

/// The URL Standard's list of special schemes.
///
/// This is data rather than an algorithm — five names the standard fixes —
/// and `url` does not expose the classification, so the two callers that
/// need it keep their own copy of the list. `file` is deliberately absent:
/// the two rules below are about `file` *as the target*, and both spell that
/// out at the call site.
fn is_special(scheme: &str) -> bool {
    matches!(scheme, "ftp" | "http" | "https" | "ws" | "wss")
}

/// The `host` setter, which the standard defines as parsing a host *and* an
/// optional port and then applying both.
///
/// The order matters and is the whole point: the value is parsed in full
/// before anything is written, so a bad port leaves the host alone too.
/// `u.host = "other.example:99999"` is a no-op, not "host changed, port
/// dropped".
fn set_host(url: &mut Url, value: &str) {
    // `written` distinguishes "no port separator" from "a colon and then
    // nothing", which the standard treats alike for the port but not for
    // the `file:` check below.
    let Some((host, port, written)) = split_host_port(value) else {
        return;
    };
    // Resolve the port first, and only commit once it is known good.
    // Resolve any written port *before* touching the host: a port the
    // standard cannot accept aborts the whole assignment, host included.
    let port = match port {
        // No port was written, so the port state never ran and whatever port
        // the URL already carried survives. This is the rule that is easy to
        // get backwards — `u.host = "other.example:"` on a URL already on
        // :8080 leaves it on :8080, it does not clear the port.
        None | Some("") => None,
        Some(digits) => match parse_port(digits) {
            Some(port) => Some(port),
            None => return,
        },
    };
    // A `file:` URL has no port at all, and its host state treats a
    // written-out port — empty or not — as a parse failure, so the *host* is
    // refused along with it. `url` would accept the host and drop the port,
    // which is a different URL than node produces.
    if url.scheme() == "file" && written {
        return;
    }
    // `set_host` refuses an empty host on a special scheme, which is exactly
    // the no-op node performs for `u.host = ""` on `http://x/`.
    if url.set_host(Some(host)).is_err() {
        return;
    }
    if let Some(port) = port {
        let _ = url.set_port(Some(port));
    }
}

/// Split `host[:port]` the way the authority parser does, as
/// `(host, port, a_colon_was_written)`.
///
/// The bracketed-IPv6 case is taken first so that the colons inside `[::1]`
/// are not mistaken for the port separator.
fn split_host_port(value: &str) -> Option<(&str, Option<&str>, bool)> {
    if let Some(rest) = value.strip_prefix('[') {
        let close = rest.find(']')?;
        let host = &value[..close + 2];
        return Some(match &rest[close + 1..] {
            "" => (host, None, false),
            // Anything other than a `:` here — `/x`, `]x` — is not a
            // host-and-port pair at all, so the whole setter is a no-op.
            after => (host, Some(after.strip_prefix(':')?), true),
        });
    }
    Some(match value.rfind(':') {
        Some(index) => (&value[..index], Some(&value[index + 1..]), true),
        None => (value, None, false),
    })
}

/// The URL Standard's port state: take digits, stop at the first non-digit,
/// and fail only if what was taken is empty or out of range.
///
/// This is the one rule the `url` crate cannot carry, because
/// `Url::set_port` takes an already-numeric `Option<u16>`. It is also the
/// rule a hand-written version most often gets wrong in the other
/// direction — treating `"8080abc"` as a parse failure when node treats it
/// as `8080`.
fn parse_port(text: &str) -> Option<u16> {
    let digits: String = text.chars().take_while(char::is_ascii_digit).collect();
    digits.parse::<u16>().ok()
}

/// The `application/x-www-form-urlencoded` parser, as an ordered entry list.
///
/// `url` vendors `form_urlencoded`, the standard's own codec, so this is the
/// same decoder node uses — including its two rules that a hand-written
/// version gets wrong: `+` is a space, and an invalid `%` escape is kept
/// verbatim rather than throwing.
pub(crate) fn params_parse(text: &str) -> serde_json::Value {
    serde_json::Value::Array(
        url::form_urlencoded::parse(text.as_bytes())
            .map(|(key, value)| serde_json::json!([key, value]))
            .collect(),
    )
}

/// The `application/x-www-form-urlencoded` serializer.
pub(crate) fn params_serialize(entries: &[(String, String)]) -> String {
    let mut serializer = url::form_urlencoded::Serializer::new(String::new());
    for (key, value) in entries {
        serializer.append_pair(key, value);
    }
    serializer.finish()
}

fn base_url(base: &str) -> Result<Url, UrlError> {
    Url::parse(base).map_err(|_| invalid_url())
}

fn invalid_url() -> UrlError {
    UrlError {
        code: INVALID_URL,
        message: INVALID_URL_MESSAGE.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn href(input: &str) -> String {
        parse(input, None).expect("parses")["href"]
            .as_str()
            .unwrap()
            .to_string()
    }

    fn field(input: &str, base: Option<&str>, name: &str) -> serde_json::Value {
        parse(input, base).expect("parses")[name].clone()
    }

    fn set_field(input: &str, field_name: &str, value: &str) -> String {
        set(input, field_name, Some(value)).expect("parses")["href"]
            .as_str()
            .unwrap()
            .to_string()
    }

    #[test]
    fn a_default_port_is_dropped_and_a_non_default_one_is_kept() {
        assert_eq!(href("https://example.com:443/"), "https://example.com/");
        assert_eq!(href("https://example.com:80/"), "https://example.com:80/");
        assert_eq!(href("http://example.com:80/"), "http://example.com/");
        assert_eq!(href("ws://example.com:80/s"), "ws://example.com/s");
        assert_eq!(
            field("https://example.com:443/", None, "origin").as_str(),
            Some("https://example.com")
        );
        assert_eq!(
            field("https://example.com:80/", None, "origin").as_str(),
            Some("https://example.com:80")
        );
    }

    #[test]
    fn an_opaque_origin_serialises_as_null() {
        for input in [
            "file:///a/b",
            "mailto:a@b",
            "data:text/plain,x",
            "about:blank",
            "tel:+1",
            "urn:isbn:1",
        ] {
            assert_eq!(
                field(input, None, "origin").as_str(),
                Some("null"),
                "{input}"
            );
        }
    }

    #[test]
    fn the_getters_spell_themselves_the_way_node_does() {
        let record = parse("https://u:p@example.com:8443/a/b?c=d#e", None).expect("parses");
        assert_eq!(record["protocol"].as_str(), Some("https:"));
        assert_eq!(record["username"].as_str(), Some("u"));
        assert_eq!(record["password"].as_str(), Some("p"));
        assert_eq!(record["host"].as_str(), Some("example.com:8443"));
        assert_eq!(record["hostname"].as_str(), Some("example.com"));
        assert_eq!(record["port"].as_str(), Some("8443"));
        assert_eq!(record["pathname"].as_str(), Some("/a/b"));
        assert_eq!(record["search"].as_str(), Some("?c=d"));
        assert_eq!(record["hash"].as_str(), Some("#e"));
    }

    #[test]
    fn an_absent_port_and_hash_are_the_empty_string() {
        let record = parse("https://example.com:443/a", None).expect("parses");
        assert_eq!(record["port"].as_str(), Some(""));
        assert_eq!(record["hash"].as_str(), Some(""));
        assert_eq!(record["search"].as_str(), Some(""));
    }

    #[test]
    fn an_ipv6_host_keeps_its_brackets_in_both_spellings() {
        let record = parse("http://[::1]:8080/a", None).expect("parses");
        assert_eq!(record["hostname"].as_str(), Some("[::1]"));
        assert_eq!(record["host"].as_str(), Some("[::1]:8080"));
    }

    #[test]
    fn a_parse_failure_is_one_message_however_it_failed() {
        for input in ["", "not a url", "https://example.com:65536/"] {
            let error = parse(input, None).expect_err("must be refused");
            assert_eq!(error.code, INVALID_URL, "{input}");
            assert_eq!(error.message, "Invalid URL", "{input}");
        }
    }

    #[test]
    fn a_relative_reference_resolves_against_the_base() {
        let base = Some("http://base.example/dir/file?q=1#h");
        assert_eq!(
            field("a", base, "href").as_str(),
            Some("http://base.example/dir/a")
        );
        assert_eq!(
            field("/a", base, "href").as_str(),
            Some("http://base.example/a")
        );
        assert_eq!(
            field("?q", base, "href").as_str(),
            Some("http://base.example/dir/file?q")
        );
        // `..` clamps at the root rather than walking above it.
        assert_eq!(
            field("../../a", base, "href").as_str(),
            Some("http://base.example/a")
        );
        assert_eq!(
            field("//other.example/x", base, "href").as_str(),
            Some("http://other.example/x")
        );
    }

    #[test]
    fn the_scheme_setter_is_a_state_machine_not_a_string_replace() {
        // special to special is allowed
        assert_eq!(
            set_field("http://example.com/a", "protocol", "https"),
            "https://example.com/a"
        );
        assert_eq!(
            set_field("http://example.com/a", "protocol", "https:"),
            "https://example.com/a"
        );
        assert_eq!(
            set_field("http://example.com/a", "protocol", "file"),
            "file://example.com/a"
        );
        // special to non-special is a silent no-op, and so is a bad scheme
        for value in ["foo", "mailto", "", "1http", "ht tp"] {
            assert_eq!(
                set_field("http://example.com/a", "protocol", value),
                "http://example.com/a",
                "{value}"
            );
        }
    }

    #[test]
    fn the_port_setter_takes_leading_digits_and_stops() {
        let base = "http://example.com/a";
        // The rule `Url::set_port` cannot carry: digits then stop.
        assert_eq!(
            set_field(base, "port", "8080abc"),
            "http://example.com:8080/a"
        );
        assert_eq!(set_field(base, "port", "0"), "http://example.com:0/a");
        // No digits, or out of range, is a no-op.
        for value in ["abc", "-1", "65536", ""] {
            assert_eq!(set_field(base, "port", value), base, "{value}");
        }
        assert_eq!(
            set_field(base, "port", "65535"),
            "http://example.com:65535/a"
        );
    }

    #[test]
    fn a_port_is_a_no_op_where_the_standard_says_it_is() {
        for base in ["file:///a/b", "mailto:a@b", "about:blank"] {
            assert_eq!(set_field(base, "port", "8080"), base, "{base}");
        }
    }

    #[test]
    fn the_host_setter_writes_host_and_port_together_or_not_at_all() {
        let base = "http://example.com/a";
        assert_eq!(
            set_field(base, "host", "other.example:8080"),
            "http://other.example:8080/a"
        );
        assert_eq!(
            set_field(base, "host", "other.example:"),
            "http://other.example/a"
        );
        assert_eq!(set_field(base, "host", "[::1]:8080"), "http://[::1]:8080/a");
        assert_eq!(set_field(base, "host", "[::1]"), "http://[::1]/a");
        // An empty host is a parse failure on a special scheme.
        assert_eq!(set_field(base, "host", ""), base);
        // A bad port aborts the whole assignment, host included.
        assert_eq!(set_field(base, "host", "other.example:99999"), base);
        assert_eq!(set_field(base, "host", "bad host"), base);
        // `hostname` is the host alone, so a port in it is a failure.
        assert_eq!(set_field(base, "hostname", "other.example:8080"), base);
        assert_eq!(
            set_field(base, "hostname", "other.example"),
            "http://other.example/a"
        );
    }

    #[test]
    fn a_file_url_takes_a_host_but_never_a_port() {
        assert_eq!(
            set_field("file:///a/b", "host", "example.com"),
            "file://example.com/a/b"
        );
        assert_eq!(
            set_field("file:///a/b", "host", "[::1]"),
            "file://[::1]/a/b"
        );
        assert_eq!(
            set_field("file:///a/b", "host", "other.example:8080"),
            "file:///a/b"
        );
    }

    #[test]
    fn the_pathname_setter_percent_encodes_what_would_end_the_path() {
        let base = "http://example.com/a?b#c";
        assert_eq!(set_field(base, "pathname", ""), "http://example.com/?b#c");
        assert_eq!(
            set_field(base, "pathname", "x/y"),
            "http://example.com/x/y?b#c"
        );
        assert_eq!(
            set_field(base, "pathname", "/a b"),
            "http://example.com/a%20b?b#c"
        );
        assert_eq!(
            set_field(base, "pathname", "/a#b"),
            "http://example.com/a%23b?b#c"
        );
        assert_eq!(
            set_field(base, "pathname", "/a?b"),
            "http://example.com/a%3Fb?b#c"
        );
    }

    #[test]
    fn the_search_and_hash_setters_strip_one_leading_delimiter() {
        let base = "http://example.com/a";
        assert_eq!(
            set_field(base, "search", "?a=1"),
            "http://example.com/a?a=1"
        );
        assert_eq!(set_field(base, "search", "a=1"), "http://example.com/a?a=1");
        assert_eq!(set_field(base, "hash", "#f"), "http://example.com/a#f");
        assert_eq!(set_field(base, "hash", "f"), "http://example.com/a#f");
        // The empty string removes the component entirely. What a bare `?`
        // or `#` leaves behind is a separate rule, covered by
        // `the_query_and_fragment_setters_tell_a_delimiter_from_an_empty_string`.
        assert_eq!(set_field(base, "search", ""), "http://example.com/a");
        assert_eq!(set_field(base, "hash", ""), "http://example.com/a");
    }

    #[test]
    fn the_userinfo_setters_percent_encode_and_accept_the_empty_string() {
        let base = "http://example.com/a";
        assert_eq!(set_field(base, "username", "u"), "http://u@example.com/a");
        assert_eq!(set_field(base, "username", ""), "http://example.com/a");
        assert_eq!(set_field(base, "password", "p"), "http://:p@example.com/a");
        assert_eq!(set_field(base, "password", ""), "http://example.com/a");
    }

    // The rules below are the ones `url` does not carry and this module has
    // to supply. They are recorded here as well as in the differential
    // fixture because a fixture only catches them again if somebody re-runs
    // the recording — these fail the moment the workaround is deleted.

    #[test]
    fn an_empty_but_present_query_or_fragment_reads_as_the_empty_string() {
        // The href keeps the delimiter; the getter does not repeat it.
        let record = parse("http://example.com/?#", None).expect("parses");
        assert_eq!(record["href"].as_str(), Some("http://example.com/?#"));
        assert_eq!(record["search"].as_str(), Some(""));
        assert_eq!(record["hash"].as_str(), Some(""));
    }

    #[test]
    fn the_query_and_fragment_setters_tell_a_delimiter_from_an_empty_string() {
        let base = "http://example.com/a?b#c";
        // The empty string removes the component; the bare delimiter leaves an
        // empty one behind it, which is a different href.
        assert_eq!(set_field(base, "search", ""), "http://example.com/a#c");
        assert_eq!(set_field(base, "search", "?"), "http://example.com/a?#c");
        assert_eq!(set_field(base, "hash", ""), "http://example.com/a?b");
        assert_eq!(set_field(base, "hash", "#"), "http://example.com/a?b#");
    }

    #[test]
    fn the_pathname_setter_has_nowhere_to_write_on_an_opaque_url() {
        for value in ["", "/", "/x/y", "/a b"] {
            assert_eq!(
                set_field("about:blank", "pathname", value),
                "about:blank",
                "{value}"
            );
        }
        // A non-opaque URL is unaffected: it has a path state to write to.
        assert_eq!(set_field("non-spec:/p", "pathname", "/x"), "non-spec:/x");
    }

    #[test]
    fn an_empty_path_on_a_hostless_url_is_one_empty_segment() {
        // With no host to anchor it, the path is still a segment, and one
        // empty segment serialises as `/`.
        assert_eq!(set_field("non-spec:/p", "pathname", ""), "non-spec:/");
        assert_eq!(field("non-spec:/", None, "pathname").as_str(), Some("/"));
    }

    #[test]
    fn writing_an_empty_host_onto_a_url_that_has_none_is_a_no_op() {
        // There is no authority to remove, and growing one would be a
        // different URL.
        assert_eq!(set_field("non-spec:/p", "host", ""), "non-spec:/p");
        assert_eq!(set_field("non-spec:/p", "hostname", ""), "non-spec:/p");
        // A URL that does have a host can still lose it.
        assert_eq!(set_field("foo://host/a", "hostname", ""), "foo:///a");
    }

    #[test]
    fn a_port_that_was_never_written_leaves_the_existing_one_alone() {
        // The rule that is easy to get backwards: an empty port after the
        // colon is not a request to clear the port.
        let with_port = "https://example.com:8080/a";
        assert_eq!(
            set_field(with_port, "host", "other.example:"),
            "https://other.example:8080/a"
        );
        assert_eq!(
            set_field(with_port, "host", "[::1]"),
            "https://[::1]:8080/a"
        );
        assert_eq!(
            set_field(with_port, "host", "other.example:9090"),
            "https://other.example:9090/a"
        );
        // A URL with no port is equally unaffected.
        let no_port = "http://example.com/a";
        assert_eq!(
            set_field(no_port, "host", "other.example:"),
            "http://other.example/a"
        );
    }

    #[test]
    fn the_scheme_setter_reaches_file_from_a_special_url() {
        // `url` refuses this one; the standard allows it, and so does node.
        assert_eq!(
            set_field("http://example.com/a?b#c", "protocol", "file"),
            "file://example.com/a?b#c"
        );
        assert_eq!(
            set_field("https://example.com/a", "protocol", "file"),
            "file://example.com/a"
        );
        // The standard's own refusals still hold: credentials or a port.
        assert_eq!(
            set_field("https://u:p@example.com/a", "protocol", "file"),
            "https://u:p@example.com/a"
        );
        assert_eq!(
            set_field("https://example.com:8080/a", "protocol", "file"),
            "https://example.com:8080/a"
        );
        // A non-special URL still cannot become special.
        assert_eq!(set_field("non-spec:/p", "protocol", "file"), "non-spec:/p");
    }

    #[test]
    fn the_form_urlencoded_parser_reads_the_standard() {
        let entries = params_parse("a=1&b=2&a=3");
        assert_eq!(
            entries,
            serde_json::json!([["a", "1"], ["b", "2"], ["a", "3"]])
        );
        // A leading `?` is not part of the query when the caller already cut it.
        assert_eq!(params_parse(""), serde_json::json!([]));
        // `+` is a space and an invalid escape is kept verbatim.
        assert_eq!(params_parse("a+b=c+d"), serde_json::json!([["a b", "c d"]]));
        assert_eq!(params_parse("%zz=1"), serde_json::json!([["%zz", "1"]]));
        assert_eq!(params_parse("a"), serde_json::json!([["a", ""]]));
    }

    #[test]
    fn the_form_urlencoded_serializer_writes_the_standard() {
        let entries = vec![
            ("a".to_string(), "1".to_string()),
            ("b c".to_string(), "d+e".to_string()),
        ];
        assert_eq!(params_serialize(&entries), "a=1&b+c=d%2Be");
        assert_eq!(params_serialize(&[]), "");
        // The form-safe set survives unescaped and a space becomes `+`, but
        // `~` is *not* in it: the standard's set is alphanumerics plus
        // `*`, `-`, `.` and `_`, so node writes `k=%7E` here too.
        let safe = vec![("k".to_string(), "*-._ ~".to_string())];
        assert_eq!(params_serialize(&safe), "k=*-._+%7E");
    }

    #[test]
    fn a_parsed_query_round_trips_through_the_serializer() {
        for text in ["a=1&b=2", "a+b=c+d", "a=%C3%BC", "a", "a="] {
            let entries: Vec<(String, String)> = url::form_urlencoded::parse(text.as_bytes())
                .map(|(key, value)| (key.into_owned(), value.into_owned()))
                .collect();
            let serialized = params_serialize(&entries);
            let reparsed = url::form_urlencoded::parse(serialized.as_bytes())
                .map(|(key, value)| (key.into_owned(), value.into_owned()))
                .collect::<Vec<_>>();
            assert_eq!(reparsed, entries, "{text}");
        }
    }
}
