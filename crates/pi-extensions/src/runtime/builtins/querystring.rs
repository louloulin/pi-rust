//! `node:querystring` — the legacy query-string codec.
//!
//! # Why this exists alongside `URLSearchParams`
//!
//! Node has had the WHATWG parser for years and still ships this module,
//! and the corpus imports it: `URLSearchParams` answers a *different*
//! contract, and the differences are observable. `querystring.parse`
//! returns a plain object whose values are strings (or arrays of them),
//! honours a custom separator/equator (`parse("a;b=c", ";", "=")`), and
//! stops at `maxKeys`; none of those are `URLSearchParams`' shape.
//!
//! # What is here, and what is not
//!
//! `parse` / `stringify` / `escape` / `unescape` and their `encode` /
//! `decode` aliases — the whole module surface on node v24.16.0. The
//! percent-encoding pair follows node's table exactly: `escape` leaves
//! `A-Z a-z 0-9 - _ . ! ~ * ' ( )` alone and hex-encodes the rest as
//! UTF-8, and `unescape` treats `+` as a space (which `decodeURIComponent`
//! does *not* — it is the one behaviour an extension depends on that the
//! WHATWG helpers do not have).
//!
//! `maxKeys` is honoured as node honours it: a cap of `0` answers an empty
//! object, a negative one is treated as no cap at all.

use super::VirtualModule;

/// `node:querystring` (and the bare alias).
pub(crate) const MODULE: VirtualModule = VirtualModule {
    specifier: "node:querystring",
    aliases: &["querystring"],
    exports: EXPORTS,
    install_script: INSTALL_SCRIPT,
};

/// Every name `node:querystring` publishes, `default` excluded.
pub(crate) const EXPORTS: &[&str] = &[
    "parse",
    "stringify",
    "escape",
    "unescape",
    "encode",
    "decode",
];

const INSTALL_SCRIPT: &str = r#"
(() => {
  const __pi_querystring_module = (() => {
  // The two characters a query value may carry unescaped, beyond what
  // `encodeURIComponent` already leaves alone. Node's table is
  // `A-Z a-z 0-9 - _ . ! ~ * ' ( )`, which is `encodeURIComponent`'s set
  // plus `! ' ( ) *`.
  const UNESCAPED = /[A-Za-z0-9\-_.!~*'()]/;

  function escapeChar(char) {
    if (UNESCAPED.test(char)) return char;
    const bytes = new TextEncoder().encode(char);
    let out = "";
    for (const byte of bytes) {
      out += "%" + byte.toString(16).toUpperCase().padStart(2, "0");
    }
    return out;
  }

  function escape(string) {
    return String(string).replace(/[^A-Za-z0-9\-_.!~*'()]/g, escapeChar);
  }

  // `unescape` is `decodeURIComponent` plus the `+`-is-a-space rule, which
  // is the one behaviour a caller means when it reaches for this module
  // instead of the WHATWG helpers.
  function unescape(string) {
    return decodeURIComponent(String(string).replace(/\+/g, " "));
  }

  function parse(qs, sep, eq, options) {
    const separator = sep === undefined || sep === null ? "&" : String(sep);
    const equator = eq === undefined || eq === null ? "=" : String(eq);
    const maxKeys =
      options !== null && options !== undefined && options.maxKeys !== undefined
        ? Number(options.maxKeys)
        : 1000;
    const object = {};
    if (typeof qs !== "string" || qs.length === 0) return object;
    const pairs = qs.split(separator);
    // A cap of `0` answers an empty object and a negative one means "no
    // cap" — node's own two readings of the same option.
    const limit = maxKeys === 0 ? 0 : maxKeys < 0 ? pairs.length : maxKeys;
    for (let index = 0; index < pairs.length && index < limit; index++) {
      const pair = pairs[index];
      if (pair === "") continue;
      const eqAt = pair.indexOf(equator);
      const rawKey = eqAt === -1 ? pair : pair.slice(0, eqAt);
      const rawValue = eqAt === -1 ? "" : pair.slice(eqAt + equator.length);
      const key = unescape(rawKey);
      const value = unescape(rawValue);
      if (!Object.prototype.hasOwnProperty.call(object, key)) {
        object[key] = value;
      } else if (Array.isArray(object[key])) {
        object[key].push(value);
      } else {
        object[key] = [object[key], value];
      }
    }
    return object;
  }

  function stringify(object, sep, eq, options) {
    const separator = sep === undefined || sep === null ? "&" : String(sep);
    const equator = eq === undefined || eq === null ? "=" : String(equator);
    if (object === null || typeof object !== "object") return "";
    const parts = [];
    for (const key of Object.keys(object)) {
      const encodedKey = escape(key);
      const value = object[key];
      if (Array.isArray(value)) {
        for (const entry of value) {
          parts.push(encodedKey + equator + escape(entry));
        }
      } else if (value !== undefined) {
        parts.push(encodedKey + equator + escape(value));
      }
    }
    return parts.join(separator);
  }

  const mod = {
    parse: parse,
    stringify: stringify,
    escape: escape,
    unescape: unescape,
  };
  // The two aliases node has published since the module existed; they are
  // the same functions and `Object.is(querystring.encode, querystring.escape)`
  // holds here as it does there.
  mod.encode = escape;
  mod.decode = unescape;
  mod.default = mod;
  return mod;
})();

  globalThis.__pi_virtual_modules["node:querystring"] = __pi_querystring_module;
  globalThis.__pi_virtual_modules["querystring"] = __pi_querystring_module;
})();
"#;
