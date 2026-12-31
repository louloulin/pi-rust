// Differential probe for `node:string_decoder`.
//
// The same bytes are run by `tests/node_builtins.rs` inside the extension
// host and by `node --input-type=module` on a real Node; the two results are
// compared case by case. Every value here was *measured* on Node v24.16.0
// first — the lead-byte hold table in particular is not the one a spec
// reading would suggest, and the point of pinning it here is that a future
// "cleanup" toward the strict rule shows up as a test failure rather than
// as silently different output for a chunked reader.

import * as ns from "node:string_decoder";
import { StringDecoder } from "node:string_decoder";

const enc = new TextEncoder();
const bytes = (s) => enc.encode(s);

/** `fn()` -> its result, or the throw's `name:code:message`. */
function attempt(fn) {
  try {
    return { ok: fn() };
  } catch (error) {
    return { err: error.name + ":" + (error.code || "") + ":" + error.message };
  }
}

export function __pi_sd_differential() {
  const out = {};

  // --- the hold table, one byte at a time, for every lead byte ------------
  // This is the load-bearing measurement: it says which trailing bytes are
  // held, and `lastNeed`/`lastTotal` say how many were expected.
  const holds = {};
  for (let b = 0x80; b <= 0xff; b++) {
    const d = new StringDecoder("utf8");
    const wrote = d.write(new Uint8Array([b]));
    holds["0x" + b.toString(16).padStart(2, "0")] = [
      wrote,
      d.lastNeed,
      d.lastTotal,
      Array.from(d.lastChar || []),
    ];
  }
  out.lead_table = holds;

  // --- the whole stream reconstructed at several chunk sizes --------------
  // 1 is the pathological case (every character is split), 4096 is the size
  // the one corpus consumer actually reads with.
  const samples = {
    ascii: "hello world",
    latin: "héllo → wörld",
    cjk: "日本語テキスト、中文测试。",
    emoji: "🌍👨‍👩‍👧🏳️‍🌈 mixed with text",
    combining: "éx̂ȩ",
    jsonl: '{"a":1,"b":"→"}\n{"c":"🌍"}\n',
    nul: "a bc",
  };
  for (const [name, text] of Object.entries(samples)) {
    const source = text.repeat(40);
    const raw = bytes(source);
    for (const size of [1, 2, 3, 4, 5, 7, 16, 4096]) {
      const d = new StringDecoder("utf8");
      let acc = "";
      for (let i = 0; i < raw.length; i += size) acc += d.write(raw.subarray(i, i + size));
      acc += d.end();
      out["roundtrip/" + name + "/" + size] = [acc === source, acc.length];
    }
  }

  // --- truncation and invalid input --------------------------------------
  // Held bytes are flushed by `end()`. What they flush *to* is the ordinary
  // UTF-8 decoder's business, so these cases pin the stream layer: how much
  // is held, when, and that `end()` does not lose it silently.
  out.truncation = [
    [0xf0],
    [0xf0, 0x9f],
    [0xf0, 0x9f, 0x98],
    [0xe2],
    [0xe2, 0x82],
    [0xc0],
    [0x80],
    [0xf8],
    [0xff],
  ].map((seq) => {
    const d = new StringDecoder("utf8");
    const held = d.write(new Uint8Array(seq));
    const need = [d.lastNeed, d.lastTotal];
    const flushed = d.end();
    return [seq.map((b) => "0x" + b.toString(16)), held, need, flushed];
  });

  // An invalid sequence that *is* completed still goes through the ordinary
  // decoder, so the output must equal decoding the same bytes in one go.
  const completedCases = [
    [0xe0, 0x80, 0x80],
    [0xed, 0xa0, 0x80],
    [0xf0, 0x80, 0x80, 0x80],
    [0xf4, 0x90, 0x80, 0x80],
    [0xf5, 0x80, 0x80, 0x80],
    [0xe2, 0x82, 0x41],
    [0xc2, 0x41],
  ];
  out.completed_invalid = completedCases.map((seq) => {
    const whole = new StringDecoder("utf8");
    const expected = whole.write(new Uint8Array(seq)) + whole.end();
    const split = new StringDecoder("utf8");
    let acc = "";
    for (const b of seq) acc += split.write(new Uint8Array([b]));
    acc += split.end();
    return [seq.map((b) => "0x" + b.toString(16)), expected, acc, acc === expected];
  });

  // --- the other encodings ------------------------------------------------
  // UTF-16LE holds an odd trailing byte, which is the one place the
  // "fixed width needs no state" reasoning is wrong.
  out.encodings = [
    "ascii",
    "utf8",
    "utf-8",
    "UTF8",
    "ucs2",
    "ucs-2",
    "utf-16le",
    "latin1",
    "binary",
    "base64",
    "base64url",
    "BASE64URL",
    "base64url ",
    "hex",
    "HEX",
    "iso-8859-1",
    "latin-1",
    "utf16",
    "utf-16",
    "unicode",
    "utf8 ",
    "",
    null,
    undefined,
  ].map((label) => attempt(() => new StringDecoder(label).encoding));

  out.utf16le = (() => {
    const d = new StringDecoder("utf16le");
    const first = d.write(new Uint8Array([0x61]));
    const need = [d.lastNeed, d.lastTotal, Array.from(d.lastChar || [])];
    const second = d.write(new Uint8Array([0x42]));
    return [first, need, second + d.end()];
  })();
  out.utf16le_orphan = (() => {
    const d = new StringDecoder("ucs2");
    d.write(new Uint8Array([0x41]));
    return [d.lastNeed, d.lastTotal, d.end()];
  })();
  out.latin1 = (() => {
    const d = new StringDecoder("latin1");
    return [d.write(new Uint8Array([0xe9, 0x41])), d.lastNeed, d.lastTotal, d.end()];
  })();
  out.ascii_high = (() => {
    const d = new StringDecoder("ascii");
    return [d.write(new Uint8Array([0xe9, 0xff, 0x41])), d.lastNeed, d.end()];
  })();

  // --- the group-rendering encodings ---------------------------------------
  // base64 and base64url are *streaming* renderers: they emit whole
  // 3-byte groups and hold the remainder until `end()`, so a `write` of
  // four bytes answers three bytes' worth of text and keeps the fourth.
  // A per-`write` renderer gets this wrong in a way nothing else in this
  // file would notice, which is why it is written out for every length from
  // 0 to 9 and for several chunk sizes. `hex` looks like it belongs here and
  // does not — it renders a byte at a time and never holds.
  out.group_encodings = {};
  for (const encoding of ["base64", "base64url", "hex"]) {
    const rows = {};
    for (const n of [0, 1, 2, 3, 4, 5, 6, 7, 8, 9]) {
      const raw = Array.from({ length: n }, (_, i) => (i * 61 + 7) & 0xff);
      for (const size of [1, 2, 3, 4, 5]) {
        const d = new StringDecoder(encoding);
        let acc = "";
        for (let i = 0; i < raw.length; i += size) {
          acc += d.write(Uint8Array.from(raw.slice(i, i + size)));
        }
        rows[n + "/" + size] = [
          acc,
          d.lastNeed,
          d.lastTotal,
          Array.from(d.lastChar || []),
          d.end(),
        ];
      }
    }
    out.group_encodings[encoding] = rows;
  }

  // The state after `end()` is reset, so the next `write` starts a fresh
  // group rather than continuing the one that was flushed.
  out.after_end = (() => {
    const d = new StringDecoder("base64");
    d.write(Uint8Array.from([1, 2, 3, 4, 5]));
    return [d.end(), d.write(Uint8Array.from([6, 7, 8])), d.end(), d.lastNeed, d.lastTotal];
  })();

  // --- the sticky window, one byte at a time ------------------------------
  // `lastChar` is not "the pending bytes". A write rewrites it only when it
  // starts or ends mid-character, and it is never cleared afterwards, so a
  // decoder that has just finished a 4-byte character still reports all four
  // of its bytes — and keeps reporting them through `end()` and any later
  // ASCII. The `group_encodings` rows above cover the split-write case for
  // the group renderings; this is the same question for UTF-8, where the
  // answer is a rule rather than an artifact.
  out.last_char_sticky = (() => {
    const rows = [];
    const d = new StringDecoder("utf8");
    for (const b of [0x61, 0xf0, 0x9f, 0x98, 0x8d, 0x21, 0x62]) {
      const wrote = d.write(new Uint8Array([b]));
      rows.push([b, wrote, d.lastNeed, d.lastTotal, Array.from(d.lastChar || [])]);
    }
    rows.push(["end", d.end(), d.lastNeed, d.lastTotal, Array.from(d.lastChar || [])]);
    const after = d.write(new Uint8Array([0x63]));
    rows.push(["after", after, d.lastNeed, d.lastTotal, Array.from(d.lastChar || [])]);
    return rows;
  })();

  out.utf16le_window = (() => {
    const rows = [];
    const d = new StringDecoder("utf16le");
    for (const chunk of [[0x61], [0x42], [0x43, 0x00], [0x44]]) {
      const wrote = d.write(Uint8Array.from(chunk));
      rows.push([Array.from(chunk), Array.from(wrote), d.lastNeed, d.lastTotal, Array.from(d.lastChar || [])]);
    }
    return rows;
  })();

  // --- a string argument never enters the stream --------------------------
  // Node's `write` is `if (typeof buf === 'string') return buf;` before it
  // looks at anything else, so the string comes back verbatim and the bytes
  // that follow are encoded as if it had never been written. Indistinguishable
  // for UTF-8, which is why it went unnoticed; obvious for base64.
  out.string_passthrough = ["utf8", "base64", "hex", "utf16le"].map((encoding) => {
    const d = new StringDecoder(encoding);
    return [
      encoding,
      d.write("XY"),
      d.lastNeed,
      d.lastTotal,
      d.write(Uint8Array.from([1, 2, 3])),
      d.end(),
    ];
  });

  // --- end()'s argument handling -------------------------------------------
  // Only `undefined` means "no argument". `end(null)` is `write(null)`, and
  // that throws.
  out.end_arguments = [
    undefined,
    null,
    0,
    "abc",
    new Uint8Array([0x62]),
  ].map((value) => attempt(() => new StringDecoder("utf8").end(value)));

  // --- text(buf, offset) --------------------------------------------------
  // Undocumented in Node too, and under its own "legacy" heading — but a
  // method there, not an absent property. It drops the pending character and
  // re-reads from `offset`.
  out.text_method = [
    typeof new StringDecoder("utf8").text,
    (() => {
      const d = new StringDecoder("utf8");
      d.write(new Uint8Array([0xf0, 0x9f]));
      const before = [d.lastNeed, d.lastTotal, Array.from(d.lastChar || [])];
      const wrote = d.text(new Uint8Array([0x61, 0x62, 0x63, 0x64]), 2);
      return [before, wrote, d.lastNeed, d.lastTotal, Array.from(d.lastChar || [])];
    })(),
    (() => {
      const d = new StringDecoder("base64");
      d.write(new Uint8Array([0, 0]));
      return [d.write(Uint8Array.from([1, 2, 3, 4, 5])), d.text(new Uint8Array([9, 9, 9]), 1), d.end()];
    })(),
  ];

  // --- argument handling --------------------------------------------------
  out.arguments = [
    undefined,
    null,
    true,
    false,
    0,
    1,
    1n,
    Symbol("s"),
    {},
    [],
    new ArrayBuffer(2),
    new DataView(bytes("hi").buffer),
    new BigInt64Array([97n]),
    function makeThing() {},
  ].map((value) => attempt(() => new StringDecoder("utf8").write(value)));

  // A string argument is encoded as UTF-8 first, so it round-trips.
  out.string_argument = [
    new StringDecoder("utf8").write("abc"),
    new StringDecoder("utf8").write("🌍"),
    new StringDecoder("utf8").write("é"),
  ];

  // --- end() and the deprecated accessors --------------------------------
  out.end_semantics = (() => {
    const d = new StringDecoder("utf8");
    d.write(bytes("a"));
    return [d.end(), d.end(), d.write(bytes("b")) + d.end()];
  })();
  out.end_with_buffer = (() => {
    const d = new StringDecoder("utf8");
    return d.write(bytes("a")) + d.end(bytes("b"));
  })();
  out.empty_writes = (() => {
    const d = new StringDecoder("utf8");
    return [d.write(new Uint8Array(0)), d.write(new Uint8Array(0)), d.end()];
  })();

  // --- the module's own shape --------------------------------------------
  // `node:string_decoder` is CommonJS upstream, so its ESM `default` export
  // is `module.exports` — an object holding the class, not the class.
  const instance = new StringDecoder("utf8");
  out.module_shape = [
    typeof ns.default,
    ns.default === StringDecoder,
    Object.keys(ns.default || {}).sort().join(","),
    Object.keys(ns).sort().join(","),
    Object.getOwnPropertyNames(StringDecoder.prototype).sort().join(","),
    Object.getOwnPropertyNames(instance).sort().join(","),
    StringDecoder.name,
  ];
  out.text_getter = [instance.text, (instance.write(bytes("abc")), instance.text)];

  return out;
}
