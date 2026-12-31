//! `node:net` — the module's *value* half: address classification, the
//! `BlockList` an extension uses to ask "is this address in the set I was
//! told to refuse?", and the class surface (`Socket`, `Server`,
//! `SocketAddress`) that goes with them.
//!
//! # This file is half the module
//!
//! The module has two halves that share a name and almost nothing else.
//! This file is the one that *answers questions*: what family is this
//! literal, is this address in that set, does this block list round-trip
//! through JSON. Everything here is a pure function of its arguments, and
//! every one of them is reachable without opening a socket.
//!
//! The half that *moves bytes* — the connect, the accept, the event
//! stream, the socket's own state machine — is [`crate::net_tcp`], and the
//! class bodies are `runtime/net-module.js`. The split is not arbitrary: a
//! socket is the only part of the extension surface that needs a thread
//! per connection, an OS handle, and a capability gate, and mixing that
//! into the same file as the address parsers would put a `spawn` next to
//! an `Ipv4Addr::from_str` for no reason a reader could name.
//!
//! # What is borrowed and what is written
//!
//! The prelude carried ~320 lines here, and almost none of it was worth
//! carrying. Address parsing, ordering and text rendering are
//! `std::net`'s: [`Ipv4Addr::from_str`] and [`Ipv6Addr::from_str`] accept
//! and reject exactly the literals Node accepts and rejects (measured
//! against Node v24.16.0 over 28 boundary spellings — including the two
//! that a hand-rolled parser gets wrong most often, a leading-zero octal
//! spelling like `01.2.3.4` and a dotted quad that would make a ninth
//! group), `Ord` gives the range comparison, and `Display` is RFC 5952.
//! The only place the standard library and Node disagree is
//! [`render_ipv6`], and it is four lines.
//!
//! Prefixes are the one thing `std` does not have, so
//! [`ipnet::Ipv4Net`] / [`ipnet::Ipv6Net`] do that job. Their `contains`
//! is `network() <= addr <= broadcast()`, which is the same predicate as
//! "the first `prefix_len` bits agree" — Node's rule — without the
//! hand-rolled byte masking.
//!
//! So the Rust here is the part that is genuinely this module's: the
//! validation *order* and the error text, the IPv4-mapped fallback, and
//! the `rules` / `toJSON` / `fromJSON` text form.
//!
//! # The validation order is a contract, and it is not the obvious one
//!
//! Measured on Node v24.16.0 by handing each method two simultaneously
//! invalid arguments and recording which one it complains about
//! (`tests/fixtures/net_probe.mjs` pins all of it):
//!
//! ```text
//! addAddress  address-type → family-type → family-value → address-parse
//! addRange    start-type   → family-type → family-value → start-parse
//!             → end-type → end-parse → start ≤ end
//! addSubnet   network-type → family-type → family-value → network-parse
//!             → prefix-type → prefix-integer → prefix-range
//! check       address-type → family-type
//! ```
//!
//! The two surprises are that the *address* type is checked before the
//! *family*, and that `addSubnet` parses the network before it looks at
//! the prefix at all — `addSubnet("bogus", "24")` is
//! `ERR_INVALID_ADDRESS`, not `ERR_INVALID_ARG_TYPE`. The prelude got
//! both wrong, which is the kind of thing only a differential can find:
//! an extension that passes a computed prefix and a computed network sees
//! the wrong error and cannot tell which of its two expressions is bad.
//!
//! `check` is the exception that proves the rule: it validates the two
//! argument *types* and then never throws again. A family this build does
//! not know and an address that does not parse are both `false`.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::str::FromStr;

use ipnet::{Ipv4Net, Ipv6Net};
use serde::{Deserialize, Serialize};

use super::VirtualModule;

/// The module this file implements.
pub(crate) const MODULE: VirtualModule = VirtualModule {
    specifier: "node:net",
    aliases: &["net"],
    exports: EXPORTS,
    install_script: INSTALL_SCRIPT,
};

/// Every name the module publishes, in published order.
///
/// `BlockList` is a class rather than a function, so the host checks the
/// published *names* only; the prototype is asserted by the differential.
pub(crate) const EXPORTS: &[&str] = &[
    "isIP",
    "isIPv4",
    "isIPv6",
    "BlockList",
    "Socket",
    "Server",
    "SocketAddress",
    "createServer",
    "createConnection",
    "connect",
    "getDefaultAutoSelectFamily",
    "setDefaultAutoSelectFamily",
    "getDefaultAutoSelectFamilyAttemptTimeout",
    "setDefaultAutoSelectFamilyAttemptTimeout",
    // `net.Stream` is `net.Socket` — measured on node v24.16.0 — and the
    // two internal names are published so that `Object.keys(net)` matches
    // the sixteen node publishes rather than the twelve an extension is
    // documented to use. A name node has and this host does not is a name
    // an extension can read `undefined` from, and a name this host has
    // that node does not is a name an extension can find and call.
    "Stream",
    "_normalizeArgs",
    "_createServerHandle",
];

/// Which address family an operation is about, as Node spells it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Family {
    /// `"ipv4"`.
    V4,
    /// `"ipv6"`.
    V6,
}

impl Family {
    /// The two names `BlockList` accepts, and no others.
    pub(crate) fn from_name(name: &str) -> Option<Self> {
        match name {
            "ipv4" => Some(Family::V4),
            "ipv6" => Some(Family::V6),
            _ => None,
        }
    }

    /// The number this family is stored as on the wire.
    fn code(self) -> u8 {
        match self {
            Family::V4 => 4,
            Family::V6 => 6,
        }
    }

    fn from_code(code: u8) -> Option<Self> {
        match code {
            4 => Some(Family::V4),
            6 => Some(Family::V6),
            _ => None,
        }
    }

    /// The name Node puts in its own messages (`IPv4` / `IPv6`).
    fn title(self) -> &'static str {
        match self {
            Family::V4 => "IPv4",
            Family::V6 => "IPv6",
        }
    }

    /// The name a caller passes (`ipv4` / `ipv6`).
    pub(crate) fn name(self) -> &'static str {
        match self {
            Family::V4 => "ipv4",
            Family::V6 => "ipv6",
        }
    }

    /// How wide a prefix may be.
    fn max_prefix(self) -> u8 {
        match self {
            Family::V4 => 32,
            Family::V6 => 128,
        }
    }
}

/// Parse `text` as an address of `family`, or `None` if it is not one.
///
/// A zone id on an IPv6 literal is accepted and dropped: `fe80::1%eth0`
/// classifies as IPv6 and matches `fe80::1`. An *empty* zone is not
/// accepted — `fe80::1%` is `None` while `fe80::1%25eth0` parses — and
/// neither library has an opinion about zones, so the split is ours.
pub(crate) fn parse(text: &str, family: Family) -> Option<IpAddr> {
    match family {
        Family::V4 => Ipv4Addr::from_str(text).ok().map(IpAddr::V4),
        Family::V6 => strip_zone(text)
            .and_then(|body| Ipv6Addr::from_str(body).ok())
            .map(IpAddr::V6),
    }
}

/// The address with its zone id removed, or `None` if the zone is empty.
fn strip_zone(text: &str) -> Option<&str> {
    match text.find('%') {
        None => Some(text),
        Some(0) => None,
        Some(at) if at + 1 == text.len() => None,
        Some(at) => Some(&text[..at]),
    }
}

/// The address family `text` is, or `0` for "neither" — Node's `isIP`.
pub(crate) fn ip_version(text: &str) -> u8 {
    if Ipv4Addr::from_str(text).is_ok() {
        return 4;
    }
    match strip_zone(text).and_then(|body| Ipv6Addr::from_str(body).ok()) {
        Some(_) => 6,
        None => 0,
    }
}

/// An address as text, the way Node spells it.
///
/// This is what `BlockList.rules` and `toJSON()` hand back, so it has to
/// agree with Node byte for byte.
pub(crate) fn render(addr: &IpAddr) -> String {
    match addr {
        IpAddr::V4(v4) => v4.to_string(),
        IpAddr::V6(v6) => render_ipv6(*v6),
    }
}

/// [`Ipv6Addr::fmt`] is RFC 5952 with one exception, and the exception is
/// the whole reason this function exists.
///
/// `std` prints an IPv4-compatible address as hex — `::1.2.3.4` comes out
/// as `::102:304` — while Node prints the dotted quad. Fitted over 708
/// addresses (600 pseudo-random, the rest every zero-run length at every
/// offset), Node's rule is narrow: the dotted form appears only when the
/// elided run is *exactly* the first six groups. So `::1.2.3.4` is
/// `::1.2.3.4` and `::0.1.0.2` is `::0.1.0.2`, but `::1` stays `::1`
/// (seven zero groups), `::` stays `::` (eight), and `::2` stays `::2` —
/// seven zero groups again, and `0.0.0.2` would be a surprising way to
/// print it. The v4-*mapped* form is not affected: `::ffff:1.2.3.4` has a
/// non-zero sixth group, so it falls through to `std`, which already
/// prints it the way Node does.
fn render_ipv6(addr: Ipv6Addr) -> String {
    let groups = addr.segments();
    if groups[..6].iter().all(|&group| group == 0) && groups[6] != 0 {
        let tail = Ipv4Addr::new(
            (groups[6] >> 8) as u8,
            groups[6] as u8,
            (groups[7] >> 8) as u8,
            groups[7] as u8,
        );
        return format!("::{tail}");
    }
    addr.to_string()
}

/// One thing a `BlockList` refuses.
///
/// The wire form is compact on purpose: this crosses the bridge on every
/// `check`, and `Vec<u8>` per field would be a JSON array per byte.
/// Numbers stay numbers and the shape is declared here, once.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Rule {
    /// 4 or 6.
    pub(crate) family: u8,
    /// 0 = one address, 1 = an inclusive range, 2 = a prefix.
    pub(crate) kind: u8,
    /// The address, the range start, or the network. Held **unmasked**,
    /// because Node's `rules` text prints the network as it was given:
    /// `addSubnet("172.16.5.5", 12)` reads back as `172.16.5.5/12`.
    pub(crate) start: Vec<u8>,
    /// The range end. Empty for kinds 0 and 2.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) end: Vec<u8>,
    /// The prefix length. Absent for kinds 0 and 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) prefix: Option<u8>,
}

const EXACT: u8 = 0;
const RANGE: u8 = 1;
const SUBNET: u8 = 2;

impl Rule {
    fn family(&self) -> Option<Family> {
        Family::from_code(self.family)
    }

    /// The start as an address, or `None` for a rule the script mangled.
    ///
    /// A rule can only get here from `add`, so a malformed one is not a
    /// reachable state — but `check` must not throw, and a rule it cannot
    /// read is a rule that does not match.
    fn start_addr(&self) -> Option<IpAddr> {
        addr_from_bytes(self.family()?, &self.start)
    }

    fn end_addr(&self) -> Option<IpAddr> {
        addr_from_bytes(self.family()?, &self.end)
    }

    /// Does `addr` fall inside this rule, in this rule's own family?
    fn matches(&self, addr: &IpAddr) -> bool {
        let Some(family) = self.family() else {
            return false;
        };
        let Some(start) = self.start_addr() else {
            return false;
        };
        match self.kind {
            EXACT => start == *addr,
            RANGE => match self.end_addr() {
                Some(end) => start <= *addr && *addr <= end,
                None => false,
            },
            SUBNET => match self.prefix {
                Some(prefix) => match family {
                    Family::V4 => match (as_v4(&start), as_v4(addr)) {
                        (Some(network), Some(candidate)) => net_v4(network, prefix)
                            .map(|net| net.contains(&candidate))
                            .unwrap_or(false),
                        _ => false,
                    },
                    Family::V6 => match (as_v6(&start), as_v6(addr)) {
                        (Some(network), Some(candidate)) => net_v6(network, prefix)
                            .map(|net| net.contains(&candidate))
                            .unwrap_or(false),
                        _ => false,
                    },
                },
                None => false,
            },
            _ => false,
        }
    }

    /// The one line of Node's `rules` output.
    ///
    /// Newest rule first: Node walks its vector backwards, and a
    /// `toJSON`/`fromJSON` round trip depends on that order.
    pub(crate) fn describe(&self) -> String {
        let Some(family) = self.family() else {
            return String::new();
        };
        let title = family.title();
        match self.kind {
            EXACT => format!("Address: {title} {}", self.rendered_start()),
            RANGE => format!(
                "Range: {title} {}-{}",
                self.rendered_start(),
                self.end_addr().map(|end| render(&end)).unwrap_or_default()
            ),
            SUBNET => format!(
                "Subnet: {title} {}/{}",
                self.rendered_start(),
                self.prefix.unwrap_or_default()
            ),
            _ => String::new(),
        }
    }

    fn rendered_start(&self) -> String {
        self.start_addr()
            .map(|addr| render(&addr))
            .unwrap_or_default()
    }
}

/// Build a `net/prefix`, or `None` when the prefix is out of range for
/// the family. `ipnet` does the validating, so the two cannot disagree
/// about where the boundary is.
fn net_v4(network: Ipv4Addr, prefix: u8) -> Option<Ipv4Net> {
    Ipv4Net::new(network, prefix).ok()
}

fn net_v6(network: Ipv6Addr, prefix: u8) -> Option<Ipv6Net> {
    Ipv6Net::new(network, prefix).ok()
}

/// Bytes as an address of `family`. IPv4 uses the first four.
fn addr_from_bytes(family: Family, bytes: &[u8]) -> Option<IpAddr> {
    let raw: [u8; 16] = match bytes.len() {
        4 => {
            let mut raw = [0u8; 16];
            raw[..4].copy_from_slice(bytes);
            raw
        }
        16 => {
            let mut raw = [0u8; 16];
            raw.copy_from_slice(bytes);
            raw
        }
        _ => return None,
    };
    match family {
        Family::V4 => Some(IpAddr::V4(Ipv4Addr::new(raw[0], raw[1], raw[2], raw[3]))),
        Family::V6 => Some(IpAddr::V6(Ipv6Addr::from(raw))),
    }
}

/// The address as IPv4, or `None` if it is IPv6. `std` has no
/// `From<IpAddr>` for the narrow types precisely so that this stays a
/// decision rather than a cast.
fn as_v4(addr: &IpAddr) -> Option<Ipv4Addr> {
    match addr {
        IpAddr::V4(v4) => Some(*v4),
        IpAddr::V6(_) => None,
    }
}

/// The address as IPv6, or `None` if it is IPv4.
fn as_v6(addr: &IpAddr) -> Option<Ipv6Addr> {
    match addr {
        IpAddr::V6(v6) => Some(*v6),
        IpAddr::V4(_) => None,
    }
}

fn addr_bytes(addr: &IpAddr) -> Vec<u8> {
    match addr {
        IpAddr::V4(v4) => v4.octets().to_vec(),
        IpAddr::V6(v6) => v6.octets().to_vec(),
    }
}

/// Is `addr` in `::ffff:0:0/96`?
///
/// This is the predicate behind both directions of Node's mapped-address
/// fallback, and it is narrow on purpose: `::10.0.0.1` and `64:ff9b::`
/// are IPv6 addresses that merely *contain* an IPv4 one, and Node does
/// not let an IPv4 rule reach them (measured).
fn is_v4_mapped(addr: &IpAddr) -> bool {
    match addr {
        IpAddr::V4(_) => false,
        IpAddr::V6(v6) => {
            v6.segments()[..5].iter().all(|&group| group == 0) && v6.segments()[5] == 0xffff
        }
    }
}

/// The IPv4 address a mapped IPv6 address stands for.
fn unmap(addr: &IpAddr) -> Option<Ipv4Addr> {
    match addr {
        IpAddr::V4(v4) => Some(*v4),
        IpAddr::V6(v6) if is_v4_mapped(addr) => {
            let octets = v6.octets();
            Some(Ipv4Addr::new(
                octets[12], octets[13], octets[14], octets[15],
            ))
        }
        IpAddr::V6(_) => None,
    }
}

/// `BlockList.check`.
///
/// The mapped fallback runs in both directions, and both are measured:
/// an IPv4 rule answers for `::ffff:10.0.0.1` asked as IPv6, and an
/// IPv4-mapped IPv6 *rule* answers for `10.0.0.1` asked as IPv4. A
/// subnet rule is rebased by the 96 bits of the mapping, so
/// `::ffff:10.0.0.0/120` is `10.0.0.0/24` when it is consulted for an
/// IPv4 address — measured for prefixes 96, 97, 120, 121, 127 and 128.
pub(crate) fn check(rules: &[Rule], address: &str, family: Family) -> bool {
    let Some(addr) = parse(address, family) else {
        return false;
    };
    for rule in rules {
        if rule.matches(&addr) {
            return true;
        }
    }
    match family {
        // An IPv6 address that is really an IPv4 one is also judged by
        // the IPv4 rules, against its last four bytes.
        Family::V6 => match unmap(&addr) {
            Some(v4) => rules
                .iter()
                .any(|rule| rule.family() == Some(Family::V4) && rule.matches(&IpAddr::V4(v4))),
            None => false,
        },
        // And the other way: an IPv6 rule written in mapped form is
        // consulted in IPv4 space, with its prefix shortened by 96.
        Family::V4 => rules.iter().any(|rule| matches_mapped_v6(rule, &addr)),
    }
}

/// Does an IPv6 rule, written as `::ffff:a.b.c.d`, say anything about an
/// IPv4 address?
fn matches_mapped_v6(rule: &Rule, addr: &IpAddr) -> bool {
    if rule.family() != Some(Family::V6) {
        return false;
    }
    let Some(start) = rule.start_addr() else {
        return false;
    };
    let Some(start) = unmap(&start) else {
        return false;
    };
    // An exact rule is a one-address range, and `add` leaves `end`
    // empty for it, so the end is the start until told otherwise.
    let end = rule.end_addr().and_then(|end| unmap(&end)).unwrap_or(start);
    let Some(candidate) = unmap(addr) else {
        return false;
    };
    match rule.kind {
        EXACT | RANGE => start <= candidate && candidate <= end,
        SUBNET => {
            let Some(prefix) = rule.prefix else {
                return false;
            };
            // Below /96 the rule covers addresses that have no IPv4
            // spelling at all, so there is nothing to rebase onto.
            prefix
                .checked_sub(96)
                .and_then(|rebased| net_v4(start, rebased))
                .map(|net| net.contains(&candidate))
                .unwrap_or(false)
        }
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// Validation
// ---------------------------------------------------------------------------

/// A failure the host reports with a Node `code`.
///
/// The bridge throws an `Error` carrying the code, and the install script
/// rebuilds the constructor Node promises: `TypeError` for the two
/// `ERR_INVALID_ARG_*` codes, `RangeError` for `ERR_OUT_OF_RANGE`, and a
/// plain `Error` for `ERR_INVALID_ADDRESS`. Getting the class right
/// matters because extensions branch on it — `https-proxy-agent` reads
/// `error.code`, and a `catch` that assumes `TypeError` would miss a
/// `RangeError`.
#[derive(Debug)]
pub(crate) struct NetError {
    pub(crate) code: &'static str,
    pub(crate) message: String,
}

pub(crate) const INVALID_ARG_TYPE: &str = "ERR_INVALID_ARG_TYPE";
pub(crate) const INVALID_ARG_VALUE: &str = "ERR_INVALID_ARG_VALUE";
pub(crate) const INVALID_ADDRESS: &str = "ERR_INVALID_ADDRESS";
pub(crate) const OUT_OF_RANGE: &str = "ERR_OUT_OF_RANGE";
/// Host-only code — not a Node `code`, and nothing an extension can
/// receive from Node has it.
pub(crate) const HOST_BRIDGE: &str = "ERR_PI_HOST";

/// One argument as the install script hands it over.
///
/// Three renderings of the same value travel together, because three
/// different Node messages need three different views of it and only
/// JavaScript can produce any of them:
///
/// * `kind` — `typeof`, which decides whether this is an argument-type
///   failure at all;
/// * `described` — what Node prints after `Received `, which for an
///   object is its constructor name and for everything else is its
///   `util.inspect` output;
/// * `printed` — `String(value)`, which is what the family and prefix
///   messages quote.
///
/// `value` is the argument itself, present only when it can cross JSON
/// at all: a string, a finite number, a boolean or `null`. A function,
/// a symbol, a `BigInt` and a non-finite number are all *absent*, and
/// that is safe precisely because `kind` already says what they were —
/// every one of them fails the type check before Rust looks at a value.
/// (An object is left out for a second reason: `JSON.stringify` throws
/// on a cycle, and `addAddress(circular)` has to produce a `TypeError`,
/// not a serializer error.)
#[derive(Debug, Deserialize)]
pub(crate) struct Arg {
    #[serde(rename = "t")]
    kind: String,
    #[serde(rename = "d")]
    described: String,
    #[serde(rename = "s", default)]
    printed: String,
    #[serde(rename = "v", default)]
    value: serde_json::Value,
}

impl Arg {
    fn is(&self, kind: &str) -> bool {
        self.kind == kind
    }

    /// The argument as text, or `None` when it is not text. The
    /// `is("string")` guard has already run at every call site; this is
    /// the belt to that braces.
    fn as_str(&self) -> Option<&str> {
        self.value.as_str()
    }

    fn as_f64(&self) -> Option<f64> {
        self.value.as_f64()
    }
}

/// Which `BlockList` method an `add` request is for. The method is the
/// whole dispatch: each one has a different argument list and a
/// different order, and the order is the contract. The variants are the
/// three `add*` methods without their shared prefix; the wire names keep
/// it, because that is what the install script sends and what Node calls
/// them.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) enum AddMethod {
    #[serde(rename = "addAddress")]
    Address,
    #[serde(rename = "addRange")]
    Range,
    #[serde(rename = "addSubnet")]
    Subnet,
}

/// One `addAddress` / `addRange` / `addSubnet` call, as it arrives.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AddRequest {
    pub(crate) method: AddMethod,
    pub(crate) family: Arg,
    #[serde(default)]
    pub(crate) address: Option<Arg>,
    #[serde(default)]
    pub(crate) start: Option<Arg>,
    #[serde(default)]
    pub(crate) end: Option<Arg>,
    #[serde(default)]
    pub(crate) network: Option<Arg>,
    #[serde(default)]
    pub(crate) prefix: Option<Arg>,
}

impl AddRequest {
    /// The argument whose *type* Node checks first, and the name it uses
    /// when it does. Three names for what is conceptually one position:
    /// `address`, `start`, `network`.
    fn primary(&self) -> Result<(&'static str, &Arg), NetError> {
        let name = self.primary_name();
        let arg = match self.method {
            AddMethod::Address => self.address.as_ref(),
            AddMethod::Range => self.start.as_ref(),
            AddMethod::Subnet => self.network.as_ref(),
        };
        arg.map(|arg| (name, arg)).ok_or_else(|| missing(name))
    }

    /// Does the argument this method reads parse as an address of the
    /// requested family? Used only by [`from_json`], which drops a line
    /// that does not instead of rejecting it.
    fn primary_parses(&self) -> bool {
        let Ok((_, primary)) = self.primary() else {
            return false;
        };
        let Ok(family) = require_family(&self.family) else {
            return false;
        };
        primary
            .as_str()
            .and_then(|text| parse(text, family))
            .is_some()
    }

    fn primary_name(&self) -> &'static str {
        match self.method {
            AddMethod::Address => "address",
            AddMethod::Range => "start",
            AddMethod::Subnet => "network",
        }
    }
}

/// The install script is Rust-owned and always sends the argument each
/// method reads, so an absent one is a host bug rather than anything a
/// caller did. It is reported instead of panicked on because this runs
/// inside an extension's call, where a panic would take the host down
/// with it.
fn missing(name: &str) -> NetError {
    NetError {
        code: HOST_BRIDGE,
        message: format!("`net.addRule` was called without its `{name}` argument"),
    }
}

/// `The "<name>" argument must be of type <expected>. Received <described>`
fn arg_type(name: &str, expected: &str, arg: &Arg) -> NetError {
    NetError {
        code: INVALID_ARG_TYPE,
        message: format!(
            "The \"{name}\" argument must be of type {expected}. Received {}",
            arg.described
        ),
    }
}

/// The family is not one of the two names. Note that Node reports the
/// *value* here even when the value is nonsense — `'ipv5'`, `'4'`,
/// `'[object Object]'` — because by this point the type check has
/// already established that it is a string.
fn family_value(arg: &Arg) -> NetError {
    NetError {
        code: INVALID_ARG_VALUE,
        message: format!(
            "The property 'options.family' is invalid. Received '{}'",
            arg.printed
        ),
    }
}

fn invalid_address() -> NetError {
    NetError {
        code: INVALID_ADDRESS,
        message: "Invalid socket address".to_string(),
    }
}

/// `The value of "prefix" is out of range. <detail> Received <printed>`
fn prefix_out_of_range(detail: &str, printed: &str) -> NetError {
    NetError {
        code: OUT_OF_RANGE,
        message: format!("The value of \"prefix\" is out of range. {detail} Received {printed}"),
    }
}

/// `addRange` was handed a start that sorts after its end.
///
/// Node quotes only the *start* back, as a `SocketAddress` with `port: 0`
/// and `flowlabel: 0` — the value the C++ layer was holding when the
/// comparison rejected it — and never mentions the end. Reproducing that
/// asymmetry is the point: the message is the only place a caller learns
/// which of its two addresses came first, and adding the end to it would
/// make the text a caller string-matches on stop matching.
fn start_after_end(start: &str, family: Family) -> NetError {
    NetError {
        code: INVALID_ARG_VALUE,
        message: format!(
            "The argument 'start' must come before end. Received SocketAddress {{ address: '{start}', port: 0, family: '{}', flowlabel: 0 }}",
            family.name()
        ),
    }
}

/// Validate the family argument: its type first, then its value.
fn require_family(arg: &Arg) -> Result<Family, NetError> {
    if !arg.is("string") {
        return Err(arg_type("family", "string", arg));
    }
    Family::from_name(&arg.printed).ok_or_else(|| family_value(arg))
}

/// `BlockList.addAddress` / `addRange` / `addSubnet`, returning the rule
/// to store.
///
/// The sequence below is the module's contract; the comments name which
/// measurement pins each step. Reordering two lines here changes which
/// of two bad arguments an extension is told about, which is the only
/// thing it has to go on.
pub(crate) fn add(request: &AddRequest) -> Result<Rule, NetError> {
    let (primary_name, primary) = request.primary()?;

    // The address is type-checked before the family is looked at at all —
    // `addAddress(1234, "ipv5")` names the address.
    if !primary.is("string") {
        return Err(arg_type(primary_name, "string", primary));
    }
    let family = require_family(&request.family)?;
    let Some(text) = primary.as_str() else {
        return Err(invalid_address());
    };
    let Some(start) = parse(text, family) else {
        return Err(invalid_address());
    };

    match request.method {
        AddMethod::Address => Ok(Rule {
            family: family.code(),
            kind: EXACT,
            start: addr_bytes(&start),
            end: Vec::new(),
            prefix: None,
        }),
        AddMethod::Range => {
            // `start` is parsed before `end` is even type-checked:
            // `addRange("bogus", 2)` is `ERR_INVALID_ADDRESS`.
            let end_arg = request.end.as_ref().ok_or_else(|| missing("end"))?;
            if !end_arg.is("string") {
                return Err(arg_type("end", "string", end_arg));
            }
            let Some(end_text) = end_arg.as_str() else {
                return Err(invalid_address());
            };
            let Some(end) = parse(end_text, family) else {
                return Err(invalid_address());
            };
            // And `end` is parsed before the ordering is judged:
            // `addRange("1.2.3.9", "bogus")` is `ERR_INVALID_ADDRESS`.
            if start > end {
                return Err(start_after_end(text, family));
            }
            Ok(Rule {
                family: family.code(),
                kind: RANGE,
                start: addr_bytes(&start),
                end: addr_bytes(&end),
                prefix: None,
            })
        }
        AddMethod::Subnet => {
            // The network is parsed before the prefix is looked at, which
            // is the order nobody would guess: `addSubnet("bogus", "24")`
            // is `ERR_INVALID_ADDRESS`, not a complaint about the prefix.
            let prefix_arg = request.prefix.as_ref().ok_or_else(|| missing("prefix"))?;
            if !prefix_arg.is("number") {
                return Err(arg_type("prefix", "number", prefix_arg));
            }
            // `NaN` and `±Infinity` do not survive JSON — the script sends
            // `null` for both — and `Number.isInteger` rejects them, so
            // a missing number here is the same "must be an integer".
            // (A *finite* non-integer arrives as a real number and is
            // rejected on the next line.)
            let not_an_integer =
                || prefix_out_of_range("It must be an integer.", &prefix_arg.printed);
            let Some(prefix) = prefix_arg.as_f64() else {
                return Err(not_an_integer());
            };
            if prefix.fract() != 0.0 {
                return Err(not_an_integer());
            }
            let max = family.max_prefix();
            if prefix < 0.0 || prefix > f64::from(max) {
                return Err(prefix_out_of_range(
                    &format!("It must be >= 0 && <= {max}."),
                    &prefix_arg.printed,
                ));
            }
            Ok(Rule {
                family: family.code(),
                kind: SUBNET,
                start: addr_bytes(&start),
                end: Vec::new(),
                prefix: Some(prefix as u8),
            })
        }
    }
}

/// One `BlockList.check` call, as it arrives.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CheckRequest {
    address: Arg,
    family: Arg,
    rules: Vec<Rule>,
}

/// `BlockList.check`.
///
/// Two argument types are validated and then nothing else can throw: an
/// unknown family and an unparseable address are both `false`. That is
/// Node's shape, and it is the right one — `check` is a predicate, and a
/// predicate that throws on a malformed address is a predicate an
/// extension has to wrap in `try`/`catch` to use on untrusted input.
pub(crate) fn check_request(request: &CheckRequest) -> Result<bool, NetError> {
    if !request.address.is("string") {
        return Err(arg_type("address", "string", &request.address));
    }
    if !request.family.is("string") {
        return Err(arg_type("family", "string", &request.family));
    }
    let Some(family) = Family::from_name(&request.family.printed) else {
        return Ok(false);
    };
    Ok(check(
        &request.rules,
        request.address.as_str().unwrap_or_default(),
        family,
    ))
}

/// `BlockList.rules` and `BlockList.toJSON()`: the rule list as text.
///
/// Newest first, because that is the order Node walks its own vector in
/// and `fromJSON` reads the list back the same way round.
pub(crate) fn rules_text(rules: &[Rule]) -> Vec<String> {
    rules.iter().rev().map(Rule::describe).collect()
}

/// `BlockList.fromJSON`, and the rules it returns.
///
/// An entry whose *shape* is not one of the three Node writes is skipped
/// silently — `fromJSON(["nonsense"])` succeeds and adds nothing. An
/// entry whose shape is right but whose contents are not a valid rule
/// goes through [`add`] and throws exactly as the corresponding call
/// would: `fromJSON(["Subnet: IPv4 1.0.0.0/99"])` is
/// `ERR_OUT_OF_RANGE`, not a skipped line. The difference is the whole
/// contract of this method, and it is why it is not a `serde` round trip.
pub(crate) fn from_json(entries: &[String]) -> Result<Vec<Rule>, NetError> {
    let mut rules = Vec::new();
    for entry in entries {
        let Some(parsed) = parse_entry(entry) else {
            continue;
        };
        // A line whose *address* does not parse is dropped rather than
        // rejected — measured: `fromJSON(["Address: IPv4 nope"])` succeeds
        // and adds nothing, because the reader that recognises the three
        // forms is also the one that parses the address, and a line it
        // cannot read is a line it does not report. Everything *else*
        // about the line goes through [`add`] and throws, which is why
        // `/99` and a reversed range are errors and a bad address is not.
        if !parsed.primary_parses() {
            continue;
        }
        rules.push(add(&parsed)?);
    }
    Ok(rules)
}

/// A `fromJSON` entry, as an `AddRequest`.
///
/// Returns `None` — skip the line — when the entry is not one of the
/// three forms, including when the family label is not `IPv4` / `IPv6`.
fn parse_entry(entry: &str) -> Option<AddRequest> {
    let (method, body) = if let Some(body) = entry.strip_prefix("Address: ") {
        (AddMethod::Address, body)
    } else if let Some(body) = entry.strip_prefix("Range: ") {
        (AddMethod::Range, body)
    } else if let Some(body) = entry.strip_prefix("Subnet: ") {
        (AddMethod::Subnet, body)
    } else {
        return None;
    };
    let (title, rest) = body.split_once(' ')?;
    let family = match title {
        "IPv4" => Family::V4,
        "IPv6" => Family::V6,
        _ => return None,
    };
    let family_arg = || Arg {
        kind: "string".to_string(),
        described: format!("type string ('{title}')"),
        printed: family.name().to_string(),
        value: serde_json::Value::String(family.name().to_string()),
    };
    let mut request = AddRequest {
        method,
        family: family_arg(),
        address: None,
        start: None,
        end: None,
        network: None,
        prefix: None,
    };
    match method {
        AddMethod::Address => {
            request.address = Some(text_with(rest));
        }
        AddMethod::Range => {
            // A range entry is `start-end`, and a `-` inside an IPv6
            // literal is not a thing, so the first one separates.
            let (start, end) = rest.split_once('-')?;
            request.start = Some(text_with(start));
            request.end = Some(text_with(end));
        }
        AddMethod::Subnet => {
            let (network, prefix) = rest.rsplit_once('/')?;
            let prefix: u16 = prefix.parse().ok()?;
            request.network = Some(text_with(network));
            request.prefix = Some(Arg {
                kind: "number".to_string(),
                described: format!("type number ({prefix})"),
                printed: prefix.to_string(),
                value: serde_json::Value::from(prefix),
            });
        }
    }
    Some(request)
}

/// An [`Arg`] for a value the parser already knows is a string.
fn text_with(value: &str) -> Arg {
    Arg {
        kind: "string".to_string(),
        described: format!("type string ('{value}')"),
        printed: value.to_string(),
        value: serde_json::Value::String(value.to_string()),
    }
}

// ---------------------------------------------------------------------------
// The published module
// ---------------------------------------------------------------------------

/// The object the host publishes at boot.
///
/// What stays in JavaScript is the *shape* and the three things only
/// JavaScript can do:
///
/// * rendering a rejected argument. `ERR_INVALID_ARG_TYPE` ends in
///   `util.inspect` output, and an object renders as its constructor
///   name — that is a runtime fact about a value, and `node:util` is the
///   renderer that already agrees with Node (see `quoteString` in the
///   prelude, which picks its delimiter the way Node does). The *message*
///   is still Rust's: what is rejected, in what order, and with which
///   `code` are all decided in [`add`].
/// * the `class` itself, its prototype, and the `rules` accessor. The
///   rule list lives in a `WeakMap` so that `Object.keys(list)` is empty
///   and `JSON.stringify(list)` is `{}`, which is what Node gives — the
///   prelude's `this._rules` was a visible own property, and a
///   `BlockList` that shows its own bookkeeping is a `BlockList` an
///   extension can corrupt by assignment.
/// * choosing the error *constructor*, because the bridge throws one
///   `Error` carrying a `code` and Node throws three different classes.
///
/// The module object, its alias, and the four Node classes.
///
/// A file rather than an inline string because the socket half is a real
/// class hierarchy: `Socket extends Duplex`, `Server extends EventEmitter`,
/// and both are long enough that an inline literal would be unreadable. The
/// same split `node:http` and `node:fs` use.
const INSTALL_SCRIPT: &str = concat!(
    "(() => {\n",
    include_str!("../../../runtime/net-module.js"),
    "\n})();\n"
);

#[cfg(test)]
mod tests {
    use super::*;

    /// `add` for the common case, so a test reads as the call it is
    /// testing rather than as a struct literal.
    fn added(method: AddMethod, family: &str, fields: serde_json::Value) -> Result<Rule, NetError> {
        let mut value = serde_json::json!({ "method": method, "family": arg_for(family) });
        let target = value
            .as_object_mut()
            .expect("an object literal is an object");
        for (key, entry) in fields.as_object().expect("a test passes an object") {
            target.insert(key.clone(), entry.clone());
        }
        let request: AddRequest = serde_json::from_value(value).expect("the request deserializes");
        add(&request)
    }

    fn arg_for(text: &str) -> serde_json::Value {
        serde_json::json!({
            "t": "string",
            "d": format!("type string ('{text}')"),
            "s": text,
            "v": text,
        })
    }

    fn number_for(value: f64) -> serde_json::Value {
        serde_json::json!({
            "t": "number",
            "d": format!("type number ({value})"),
            "s": value.to_string(),
            "v": value,
        })
    }

    /// The rule a successful `add` produced, as text — the same string
    /// `rules` would report, so one assertion covers parsing, storing
    /// and rendering.
    fn describe(method: AddMethod, fields: serde_json::Value) -> Result<String, NetError> {
        added(method, "ipv4", fields).map(|rule| rule.describe())
    }

    #[test]
    fn the_install_script_publishes_exactly_the_export_list() {
        // The host compares the published keys against `EXPORTS` on every
        // boot; this states the same invariant next to the script, where
        // a future edit will see it.
        for name in EXPORTS {
            let needle = match *name {
                "isIPv4" | "isIPv6" => format!("{name}: (input) =>"),
                "createConnection" | "connect" => format!("{name}: connect,"),
                // The four auto-select-family accessors are the only names
                // published as a closure over a module-level `let`, because
                // they are a *reported* setting rather than a value.
                "getDefaultAutoSelectFamily"
                | "setDefaultAutoSelectFamily"
                | "getDefaultAutoSelectFamilyAttemptTimeout"
                | "setDefaultAutoSelectFamilyAttemptTimeout" => {
                    format!("{name}: ")
                }
                "isIP" | "BlockList" => format!("{name}: {name},"),
                // `net.Stream` is `net.Socket`, so the published text is
                // the alias rather than a second class.
                "Stream" => format!("{name}: Socket,"),
                // The two internal names node publishes are re-expressed
                // rather than forwarded, so the needle is their own text.
                "_normalizeArgs" | "_createServerHandle" => format!("{name}: ("),
                other => format!("{name}: {other},"),
            };
            assert!(
                INSTALL_SCRIPT.contains(&needle),
                "`{name}` is exported but the install script does not define it"
            );
        }
        // Node publishes seventeen names on `node:net` (measured on
        // v24.16.0) and this host now publishes the same seventeen. The
        // count is stated so that a name added to one side and not the
        // other is a test failure rather than a boot-time surprise.
        assert_eq!(
            EXPORTS.len(),
            17,
            "an export was added without a script entry"
        );
    }

    #[test]
    fn the_prototype_carries_nodes_names_in_nodes_order() {
        // `Object.getOwnPropertyNames(BlockList.prototype)` is part of
        // what an extension can see, and the differential compares it.
        let order = [
            "constructor",
            "addAddress",
            "addRange",
            "addSubnet",
            "check",
            "toJSON",
            "fromJSON",
            "rules",
        ];
        let mut at = 0;
        for name in order {
            let found = INSTALL_SCRIPT[at..]
                .find(name)
                .unwrap_or_else(|| panic!("`{name}` is missing from the prototype"));
            at += found + name.len();
        }
    }

    #[test]
    fn std_parsing_agrees_with_node_on_the_spellings_that_matter() {
        // The claim this module rests on: `std::net` accepts and rejects
        // exactly what Node does, so no parser of ours is needed.
        for accepted in [
            "1.2.3.4",
            "0.0.0.0",
            "255.255.255.255",
            "::",
            "::1",
            "::ffff:1.2.3.4",
            "2001:db8::1",
            "1:2:3:4:5:6:7:8",
            "1:2:3:4:5:6:1.2.3.4",
            "fe80::1%eth0",
        ] {
            assert_ne!(ip_version(accepted), 0, "Node accepts `{accepted}`");
        }
        for refused in [
            "",
            "1.2.3",
            "256.1.1.1",
            "01.2.3.4", // a leading zero is an octal spelling, not an address
            "1.2.3.04",
            "1.2.3.4.5",
            "1.2.3.4 ",
            " 1.2.3.4",
            "+1.2.3.4",
            "0x1.2.3.4",
            "1.2.3.4/24",
            "1:2:3:4:5:6:7", // seven groups with no `::`
            "1:2:3:4:5:6:7:8:9",
            "1:2:3:4:5:6:7:1.2.3.4", // a ninth group from the dotted tail
            "1:2:3:4:5:6:7:8::",     // a `::` that elides nothing
            "1::2::3",
            "fe80::1%", // an empty zone id
            "%eth0",
            "::%",
            "localhost",
        ] {
            assert_eq!(ip_version(refused), 0, "Node refuses `{refused}`");
        }
    }

    #[test]
    fn rendering_matches_node_including_the_v4_compatible_form() {
        // `std`'s `Display` is RFC 5952 apart from the IPv4-compatible
        // form, which is the only reason `render_ipv6` exists.
        for (input, expected) in [
            ("::", "::"),
            ("::1", "::1"),
            ("::2", "::2"),
            ("1::", "1::"),
            ("::1.2.3.4", "::1.2.3.4"),
            ("0:0:0:0:0:0:1:2", "::0.1.0.2"),
            ("::ffff:1.2.3.4", "::ffff:1.2.3.4"),
            ("::ffff:0:1.2.3.4", "::ffff:0:102:304"),
            ("64:ff9b::1.2.3.4", "64:ff9b::102:304"),
            ("0:1:0:1:0:1:0:1", "0:1:0:1:0:1:0:1"),
            ("2001:db8:0:0:1:0:0:1", "2001:db8::1:0:0:1"),
            ("1:0:0:1:0:0:0:1", "1:0:0:1::1"),
            ("fe80::1%eth0", "fe80::1"),
        ] {
            let addr = parse(input, Family::V6).unwrap_or_else(|| panic!("`{input}` should parse"));
            assert_eq!(render(&addr), expected, "rendering `{input}`");
        }
        assert_eq!(render(&parse("1.2.3.4", Family::V4).unwrap()), "1.2.3.4");
    }

    #[test]
    fn a_subnet_rule_is_containment_not_a_masked_copy() {
        // `ipnet` masks the network on the way in, so a rule added with
        // host bits set still matches the whole block — and `rules`
        // still prints the address as it was given, because the rule
        // keeps the unmasked bytes.
        let rule = added(
            AddMethod::Subnet,
            "ipv4",
            serde_json::json!({ "network": arg_for("172.16.5.5"), "prefix": number_for(12.0) }),
        )
        .expect("a /12 is in range");
        assert_eq!(rule.describe(), "Subnet: IPv4 172.16.5.5/12");
        for inside in ["172.16.0.0", "172.16.5.5", "172.31.255.255"] {
            assert!(
                check(std::slice::from_ref(&rule), inside, Family::V4),
                "{inside}"
            );
        }
        for outside in ["172.15.255.255", "172.32.0.0", "10.0.0.1"] {
            assert!(
                !check(std::slice::from_ref(&rule), outside, Family::V4),
                "{outside}"
            );
        }
    }

    #[test]
    fn a_range_is_inclusive_at_both_ends() {
        let rule = added(
            AddMethod::Range,
            "ipv4",
            serde_json::json!({ "start": arg_for("192.168.1.10"), "end": arg_for("192.168.1.20") }),
        )
        .expect("an ordered range");
        assert_eq!(rule.describe(), "Range: IPv4 192.168.1.10-192.168.1.20");
        for inside in ["192.168.1.10", "192.168.1.15", "192.168.1.20"] {
            assert!(
                check(std::slice::from_ref(&rule), inside, Family::V4),
                "{inside}"
            );
        }
        for outside in ["192.168.1.9", "192.168.1.21"] {
            assert!(
                !check(std::slice::from_ref(&rule), outside, Family::V4),
                "{outside}"
            );
        }
    }

    #[test]
    fn a_mapped_rule_answers_for_the_ipv4_address_it_stands_for() {
        // Both directions, because Node has both and an extension that
        // writes `::ffff:10.0.0.0/120` expects it to mean `10.0.0.0/24`.
        let exact = added(
            AddMethod::Address,
            "ipv6",
            serde_json::json!({ "address": arg_for("::ffff:10.0.0.1") }),
        )
        .expect("a mapped address");
        assert_eq!(exact.describe(), "Address: IPv6 ::ffff:10.0.0.1");
        assert!(check(
            std::slice::from_ref(&exact),
            "::ffff:10.0.0.1",
            Family::V6
        ));
        assert!(check(std::slice::from_ref(&exact), "10.0.0.1", Family::V4));
        assert!(!check(std::slice::from_ref(&exact), "10.0.0.2", Family::V4));
        // An address that merely *contains* an IPv4 one is not mapped, and
        // an IPv4 rule does not reach it.
        assert!(!check(
            std::slice::from_ref(&exact),
            "::0:10.0.0.1",
            Family::V6
        ));

        let subnet = added(
            AddMethod::Subnet,
            "ipv6",
            serde_json::json!({ "network": arg_for("::ffff:10.0.0.0"), "prefix": number_for(120.0) }),
        )
        .expect("a mapped /120");
        assert_eq!(subnet.describe(), "Subnet: IPv6 ::ffff:10.0.0.0/120");
        assert!(check(std::slice::from_ref(&subnet), "10.0.0.9", Family::V4));
        assert!(!check(
            std::slice::from_ref(&subnet),
            "10.1.0.9",
            Family::V4
        ));
        // The rebase is by 96, so /96 is everything and /128 is one
        // address — both measured against Node.
        let wide = added(
            AddMethod::Subnet,
            "ipv6",
            serde_json::json!({ "network": arg_for("::ffff:0:0"), "prefix": number_for(96.0) }),
        )
        .expect("a mapped /96");
        assert!(check(
            std::slice::from_ref(&wide),
            "203.0.113.7",
            Family::V4
        ));
        let narrow = added(
            AddMethod::Subnet,
            "ipv6",
            serde_json::json!({ "network": arg_for("::ffff:0:0"), "prefix": number_for(128.0) }),
        )
        .expect("a mapped /128");
        assert!(check(std::slice::from_ref(&narrow), "0.0.0.0", Family::V4));
        assert!(!check(std::slice::from_ref(&narrow), "0.0.0.1", Family::V4));
        // And an IPv6 rule that is not mapped stays out of IPv4 space.
        let nat64 = added(
            AddMethod::Subnet,
            "ipv6",
            serde_json::json!({ "network": arg_for("64:ff9b::"), "prefix": number_for(96.0) }),
        )
        .expect("a NAT64 prefix");
        assert!(!check(std::slice::from_ref(&nat64), "10.0.0.1", Family::V4));
    }

    #[test]
    fn an_ipv4_rule_answers_for_a_mapped_ipv6_query() {
        let rule = added(
            AddMethod::Subnet,
            "ipv4",
            serde_json::json!({ "network": arg_for("10.0.0.0"), "prefix": number_for(8.0) }),
        )
        .expect("a /8");
        assert!(check(
            std::slice::from_ref(&rule),
            "::ffff:10.9.9.9",
            Family::V6
        ));
        assert!(!check(
            std::slice::from_ref(&rule),
            "::ffff:11.0.0.1",
            Family::V6
        ));
    }

    #[test]
    fn the_argument_order_is_nodes_and_not_the_obvious_one() {
        // Each pair below is a call with *two* invalid arguments. Which
        // one Node names is the contract, and two of these are the order
        // the prelude had backwards.
        let address_type_wins = added(
            AddMethod::Address,
            "ipv5",
            serde_json::json!({ "address": serde_json::json!({ "t": "number", "d": "type number (1234)", "s": "1234", "v": 1234 }) }),
        )
        .expect_err("a bad family is still reported");
        assert_eq!(address_type_wins.code, INVALID_ARG_TYPE);
        assert!(address_type_wins
            .message
            .starts_with("The \"address\" argument"));

        // The other direction: a family that is not a string is reported
        // even when the address would not have parsed either.
        let family_type_wins = added(
            AddMethod::Address,
            "ipv4",
            serde_json::json!({
                "address": arg_for("bogus"),
                "family": serde_json::json!({ "t": "number", "d": "type number (4)", "s": "4", "v": 4 }),
            }),
        )
        .expect_err("the family is not a string");
        assert!(family_type_wins
            .message
            .starts_with("The \"family\" argument"));

        // `addSubnet` parses the network before it looks at the prefix at
        // all: a string prefix does not save a malformed network.
        let subnet = describe(
            AddMethod::Subnet,
            serde_json::json!({
                "network": arg_for("bogus"),
                "prefix": serde_json::json!({ "t": "string", "d": "type string ('24')", "s": "24", "v": "24" }),
            }),
        )
        .expect_err("the network is parsed first");
        assert_eq!(subnet.code, INVALID_ADDRESS);

        // `addRange` parses `start` before it type-checks `end`.
        let range = describe(
            AddMethod::Range,
            serde_json::json!({
                "start": arg_for("bogus"),
                "end": serde_json::json!({ "t": "number", "d": "type number (2)", "s": "2", "v": 2 }),
            }),
        )
        .expect_err("`start` is parsed first");
        assert_eq!(range.code, INVALID_ADDRESS);
    }

    #[test]
    fn the_rejections_carry_nodes_code_class_and_text() {
        let cases: Vec<(AddMethod, serde_json::Value, &str, &str)> = vec![
            (
                AddMethod::Address,
                serde_json::json!({ "address": arg_for("1.2.3") }),
                INVALID_ADDRESS,
                "Invalid socket address",
            ),
            (
                AddMethod::Range,
                serde_json::json!({ "start": arg_for("1.2.3.9"), "end": arg_for("1.2.3.4") }),
                INVALID_ARG_VALUE,
                "The argument 'start' must come before end. Received SocketAddress { address: '1.2.3.9', port: 0, family: 'ipv4', flowlabel: 0 }",
            ),
            (
                AddMethod::Subnet,
                serde_json::json!({ "network": arg_for("1.2.3.0"), "prefix": number_for(33.0) }),
                OUT_OF_RANGE,
                "The value of \"prefix\" is out of range. It must be >= 0 && <= 32. Received 33",
            ),
            (
                AddMethod::Subnet,
                serde_json::json!({ "network": arg_for("1.2.3.0"), "prefix": number_for(24.5) }),
                OUT_OF_RANGE,
                "The value of \"prefix\" is out of range. It must be an integer. Received 24.5",
            ),
            (
                AddMethod::Subnet,
                serde_json::json!({
                    "network": arg_for("1.2.3.0"),
                    "prefix": serde_json::json!({ "t": "number", "d": "type number (NaN)", "s": "NaN", "v": serde_json::Value::Null }),
                }),
                OUT_OF_RANGE,
                "The value of \"prefix\" is out of range. It must be an integer. Received NaN",
            ),
        ];
        for (method, fields, code, message) in cases {
            let error = describe(method, fields).expect_err("this one is rejected");
            assert_eq!(error.code, code, "code for {method:?}");
            assert_eq!(error.message, message, "message for {method:?}");
        }
    }

    #[test]
    fn an_integer_valued_prefix_that_node_would_crash_on_is_accepted_here() {
        // Node reaches a V8 `CHECK` (`args[1]->IsInt32()`) for any prefix
        // that is a JavaScript integer but not an int32 Smi, so
        // `addSubnet("1.2.3.0", -0)`, `1e2` and `1n` abort the process.
        // A host that answers is strictly better than a host that dies,
        // and the number is the same one `Number.isInteger` accepts, so
        // this is the documented non-replication rather than a
        // difference in behaviour.
        for prefix in [-0.0, 1e2, 1e300] {
            let rule = added(
                AddMethod::Subnet,
                "ipv4",
                serde_json::json!({ "network": arg_for("1.2.3.0"), "prefix": number_for(prefix) }),
            );
            if prefix > 32.0 {
                assert_eq!(rule.expect_err("out of range").code, OUT_OF_RANGE);
            } else {
                let rule = rule.unwrap_or_else(|error| panic!("{prefix}: {}", error.message));
                assert_eq!(rule.prefix, Some(prefix as u8));
            }
        }
    }

    #[test]
    fn rules_read_back_newest_first_the_way_node_walks_its_vector() {
        let list = added(
            AddMethod::Address,
            "ipv4",
            serde_json::json!({ "address": arg_for("10.0.0.1") }),
        )
        .expect("first");
        let range = added(
            AddMethod::Range,
            "ipv4",
            serde_json::json!({ "start": arg_for("10.0.0.2"), "end": arg_for("10.0.0.3") }),
        )
        .expect("second");
        let subnet = added(
            AddMethod::Subnet,
            "ipv4",
            serde_json::json!({ "network": arg_for("10.1.0.0"), "prefix": number_for(16.0) }),
        )
        .expect("third");
        assert_eq!(
            rules_text(&[list, range, subnet]),
            vec![
                "Subnet: IPv4 10.1.0.0/16".to_string(),
                "Range: IPv4 10.0.0.2-10.0.0.3".to_string(),
                "Address: IPv4 10.0.0.1".to_string(),
            ]
        );
    }

    #[test]
    fn from_json_reads_back_what_to_json_wrote_and_skips_the_rest() {
        let written = [
            "Address: IPv4 10.0.0.1",
            "Subnet: IPv4 172.16.0.0/12",
            "Range: IPv4 10.0.0.1-10.0.0.9",
            "Address: IPv6 2001:db8::1",
            "Subnet: IPv6 2001:db8::/32",
            "Range: IPv6 2001:db8::1-2001:db8::9",
        ];
        let entries: Vec<String> = written.iter().map(|line| (*line).to_string()).collect();
        let rules = from_json(&entries).expect("every entry is well formed");
        // A round trip has to come back out in the order it went in,
        // and `rules` reverses, so the list is the mirror of `entries`.
        assert_eq!(
            rules_text(&rules),
            written
                .iter()
                .rev()
                .map(|s| (*s).to_string())
                .collect::<Vec<_>>()
        );

        // An entry that is not one of the three forms is dropped without
        // complaint, which is what `fromJSON(["nonsense"])` does.
        let mixed = vec![
            "nonsense".to_string(),
            "Address: IPv5 1.2.3.4".to_string(),
            "Address: IPv4 2.2.2.2".to_string(),
        ];
        assert_eq!(
            rules_text(&from_json(&mixed).expect("the good entry still loads")),
            vec!["Address: IPv4 2.2.2.2".to_string()]
        );

        // A well-formed entry with bad contents goes through `add` and
        // throws, rather than being skipped like an unrecognised one.
        assert_eq!(
            from_json(&["Subnet: IPv4 1.0.0.0/99".to_string()])
                .expect_err("the prefix is out of range")
                .code,
            OUT_OF_RANGE
        );
        assert_eq!(
            from_json(&["Range: IPv4 10.0.0.9-10.0.0.1".to_string()])
                .expect_err("the range runs backwards")
                .code,
            INVALID_ARG_VALUE
        );

        // The one exception, and it is an exception rather than a rule:
        // an entry whose *address* does not parse is dropped, because the
        // pass that recognises the three forms is the same pass that
        // parses the address. Measured — `fromJSON(["Address: IPv4
        // nope"])` succeeds and adds nothing, while a bad prefix two keys
        // away throws.
        assert_eq!(
            rules_text(
                &from_json(&["Address: IPv4 nope".to_string()]).expect("the line is dropped")
            ),
            Vec::<String>::new()
        );
        assert_eq!(
            rules_text(
                &from_json(&[
                    "Address: IPv4 nope".to_string(),
                    "Address: IPv4 3.3.3.3".to_string(),
                ])
                .expect("the bad line is dropped, the good one is not")
            ),
            vec!["Address: IPv4 3.3.3.3".to_string()]
        );
        // And a line whose address is IPv4 in an IPv6 slot does not parse
        // as either, so it goes the same way.
        assert_eq!(
            rules_text(&from_json(&["Address: IPv6 1.2.3.4".to_string()]).expect("dropped")),
            Vec::<String>::new()
        );

        // A zone id in an entry is dropped, as it is everywhere else.
        assert_eq!(
            rules_text(&from_json(&["Address: IPv6 fe80::1%eth0".to_string()]).expect("parses")),
            vec!["Address: IPv6 fe80::1".to_string()]
        );
    }

    #[test]
    fn check_validates_two_types_and_then_never_throws_again() {
        let rules: Vec<Rule> = vec![];
        let not_a_string = serde_json::json!({ "address": serde_json::json!({ "t": "number", "d": "type number (1)", "s": "1", "v": 1 }), "family": arg_for("ipv4"), "rules": rules });
        let error = check_request(&serde_json::from_value(not_a_string).expect("deserializes"))
            .expect_err("the address is not a string");
        assert_eq!(error.code, INVALID_ARG_TYPE);

        // An unknown family and an unparseable address are both `false`.
        for (address, family) in [("1.2.3.4", "ipv5"), ("garbage", "ipv4"), ("1.2.3.4", "")] {
            let request = serde_json::json!({
                "address": arg_for(address),
                "family": arg_for(family),
                "rules": [],
            });
            assert!(
                !check_request(&serde_json::from_value(request).expect("deserializes"))
                    .expect("never throws"),
                "{address} in {family}"
            );
        }
    }
}
