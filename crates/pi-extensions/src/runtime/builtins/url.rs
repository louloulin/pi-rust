//! `node:url`, POSIX flavour — a port of Node's own `url` internals.
//!
//! The prelude used to carry a regex approximation of this module. It is
//! here for the same reason `path` is: both functions are pure string
//! maths, and the approximation was visibly *not* Node. It refused every
//! relative path (`pathToFileURL("a/b")` threw where Node answers
//! `file:///<cwd>/a/b`), it kept the host of a `file://host/...` URL
//! instead of refusing it, it swallowed a malformed percent escape instead
//! of throwing a `URIError`, and it never removed `.`/`..` segments, which
//! the URL parser does before `fileURLToPath` ever sees the path.
//!
//! The port is verified differentially: `tests/node_url.rs` replays
//! `tests/fixtures/url_posix_node.json` — Node v24.16.0's own output for
//! `tests/fixtures/url_posix_probe.mjs` — through a real extension import.

use super::VirtualModule;

/// The module this file implements.
pub(crate) const MODULE: VirtualModule = VirtualModule {
    specifier: "node:url",
    aliases: &["url"],
    exports: EXPORTS,
    install_script: INSTALL_SCRIPT,
};

/// Names the published object carries. `default` is not here: the ESM
/// facade declares its own.
pub(crate) const EXPORTS: &[&str] = &[
    "fileURLToPath",
    "pathToFileURL",
    "URL",
    "URLSearchParams",
    // The legacy serializer and parser. Deprecated in Node but still
    // published, and the corpus calls both.
    "format",
    "parse",
    "Url",
];

/// A failure the host reports with a Node `code`.
///
/// Node throws these from `node:url` as `TypeError`s, except the
/// malformed-percent case, which comes out of `decodeURIComponent` as a
/// `URIError`. The bridge reports every failure as an `Error` carrying a
/// `code`, so the install script rebuilds the right constructor — the same
/// split `path` uses for its `TypeError`s.
#[derive(Debug)]
pub(crate) struct UrlError {
    /// The `code` property the thrown error carries (`ERR_INVALID_URL` …).
    pub(crate) code: &'static str,
    /// The message, already shaped the way Node shapes it.
    pub(crate) message: String,
}

pub(crate) const INVALID_URL: &str = "ERR_INVALID_URL";
pub(crate) const INVALID_URL_SCHEME: &str = "ERR_INVALID_URL_SCHEME";
pub(crate) const INVALID_FILE_URL_HOST: &str = "ERR_INVALID_FILE_URL_HOST";
pub(crate) const INVALID_FILE_URL_PATH: &str = "ERR_INVALID_FILE_URL_PATH";
/// Host-only code: not a Node `code` at all, it is the marker the install
/// script turns back into `new URIError("URI malformed")`.
pub(crate) const INVALID_URI: &str = "ERR_INVALID_URI";

const URI_MALFORMED: &str = "URI malformed";

/// The object the host publishes at boot.
///
/// Both functions are one bridge call; what stays here is the argument
/// check and the error *constructor*. The bridge throws an `Error` with a
/// `code`, and `node:url` throws `TypeError` (or `URIError` for a malformed
/// percent escape), so the script rebuilds the shape Node promises before
/// extension code can catch it.
const INSTALL_SCRIPT: &str = concat!(
    "(() => {\n",
    r#"
  const call = (op, args) => globalThis.__pi_node_call(op, args);
  function throwShaped(err) {
    const code = err && typeof err.code === "string" ? err.code : null;
    if (code === "ERR_INVALID_URI") throw new URIError("URI malformed");
    if (code && code.indexOf("ERR_") === 0) {
      const shaped = new TypeError(err.message);
      shaped.code = code;
      throw shaped;
    }
    throw err;
  }
  function fileURLToPath(input) {
    let href;
    if (typeof input === "string") href = input;
    else if (input && typeof input.href === "string") href = input.href;
    else if (input && typeof input.toString === "function") href = String(input);
    else throw new TypeError("The 'url' argument must be of type string or an instance of URL");
    try {
      return call("url.fileURLToPath", { href: href });
    } catch (err) {
      throwShaped(err);
    }
  }
  function pathToFileURL(path) {
    if (typeof path !== "string") {
      throw new TypeError("The 'path' argument must be of type string");
    }
    // `path.resolve` semantics: a relative path is resolved against the
    // working directory the host handed the extension.
    const cwd =
      typeof globalThis._pi_cwd === "string" && globalThis._pi_cwd ? globalThis._pi_cwd : null;
    const href = call("url.pathToFileURL", { path: path, cwd: cwd });
    // Node hands back a real `URL`, and this host now has one: the fragment
    // below publishes the class off the `url` crate. Before that move the
    // only thing available was a `{ href, toString, toJSON }` literal, which
    // satisfied the corpus reading `.href` but failed `instanceof URL` and
    // every accessor the class actually defines.
    return new globalThis.URL(href);
  }
  /**
   * `url.format(urlObject)` — the legacy serializer.
   *
   * Kept because the corpus calls it and because its two argument shapes
   * both have to work: a WHATWG `URL` answers with its `href`, and a legacy
   * plain object is reassembled from its parts. Node treats a string as a
   * URL to be parsed first, which is why a bad one raises `ERR_INVALID_URL`
   * rather than producing a surprising string.
   *
   * The reassembly order is the legacy one — `protocol`, `auth`, `host`
   * (or `hostname` + `port`), `pathname`, `search`, `hash` — and the two
   * spellings Node accepts for a few of those parts (`auth` or
   * `username`/`password`, `search` or `query`) are both read.
   */
  function format(urlObject) {
    if (urlObject === null || urlObject === undefined) {
      throw new TypeError(
        'The "urlObject" argument must be of type object or string. Received ' +
          (urlObject === null ? "null" : typeof urlObject),
      );
    }
    if (typeof urlObject === "string" || urlObject instanceof URL) {
      return new URL(String(urlObject)).href;
    }
    const out = [];
    if (urlObject.protocol !== undefined) {
      const protocol = String(urlObject.protocol);
      out.push(protocol.endsWith(":") ? protocol : protocol + ":");
    }
    let auth = urlObject.auth;
    if (auth === undefined && (urlObject.username !== undefined || urlObject.password !== undefined)) {
      const user = urlObject.username === undefined ? "" : String(urlObject.username);
      const password = urlObject.password === undefined ? "" : String(urlObject.password);
      auth = password === "" ? user : user + ":" + password;
    }
    let host;
    if (urlObject.host !== undefined && urlObject.host !== null) {
      host = String(urlObject.host);
    } else {
      const hostname = urlObject.hostname === undefined ? "" : String(urlObject.hostname);
      const port = urlObject.port === undefined || urlObject.port === null ? "" : String(urlObject.port);
      host = port === "" ? hostname : hostname + ":" + port;
    }
    if (host !== "") {
      out.push("//");
      if (auth !== undefined && auth !== null && String(auth) !== "") {
        out.push(String(auth), "@");
      }
      out.push(host);
    }
    if (urlObject.pathname !== undefined) {
      out.push(String(urlObject.pathname));
    }
    if (urlObject.search !== undefined && urlObject.search !== null) {
      const search = String(urlObject.search);
      if (search !== '') out.push(search.startsWith('?') ? search : '?' + search);
    } else if (urlObject.query !== undefined && urlObject.query !== null) {
      const query =
        typeof urlObject.query === "string"
          ? urlObject.query
          : new URLSearchParams(urlObject.query).toString();
      if (query !== '') out.push('?', query);
    }
    if (urlObject.hash !== undefined && urlObject.hash !== null) {
      const hash = String(urlObject.hash);
      if (hash !== '') out.push(hash.startsWith('#') ? hash : '#' + hash);
    }
    return out.join("");
  }

  /**
   * The legacy `Url` object `url.parse` returns.
   *
   * Not a `URL`: node's legacy parser answers a plain record whose fields
   * are all strings (or null), and `url.format(record)` round-trips it. The
   * class exists so `instanceof url.Url` holds and so `Url.prototype.format`
   * is reachable, which is what the corpus's two references check.
   */
  class Url {
    constructor() {
      this.protocol = null;
      this.slashes = null;
      this.auth = null;
      this.host = null;
      this.port = null;
      this.hostname = null;
      this.hash = null;
      this.search = null;
      this.query = null;
      this.pathname = null;
      this.path = null;
      this.href = null;
    }

    format() {
      this.href = format(this);
      return this.href;
    }

    resolve(relative) {
      return parse(new URL(relative, this.href).href);
    }
  }

  /**
   * `url.parse(urlString[, parseQueryString[, slashesDenoteHost]])`.
   *
   * The parts come from the WHATWG parser when the input has a scheme, and
   * from the legacy "this is just a path" reading when it does not — which
   * is the behaviour that made `url.parse("example.com/a")` answer
   * `pathname: "example.com/a"` rather than a host. A malformed absolute URL
   * returns `null` instead of throwing, which is the difference between this
   * and `new URL`.
   */
  function parse(urlString, parseQueryString, slashesDenoteHost) {
    if (typeof urlString !== "string") {
      throw new TypeError(
        'The "url" argument must be of type string. Received ' +
          (urlString === null ? "null" : typeof urlString),
      );
    }
    const record = new Url();
    const looksAbsolute = /^[a-zA-Z][a-zA-Z0-9+.-]*:/.test(urlString);
    if (!looksAbsolute && !(slashesDenoteHost === true && urlString.startsWith("//"))) {
      // The legacy "path only" reading.
      record.pathname = urlString.split(/[?#]/)[0];
      const hashAt = urlString.indexOf('#');
      if (hashAt !== -1) record.hash = urlString.slice(hashAt);
      const queryAt = urlString.indexOf('?');
      if (queryAt !== -1) {
        const end = hashAt === -1 ? urlString.length : hashAt;
        record.search = urlString.slice(queryAt, end);
      }
      record.path = (record.pathname || "") + (record.search || "");
      record.href = urlString;
      if (parseQueryString === true) {
        record.query = Object.fromEntries(new URLSearchParams(record.search || ""));
      }
      return record;
    }
    let parsed;
    try {
      parsed = new URL(urlString.startsWith("//") ? "http:" + urlString : urlString);
    } catch (_error) {
      return null;
    }
    record.protocol = parsed.protocol;
    record.slashes = urlString.startsWith("//") || parsed.host !== "";
    record.host = parsed.host === "" ? null : parsed.host;
    record.hostname = parsed.hostname === "" ? null : parsed.hostname;
    record.port = parsed.port === "" ? null : parsed.port;
    record.pathname = parsed.pathname;
    record.search = parsed.search === "" ? null : parsed.search;
    record.hash = parsed.hash === "" ? null : parsed.hash;
    record.path = (record.pathname || "") + (record.search || "");
    record.href = parsed.href;
    if (parsed.username !== "" || parsed.password !== "") {
      record.auth =
        parsed.password === "" ? parsed.username : parsed.username + ":" + parsed.password;
    }
    if (parseQueryString === true) {
      record.query = Object.fromEntries(new URLSearchParams(parsed.search));
    }
    return record;
  }

  const mod = {
    fileURLToPath: fileURLToPath,
    pathToFileURL: pathToFileURL,
    format: format,
    parse: parse,
    Url: Url,
  };
  mod.default = mod;
  globalThis.__pi_virtual_modules["node:url"] = mod;
  globalThis.__pi_virtual_modules["url"] = mod;
"#,
    // The two WHATWG classes, spliced into the same IIFE. What is left in
    // JavaScript after the move to the `url` crate is the class identity, the
    // ten getters, the nine setters and the live `searchParams` coupling —
    // every one of them a property of *being a JS class*, since registering a
    // Rust class needs `unsafe` and this crate forbids it. Every parse, every
    // serialization and every setter step is one `__pi_node_call` into
    // `url_whatwg.rs`. This is the arrangement `assert.rs` uses for
    // `assert-module.js`.
    include_str!("../../../runtime/url-class.js"),
    "\n})();\n",
);

/// `url.fileURLToPath` for a `file:` URL, POSIX.
///
/// The input is the href string; a `URL` object reaches the op through its
/// `href`, which is what `fileURLToPath(new URL(...))` reads anyway.
pub(crate) fn file_url_to_path(href: &str) -> Result<String, UrlError> {
    let (scheme, rest) = split_scheme(href).ok_or_else(|| UrlError {
        code: INVALID_URL,
        message: "Invalid URL".to_string(),
    })?;
    if !scheme.eq_ignore_ascii_case("file") {
        return Err(UrlError {
            code: INVALID_URL_SCHEME,
            message: "The URL must be of scheme file".to_string(),
        });
    }

    // A special scheme treats `\` as a separator, so `file:///a\..\b` is
    // `file:///a/../b` and normalises to `/b`.
    let rest = rest.replace('\\', "/");

    let (authority, raw_path) = match rest.strip_prefix("//") {
        Some(after) => {
            let end = after.find(['/', '?', '#']).unwrap_or(after.len());
            (&after[..end], &after[end..])
        }
        None => ("", rest.as_str()),
    };

    // The URL parser maps a `localhost` host onto the empty host; every
    // other non-empty host is refused.
    let host = authority.to_ascii_lowercase();
    if !host.is_empty() && host != "localhost" {
        return Err(UrlError {
            code: INVALID_FILE_URL_HOST,
            message: format!(
                "File URL host must be \"localhost\" or empty on {}",
                platform_name()
            ),
        });
    }

    let end = raw_path.find(['?', '#']).unwrap_or(raw_path.len());
    let path = normalize_path(&raw_path[..end]);

    // Node refuses an encoded separator *before* decoding, because decoding
    // it would turn one path segment into two.
    let bytes = path.as_bytes();
    for (index, byte) in bytes.iter().enumerate() {
        if *byte == b'%'
            && bytes.get(index + 1) == Some(&b'2')
            && bytes
                .get(index + 2)
                .is_some_and(|third| (*third | 0x20) == b'f')
        {
            return Err(UrlError {
                code: INVALID_FILE_URL_PATH,
                message: "File URL path must not include encoded / characters".to_string(),
            });
        }
    }

    if !path.contains('%') {
        return Ok(path);
    }
    percent_decode(&path).ok_or_else(|| UrlError {
        code: INVALID_URI,
        message: URI_MALFORMED.to_string(),
    })
}

/// `url.pathToFileURL`: resolve, then percent-encode the path bytes.
pub(crate) fn path_to_file_url(path: &str, cwd: Option<&str>) -> String {
    let parts = vec![path.to_string()];
    let mut resolved = super::path::resolve(&parts, cwd);
    // `path.resolve` normalises a trailing separator away; Node puts it
    // back, because `file:///a/b/` and `file:///a/b` are different URLs.
    if path.ends_with('/') && !resolved.ends_with('/') {
        resolved.push('/');
    }
    let mut href = String::with_capacity(resolved.len() + 8);
    href.push_str("file://");
    for byte in resolved.bytes() {
        if is_path_safe(byte) {
            href.push(char::from(byte));
        } else {
            href.push('%');
            href.push(HEX[(byte >> 4) as usize]);
            href.push(HEX[(byte & 0x0f) as usize]);
        }
    }
    href
}

/// The bytes a `file:` URL leaves alone in its path.
///
/// Measured, not guessed: Node's path encoder (`bindingUrl.pathToFileURL`)
/// escapes `~`, `[`, `]`, `^`, `|`, `\` and `%` along with everything
/// outside this set, which is *not* what `encodeURIComponent` does — the
/// prelude used `encodeURIComponent` and answered `file:///a%7E b` where
/// Node answers `file:///a%7Eb`.
fn is_path_safe(byte: u8) -> bool {
    byte.is_ascii_alphanumeric()
        || matches!(
            byte,
            b'!' | b'$'
                | b'&'
                | b'\''
                | b'('
                | b')'
                | b'*'
                | b'+'
                | b','
                | b'-'
                | b'.'
                | b':'
                | b';'
                | b'='
                | b'@'
                | b'_'
                | b'/'
        )
}

const HEX: [char; 16] = [
    '0', '1', '2', '3', '4', '5', '6', '7', '8', '9', 'A', 'B', 'C', 'D', 'E', 'F',
];

/// The URL parser's path normalisation, which is not `path.normalize`.
///
/// Two differences matter. Empty segments are kept (`/a//b` stays), and a
/// `.`/`..` segment that ends the path leaves a trailing separator behind
/// (`/a/.` is `/a/`, `/a/..` is `/`), because the state machine appends an
/// empty segment when the segment ends at the end of the input rather than
/// at a separator.
fn normalize_path(path: &str) -> String {
    let body = path.strip_prefix('/').unwrap_or(path);
    let parts: Vec<&str> = body.split('/').collect();
    let last = parts.len().saturating_sub(1);
    let mut out: Vec<&str> = Vec::with_capacity(parts.len());
    for (index, part) in parts.iter().enumerate() {
        if is_single_dot_segment(part) {
            if index == last {
                out.push("");
            }
            continue;
        }
        if is_double_dot_segment(part) {
            out.pop();
            if index == last {
                out.push("");
            }
            continue;
        }
        out.push(part);
    }
    let mut joined = out.join("/");
    joined.insert(0, '/');
    joined
}

/// `.` or `%2e`, ASCII case-insensitive, per the URL spec.
fn is_single_dot_segment(segment: &str) -> bool {
    segment == "." || segment.eq_ignore_ascii_case("%2e")
}

/// `..`, `.%2e`, `%2e.` or `%2e%2e`, ASCII case-insensitive.
fn is_double_dot_segment(segment: &str) -> bool {
    matches!(segment, "..")
        || segment.eq_ignore_ascii_case(".%2e")
        || segment.eq_ignore_ascii_case("%2e.")
        || segment.eq_ignore_ascii_case("%2e%2e")
}

/// `scheme:` split, or `None` when the input has no valid scheme — which is
/// what Node reports as `ERR_INVALID_URL`.
fn split_scheme(href: &str) -> Option<(&str, &str)> {
    let colon = href.find(':')?;
    let scheme = &href[..colon];
    let mut chars = scheme.chars();
    if !chars.next()?.is_ascii_alphabetic() {
        return None;
    }
    if !chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')) {
        return None;
    }
    Some((scheme, &href[colon + 1..]))
}

/// `decodeURIComponent`, strict: a truncated escape, a non-hex digit or a
/// byte sequence that is not UTF-8 is `URI malformed`, not a fallback.
fn percent_decode(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] != b'%' {
            out.push(bytes[index]);
            index += 1;
            continue;
        }
        let high = hex_value(*bytes.get(index + 1)?)?;
        let low = hex_value(*bytes.get(index + 2)?)?;
        out.push(high * 16 + low);
        index += 3;
    }
    String::from_utf8(out).ok()
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// `std::env::consts::OS` in Node's spelling, for the one error message
/// that names the platform.
fn platform_name() -> &'static str {
    match std::env::consts::OS {
        "macos" => "darwin",
        "windows" => "win32",
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_file_urls_decode_to_their_path() {
        assert_eq!(file_url_to_path("file:///a/b").unwrap(), "/a/b");
        assert_eq!(file_url_to_path("file:///a%20b").unwrap(), "/a b");
        assert_eq!(file_url_to_path("file://localhost/a/b").unwrap(), "/a/b");
        assert_eq!(file_url_to_path("file://LOCALHOST/a/b").unwrap(), "/a/b");
        assert_eq!(file_url_to_path("FILE:///a/b").unwrap(), "/a/b");
        assert_eq!(file_url_to_path("file:///").unwrap(), "/");
        assert_eq!(file_url_to_path("file://").unwrap(), "/");
        assert_eq!(file_url_to_path("file://///").unwrap(), "///");
        assert_eq!(file_url_to_path("file:////a").unwrap(), "//a");
        assert_eq!(file_url_to_path("file:/a/b").unwrap(), "/a/b");
        assert_eq!(file_url_to_path("file:b").unwrap(), "/b");
    }

    #[test]
    fn the_url_parser_normalises_dot_segments_before_the_path_is_read() {
        assert_eq!(file_url_to_path("file:///a/../b").unwrap(), "/b");
        assert_eq!(file_url_to_path("file:///a/./b").unwrap(), "/a/b");
        assert_eq!(file_url_to_path("file:///a/.").unwrap(), "/a/");
        assert_eq!(file_url_to_path("file:///a/..").unwrap(), "/");
        assert_eq!(file_url_to_path("file:///a//b").unwrap(), "/a//b");
        assert_eq!(file_url_to_path("file:///a/%2e%2e/b").unwrap(), "/b");
        assert_eq!(file_url_to_path("file:///a/%2E/b").unwrap(), "/a/b");
        assert_eq!(file_url_to_path("file:///%2E/b").unwrap(), "/b");
        assert_eq!(file_url_to_path("file:///%2e%2e/b").unwrap(), "/b");
        assert_eq!(file_url_to_path("file:///a/b/..").unwrap(), "/a/");
        assert_eq!(file_url_to_path("file:///a/b/.").unwrap(), "/a/b/");
        assert_eq!(file_url_to_path("file:///a/%2E%2E").unwrap(), "/");
        assert_eq!(file_url_to_path("file:///.").unwrap(), "/");
        assert_eq!(file_url_to_path("file:///..").unwrap(), "/");
        assert_eq!(file_url_to_path("file:///a/./").unwrap(), "/a/");
        assert_eq!(file_url_to_path("file:///a\\..\\b").unwrap(), "/b");
    }

    #[test]
    fn a_non_empty_host_is_refused() {
        let error = file_url_to_path("file://host/a/b").expect_err("a host must be refused");
        assert_eq!(error.code, INVALID_FILE_URL_HOST);
        assert!(error.message.contains("localhost"), "{}", error.message);
    }

    #[test]
    fn an_encoded_separator_is_refused_before_decoding() {
        for href in ["file:///a%2Fb", "file:///a%2fb", "file:///%2F"] {
            let error = file_url_to_path(href).expect_err("an encoded / must be refused");
            assert_eq!(error.code, INVALID_FILE_URL_PATH, "{href}");
        }
    }

    #[test]
    fn a_malformed_escape_is_uri_malformed_not_a_fallback() {
        for href in ["file:///a%b", "file:///a%zzb", "file:///a%2"] {
            let error = file_url_to_path(href).expect_err("a bad escape must be refused");
            assert_eq!(error.code, INVALID_URI, "{href}");
            assert_eq!(error.message, "URI malformed", "{href}");
        }
    }

    #[test]
    fn a_scheme_that_is_not_file_is_named_as_such() {
        let error = file_url_to_path("http://x/").expect_err("http is not file");
        assert_eq!(error.code, INVALID_URL_SCHEME);
        assert_eq!(error.message, "The URL must be of scheme file");
    }

    #[test]
    fn input_without_a_scheme_is_an_invalid_url() {
        for href in ["", "/a/b", "not a url"] {
            let error = file_url_to_path(href).expect_err("a missing scheme must be refused");
            assert_eq!(error.code, INVALID_URL, "{href}");
            assert_eq!(error.message, "Invalid URL", "{href}");
        }
    }

    #[test]
    fn path_to_file_url_encodes_everything_the_url_parser_would() {
        assert_eq!(path_to_file_url("/a/b", Some("/tmp")), "file:///a/b");
        assert_eq!(path_to_file_url("/a b/c", Some("/tmp")), "file:///a%20b/c");
        assert_eq!(path_to_file_url("/a%b", Some("/tmp")), "file:///a%25b");
        assert_eq!(path_to_file_url("/a#b", Some("/tmp")), "file:///a%23b");
        assert_eq!(path_to_file_url("/a~b", Some("/tmp")), "file:///a%7Eb");
        assert_eq!(path_to_file_url("/a[b]", Some("/tmp")), "file:///a%5Bb%5D");
        assert_eq!(path_to_file_url("/\u{e9}", Some("/tmp")), "file:///%C3%A9");
        assert_eq!(path_to_file_url("/", Some("/tmp")), "file:///");
    }

    #[test]
    fn a_relative_path_resolves_against_the_working_directory() {
        assert_eq!(path_to_file_url("a/b", Some("/tmp")), "file:///tmp/a/b");
        assert_eq!(path_to_file_url("", Some("/tmp")), "file:///tmp");
        assert_eq!(path_to_file_url(".", Some("/tmp")), "file:///tmp");
        assert_eq!(path_to_file_url("../a", Some("/tmp/x")), "file:///tmp/a");
        // A trailing separator survives `resolve`, so the URL keeps it.
        assert_eq!(path_to_file_url("/a/b/", Some("/tmp")), "file:///a/b/");
    }
}
