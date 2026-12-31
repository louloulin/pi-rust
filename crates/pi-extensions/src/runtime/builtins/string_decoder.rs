//! `node:string_decoder` — incremental decoding of a byte stream into text.
//!
//! # Why this is not `new TextDecoder().decode(bytes)`
//!
//! A `TextDecoder` turns a whole buffer into a whole string, so it has no
//! notion of "the last few bytes were half a character". A `StringDecoder`
//! *is* that notion: `write()` is handed whatever a `read()` returned, which
//! can end in the middle of a multi-byte character, and the decoder has to
//! hold those bytes back until the next `write()` completes them. Decoding
//! each chunk independently would turn every character that straddled a
//! read boundary into U+FFFD — silent corruption of exactly the data the
//! caller is trying to read.
//!
//! The one corpus consumer is a chunked read of a JSONL file
//! (`@quintinshaw/pi-dynamic-workflows` reads a 4 KiB buffer at a time and
//! scans it for `\n`), so a 4 KiB boundary landing mid-character is the
//! common case, not the corner one. That is also why the bytes reach this
//! module as a borrowed `Uint8Array` rather than as JSON: a 4 KiB `write()`
//! is a pointer hand-off, not a 4096-element array to serialise.
//!
//! # The hold-back rule, as measured rather than as specified
//!
//! Which trailing bytes are held is *entirely* a function of the last
//! non-continuation byte, and Node does **not** apply the second-byte range
//! restrictions a strict UTF-8 validator would. Measured over all 128 lead
//! bytes on Node v24.16.0, writing one byte at a time:
//!
//! ```text
//! 0x80..0xBF -> nothing held, decoded immediately as U+FFFD
//! 0xC0..0xDF -> held until 2 bytes
//! 0xE0..0xEF -> held until 3 bytes
//! 0xF0..0xF7 -> held until 4 bytes
//! 0xF8..0xFF -> nothing held, decoded immediately as U+FFFD
//! ```
//!
//! Note `0xC0`/`0xC1` (never a valid lead) and `0xF5`–`0xF7` (past
//! U+10FFFF) are *held* anyway. They are flushed as U+FFFD later — one per
//! byte, since the ordinary UTF-8 decoder is what decodes them — so the only
//! observable difference is a one-chunk delay, not different output. An
//! implementation that range-checked the lead and refused to hold them would
//! disagree on that timing.
//!
//! # Three encodings carry state, and they carry it for different reasons
//!
//! UTF-8 holds the start of a character the chunk cut in half. UTF-16LE holds
//! the low half of a code unit, two bytes being one unit. `base64` and
//! `base64url` hold a *whole partial group*: they render in 3-byte groups and
//! a group is the smallest thing they can emit, so writing four bytes answers
//! three bytes' worth of text and keeps the fourth. Measured:
//! `new StringDecoder("base64").write([1,2,3,4])` is `"AQID"` with
//! `lastNeed === 2`, and `end()` answers `"BA=="`. A per-`write` renderer gets
//! that wrong in a way nothing else in this module would notice.
//!
//! `hex` looks like it belongs in that last group and does not — it renders a
//! byte at a time and never holds — and neither `ascii` nor `latin1` do.
//!
//! # A string argument never enters the stream
//!
//! Node's `write` is `if (typeof buf === 'string') return buf;` before it
//! looks at anything else. The string is returned verbatim and the decoder's
//! state is untouched: measured, on a `base64` decoder `write("XY")` answers
//! `"XY"` and the following `write([1,2,3])` answers `"AQID"`. For UTF-8 the
//! two readings are indistinguishable, which is why the shim got away with
//! encoding it and why nothing caught the difference until the group
//! encodings were measured.
//!
//! `end` inherits the rule from `write` and adds one of its own: only
//! `undefined` means "no argument", so `end(null)` throws the same
//! `ERR_INVALID_ARG_TYPE` `write(null)` does rather than being read as an
//! absent buffer.
//!
//! # `lastChar` is a window, not a mirror
//!
//! `lastNeed` and `lastTotal` are exactly "how many bytes are pending" and
//! "how long is the character they belong to". `lastChar` is neither: it is a
//! four-byte window Node keeps for the character in progress, and it is
//! *sticky*. Measured, a UTF-8 decoder fed `0xF0` then `0x9F 0x98 0x8D`
//! reports `[240, 159, 152, 141]` after the character completed, and keeps
//! reporting it through `end()` and through any later ASCII. A write rewrites
//! the window only when it either started with a pending character or ended
//! with one; a write that neither starts nor ends mid-character leaves it
//! alone. [`write`] implements that rule, and the differential fixture pins
//! it.
//!
//! For `base64` / `base64url` the window is a C++ buffer artifact with no
//! specifiable meaning — its contents change with how the same bytes are
//! split across `write` calls — so this module shows the pending group, which
//! is what Node reports for a single write of any length. That is the one
//! recorded divergence, and it is documented in `docs/NODE_BUILTINS.md`.
//!
//! # `text(buf, offset)` is a method, not an absent property
//!
//! Node keeps it (under its own "undocumented legacy stuff" heading) as a
//! method that drops the pending character and re-reads `buf` from `offset`.
//! The shim had a getter answering `undefined` in its place, so `typeof
//! decoder.text` was `"undefined"` instead of `"function"` and a caller that
//! used it got a `TypeError` rather than text.
//!
//! # Why the decoders are libraries and not local functions
//!
//! The contract of this class is "my output equals the ordinary decoder's",
//! and Node's ordinary decoder is the WHATWG Encoding Standard — its
//! *maximal subpart* rule for ill-formed input, not "one replacement per bad
//! byte". `E0 80 80` is three U+FFFD and `E2 82 41` is one U+FFFD followed by
//! `A`, because the byte that broke a character is re-read from scratch
//! rather than swallowed by it. That is a rule with edges, and it has to be
//! right on bytes nobody tests.
//!
//! So the decode is [`encoding_rs`], the reference implementation of that
//! standard (what Firefox and Servo decode with), rather than a maximal-subpart
//! loop that would have to be kept correct forever; `base64`, `base64url` and
//! `hex` are Node's own renderings and need no interpretation at all. Three
//! decoders stayed local because a library would be *wrong* for them: `ascii`
//! masks the high bit rather than decoding, `latin1` is a byte-to-code-unit
//! map with no error case, and `utf16le` has to keep unpaired surrogates —
//! the opposite of what `encoding_rs` and `String::from_utf16` do with them,
//! and the reason [`Decoded`] has two shapes.
//!
//! `tests/node_string_decoder.rs` is what proves the choices were right: it
//! replays Node's own output for the same inputs and accepts exactly one
//! divergence, the `base64` window above.

use super::VirtualModule;

/// The module this file implements.
pub(crate) const MODULE: VirtualModule = VirtualModule {
    specifier: "node:string_decoder",
    aliases: &["string_decoder"],
    exports: EXPORTS,
    install_script: INSTALL_SCRIPT,
};

/// Names the published object carries. `default` is not here: it is defined
/// non-enumerable by the install script, because Node's `node:string_decoder`
/// is CommonJS and its ESM `default` export is `module.exports`.
pub(crate) const EXPORTS: &[&str] = &["StringDecoder"];

/// The encodings Node accepts, and the one this host implements for each.
///
/// Deliberately *not* a superset. `iso-8859-1`, `latin-1`, `utf16`, `utf-16`,
/// `unicode` and a name with a trailing space all throw on Node despite
/// looking reasonable. Accepting them here would be a guess that silently
/// diverges on the extension that relies on the throw.
pub(crate) const ENCODINGS: &[(&str, &str)] = &[
    ("ascii", "ascii"),
    ("utf8", "utf8"),
    ("utf-8", "utf8"),
    ("ucs2", "utf16le"),
    ("ucs-2", "utf16le"),
    ("utf-16le", "utf16le"),
    ("utf16le", "utf16le"),
    ("base64", "base64"),
    ("base64url", "base64url"),
    ("hex", "hex"),
    ("latin1", "latin1"),
    ("binary", "latin1"),
];

/// A decoder's carried state, and the three accessors Node caches beside it.
///
/// Node keeps this in a `Buffer` handed to a C++ binding, and reads
/// `lastNeed` / `lastTotal` / `lastChar` straight out of it. The same four
/// numbers travel here, as data: the install script caches the object and
/// hands it back on the next call, so a decoder is stateless on the Rust side
/// and nothing has to be allocated per instance or freed when one is dropped.
///
/// The field names are Node's own — `lastNeed`, `lastTotal`, `lastChar` — so
/// the wire shape reads like the API it stands in for and the install script
/// can seed a decoder with a literal.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DecoderState {
    /// Bytes carried into the next `write`: the unfinished start of a
    /// character for UTF-8 and UTF-16LE, the partial group for base64.
    pub(crate) bytes: Vec<u8>,
    /// `lastNeed` — bytes still wanted to finish the pending character.
    pub(crate) need: usize,
    /// `lastTotal` — the pending character's whole length, `0` when idle.
    pub(crate) total: usize,
    /// `lastChar` — always four bytes, left-aligned and zero-padded.
    pub(crate) last_char: [u8; 4],
}

impl DecoderState {
    /// A decoder that has read nothing: no carry, and a blank window.
    pub(crate) fn empty() -> Self {
        Self::default()
    }

    /// The same window with the carry cleared, which is what `end()` leaves
    /// behind and what `text()` resets to. Node's `end` does not blank the
    /// window — measured: after `end()` a UTF-8 decoder still reports the
    /// bytes it flushed — and neither does this.
    fn cleared(&self) -> Self {
        Self {
            bytes: Vec::new(),
            need: 0,
            total: 0,
            last_char: self.last_char,
        }
    }

    /// The window showing `bytes`, left-aligned and zero-padded.
    fn window(bytes: &[u8]) -> [u8; 4] {
        let mut out = [0u8; 4];
        let take = bytes.len().min(4);
        out[..take].copy_from_slice(&bytes[..take]);
        out
    }
}

/// A decoded byte string, in whichever form survives the bridge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Decoded {
    /// Ordinary text, returnable as a Rust `String`.
    Text(String),
    /// UTF-16 code units, for the one encoding that can produce an unpaired
    /// surrogate. See the module docs.
    Utf16(Vec<u16>),
}

impl serde::Serialize for Decoded {
    /// The `(kind, value)` pair the install script reads back.
    ///
    /// The tag is not decoration: the install script has to know which of the
    /// two forms it got before it can build a string, and a lone surrogate
    /// cannot survive the trip as one.
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = serializer.serialize_map(Some(2))?;
        match self {
            Self::Text(text) => {
                map.serialize_entry("kind", "text")?;
                map.serialize_entry("text", text)?;
            }
            Self::Utf16(units) => {
                map.serialize_entry("kind", "units")?;
                map.serialize_entry("units", units)?;
            }
        }
        map.end()
    }
}

impl Decoded {
    /// Two answers from one call, concatenated. `end()` is `write()` then
    /// flush, so it has to be able to join them.
    ///
    /// The mixed case cannot arise: only UTF-16LE answers units, and its
    /// flush is empty because it drops the orphan byte rather than replacing
    /// it. It is still written out rather than `unwrap`ed, so a future
    /// encoding fails a test instead of a debug build.
    fn join(self, other: Self) -> Self {
        match (self, other) {
            (Self::Text(mut left), Self::Text(right)) => {
                left.push_str(&right);
                Self::Text(left)
            }
            (Self::Utf16(mut left), Self::Utf16(right)) => {
                left.extend(right);
                Self::Utf16(left)
            }
            (Self::Utf16(left), Self::Text(right)) => {
                let mut units = left;
                units.extend(right.encode_utf16());
                Self::Utf16(units)
            }
            (Self::Text(left), Self::Utf16(right)) => {
                let mut out = left;
                for unit in right {
                    if let Some(character) = char::from_u32(u32::from(unit)) {
                        out.push(character);
                    } else {
                        out.push('\u{fffd}');
                    }
                }
                Self::Text(out)
            }
        }
    }
}

/// What one `write` produced, and what the decoder looks like afterwards.
#[derive(Debug, serde::Serialize)]
pub(crate) struct WriteOutcome {
    /// The text `write` returns.
    pub(crate) text: Decoded,
    /// The decoder's state after the call.
    pub(crate) state: DecoderState,
}

/// The object the host publishes at boot.
///
/// The class stays in JavaScript because its *shape* is the contract:
/// `StringDecoder.prototype` has to carry exactly `constructor` / `end` /
/// `lastChar` / `lastNeed` / `lastTotal` / `text` / `write`, and an instance
/// exactly `["encoding"]`. What decides anything — the state machine, the
/// decoders, the encoding table — is in Rust, and what the script keeps is the
/// state object Rust handed back, so reading `lastNeed` costs nothing.
const INSTALL_SCRIPT: &str = r#"
(() => {
  const call = (op, args, payload) => globalThis.__pi_node_call(op, args, payload);
  const ENCODINGS = new Map(call("string_decoder.encodings", {}).map((e) => [e[0], e[1]]));
  const BufferCtor = globalThis.__pi_virtual_modules["node:buffer"].Buffer;

  function normalize(label) {
    // Falsy means "the constructor got no argument", which is utf8.
    if (!label) return "utf8";
    const canonical = ENCODINGS.get(String(label).toLowerCase());
    if (canonical === undefined) {
      const err = new TypeError("Unknown encoding: " + label);
      err.code = "ERR_UNKNOWN_ENCODING";
      throw err;
    }
    return canonical;
  }

  /**
   * Render a rejected argument the way Node's `ERR_INVALID_ARG_TYPE` does, so
   * a caller that switches on the message sees the same text. The three
   * shapes are `null`/`undefined`, `type <typeof> (<value>)` for a primitive,
   * and `an instance of <Constructor>` for an object.
   */
  function argTypeDesc(value) {
    if (value === null) return "null";
    if (value === undefined) return "undefined";
    const kind = typeof value;
    if (kind === "object") {
      const name = value.constructor && value.constructor.name;
      return "an instance of " + (name || "Object");
    }
    if (kind === "function") return "function " + (value.name || "");
    // Node renders a BigInt with its `n` suffix, which is what distinguishes
    // `1n` from the number `1` in this message.
    return "type " + kind + " (" + String(value) + (kind === "bigint" ? "n" : "") + ")";
  }

  function reject(value) {
    const err = new TypeError(
      'The "buf" argument must be an instance of Buffer, TypedArray, or DataView. Received ' +
        argTypeDesc(value),
    );
    err.code = "ERR_INVALID_ARG_TYPE";
    throw err;
  }

  /**
   * The bytes of `buf`, or `null` when it is a string.
   *
   * A string is *not* encoded: Node's `write` is `if (typeof buf ===
   * 'string') return buf;`, so a string passes through untouched and leaves
   * the decoder's state alone. Measured: on a `base64` decoder
   * `write("XY")` answers `"XY"` and the following `write([1,2,3])` answers
   * `"AQID"` — the string never entered the stream.
   *
   * Every other accepted shape becomes a `Uint8Array`, which is what lets the
   * bridge hand it to Rust without a copy: a `Buffer` and a `Uint8Array` are
   * already one, and any other view (a `DataView`, even a `BigInt64Array`) is
   * re-viewed over the same storage.
   */
  function toBytes(buf) {
    if (typeof buf === "string") return null;
    if (buf instanceof Uint8Array) return buf;
    if (ArrayBuffer.isView(buf)) {
      return new Uint8Array(buf.buffer, buf.byteOffset, buf.byteLength);
    }
    reject(buf);
  }

  /**
   * A bridge answer, in one of the two forms the host can send: text, or
   * UTF-16 code units. See `Decoded` on the Rust side for why the second
   * form exists at all.
   */
  function toText(result) {
    if (result.kind !== "units") return result.text;
    let out = "";
    for (let i = 0; i < result.units.length; i++) out += String.fromCharCode(result.units[i]);
    return out;
  }

  /**
   * The decoder's state, in a `WeakMap` rather than an own property because
   * Node keeps it in a private C++ field: `Object.getOwnPropertyNames(decoder)`
   * is exactly `["encoding"]`, and a visible `__state` would be a difference
   * every introspection sees. The `null` is the state of a decoder that has
   * read nothing, which is not the same as an absent entry.
   */
  const state = new WeakMap();

  function stateOf(decoder) {
    const held = state.get(decoder);
    return held === undefined ? { bytes: [], need: 0, total: 0, lastChar: [0, 0, 0, 0] } : held;
  }

  class StringDecoder {
    constructor(encoding) {
      this.encoding = normalize(encoding);
      state.set(this, { bytes: [], need: 0, total: 0, lastChar: [0, 0, 0, 0] });
    }

    write(buf) {
      // Node short-circuits a string before it looks at the argument type, so
      // `write("x")` cannot throw and cannot change the state.
      if (typeof buf === "string") return buf;
      const bytes = toBytes(buf);
      const result = call(
        "string_decoder.write",
        { encoding: this.encoding, state: stateOf(this) },
        bytes,
      );
      state.set(this, result.state);
      return toText(result.text);
    }

    end(buf) {
      // `buf === undefined` is the only "nothing to write" case: Node writes
      // anything else, so `end(null)` throws the same `ERR_INVALID_ARG_TYPE`
      // `write(null)` does rather than being read as "no argument".
      let out = "";
      // `undefined` rather than `null`: the bridge's payload argument is
      // optional, and "absent" has to arrive as absent — see `__pi_node_call`.
      let payload;
      if (buf !== undefined) {
        if (typeof buf === "string") {
          out = buf;
        } else {
          payload = toBytes(buf);
        }
      }
      const result = call(
        "string_decoder.end",
        { encoding: this.encoding, state: stateOf(this), hasBuffer: payload !== undefined },
        payload,
      );
      state.set(this, result.state);
      return out + toText(result.text);
    }

    /** Bytes still needed to finish the pending character. */
    get lastNeed() {
      return stateOf(this).need;
    }

    /** Total bytes in the pending character, or 0 when none is pending. */
    get lastTotal() {
      return stateOf(this).total;
    }

    /**
     * The window Node keeps for the character in progress, as a real
     * `Buffer`. Four bytes even for UTF-16LE, whose character is only two, and
     * left-padded with zeros: measured, pending `[0xF0, 0x9F]` reads back as
     * `[240, 159, 0, 0]`.
     */
    get lastChar() {
      return BufferCtor.from(Uint8Array.from(stateOf(this).lastChar));
    }

    /**
     * Undocumented in Node too, but a *method* there and callable: it drops
     * the pending character and re-reads `buf` from `offset`. The shim had a
     * getter answering `undefined` in its place, so a caller that used it got
     * a `TypeError` instead of text.
     */
    text(buf, offset) {
      const reset = call("string_decoder.reset", { state: stateOf(this) }).state;
      state.set(this, reset);
      return this.write(buf.slice(offset || 0));
    }
  }

  // Node's `node:string_decoder` is CommonJS, so its ESM `default` export is
  // `module.exports` — an object, not the class. `import sd from
  // "node:string_decoder"` therefore yields `{ StringDecoder }` on Node too.
  //
  // `default` is *non-enumerable*, and that is load-bearing rather than
  // cosmetic: the ESM facade the host generates re-exports every enumerable
  // key of this object, so an enumerable `default` would be published as a
  // named export alongside the class. Node's own `Object.keys(default)`
  // answers `["StringDecoder"]`, and the differential fixture records that
  // exact list — a second key is a divergence the corpus test catches.
  const mod = { StringDecoder: StringDecoder };
  Object.defineProperty(mod, "default", {
    value: { StringDecoder: StringDecoder },
    enumerable: false,
    configurable: true,
    writable: true,
  });
  globalThis.__pi_virtual_modules["node:string_decoder"] = mod;
  globalThis.__pi_virtual_modules["string_decoder"] = mod;
})();
"#;

/// Bytes in the UTF-8 character a lead byte introduces, or `0` when the byte
/// cannot start one.
///
/// Derived from the measured table in the module docs, not from the spec: it
/// treats `0xC0`–`0xF7` as leads and everything else as not one.
fn utf8_sequence_length(lead: u8) -> usize {
    match lead {
        0xc0..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf7 => 4,
        _ => 0,
    }
}

/// How many trailing bytes of `bytes` are the unfinished start of a UTF-8
/// character, and therefore must wait for the next `write`.
///
/// The scan looks back at most 3 bytes, since that is the longest character.
/// A run of continuation bytes with no lead in range is not a prefix of
/// anything — it is already invalid — and decodes immediately as U+FFFD,
/// which is what the measured table says for `0x80`..`0xBF`.
fn utf8_incomplete_tail(bytes: &[u8]) -> Hold {
    let start = bytes.len().saturating_sub(3);
    for index in (start..bytes.len()).rev() {
        if bytes[index] & 0xc0 == 0x80 {
            continue; // a continuation; keep going back
        }
        let total = utf8_sequence_length(bytes[index]);
        let present = bytes.len() - index;
        if total != 0 && present < total {
            return Hold {
                count: present,
                total,
            };
        }
        return Hold::NONE;
    }
    Hold::NONE
}

/// What `write` has to hold back, and how long the character it belongs to is
/// in total.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Hold {
    /// Trailing bytes that are the unfinished start of a character.
    pub(crate) count: usize,
    /// The whole character's length, or `0` when nothing is pending.
    pub(crate) total: usize,
}

impl Hold {
    /// Nothing is pending. Every encoding but the three that carry state maps
    /// a byte to a character with no carry at all.
    const NONE: Self = Self { count: 0, total: 0 };
}

/// The hold-back decision for one buffer in `encoding`.
///
/// Three encodings carry state, and they carry it for different reasons:
///
/// * UTF-8 holds the start of a character the buffer cut in half;
/// * UTF-16LE holds the low half of a code unit, two bytes being one unit;
/// * base64 and base64url hold a *whole* partial group, because they render
///   in 3-byte groups and a group is the smallest thing they can emit.
///   Writing four bytes answers three bytes' worth of base64 and holds the
///   fourth — measured, and not something a per-`write` encoder gets right.
///
/// `hex` looks like it belongs in that last group and does not: it renders a
/// byte at a time, so it never has a partial group to hold.
fn hold(bytes: &[u8], encoding: &str) -> Hold {
    match encoding {
        "utf8" => utf8_incomplete_tail(bytes),
        "utf16le" if bytes.len() % 2 == 1 => Hold { count: 1, total: 2 },
        "base64" | "base64url" => match bytes.len() % 3 {
            0 => Hold::NONE,
            count => Hold { count, total: 3 },
        },
        _ => Hold::NONE,
    }
}

/// Bytes as text in `encoding`, the way `Buffer#toString` renders them.
///
/// These are *renderings*, not decoders: `StringDecoder("base64")` answers
/// the base64 form of the bytes it is given, exactly as
/// `Buffer.from(bytes).toString("base64")` does. UTF-16LE is the exception:
/// it is a real decode, and one that has to keep unpaired surrogates.
fn decode(bytes: &[u8], encoding: &str) -> Decoded {
    match encoding {
        "ascii" => Decoded::Text(decode_ascii(bytes)),
        "latin1" => Decoded::Text(decode_latin1(bytes)),
        "base64" => Decoded::Text(encode_base64(bytes)),
        "base64url" => Decoded::Text(encode_base64url(bytes)),
        "hex" => Decoded::Text(encode_hex(bytes)),
        "utf16le" => Decoded::Utf16(decode_utf16le(bytes)),
        // `Buffer#toString` treats anything unrecognised as UTF-8, and the
        // install script only ever sends a canonical name, so this arm is a
        // safety net rather than a reachable behaviour.
        _ => Decoded::Text(decode_utf8_lossy(bytes)),
    }
}

/// What `end()` makes of the bytes a decoder was holding.
///
/// The three carry-holding encodings answer differently, which is the whole
/// reason this is a table and not a branch in the install script:
///
/// * UTF-8 flushes through the ordinary decoder, so the held bytes become
///   U+FFFD — one per byte, which is what makes truncation recognisable.
/// * base64 / base64url flush the partial group, padded for `base64` and
///   unpadded for `base64url` (measured: `end()` on one held byte answers
///   `"Bw=="` and `"__8"` respectively).
/// * UTF-16LE *drops* the orphan byte. Measured Node does not replace it, and
///   that is the one place it disagrees with UTF-8.
///
/// The single-byte encodings hold nothing, so their arm is unreachable; it
/// answers empty rather than panicking, so a future encoding cannot turn a
/// missed case into a crash.
fn flush(held: &[u8], encoding: &str) -> Decoded {
    match encoding {
        "utf8" => Decoded::Text(decode_utf8_lossy(held)),
        "base64" => Decoded::Text(encode_base64(held)),
        "base64url" => Decoded::Text(encode_base64url(held)),
        _ => Decoded::Text(String::new()),
    }
}

/// One `write`, and the state it leaves behind.
///
/// The whole decoder is this function plus [`end`]. The parts that are easy
/// to get subtly wrong, and what Node does:
///
/// * a string argument never reaches here — the install script returns it
///   verbatim, exactly as Node's `write` does;
/// * the carry is joined to the new bytes *before* the hold decision, so a
///   character split across three writes is assembled the same way as one
///   split across two;
/// * `lastChar` is a window, not a mirror. It is rewritten only by a write
///   that either started with a pending character or ended with one, and it
///   is *not* cleared when the character completes — measured: a UTF-8
///   decoder fed `0xF0` then `0x9F 0x98 0x8D` reports
///   `[240, 159, 152, 141]` afterwards, and keeps reporting it through
///   `end()` and any later ASCII.
pub(crate) fn write(state: &DecoderState, incoming: &[u8], encoding: &str) -> WriteOutcome {
    let mut joined = Vec::with_capacity(state.bytes.len() + incoming.len());
    joined.extend_from_slice(&state.bytes);
    joined.extend_from_slice(incoming);
    let started_pending = !state.bytes.is_empty();

    let decision = hold(&joined, encoding);
    let split = joined.len() - decision.count;
    let text = decode(&joined[..split], encoding);

    let mut out = DecoderState {
        bytes: joined[split..].to_vec(),
        need: decision.total.saturating_sub(decision.count),
        total: decision.total,
        last_char: state.last_char,
    };
    if started_pending || decision.count != 0 {
        // A character that *completed* in this write still has a length, and
        // the window shows it whole — that length is the one the carry was
        // holding, not the zero this write's own decision reports.
        let total = if decision.total != 0 {
            decision.total
        } else {
            state.total
        };
        out.last_char = window_for(state.last_char, &joined, total, decision.count, encoding);
    }
    WriteOutcome { text, state: out }
}

/// The window a write leaves behind: the character it was working on.
///
/// For UTF-8 and UTF-16LE the window is written **positionally and
/// partially**. The bytes of the character in progress go in at their offsets
/// within the character, and only as many as this write actually supplied, so
/// whatever the previous write left past that point survives. Measured, a
/// UTF-16LE decoder that has just completed `AB` and is then handed `0x44`
/// reports `[0x44, 0x42, 0, 0]`: the new byte lands at offset 0 and offset 1
/// still holds the `0x42` from before. Overwriting the whole window instead
/// would answer `[0x44, 0, 0, 0]`.
///
/// For the group renderings the pending bytes are the meaningful part, and
/// they *are* written from offset 0 — the two branches differ because Node's
/// window is a C++ buffer whose discipline differs per encoding. See the
/// module docs for the one case where the group branch is measurably not what
/// Node does.
fn window_for(
    previous: [u8; 4],
    joined: &[u8],
    total: usize,
    pending: usize,
    encoding: &str,
) -> [u8; 4] {
    match encoding {
        "utf8" | "utf16le" => {
            let mut window = previous;
            if total == 0 {
                return window;
            }
            let take = total.min(joined.len());
            let start = joined.len() - take;
            window[..take].copy_from_slice(&joined[start..]);
            window
        }
        _ => DecoderState::window(&joined[joined.len().saturating_sub(pending)..]),
    }
}

/// `end()`: flush the carry, and clear it.
///
/// `incoming` is `None` for `end()` with no argument and `Some` for
/// `end(buffer)`, which is `write(buffer)` and then this. `end(null)` never
/// arrives — Node throws in `write` first, and so does the install script.
pub(crate) fn end(state: &DecoderState, incoming: Option<&[u8]>, encoding: &str) -> WriteOutcome {
    let (text, next) = match incoming {
        Some(bytes) => {
            let outcome = write(state, bytes, encoding);
            (outcome.text, outcome.state)
        }
        None => (Decoded::Text(String::new()), state.clone()),
    };
    let flushed = flush(&next.bytes, encoding);
    let cleared = next.cleared();
    WriteOutcome {
        text: text.join(flushed),
        state: cleared,
    }
}

/// `text(buf, offset)`: drop the carry without touching the window.
///
/// Node sets `kMissingBytes` and `kBufferedBytes` to zero and leaves the
/// `lastChar` window alone, so a decoder that has flushed a character and
/// then called `text` still reports that character.
pub(crate) fn reset(state: &DecoderState) -> DecoderState {
    state.cleared()
}

/// UTF-8 bytes as text, with the WHATWG decoder's error handling.
///
/// "Maximal subpart" is the rule that matters: an ill-formed sequence yields
/// *one* U+FFFD for the longest prefix that could still have been a
/// character, and the byte that broke it is re-examined from scratch. That is
/// not the same as consuming the lead byte's nominal length, and the two
/// differ on real input — `E0 80 80` is three U+FFFD (the overlong second
/// byte ends the subpart at `E0`, and the two `80`s are then stray
/// continuations) while `E2 82 41` is one U+FFFD followed by `A`, because the
/// `41` is ASCII and must not be swallowed by the failed 3-byte character.
///
/// [`encoding_rs::UTF_8`] is the reference implementation of that rule, so
/// this is a call rather than a reimplementation; `node:buffer` reads the
/// same function when it moves.
pub(crate) fn decode_utf8_lossy(bytes: &[u8]) -> String {
    encoding_rs::UTF_8
        .decode_without_bom_handling(bytes)
        .0
        .into_owned()
}

/// `Buffer#toString("ascii")` in this host resolves `ascii` to `latin1` and
/// so would turn `0xE9` into `ð`. Node's `ascii` masks the high bit instead,
/// giving `i`, and `StringDecoder` is where that difference is observable, so
/// it is resolved here rather than delegated.
fn decode_ascii(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| char::from(byte & 0x7f)).collect()
}

/// One byte per UTF-16 code unit.
fn decode_latin1(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| char::from(*byte)).collect()
}

/// Node's base64 rendering of a byte string: standard alphabet, padded.
fn encode_base64(bytes: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// Node's base64url rendering: the URL-safe alphabet, and never padded —
/// measured, `end()` on one held byte answers `"__8"` where `base64` answers
/// `"Bw=="`.
fn encode_base64url(bytes: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// Node's hex rendering of a byte string: two lower-case digits per byte.
fn encode_hex(bytes: &[u8]) -> String {
    hex::encode(bytes)
}

/// UTF-16LE bytes as code units, unpaired surrogates kept as they are.
///
/// Node does not replace them: `new StringDecoder("utf16le").write([0x00,
/// 0xd8])` answers `"\ud800"`. A trailing odd byte is not a code unit and
/// never reaches here — `end()` drops it, so `chunks_exact` is exact.
fn decode_utf16le(bytes: &[u8]) -> Vec<u16> {
    bytes
        .chunks_exact(2)
        .map(|pair| u16::from(pair[0]) | (u16::from(pair[1]) << 8))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A decoder that has read nothing, for the `write`/`end` cases.
    fn fresh() -> DecoderState {
        DecoderState::empty()
    }

    /// `write`, keeping the answer in whichever of the two forms it came in.
    fn step(state: &DecoderState, bytes: &[u8], encoding: &str) -> (Decoded, DecoderState) {
        let outcome = write(state, bytes, encoding);
        (outcome.text, outcome.state)
    }

    /// `write` for the encodings whose answer is text. UTF-16LE cannot be
    /// read through this: it answers code units, which is the whole reason
    /// [`Decoded`] has two shapes.
    fn text(state: &DecoderState, bytes: &[u8], encoding: &str) -> (String, DecoderState) {
        let (answer, next) = step(state, bytes, encoding);
        let Decoded::Text(text) = answer else {
            panic!("{encoding} answered code units for a text case");
        };
        (text, next)
    }

    #[test]
    fn the_install_script_publishes_exactly_the_export_list() {
        for name in EXPORTS {
            assert!(
                INSTALL_SCRIPT.contains(&format!("{name}: StringDecoder")),
                "`{name}` is exported but the install script does not define it"
            );
        }
    }

    #[test]
    fn the_encoding_table_is_the_measured_one() {
        for (label, canonical) in ENCODINGS {
            assert!(
                matches!(
                    *canonical,
                    "ascii" | "utf8" | "utf16le" | "base64" | "base64url" | "hex" | "latin1"
                ),
                "{label} maps to an encoding this module cannot decode"
            );
        }
        // The names Node refuses, and this host refuses with it.
        for refused in ["iso-8859-1", "latin-1", "utf16", "utf-16", "unicode"] {
            assert!(
                !ENCODINGS.iter().any(|(label, _)| *label == refused),
                "{refused} throws on Node and must not be accepted here"
            );
        }
        assert!(!ENCODINGS.iter().any(|(label, _)| label.contains(' ')));
    }

    #[test]
    fn the_hold_table_matches_the_measured_node_behaviour() {
        // The whole 128-entry table, written out because the table *is* the
        // contract: a "cleanup" toward a strict UTF-8 validator changes
        // `lastNeed` / `lastTotal` for `0xC0`, `0xC1` and `0xF5`–`0xF7`.
        for lead in 0x80u8..=0xff {
            let expected = match lead {
                0x80..=0xbf | 0xf8..=0xff => Hold::NONE,
                0xc0..=0xdf => Hold { count: 1, total: 2 },
                0xe0..=0xef => Hold { count: 1, total: 3 },
                _ => Hold { count: 1, total: 4 },
            };
            assert_eq!(hold(&[lead], "utf8"), expected, "lead byte 0x{lead:02x}");
        }
    }

    #[test]
    fn only_three_encodings_hold_anything() {
        for encoding in ["ascii", "latin1", "hex"] {
            assert_eq!(hold(&[0xf0, 0x9f], encoding), Hold::NONE, "{encoding}");
        }
        assert_eq!(hold(&[0x41], "utf16le"), Hold { count: 1, total: 2 });
        assert_eq!(hold(&[0x41, 0x00], "utf16le"), Hold::NONE);
        // base64 and base64url hold a whole partial *group*, so `total` is
        // the group and `count` is what is left of it.
        assert_eq!(hold(&[1, 2, 3, 4], "base64"), Hold { count: 1, total: 3 });
        assert_eq!(
            hold(&[1, 2, 3, 4, 5], "base64"),
            Hold { count: 2, total: 3 }
        );
        assert_eq!(hold(&[1, 2, 3, 4, 5, 6], "base64"), Hold::NONE);
        assert_eq!(
            hold(&[1, 2, 3, 4], "base64url"),
            Hold { count: 1, total: 3 }
        );
    }

    #[test]
    fn a_held_character_is_found_by_looking_back_three_bytes() {
        // A complete character is not held, however it ends.
        assert_eq!(hold(b"a\xf0\x9f\x98\x8d", "utf8"), Hold::NONE);
        // Three of four bytes: the lead is 3 back, which is the limit.
        assert_eq!(hold(b"a\xf0\x9f\x98", "utf8"), Hold { count: 3, total: 4 });
        // A stray continuation run with no lead is invalid, not a prefix.
        assert_eq!(hold(b"a\x80\x80\x80", "utf8"), Hold::NONE);
    }

    #[test]
    fn base64_streams_in_three_byte_groups_whatever_the_chunking() {
        // The same bytes, chunked five different ways, have to produce the
        // same text — that is the whole point of holding a group.
        let source: Vec<u8> = (1..=11u8).collect();
        let expected = "AQIDBAUGBwgJCgs=";
        for size in [1usize, 2, 3, 4, 5] {
            let mut state = fresh();
            let mut acc = String::new();
            for chunk in source.chunks(size) {
                let (text, next) = text(&state, chunk, "base64");
                acc.push_str(&text);
                state = next;
            }
            let flushed = end(&state, None, "base64");
            let Decoded::Text(flushed) = flushed.text else {
                panic!("base64 answered code units");
            };
            acc.push_str(&flushed);
            assert_eq!(acc, expected, "chunk size {size}");
        }
    }

    #[test]
    fn utf8_decoding_follows_maximal_subpart_not_the_nominal_length() {
        let cases: &[(&[u8], &str)] = &[
            (b"hello", "hello"),
            ("héllo → wörld".as_bytes(), "héllo → wörld"),
            ("日本語".as_bytes(), "日本語"),
            ("🌍".as_bytes(), "🌍"),
            (&[0xe0, 0x80, 0x80], "\u{fffd}\u{fffd}\u{fffd}"),
            (&[0xed, 0xa0, 0x80], "\u{fffd}\u{fffd}\u{fffd}"),
            // `ED`'s second-byte ceiling of `9F` says the subpart is the
            // single lead byte, so all three bytes are replacements.
            (&[0xed, 0xbf, 0xbf], "\u{fffd}\u{fffd}\u{fffd}"),
            (
                &[0xf0, 0x80, 0x80, 0x80],
                "\u{fffd}\u{fffd}\u{fffd}\u{fffd}",
            ),
            (
                &[0xf4, 0x90, 0x80, 0x80],
                "\u{fffd}\u{fffd}\u{fffd}\u{fffd}",
            ),
            (
                &[0xf5, 0x80, 0x80, 0x80],
                "\u{fffd}\u{fffd}\u{fffd}\u{fffd}",
            ),
            // The byte that broke the character is re-read from scratch.
            (&[0xe2, 0x82, 0x41], "\u{fffd}A"),
            (&[0xc2, 0x41], "\u{fffd}A"),
            (&[0xf4, 0x90, 0x80, 0x41], "\u{fffd}\u{fffd}\u{fffd}A"),
            (&[0xe0, 0x80, 0x41], "\u{fffd}\u{fffd}A"),
            (&[0xc0], "\u{fffd}"),
            (&[0x80], "\u{fffd}"),
            (&[0xf8], "\u{fffd}"),
            (&[0xff], "\u{fffd}"),
            // Truncation is one replacement for the whole partial character.
            (&[0xf0, 0x9f], "\u{fffd}"),
            (&[0xe2, 0x82], "\u{fffd}"),
            // The edges of the valid range stay characters.
            (&[0xed, 0x9f, 0xbf], "\u{d7ff}"),
            (&[0xee, 0x80, 0x80], "\u{e000}"),
            (&[0xef, 0xbf, 0xbe], "\u{fffe}"),
            (&[0xf4, 0x8f, 0xbf, 0xbe], "\u{10fffe}"),
        ];
        for (bytes, expected) in cases {
            assert_eq!(decode_utf8_lossy(bytes), *expected, "{bytes:02x?}");
        }
    }

    #[test]
    fn the_byte_encodings_render_the_way_node_does() {
        assert_eq!(
            decode(&[0xe9, 0xff, 0x41], "ascii"),
            Decoded::Text("i\u{7f}A".to_string())
        );
        assert_eq!(
            decode(&[0xe9, 0x41], "latin1"),
            Decoded::Text("éA".to_string())
        );
        assert_eq!(
            decode(&[1, 2, 3], "base64"),
            Decoded::Text("AQID".to_string())
        );
        assert_eq!(
            decode(&[4, 5, 6, 7], "base64"),
            Decoded::Text("BAUGBw==".to_string())
        );
        assert_eq!(decode(&[], "base64"), Decoded::Text(String::new()));
        assert_eq!(
            decode(&[251, 255, 190], "base64url"),
            Decoded::Text("-_--".to_string())
        );
        assert_eq!(
            decode(&[0, 1, 254, 255], "hex"),
            Decoded::Text("0001feff".to_string())
        );
        assert_eq!(decode(&[], "hex"), Decoded::Text(String::new()));
    }

    #[test]
    fn utf16le_keeps_unpaired_surrogates() {
        // Node answers `"\ud800"` here, not U+FFFD, and a lone surrogate has
        // no `String` — which is why this encoding returns code units.
        assert_eq!(
            decode(&[0x00, 0xd8], "utf16le"),
            Decoded::Utf16(vec![0xd800])
        );
        assert_eq!(
            decode(&[0x00, 0xdc], "utf16le"),
            Decoded::Utf16(vec![0xdc00])
        );
        assert_eq!(
            decode(&[0x3d, 0xd8, 0x00, 0xde], "utf16le"),
            Decoded::Utf16(vec![0xd83d, 0xde00])
        );
        // An odd trailing byte is not a code unit; `end()` drops it, so the
        // decoder never sees one.
        assert_eq!(decode(&[0x41], "utf16le"), Decoded::Utf16(Vec::new()));
    }

    #[test]
    fn an_unrecognised_encoding_decodes_as_utf8() {
        // `Buffer#toString` does this too, and the install script only ever
        // sends a canonical name, so the arm is a safety net rather than a
        // reachable behaviour.
        assert_eq!(decode(b"ok", "utf8"), Decoded::Text("ok".to_string()));
        assert_eq!(decode(b"ok", "utf-8"), Decoded::Text("ok".to_string()));
    }

    #[test]
    fn end_flushes_the_partial_group_and_utf8_flushes_replacements() {
        // One held byte: padded for base64, unpadded for base64url.
        assert_eq!(flush(&[7], "base64"), Decoded::Text("Bw==".to_string()));
        assert_eq!(
            flush(&[255, 255], "base64url"),
            Decoded::Text("__8".to_string())
        );
        // UTF-8 turns held bytes into replacements, one per byte.
        assert_eq!(
            flush(&[0xf0, 0x9f], "utf8"),
            Decoded::Text("\u{fffd}".to_string())
        );
        // UTF-16LE drops the orphan byte rather than replacing it.
        assert_eq!(flush(&[0x41], "utf16le"), Decoded::Text(String::new()));
    }

    #[test]
    fn the_accessors_follow_the_measured_state_at_every_step() {
        // Byte-at-a-time through a 4-byte character, then ASCII, reading the
        // three accessors after each write. These are Node's numbers.
        let script: &[(u8, &str, usize, usize, [u8; 4])] = &[
            (0x61, "a", 0, 0, [0, 0, 0, 0]),
            (0xf0, "", 3, 4, [240, 0, 0, 0]),
            (0x9f, "", 2, 4, [240, 159, 0, 0]),
            (0x98, "", 1, 4, [240, 159, 152, 0]),
            // The byte that completes the character is in the window, and it
            // stays there: Node's window is sticky. 0xf0 0x9f 0x98 0x80 is
            // U+1F600.
            (0x80, "😀", 0, 0, [240, 159, 152, 128]),
            (0x21, "!", 0, 0, [240, 159, 152, 128]),
        ];
        let mut state = fresh();
        for (byte, expected_text, need, total, window) in script {
            let (got, next) = text(&state, &[*byte], "utf8");
            assert_eq!(got, *expected_text, "after 0x{byte:02x}");
            assert_eq!((next.need, next.total), (*need, *total), "0x{byte:02x}");
            assert_eq!(next.last_char, *window, "0x{byte:02x}");
            state = next;
        }
        // `end` clears the carry but leaves the window, measured.
        let outcome = end(&state, None, "utf8");
        assert_eq!(outcome.text, Decoded::Text(String::new()));
        assert_eq!((outcome.state.need, outcome.state.total), (0, 0));
        assert_eq!(outcome.state.last_char, [240, 159, 152, 128]);
    }

    #[test]
    fn utf16le_holds_a_code_unit_across_writes() {
        let (answer, next) = step(&fresh(), &[0x61], "utf16le");
        assert_eq!(
            answer,
            Decoded::Utf16(Vec::new()),
            "half a code unit is no text"
        );
        assert_eq!((next.need, next.total), (1, 2));
        assert_eq!(next.last_char, [97, 0, 0, 0]);

        let outcome = write(&next, &[0x42], "utf16le");
        assert_eq!(outcome.text, Decoded::Utf16(vec![0x4261]));
        // The completed code unit is in the window, both halves.
        assert_eq!(outcome.state.last_char, [97, 66, 0, 0]);
        assert_eq!((outcome.state.need, outcome.state.total), (0, 0));

        // The orphan byte is dropped at `end`, not replaced.
        let held = step(&fresh(), &[0x41], "utf16le").1;
        assert_eq!(
            end(&held, None, "utf16le").text,
            Decoded::Text(String::new())
        );
    }

    #[test]
    fn end_is_write_then_flush_and_leaves_a_reusable_decoder() {
        // `end(buffer)` completes a base64 group across the boundary, which is
        // the case a stateless implementation gets wrong.
        let (_, held) = text(&fresh(), &[1, 2, 3, 4], "base64");
        assert_eq!((held.need, held.total), (2, 3));
        assert_eq!(held.last_char, [4, 0, 0, 0]);

        let outcome = end(&held, Some(&[5, 6]), "base64");
        assert_eq!(outcome.text, Decoded::Text("BAUG".to_string()));
        assert_eq!((outcome.state.need, outcome.state.total), (0, 0));

        // Reuse after `end` starts a fresh group, measured.
        let (text, next) = text(&outcome.state, &[6, 7, 8], "base64");
        assert_eq!(text, "BgcI");
        assert_eq!((next.need, next.total), (0, 0));
    }

    #[test]
    fn a_write_with_no_carry_and_no_hold_leaves_the_window_alone() {
        // Measured: ASCII after a completed character does not disturb it.
        let mut state = fresh();
        for byte in [0xf0, 0x9f, 0x98, 0x8d] {
            state = step(&state, &[byte], "utf8").1;
        }
        assert_eq!(state.last_char, [240, 159, 152, 141]);
        let (_, after) = text(&state, &[0x61, 0x62, 0x63], "utf8");
        assert_eq!(after.last_char, [240, 159, 152, 141]);
        assert_eq!(after.bytes, Vec::<u8>::new());
    }

    #[test]
    fn reset_drops_the_carry_and_keeps_the_window() {
        // What `text(buf, offset)` does, measured: it zeroes the counts and
        // leaves `lastChar` alone.
        let (_, held) = step(&fresh(), &[0xf0, 0x9f], "utf8");
        let cleared = reset(&held);
        assert_eq!(cleared.bytes, Vec::<u8>::new());
        assert_eq!((cleared.need, cleared.total), (0, 0));
        assert_eq!(cleared.last_char, [240, 159, 0, 0]);
    }

    #[test]
    fn the_window_is_merged_positionally_not_overwritten() {
        // Measured on Node: a UTF-16LE decoder that has just completed `AB`
        // and is handed `0x44` reports `[0x44, 0x42, 0, 0]`. The new byte
        // lands at offset 0 and offset 1 keeps what the previous write put
        // there, so overwriting the whole window would answer
        // `[0x44, 0, 0, 0]`.
        let mut state = fresh();
        state = step(&state, &[0x61], "utf16le").1;
        state = step(&state, &[0x42], "utf16le").1;
        assert_eq!(state.last_char, [97, 66, 0, 0], "the completed code unit");

        let outcome = write(&state, &[0x44], "utf16le");
        assert_eq!(outcome.state.last_char, [68, 66, 0, 0], "offset 1 survives");
        assert_eq!((outcome.state.need, outcome.state.total), (1, 2));
    }

    #[test]
    fn the_state_round_trips_through_json() {
        // The install script caches this object and hands it back verbatim,
        // so the wire shape is part of the contract. `[u8; 4]` is the one
        // field that could serialise as an object instead of an array.
        let state = DecoderState {
            bytes: vec![0xf0, 0x9f],
            need: 2,
            total: 4,
            last_char: [240, 159, 152, 0],
        };
        let json = serde_json::to_string(&state).expect("state serialises");
        assert!(
            json.contains(r#""lastChar":[240,159,152,0]"#),
            "lastChar must go over the wire as four numbers: {json}"
        );
        let back: DecoderState = serde_json::from_str(&json).expect("state parses");
        assert_eq!(back, state);
    }
}
