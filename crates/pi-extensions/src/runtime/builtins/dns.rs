//! `node:dns` and `node:dns/promises` — the name-resolution surface.
//!
//! # What is Rust here, and what it bought
//!
//! Node's `dns.lookup` is `getaddrinfo(3)`, the same system resolver the
//! host's own `node:net` dial already uses (`net_tcp::dial`). Publishing it
//! through the module surface is therefore one host op over `ToSocketAddrs`
//! — no DNS client, no resolver crate, no packet encoder. What the crates
//! *cannot* give, and this module honestly refuses, is the record-query half
//! (`resolve4`, `resolveMx`, `resolveTxt`, …): those are DNS wire queries
//! (`A` / `MX` / `TXT` / `SOA`), which need a DNS client the offline registry
//! does not carry, and answering one with a `getaddrinfo` result would be a
//! plausible-shaped lie.
//!
//! `pi-web-access` reaches for exactly one name — `lookup` with
//! `{ all: true }`, to run its SSRF check against every address a hostname
//! resolves to. That is the working half; everything else is a named
//! failure, because a name that exists and throws is a better compatibility
//! story than a name that does not exist at all.
//!
//! # The split between the two modules is Node's
//!
//! `node:dns` is callback-style and carries the three `hints` flags
//! (`ADDRCONFIG`, `ALL`, `V4MAPPED`) and a `promises` property; the promise
//! submodule has the same names minus those flags and minus itself. The host
//! checks each registered specifier's published keys against its own
//! declared list, so both spellings are a contract, not an object that
//! happens to exist.

use super::VirtualModule;

/// `node:dns` (and the bare `dns` alias).
pub(crate) const MODULE: VirtualModule = VirtualModule {
    specifier: "node:dns",
    aliases: &["dns"],
    exports: EXPORTS,
    install_script: INSTALL_SCRIPT,
};

/// `node:dns/promises` (and the bare `dns/promises` alias).
pub(crate) const PROMISES_MODULE: VirtualModule = VirtualModule {
    specifier: "node:dns/promises",
    aliases: &["dns/promises"],
    exports: PROMISES_EXPORTS,
    install_script: INSTALL_SCRIPT,
};

/// Every name `node:dns` publishes, `default` excluded.
pub(crate) const EXPORTS: &[&str] = &[
    // The `lookup` hints, integers on this module only.
    "ADDRCONFIG",
    "ALL",
    "V4MAPPED",
    // getaddrinfo error codes, values read from Node v24.16.0.
    "ADDRGETNETWORKPARAMS",
    "BADFAMILY",
    "BADFLAGS",
    "BADHINTS",
    "BADNAME",
    "BADQUERY",
    "BADRESP",
    "BADSTR",
    "CANCELLED",
    "CONNREFUSED",
    "DESTRUCTION",
    "EOF",
    "FILE",
    "FORMERR",
    "LOADIPHLPAPI",
    "NODATA",
    "NOMEM",
    "NONAME",
    "NOTFOUND",
    "NOTIMP",
    "NOTINITIALIZED",
    "REFUSED",
    "SERVFAIL",
    "TIMEOUT",
    // The surface.
    "Resolver",
    "getDefaultResultOrder",
    "getServers",
    "lookup",
    "lookupService",
    "promises",
    "resolve",
    "resolve4",
    "resolve6",
    "resolveAny",
    "resolveCaa",
    "resolveCname",
    "resolveMx",
    "resolveNaptr",
    "resolveNs",
    "resolvePtr",
    "resolveSoa",
    "resolveSrv",
    "resolveTlsa",
    "resolveTxt",
    "reverse",
    "setDefaultResultOrder",
    "setServers",
];

/// Every name `node:dns/promises` publishes: the same surface without the
/// three `hints` flags and without a `promises` property pointing at itself.
pub(crate) const PROMISES_EXPORTS: &[&str] = &[
    "ADDRGETNETWORKPARAMS",
    "BADFAMILY",
    "BADFLAGS",
    "BADHINTS",
    "BADNAME",
    "BADQUERY",
    "BADRESP",
    "BADSTR",
    "CANCELLED",
    "CONNREFUSED",
    "DESTRUCTION",
    "EOF",
    "FILE",
    "FORMERR",
    "LOADIPHLPAPI",
    "NODATA",
    "NOMEM",
    "NONAME",
    "NOTFOUND",
    "NOTIMP",
    "NOTINITIALIZED",
    "REFUSED",
    "Resolver",
    "SERVFAIL",
    "TIMEOUT",
    "getDefaultResultOrder",
    "getServers",
    "lookup",
    "lookupService",
    "resolve",
    "resolve4",
    "resolve6",
    "resolveAny",
    "resolveCaa",
    "resolveCname",
    "resolveMx",
    "resolveNaptr",
    "resolveNs",
    "resolvePtr",
    "resolveSoa",
    "resolveSrv",
    "resolveTlsa",
    "resolveTxt",
    "reverse",
    "setDefaultResultOrder",
    "setServers",
];

/// The two module objects and their aliases.
const INSTALL_SCRIPT: &str = r#"
(() => {
  const lookupOp = (args) => globalThis.__pi_node_call("dns.lookup", args);

  // getaddrinfo's error codes, transcribed from Node v24.16.0 rather than
  // spelled from the name: every one is "E" + the symbol except `EOF`.
  const CODES = {
    NODATA: "ENODATA",
    FORMERR: "EFORMERR",
    SERVFAIL: "ESERVFAIL",
    NOTFOUND: "ENOTFOUND",
    NOTIMP: "ENOTIMP",
    REFUSED: "EREFUSED",
    BADQUERY: "EBADQUERY",
    BADNAME: "EBADNAME",
    BADFAMILY: "EBADFAMILY",
    BADRESP: "EBADRESP",
    CONNREFUSED: "ECONNREFUSED",
    TIMEOUT: "ETIMEOUT",
    EOF: "EOF",
    FILE: "EFILE",
    NOMEM: "ENOMEM",
    DESTRUCTION: "EDESTRUCTION",
    BADSTR: "EBADSTR",
    BADFLAGS: "EBADFLAGS",
    NONAME: "ENONAME",
    BADHINTS: "EBADHINTS",
    NOTINITIALIZED: "ENOTINITIALIZED",
    LOADIPHLPAPI: "ELOADIPHLPAPI",
    ADDRGETNETWORKPARAMS: "EADDRGETNETWORKPARAMS",
    CANCELLED: "ECANCELLED",
  };

  const unsupported = (name) => () => {
    throw new Error(
      "node:dns." + name + " needs a DNS-record backend this host does not " +
      "carry; only lookup() (the system resolver) is available"
    );
  };

  class Resolver {
    constructor() {
      throw new Error(
        "node:dns.Resolver needs a DNS-record backend this host does not " +
        "carry; use the module-level lookup() (the system resolver) instead"
      );
    }
  }

  // `verbatim` is the only order the system resolver can honour — it does
  // not reorder — so `getDefaultResultOrder` answers it and
  // `setDefaultResultOrder` records a choice it cannot act on rather than
  // pretending to reorder.
  let resultOrder = "verbatim";
  const getDefaultResultOrder = () => resultOrder;
  const setDefaultResultOrder = (value) => {
    if (value !== "verbatim" && value !== "ipv4first" && value !== "ipv6first") {
      throw new Error(
        "The argument 'order' must be 'verbatim', 'ipv4first', or " +
        "'ipv6first'. Received '" + value + "'"
      );
    }
    resultOrder = value;
  };

  const defer = (fn) => {
    if (typeof queueMicrotask === "function") queueMicrotask(fn);
    else fn();
  };

  // The host op answers every address, deduplicated and family-filtered;
  // the two modules differ only in how they hand that list back.
  const lookupAddresses = (hostname, options) => {
    const opts = typeof options === "number" ? { family: options } : options || {};
    const answer = lookupOp({
      hostname: String(hostname),
      family: opts.family === undefined ? 0 : opts.family,
      all: opts.all === true,
    });
    return answer.addresses;
  };
  const shape = (addresses, all) =>
    all ? addresses : { address: addresses[0].address, family: addresses[0].family };

  const common = () => {
    const mod = Object.assign({}, CODES);
    mod.getDefaultResultOrder = getDefaultResultOrder;
    mod.setDefaultResultOrder = setDefaultResultOrder;
    mod.lookupService = unsupported("lookupService");
    mod.getServers = unsupported("getServers");
    mod.setServers = unsupported("setServers");
    mod.resolve = unsupported("resolve");
    mod.resolve4 = unsupported("resolve4");
    mod.resolve6 = unsupported("resolve6");
    mod.resolveAny = unsupported("resolveAny");
    mod.resolveCaa = unsupported("resolveCaa");
    mod.resolveCname = unsupported("resolveCname");
    mod.resolveMx = unsupported("resolveMx");
    mod.resolveNaptr = unsupported("resolveNaptr");
    mod.resolveNs = unsupported("resolveNs");
    mod.resolvePtr = unsupported("resolvePtr");
    mod.resolveSoa = unsupported("resolveSoa");
    mod.resolveSrv = unsupported("resolveSrv");
    mod.resolveTlsa = unsupported("resolveTlsa");
    mod.resolveTxt = unsupported("resolveTxt");
    mod.reverse = unsupported("reverse");
    mod.Resolver = Resolver;
    return mod;
  };

  // `node:dns` — callback style. The callback runs on the microtask queue so
  // a caller that does `dns.lookup(h, cb); after();` sees `after` first, the
  // way Node orders it.
  const dns = common();
  dns.ADDRCONFIG = 1024;
  dns.ALL = 256;
  dns.V4MAPPED = 2048;
  dns.lookup = (hostname, options, callback) => {
    if (typeof options === "function") {
      callback = options;
      options = {};
    }
    const all = typeof options === "object" && options !== null && options.all === true;
    let addresses;
    try {
      addresses = lookupAddresses(hostname, options);
    } catch (error) {
      defer(() => callback(error));
      return;
    }
    const answer = shape(addresses, all);
    defer(() => callback(null, answer));
  };

  // `node:dns/promises` — promise style.
  const promises = common();
  promises.lookup = async (hostname, options) => {
    const all = typeof options === "object" && options !== null && options.all === true;
    return shape(lookupAddresses(hostname, options), all);
  };

  dns.promises = promises;
  dns.default = dns;
  promises.default = promises;
  globalThis.__pi_virtual_modules["node:dns"] = dns;
  globalThis.__pi_virtual_modules["dns"] = dns;
  globalThis.__pi_virtual_modules["node:dns/promises"] = promises;
  globalThis.__pi_virtual_modules["dns/promises"] = promises;
})();
"#;

#[cfg(test)]
mod tests {
    use super::*;

    /// The published-key contract is enforced at boot (the host compares the
    /// fragment's keys against these lists name-for-name); what is worth
    /// pinning here is the *shape* of the split, so a later edit that moves
    /// a name between the two modules is visible next to the lists.
    #[test]
    fn the_promise_module_is_the_callback_module_minus_the_flags() {
        assert_eq!(EXPORTS.len(), 50);
        assert_eq!(PROMISES_EXPORTS.len(), 46);
        for flag in ["ADDRCONFIG", "ALL", "V4MAPPED", "promises"] {
            assert!(EXPORTS.contains(&flag), "`node:dns` should carry `{flag}`");
            assert!(
                !PROMISES_EXPORTS.contains(&flag),
                "`node:dns/promises` should not carry `{flag}`"
            );
        }
        // Every other name is common to both spellings.
        for name in PROMISES_EXPORTS {
            assert!(
                EXPORTS.contains(name),
                "`{name}` is on the promise module but not the callback one"
            );
        }
    }

    #[test]
    fn the_fragment_registers_all_four_specifiers() {
        for specifier in ["node:dns", "dns", "node:dns/promises", "dns/promises"] {
            assert!(
                INSTALL_SCRIPT.contains(&format!(
                    "globalThis.__pi_virtual_modules[\"{specifier}\"] ="
                )),
                "the fragment does not register `{specifier}`"
            );
        }
    }
}
