// WHATWG `URL` / `URLSearchParams` - the differential probe for the move
// from this host's hand-written parser to the `url` crate.
//
// `tests/url_whatwg.rs` runs this file verbatim under the host and replays
// the node v24.16.0 recording in `url_whatwg_node.json` against it. There is
// no accepted-divergence list: the crate tracks the URL Standard and the
// recording is node, so every value here has to match.
//
// URL parsing is pure string maths over the caller's own arguments, so every
// value recorded here is cwd-independent: the recording run and the host run
// can differ in working directory without any recorded value differing.

const GETTERS = [
  "href", "origin", "protocol", "username", "password", "host", "hostname",
  "port", "pathname", "search", "hash",
];

const SETTER_TARGETS = [
  "protocol", "username", "password", "host", "hostname", "port",
  "pathname", "search", "hash",
];

const U_UML = "\u00fc";
const U_EACUTE = "\u00e9";
const EMOJI = "\ud83d\udc4b";

const readUrl = (value) => {
  const out = {};
  for (const name of GETTERS) {
    try {
      out[name] = value[name];
    } catch (e) {
      out[name] = "THREW:" + e.name;
    }
  }
  out.toString = value.toString();
  out.json = value.toJSON();
  out.searchParamsText = value.searchParams.toString();
  out.searchParamsEntries = [...value.searchParams.entries()];
  out.searchParamsSize = value.searchParams.size;
  return out;
};

const makeUrl = (input, base) => {
  try {
    const url = base === undefined ? new URL(input) : new URL(input, base);
    return { ok: true, value: readUrl(url) };
  } catch (e) {
    return { ok: false, name: e.name, code: e.code ?? null, message: e.message };
  }
};

const INPUTS = [
  "http://example.com", "http://example.com/", "HTTP://EXAMPLE.COM/Path",
  "https://user:pass@example.com:8443/a/b?c=d#e",
  "https://example.com:443/", "https://example.com:80/",
  "http://example.com:8080/", "https://example.com:/a",
  "http://[::1]:8080/a", "http://[::1]/a", "http://[2001:db8::1]/",
  "http://example.com/a/../b/./c", "http://example.com/../../x",
  "http://example.com/a//b", "http://example.com/%2e%2e/b",
  "http://example.com/a b", "http://example.com/a%20b",
  "http://example.com/?", "http://example.com/#", "http://example.com/?#",
  "http://example.com/?a=1&a=2&b=", "http://example.com/?a=%20+%26",
  "http://example.com/#frag ment", "http://example.com/#a#b",
  "https://ex\u00e4mple.com/\u00fc",
  "http://example.com/?q=\u00fc",
  "ftp://example.com:21/x", "ws://example.com:80/s", "wss://example.com:443/s",
  "file:///a/b", "file://localhost/a", "file:///a%20b", "file://host/a",
  "file:///a/../b", "file:///",
  "mailto:someone@example.com", "mailto:a@b?subject=hi",
  "tel:+1-816-555-1212", "urn:isbn:0451450523",
  "data:text/plain,hello", "javascript:alert(1)", "about:blank",
  "foo://host/a/b?c#d", "foo:/a/b", "foo:a", "non-spec:/p",
  "http://example.com/a?b=1#c", "http://xn--e1afmkfd.xn--p1ai/",
  "http://example.com/\u00fcn\u00efcode/\u00fcn\u00efcode",
  "https://example.com:65535/", "https://example.com:65536/",
  "http://example.com?q=a%2Fb#f%2Fg",
  // The refusal branch. A differential that only recorded successes would
  // pass just as happily for a port that answers "" for anything it cannot
  // parse, so the inputs node rejects are recorded too.
  "", "not a url", "a", "://x", "http://", "https://ex ample.com/",
  "http://[::1/", "http://example.com:-1/", "https://example.com:65536",
];

const BASES = [
  "http://base.example/dir/file?q=1#h",
  "non-spec:/p",
];

const SETTER_VALUES = {
  protocol: ["https", "http", "https:", "file", "foo", "mailto", "", "1http", "ht tp", "HTTP"],
  username: ["", "u", "user name", "u%40x", U_UML],
  password: ["", "p", "p:ss", U_UML],
  host: ["", "example.com", "other.example:8080", "other.example:", "[::1]:8080", "[::1]", "bad host", "ex ample.com"],
  hostname: ["", "other.example", "other.example:8080", "[::1]", "bad host"],
  port: ["", "0", "80", "443", "8080", "65535", "65536", "abc", "-1", "8080abc"],
  pathname: ["", "/", "/x/y", "x/y", "/a b", "/a%2Fb", "/a#b", "/a?b"],
  search: ["", "?", "?a=1", "a=1", "?a=1&b=2", "?a b", "?a=\u00fc"],
  hash: ["", "#", "#f", "f", "#a b", "#a#b", "#\u00fc"],
};

export function __pi_url_differential() {
  const result = {};

  result.parse = {};
  for (const input of INPUTS) result.parse[input] = makeUrl(input);

  result.parseWithBase = {};
  for (const base of BASES) {
    const key = "base=" + base;
    result.parseWithBase[key] = {};
    for (const input of [
      "", "/", "a", "./a", "../a", "../../a", "//other.example/x", "?q", "#h",
      "a?q#h", "http://abs/x", "mailto:a@b", "file:///f", "?a=1#z",
    ]) {
      result.parseWithBase[key][input] = makeUrl(input, base);
    }
  }

  result.setters = {};
  for (const input of [
    "http://example.com/a?b#c", "https://u:p@example.com:8080/a/b?q=1#f",
    "file:///a/b", "mailto:someone@example.com", "foo://host/a/b",
    "non-spec:/p", "about:blank", "http://[::1]:8080/a",
  ]) {
    for (const field of SETTER_TARGETS) {
      const key = input + " " + field;
      result.setters[key] = {};
      for (const value of SETTER_VALUES[field]) {
        let url;
        try {
          url = new URL(input);
        } catch (e) {
          result.setters[key][value] = { skipped: "input does not parse" };
          continue;
        }
        try {
          url[field] = value;
          result.setters[key][value] = readUrl(url);
        } catch (e) {
          result.setters[key][value] = { threw: e.name, message: e.message };
        }
      }
    }
  }

  result.statics = {
    canParse: [
      URL.canParse("http://a/"), URL.canParse("not a url"), URL.canParse(""),
      URL.canParse("a", "http://b/"), URL.canParse("a"),
    ],
    parseOk: (() => { const u = URL.parse("http://a/b?q#f"); return u === null ? null : readUrl(u); })(),
    parseNull: URL.parse("not a url"),
    parseWithBase: (() => { const u = URL.parse("a", "http://b/c/d"); return u === null ? null : readUrl(u); })(),
  };

  const paramsCases = [
    undefined, null, "", "a=1", "?a=1", "a=1&b=2&a=3", "a", "a=", "=a", "=",
    "a+b=c+d", "a%20b=c%20d", "%zz=1", "a=1&a=2&a=3", "  a  =  1  ",
    "a=\u00fc&b=" + EMOJI, "a[]=1&a[]=2",
  ];
  result.params = {};
  for (const input of paramsCases) {
    const key = input === undefined ? "<none>" : input === null ? "<null>" : JSON.stringify(input);
    try {
      const p = input === undefined ? new URLSearchParams() : new URLSearchParams(input);
      result.params[key] = {
        ok: true, text: p.toString(), size: p.size,
        entries: [...p.entries()], keys: [...p.keys()], values: [...p.values()],
        getA: p.get("a"), getMissing: p.get("zz"), hasA: p.has("a"), hasZ: p.has("zz"),
      };
    } catch (e) {
      result.params[key] = { ok: false, name: e.name, message: e.message };
    }
  }

  result.paramsInit = {
    fromObject: (() => { const p = new URLSearchParams({ a: "1", b: "2" }); return p.toString(); })(),
    fromSequence: (() => { const p = new URLSearchParams([["a", "1"], ["b", "2"]]); return p.toString(); })(),
    fromEntries: (() => { const p = new URLSearchParams(new Map([["a", "1"]])); return p.toString(); })(),
    fromNumber: (() => { try { return new URLSearchParams(5).toString(); } catch (e) { return e.name; } })(),
    fromBadSequence: (() => { try { return new URLSearchParams([1]).toString(); } catch (e) { return e.name; } })(),
  };

  result.paramsMutation = (() => {
    const p = new URLSearchParams("b=2&a=1&c=3&a=4");
    p.append("d", "4");
    p.set("a", "9");
    p.delete("c");
    p.sort();
    const sorted = p.toString();
    p.delete("zz");
    const multi = new URLSearchParams(U_UML + "=1&a=2&Z=3");
    multi.sort();
    return {
      sorted, afterMissingDelete: p.toString(), size: p.size,
      getA: p.get("a"), getAllA: p.getAll("a"),
      multi: multi.toString(),
    };
  })();

  // The value-taking `delete` / `has` forms arrived in the standard in 2023
  // and node has them. They are recorded separately because they are the
  // easiest accessor to get half-right: both halves decide what matches, and
  // neither difference is visible on a list with no duplicates — so every
  // list here has some.
  result.paramsValueDelete = {};
  for (const [list, name, value] of [
    ["a=1&b=1&b=2&b=1", "b", "1"],
    ["a=1&b=1&b=2", "b", "9"],
    ["a=1&b=1&b=2", "zz", "1"],
    ["a=1&b=1&b=2", "b", undefined],
    ["a=1&a=1&a=1", "a", "1"],
    ["a=&a=1", "a", ""],
  ]) {
    const label = name + "\u0000" + String(value);
    const p = new URLSearchParams(list);
    p.delete(name, value);
    const after = p.toString();
    result.paramsValueDelete[label] = {
      after, size: p.size, hasValue: p.has(name, value),
      hasOther: p.has(name, value === "1" ? "2" : "1"),
    };
  }

  result.paramsLive = (() => {
    const url = new URL("http://example.com/a?x=1");
    const out = { before: url.href, identityStable: url.searchParams === url.searchParams };
    url.searchParams.append("y", "2");
    out.afterAppend = url.href;
    url.searchParams.set("x", "7");
    out.afterSet = url.href;
    url.searchParams.delete("y");
    out.afterDelete = url.href;
    out.searchAfter = url.search;
    return out;
  })();

  result.paramsEncoding = {
    roundTrip: (() => {
      const p = new URLSearchParams();
      for (const value of ["*", "-", ".", "_", "~", " ", "+", "&", "=", "%", U_UML, EMOJI, "!'()"]) {
        p.append("k", value);
      }
      return p.toString();
    })(),
  };

  return result;
}
