// Differential probe for `node:net`. Runs verbatim under this host and under
// `node`, which records `net_node.json`. Nothing in here may depend on the
// host: the inputs are literals, the errors are captured as
// `{name, code, message}`, and the working directory never appears.
import net from "node:net";

const ADDRESSES = [
  "",
  " ",
  "0.0.0.0",
  "1.2.3.4",
  "255.255.255.255",
  "256.1.1.1",
  "1.2.3",
  "1.2.3.4.5",
  "01.2.3.4",
  "1.2.3.04",
  "1.2.3.4.",
  ".1.2.3.4",
  "1..2.3",
  "1.2.3.-4",
  "1.2.3.4a",
  "1.2.3.4 ",
  " 1.2.3.4",
  "+1.2.3.4",
  "0x1.2.3.4",
  "1.2.3.4/24",
  "::",
  "::1",
  "::ffff:1.2.3.4",
  "::ffff:0:1.2.3.4",
  "2001:db8::1",
  "2001:0db8:0000:0000:0000:0000:0000:0001",
  "2001:db8:0:0:0:0:0:1",
  "1:2:3:4:5:6:7:8",
  "1:2:3:4:5:6:7:8:9",
  "1:2:3:4:5:6:1.2.3.4",
  "1:2:3:4:5:6:7:1.2.3.4",
  "1:2:3:4:5:6:7::",
  "1::8",
  "fe80::1%eth0",
  "fe80::1%",
  "%eth0",
  "fe80::1%25eth0",
  "fe80:0000:0000:0000:0202:b3ff:fe1e:8329",
  "2001:db8:::1",
  "1:::2",
  ":::",
  "12345::1",
  "1:2:3:4:5:6:7",
  "1:2:3:4:5:6:7:",
  ":1:2:3:4:5:6:7:8",
  "1:2:3:4:5:6:7:8:",
  "1:2:3:4:5:6:7:zzzz",
  "abcd::EF01",
  "ABCD::EF01",
  "1:2:3:4:5:6:1.2.3.04",
  "1:2:3:4:5:6:1.2.3",
  "1.2.3.4::",
  "::1.2.3.4",
  "::%",
  "1%2::1",
  "1.2.3.4%5",
  "localhost",
  "1.2.3.4:80",
  "[::1]",
  "1",
  "1.2",
  "1.2.3",
  "0",
  "00",
];

const NON_STRINGS = [
  0,
  1,
  -1,
  NaN,
  Infinity,
  true,
  false,
  null,
  undefined,
  {},
  [],
  [1, 2],
  { a: 1 },
  new String("1.2.3.4"),
  0x01020304,
];

function attempt(fn) {
  try {
    return { ok: true, value: fn() };
  } catch (error) {
    return {
      ok: false,
      name: error && error.constructor ? error.constructor.name : typeof error,
      code: error && error.code !== undefined ? String(error.code) : null,
      message: error && error.message !== undefined ? String(error.message) : String(error),
    };
  }
}

function isIpGroup() {
  const rows = [];
  for (const address of ADDRESSES) {
    rows.push([
      address,
      attempt(() => net.isIP(address)).value,
      attempt(() => net.isIPv4(address)).value,
      attempt(() => net.isIPv6(address)).value,
    ]);
  }
  return rows;
}

function coercionGroup() {
  const rows = [];
  for (const value of NON_STRINGS) {
    rows.push([
      typeof value === "object" && value !== null ? "object" : String(value),
      attempt(() => net.isIP(value)).value,
    ]);
  }
  return rows;
}

function addGroup() {
  const rows = [];
  const record = (label, fn) => {
    const list = new net.BlockList();
    rows.push([label, attempt(() => fn(list))]);
  };

  record("address/ok", (l) => l.addAddress("1.2.3.4"));
  record("address/ok/ipv6", (l) => l.addAddress("2001:db8::1", "ipv6"));
  record("address/ok/zone", (l) => l.addAddress("fe80::1%eth0", "ipv6"));
  record("address/family-bad", (l) => l.addAddress("1.2.3.4", "ipv5"));
  record("address/family-number", (l) => l.addAddress("1.2.3.4", 4));
  record("address/family-omitted-undefined", (l) => l.addAddress("1.2.3.4", undefined));
  record("address/not-string", (l) => l.addAddress(1234));
  record("address/not-string-null", (l) => l.addAddress(null));
  record("address/not-string-object", (l) => l.addAddress({}));
  record("address/not-string-array", (l) => l.addAddress([1]));
  record("address/not-string-fn", (l) => l.addAddress(() => {}));
  record("address/not-string-boxed", (l) => l.addAddress(new String("1.2.3.4")));
  record("address/malformed", (l) => l.addAddress("1.2.3"));
  record("address/malformed-ipv6", (l) => l.addAddress("2001:db8::x", "ipv6"));
  record("address/wrong-family", (l) => l.addAddress("2001:db8::1"));

  record("range/ok", (l) => l.addRange("1.2.3.4", "1.2.3.9"));
  record("range/ok-equal", (l) => l.addRange("1.2.3.4", "1.2.3.4"));
  record("range/ok/ipv6", (l) => l.addRange("2001:db8::1", "2001:db8::ff", "ipv6"));
  record("range/reversed", (l) => l.addRange("1.2.3.9", "1.2.3.4"));
  record("range/reversed/ipv6", (l) => l.addRange("2001:db8::ff", "2001:db8::1", "ipv6"));
  record("range/family-bad", (l) => l.addRange("1.2.3.4", "1.2.3.9", "ipv7"));
  record("range/start-not-string", (l) => l.addRange(1, "1.2.3.9"));
  record("range/end-not-string", (l) => l.addRange("1.2.3.4", 1));
  record("range/start-malformed", (l) => l.addRange("nope", 1));
  record("range/end-malformed", (l) => l.addRange("1.2.3.4", "nope"));
  record("range/start-undefined", (l) => l.addRange(undefined, "1.2.3.9"));

  record("subnet/ok", (l) => l.addSubnet("1.2.3.0", 24));
  record("subnet/ok-0", (l) => l.addSubnet("1.2.3.0", 0));
  record("subnet/ok-32", (l) => l.addSubnet("1.2.3.0", 32));
  record("subnet/ok/ipv6", (l) => l.addSubnet("2001:db8::", 64, "ipv6"));
  record("subnet/ok-128", (l) => l.addSubnet("2001:db8::", 128, "ipv6"));
  record("subnet/prefix-33", (l) => l.addSubnet("1.2.3.0", 33));
  record("subnet/prefix-negative", (l) => l.addSubnet("1.2.3.0", -1));
  record("subnet/prefix-nan", (l) => l.addSubnet("1.2.3.0", NaN));
  record("subnet/prefix-fraction", (l) => l.addSubnet("1.2.3.0", 24.5));
  record("subnet/prefix-infinity", (l) => l.addSubnet("1.2.3.0", Infinity));
  record("subnet/prefix-string", (l) => l.addSubnet("1.2.3.0", "24"));
  record("subnet/prefix-undefined", (l) => l.addSubnet("1.2.3.0", undefined));
  record("subnet/prefix-129-ipv6", (l) => l.addSubnet("2001:db8::", 129, "ipv6"));
  record("subnet/family-bad", (l) => l.addSubnet("1.2.3.0", 24, "ipv7"));
  record("subnet/network-not-string", (l) => l.addSubnet(1234, 24));
  record("subnet/network-malformed", (l) => l.addSubnet("1.2.3", 24));
  record("subnet/network-null", (l) => l.addSubnet(null, 24));
  return rows;
}

function checkGroup() {
  const rows = [];
  const list = new net.BlockList();
  list.addAddress("10.0.0.1");
  list.addRange("192.168.1.10", "192.168.1.20");
  list.addSubnet("172.16.0.0", 12);
  list.addSubnet("2001:db8::", 32, "ipv6");
  list.addAddress("::ffff:10.0.0.1", "ipv6");

  const probes = [
    "10.0.0.1",
    "10.0.0.2",
    "10.0.0.1 ",
    "192.168.1.9",
    "192.168.1.10",
    "192.168.1.15",
    "192.168.1.20",
    "192.168.1.21",
    "172.16.5.5",
    "172.32.0.1",
    "2001:db8::1",
    "2001:db9::1",
    "::ffff:10.0.0.1",
    "::ffff:10.0.0.2",
    "::1",
    "0.0.0.0",
    "garbage",
  ];
  for (const address of probes) {
    for (const family of ["ipv4", "ipv6", "ipv5", "", undefined, 4]) {
      rows.push([
        address,
        family === undefined ? "undefined" : String(family),
        attempt(() => list.check(address, family)).value,
      ]);
    }
  }

  // The empty list matches nothing, and `check` is the one method that must
  // not throw for a syntactically bad request.
  const empty = new net.BlockList();
  for (const address of ["1.2.3.4", "garbage", "::1"]) {
    rows.push(["empty/" + address, "", attempt(() => empty.check(address)).value]);
  }
  rows.push(["empty/not-string", "", attempt(() => empty.check(1)).value]);
  rows.push(["empty/object", "", attempt(() => empty.check({})).value]);

  return rows;
}

/**
 * The published shape, as an object rather than rows: a name is a path
 * here, so a test can name the one divergence it accepts instead of
 * counting array indices.
 */
function shapeGroup() {
  const list = new net.BlockList();
  list.addAddress("10.0.0.1");
  return {
    rules: typeof list.rules,
    toJSON: typeof list.toJSON,
    fromJSON: typeof list.fromJSON,
    own_keys: Object.keys(list).join(","),
    prototype: Object.getOwnPropertyNames(net.BlockList.prototype).join(","),
    module: Object.keys(net).join(","),
    default_is_module: net.default === net,
    // `typeof` and nothing more: `net.createConnection({port: 80})` in
    // Node opens a socket, and a fixture must not depend on a network.
    // That the call *throws here*, naming the host, is asserted in
    // `tests/node_net.rs` instead.
    createConnection: typeof net.createConnection,
    connect: typeof net.connect,
  };
}


// The validation *order*: each row hands one method two simultaneously
// invalid arguments, and the row records which one Node complains about.
// This is the part of the module the prelude got wrong, and the reason
// the differential exists.
//
// A `prefix` that is a JavaScript integer but not an int32 Smi (`-0`,
// `1e2`, `1n`) is deliberately absent: Node reaches a V8 `CHECK` for
// those and aborts the process, so there is no baseline to record. See
// `an_integer_valued_prefix_that_node_would_crash_on_is_accepted_here`
// in `src/runtime/builtins/net.rs`.
function orderGroup() {
  const rows = [];
  const record = (label, fn) => {
    const list = new net.BlockList();
    rows.push([label, attempt(() => fn(list))]);
  };

  record("A addrType+familyType", (l) => l.addAddress(1234, 4));
  record("A addrParse+familyType", (l) => l.addAddress("bogus", 4));
  record("A addrType+familyValue", (l) => l.addAddress(1234, "ipv5"));
  record("A addrParse+familyValue", (l) => l.addAddress("bogus", "ipv5"));
  record("A addrType", (l) => l.addAddress(1234));
  record("A familyType", (l) => l.addAddress("1.2.3.4", 4));
  record("A familyType/null", (l) => l.addAddress("1.2.3.4", null));
  record("A familyType/object", (l) => l.addAddress("1.2.3.4", {}));
  record("A familyType/array", (l) => l.addAddress("1.2.3.4", ["ipv4"]));
  record("A familyType/fn", (l) => l.addAddress("1.2.3.4", () => {}));
  record("A familyType/boxed", (l) => l.addAddress("1.2.3.4", new String("ipv4")));
  record("A addrType/symbol", (l) => l.addAddress(Symbol("s")));
  record("A familyType/empty", (l) => l.addAddress("1.2.3.4", ""));

  record("R startType+familyType", (l) => l.addRange(1, 2, 4));
  record("R startType+familyValue", (l) => l.addRange(1, 2, "ipv5"));
  record("R startParse+familyValue", (l) => l.addRange("bogus", 2, "ipv5"));
  record("R startType+endType", (l) => l.addRange(1, 2));
  record("R startParse+endType", (l) => l.addRange("bogus", 2));
  record("R endParse", (l) => l.addRange("1.2.3.4", "bogus"));
  record("R order+familyValue", (l) => l.addRange("1.2.3.9", "1.2.3.4", "ipv5"));
  record("R order", (l) => l.addRange("1.2.3.9", "1.2.3.4"));
  record("R order+endParse", (l) => l.addRange("1.2.3.9", "bogus"));
  record("R order/ipv6", (l) => l.addRange("2001:db8::ff", "2001:db8::1", "ipv6"));
  record("R mapped order", (l) => l.addRange("::ffff:10.0.0.1", "::20.0.0.9", "ipv6"));

  record("S netType+familyType", (l) => l.addSubnet(1234, 24, 4));
  record("S netType+familyValue", (l) => l.addSubnet(1234, 24, "ipv5"));
  record("S netParse+familyValue", (l) => l.addSubnet("bogus", 24, "ipv5"));
  record("S netType+prefixType", (l) => l.addSubnet(1234, "24"));
  record("S netParse+prefixType", (l) => l.addSubnet("bogus", "24"));
  record("S netParse+prefixRange", (l) => l.addSubnet("bogus", 99));
  record("S netType+prefixRange", (l) => l.addSubnet(1234, 99));
  record("S netParse+prefixInt", (l) => l.addSubnet("bogus", 24.5));
  record("S prefixRange", (l) => l.addSubnet("1.2.3.0", 99));
  record("S netParse", (l) => l.addSubnet("bogus", 24));
  record("S prefixString/quote", (l) => l.addSubnet("1.2.3.0", "a'b"));
  record("S prefixString/dquote", (l) => l.addSubnet("1.2.3.0", 'a"b'));
  record("S prefixFrac", (l) => l.addSubnet("1.2.3.0", 24.0000001));
  record("S prefix-1", (l) => l.addSubnet("1.2.3.0", -1));
  record("S prefix-128-ipv6", (l) => l.addSubnet("2001:db8::", -1, "ipv6"));
  record("S prefix-129-ipv6", (l) => l.addSubnet("2001:db8::", 129, "ipv6"));

  const c = new net.BlockList();
  rows.push(["C addrType+familyType", attempt(() => c.check(1, 4))]);
  rows.push(["C addrParse+familyType", attempt(() => c.check("bogus", 4))]);
  rows.push(["C addrType+familyValue", attempt(() => c.check(1, "ipv5"))]);
  rows.push(["C addrParse+familyValue", attempt(() => c.check("bogus", "ipv5"))]);
  rows.push(["C familyValue", attempt(() => c.check("1.2.3.4", "ipv5"))]);
  rows.push(["C addrParse", attempt(() => c.check("bogus"))]);
  rows.push(["C no args", attempt(() => c.check())]);
  rows.push(["C symbol", attempt(() => c.check(Symbol("s")))]);
  rows.push(["C familyType/object", attempt(() => c.check("1.2.3.4", {}))]);
  rows.push(["C familyType/null", attempt(() => c.check("1.2.3.4", null))]);
  return rows;
}

// The mapped-address fallback, in both directions, plus the rules text
// for each rule shape. `ipnet` and `std::net` do the arithmetic; what is
// being pinned here is *which* rules are consulted.
function mappedGroup() {
  const rows = [];
  const withRules = (build, address, family) => {
    const list = new net.BlockList();
    build(list);
    return [address, family, attempt(() => list.check(address, family)).value];
  };
  const exact4 = (l) => l.addAddress("10.0.0.1");
  const exact6 = (l) => l.addAddress("::ffff:10.0.0.1", "ipv6");
  const range6 = (l) => l.addRange("::ffff:10.0.0.1", "::ffff:10.0.0.9", "ipv6");
  const subnet8 = (l) => l.addSubnet("10.0.0.0", 8);
  const subnet120 = (l) => l.addSubnet("::ffff:10.0.0.0", 120, "ipv6");
  const subnet96 = (l) => l.addSubnet("::ffff:0:0", 96, "ipv6");
  const subnet97 = (l) => l.addSubnet("::ffff:0:0", 97, "ipv6");
  const subnet128 = (l) => l.addSubnet("::ffff:0:0", 128, "ipv6");
  const nat64 = (l) => l.addSubnet("64:ff9b::", 96, "ipv6");
  const compat6 = (l) => l.addRange("::10.0.0.1", "::10.0.0.9", "ipv6");

  const cases = [
    [exact4, "::ffff:10.0.0.1", "ipv6"],
    [exact4, "::ffff:10.0.0.2", "ipv6"],
    [subnet8, "::ffff:10.9.9.9", "ipv6"],
    [subnet8, "::ffff:11.0.0.1", "ipv6"],
    [exact6, "::ffff:10.0.0.1", "ipv6"],
    [exact6, "10.0.0.1", "ipv4"],
    [exact6, "10.0.0.2", "ipv4"],
    [exact6, "::0:10.0.0.1", "ipv6"],
    [range6, "10.0.0.5", "ipv4"],
    [range6, "10.0.1.5", "ipv4"],
    [range6, "::ffff:10.0.0.5", "ipv6"],
    [subnet120, "10.0.0.9", "ipv4"],
    [subnet120, "10.1.0.9", "ipv4"],
    [subnet120, "::ffff:10.0.0.5", "ipv6"],
    [subnet96, "0.0.0.0", "ipv4"],
    [subnet96, "203.0.113.7", "ipv4"],
    [subnet97, "0.0.0.0", "ipv4"],
    [subnet97, "0.0.0.1", "ipv4"],
    [subnet128, "0.0.0.0", "ipv4"],
    [subnet128, "0.0.0.1", "ipv4"],
    [nat64, "10.0.0.1", "ipv4"],
    [compat6, "10.0.0.5", "ipv4"],
    [compat6, "::10.0.0.5", "ipv6"],
  ];
  for (const [build, address, family] of cases) {
    rows.push(withRules(build, address, family));
  }
  return rows;
}

// `rules` / `toJSON` / `fromJSON`, and the address text they are made of.
function textGroup() {
  const rows = [];
  const dump = (label, build) => {
    const list = new net.BlockList();
    build(list);
    rows.push([label + "/rules", attempt(() => list.rules)]);
  };

  dump("exact4", (l) => l.addAddress("10.0.0.1"));
  dump("exact6", (l) => l.addAddress("2001:db8::1", "ipv6"));
  dump("exact6/zone", (l) => l.addAddress("fe80::1%eth0", "ipv6"));
  dump("range4", (l) => l.addRange("10.0.0.1", "10.0.0.9"));
  dump("range6", (l) => l.addRange("2001:db8::1", "2001:db8::9", "ipv6"));
  dump("subnet/0", (l) => l.addSubnet("10.0.0.0", 0));
  dump("subnet/host-bits", (l) => l.addSubnet("172.16.5.5", 12));
  dump("subnet/32", (l) => l.addSubnet("1.2.3.4", 32));
  dump("subnet6", (l) => l.addSubnet("2001:db8:1:2:3:4:5:6", 64, "ipv6"));
  dump("subnet6/upper", (l) => l.addSubnet("2001:DB8::1", 64, "ipv6"));
  dump("subnet6/expanded", (l) => l.addSubnet("0:0:0:0:0:0:0:1", 128, "ipv6"));
  dump("mapped/address", (l) => l.addAddress("::ffff:10.0.0.1", "ipv6"));
  dump("mapped/range", (l) => l.addRange("::ffff:10.0.0.1", "::ffff:10.0.0.9", "ipv6"));
  dump("mapped/subnet", (l) => l.addSubnet("::ffff:10.0.0.0", 120, "ipv6"));
  dump("order", (l) => {
    l.addAddress("10.0.0.1");
    l.addRange("10.0.0.2", "10.0.0.3");
    l.addSubnet("10.1.0.0", 16);
  });
  dump("duplicates", (l) => {
    l.addAddress("10.0.0.1");
    l.addAddress("10.0.0.1");
  });

  // The IPv6 text renderer, over the shapes where it can disagree with
  // `std`'s own: the v4-compatible form, the v4-mapped form, and every
  // zero-run length at every offset.
  const literals = [
    "::", "::1", "::2", "1::", "0:0:0:0:0:0:0:0", "0:0:0:0:0:0:0:1", "1:0:0:0:0:0:0:0",
    "1:0:0:1:0:0:0:1", "0:1:0:1:0:1:0:1", "2001:db8:0:0:1:0:0:1", "2001:db8:0:1:1:1:1:1",
    "2001:0:0:1:0:0:0:1", "ffff:ffff:ffff:ffff:ffff:ffff:ffff:ffff",
    "0:0:0:0:0:ffff:1.2.3.4", "0:0:0:0:0:0:1.2.3.4", "64:ff9b::1.2.3.4", "::ffff:0:1.2.3.4",
    "1:0:0:0:0:0:1.2.3.4", "::0.0.0.1", "::0.0.0.0", "::ffff:0.0.0.0", "::ffff:0.0.0.1",
    "::0.0.0.255", "::0.1.0.2",
  ];
  for (const literal of literals) {
    const list = new net.BlockList();
    list.addAddress(literal, "ipv6");
    rows.push(["render " + literal, list.rules]);
  }

  const from = (label, data) => {
    const list = new net.BlockList();
    rows.push([label, attempt(() => {
      list.fromJSON(data);
      return list.rules;
    })]);
  };
  from("from/address4", ["Address: IPv4 10.0.0.1"]);
  from("from/subnet4", ["Subnet: IPv4 172.16.0.0/12"]);
  from("from/range4", ["Range: IPv4 10.0.0.1-10.0.0.9"]);
  from("from/address6", ["Address: IPv6 2001:db8::1"]);
  from("from/subnet6", ["Subnet: IPv6 2001:db8::/32"]);
  from("from/range6", ["Range: IPv6 2001:db8::1-2001:db8::9"]);
  from("from/zone", ["Address: IPv6 fe80::1%eth0"]);
  from("from/garbage", ["nonsense"]);
  from("from/garbage+good", ["nonsense", "Address: IPv4 2.2.2.2", "Address: IPv5 3.3.3.3"]);
  from("from/empty", []);
  from("from/dupes", ["Address: IPv4 10.0.0.1", "Address: IPv4 10.0.0.1"]);
  from("from/bad-prefix", ["Subnet: IPv4 1.0.0.0/99"]);
  from("from/bad-address", ["Address: IPv4 nope"]);
  from("from/bad-end", ["Range: IPv4 10.0.0.9-10.0.0.1"]);
  from("from/json-string", '["Address: IPv4 10.0.0.1"]');
  from("from/json-object", '{"a":1}');
  from("from/json-number", '5');
  from("from/json-garbage", '"nope"');
  from("from/number", 5);
  from("from/null", null);
  from("from/undefined", undefined);
  from("from/array-of-objects", [{ type: "ipv4", addr: "10.0.0.1" }]);
  from("from/non-string-entry", [1, 2]);

  // `rules` hands back a copy, so pushing to it does not corrupt the
  // list — and `toJSON()` is a second array, not the same one.
  const live = new net.BlockList();
  live.addAddress("1.1.1.1");
  rows.push(["from/round-trip", attempt(() => {
    const copy = new net.BlockList();
    copy.fromJSON(live.toJSON());
    return [copy.check("1.1.1.1"), live.rules.length];
  })]);
  rows.push(["toJSON/is-copy", attempt(() => {
    const copy = live.rules;
    copy.push("x");
    return [live.rules.length, live.toJSON() === live.rules];
  })]);
  return rows;
}

export function __pi_net_differential() {
  return {
    is_ip: isIpGroup(),
    coercion: coercionGroup(),
    add: addGroup(),
    check: checkGroup(),
    order: orderGroup(),
    mapped: mappedGroup(),
    text: textGroup(),
    shape: shapeGroup(),
  };
}
