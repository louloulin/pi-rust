//! `node:buffer` — the byte container every other `node:*` module in this
//! host hands its data to.
//!
//! # Why this file is mostly a decision about what *not* to do
//!
//! `Buffer` is a `Uint8Array` subclass, and that single fact rules out the
//! obvious implementation. An rquickjs `Class` is how a Rust type becomes a
//! JS constructor, but registering one needs `unsafe`, and this crate is
//! `#![forbid(unsafe_code)]` — the same conclusion [`super::net`] reached.
//! So the class body is a Rust-owned literal in [`INSTALL_SCRIPT`] and the
//! *behaviour* moves to ops, exactly as `zlib` and `string_decoder` do it.
//!
//! Once the class is JavaScript, the second question is which of its
//! methods should be ops at all. The answer is measured rather than
//! assumed, and it comes out mostly *against* the bridge:
//!
//! * **UTF-8 in both directions is `TextEncoder` / `TextDecoder`.** These
//!   are **this host's**, published by `runtime/util-module.js` — QuickJS
//!   has no such intrinsic, and its predefined-atom table (read out of
//!   `rquickjs-core` 0.14) contains neither name. An earlier version of
//!   this comment called them "the engine's own", which was wrong in a
//!   way that mattered: it made the pair look like something that could
//!   not be changed, when in fact they are two small classes this
//!   repository owns.
//!
//!   What *is* true, and is the reason no UTF-8 codec lives here, is that
//!   both classes delegate to the same Rust `buffer.encode` /
//!   `buffer.decode` ops as everything else in this module, so there is
//!   exactly one implementation of the WHATWG "maximal subpart" rule and
//!   this file does not have a second one. `TextDecoder` is byte-for-byte
//!   Node's decoder, ill-formed sequences included, and the fixture's
//!   thirty-one hand-picked malformed inputs agree on every one.
//!   `TextEncoder` is *not* Node's encoder on its own — it emits WTF-8 for
//!   a lone surrogate (`ED A0 80`) where Node writes U+FFFD
//!   (`EF BF BD`) — but `String.prototype.toWellFormed` first makes the
//!   two agree, because a lone surrogate is not representable in a Rust
//!   `String` anyway and U+FFFD is what Node produces.
//! * **The whole numeric read/write family is `DataView`.** QuickJS-ng
//!   spells the float methods `getFloat32` / `getFloat64` rather than
//!   Node's `getFloatLE` / `getDoubleLE`, and it has no `*Slice` spellings
//!   at all, but the byte-level behaviour is identical and native, so a
//!   bridge round-trip per four-byte header read would be a
//!   straight downgrade. What the engine cannot do is *judge* the
//!   arguments, and the judgements are the whole contract — see below.
//! * **In-place byte edits cannot cross the bridge at all.** The payload
//!   channel borrows the engine's storage (`&[u8]`); there is no channel
//!   back that could hand Rust a mutable view of it. `fill`, `copy`, the
//!   numeric writes and `swap*` therefore keep a JavaScript loop, and that
//!   is not a reimplementation left behind — it is the only way to write
//!   into memory the engine owns. The *decisions* those methods make (which
//!   bytes, in what order, after which validation) are what moved.
//! * **hex, base64 and base64url have no engine codec and go to Rust**,
//!   along with `latin1`, `ascii` and `utf16le`, whose code-unit-level
//!   rules are one line each but whose *failure* modes — a decoder that
//!   stops instead of throwing — are the part that has to be right.
//!
//! # What the differential found
//!
//! `tests/fixtures/buffer_probe.mjs` runs verbatim here and under Node
//! v24.16.0, which recorded `tests/fixtures/buffer_node.json` — 943 rows
//! over eleven groups. Every one of the following is a case where the
//! prelude and Node disagreed, and the direction matters: four of the five
//! are the prelude *refusing* something Node accepts.
//!
//! 1. **`Buffer.from(text, "hex")` and `("base64")` never threw — they
//!    returned `""` for any string that was not entirely valid, and so
//!    does Node.** It stops at the first character it cannot use instead.
//!    Measured: `from("abc", "hex")` is `ab`, `from("6 1", "hex")` is
//!    empty, `from("!!!!", "base64")` is empty, and
//!    `from("a+b/", "base64url")` is `6be6ff` because the base64url
//!    decoder accepts the standard alphabet too. The prelude answered all
//!    four with `TypeError`, so an extension that passed a slightly
//!    damaged base64 payload — the single most likely thing to happen to a
//!    base64 payload — crashed instead of decoding the part that was
//!    readable.
//! 2. **`Buffer.from(text, 7)` threw `Unknown encoding: 7`.** Node reads a
//!    non-string encoding as "no encoding" (utf8), and only a *string* it
//!    does not recognise is an error. `Buffer.from("x", 7)`, `("x", true)`,
//!    `("x", [])`, `("x", Symbol())` and `("x", {toString(){return
//!    "hex"}})` are all `"78"`.
//! 3. **`Buffer.alloc(3, "é")` filled `C3 C3 C3`.** A string fill is
//!    encoded and then used as a *repeating pattern*, so the answer is
//!    the utf8 bytes of `é` (`C3 A9`) truncated to the pattern and
//!    restarted: `C3 A9 C3`. The prelude took the first byte and repeated
//!    that.
//! 4. **`toString(encoding, start, end)` ignored negative windows.** Node
//!    clamps a negative `start` to `0` and a negative `end` to `0` — which
//!    is *not* the slice rule (`slice(-2)` is the last two bytes, and
//!    `toString("utf8", -2)` is the whole buffer). The prelude subtracted
//!    from the length for both, so `toString("utf8", -4)` was the last
//!    four bytes.
//! 5. **Seventy-odd of the ninety-odd prototype members did not exist**:
//!    the complete numeric read/write family, `fill`, `copy`, `write`,
//!    `indexOf`, `includes`, `lastIndexOf` and `swap16/32/64`, plus the
//!    deprecated `*Slice` / `*Write` pairs and the legacy
//!    `readUint8`-style aliases. `docs/NODE_BUILTINS.md` had recorded the
//!    whole set as a gap.
//!
//! # Two normalisations, not one
//!
//! `Buffer.from(text, encoding)` and `buf.toString(encoding)` do **not**
//! agree about a non-string encoding, and the fixture records both:
//!
//! | argument | `Buffer.from` | `buf.toString` |
//! |---|---|---|
//! | `undefined` | utf8 | utf8 |
//! | `null` / `0` / `""` / `false` | utf8 | `ERR_UNKNOWN_ENCODING` |
//! | `7` / `true` / `[]` / `Symbol()` | utf8 | `ERR_UNKNOWN_ENCODING` |
//! | `{toString(){return "hex"}}` | utf8 | hex |
//! | `"buffer"` / `"nope"` | `ERR_UNKNOWN_ENCODING` | `ERR_UNKNOWN_ENCODING` |
//!
//! [`INSTALL_SCRIPT`] keeps both as `lenientEncoding` and
//! `strictEncoding`. A third rule governs `write` and `fill`, and it is
//! neither: `write` is lenient — an unknown encoding is utf8, silently —
//! while `fill` is strict, and `fill` additionally refuses a *string* that
//! decodes to nothing under hex/base64 with `ERR_INVALID_ARG_VALUE`
//! (`fill("z", "hex")`), where `fill("", "hex")` is three zero bytes.
//!
//! # Which direction a codec runs in
//!
//! The same encoding name means opposite things in different methods, and
//! getting this backwards produces plausible bytes rather than an error:
//!
//! Every method that turns a *string* into bytes runs the same way —
//! `Buffer.from(text, enc)`, `write(text, …, enc)`, `fill(text, …, enc)`
//! and `alloc(size, text, enc)` are one function with one direction — and
//! every method that turns bytes into a string runs the other. Only the
//! two are separate, because only the two are separate in Node: hex and
//! base64 read their input as the encoded form in one direction and
//! render it in the other, and a mix-up yields plausible bytes rather
//! than an error. `write("61", 0, 4, "hex")` writes the single byte `0x61`
//! and not the two ASCII characters `61`; `toString("hex")` on the same
//! buffer answers `"61"`.
//!
//! `write`'s `length` counts *bytes* and truncates at a character
//! boundary: `write("日", 0, 2)` writes **nothing** and returns `0`, while
//! `write("日", 0, 4)` writes three. `TextEncoder.prototype.encodeInto`
//! already has exactly that contract, which is one more reason the utf8
//! path stays in the engine.
//!
//! # The accepted divergences
//!
//! * **`allocUnsafe` returns zeroed memory.** Node returns whatever the
//!   pool held. The content of an `allocUnsafe` buffer is undefined by
//!   Node's own contract, and a host cannot hand out uninitialised pages
//!   without reading memory it does not own.
//! * **`Blob`, `File` and `resolveObjectURL` are the host's globals, and
//!   this host has none.** Node re-exports the web classes so that a
//!   `buffer:` URL can be resolved; publishing a stub would make an
//!   extension's `typeof Blob === "function"` feature detection take a
//!   path that cannot work, so the names are present and `undefined`.
//! * **`transcode` works here.** The recorded Node is a small-icu build
//!   whose ICU cannot transcode at all — it answers
//!   `U_ILLEGAL_ARGUMENT_ERROR` for every pair of distinct encodings — so
//!   there is nothing to compare the interesting case against. The
//!   equal-encoding case, which is the one Node can answer, is compared.
//! * **`Buffer(size)` without `new` works**, through a `Proxy` over the
//!   class, because Node still allows the deprecated form.

use base64::engine::general_purpose::{STANDARD as BASE64, URL_SAFE_NO_PAD as BASE64_URL};
use base64::Engine as _;
use serde_json::{json, Value};

use super::VirtualModule;

/// The module this file implements.
///
/// Registered *before* `string_decoder` and `zlib`, which read its
/// `Buffer` out of `globalThis.__pi_virtual_modules` while they install.
pub(crate) const MODULE: VirtualModule = VirtualModule {
    specifier: "node:buffer",
    aliases: &["buffer"],
    exports: EXPORTS,
    install_script: INSTALL_SCRIPT,
};

/// Every name the module publishes, in Node's own order.
///
/// Node publishes fifteen. Fourteen are here; the fifteenth is the
/// `Buffer` *global*, which is not an export but is installed by the same
/// script because `subagent/index.ts` in the example corpus reads
/// `Buffer.byteLength` without importing it.
pub(crate) const EXPORTS: &[&str] = &[
    "Blob",
    "Buffer",
    "File",
    "INSPECT_MAX_BYTES",
    "SlowBuffer",
    "atob",
    "btoa",
    "constants",
    "isAscii",
    "isUtf8",
    "kMaxLength",
    "kStringMaxLength",
    "resolveObjectURL",
    "transcode",
];

/// `kMaxLength`, and `constants.MAX_LENGTH`.
///
/// The prelude published `0x7fffffff` here, which is the 32-bit bound a
/// C++ `size_t` would give on the platforms Node supported when the
/// constant was written. Node publishes `2^53 - 1`, because the length is
/// a JavaScript number and the real limit is where integers stop being
/// distinguishable.
pub(crate) const MAX_LENGTH: i64 = 9_007_199_254_740_991;

/// `kStringMaxLength`, and `constants.MAX_STRING_LENGTH`.
///
/// Where `Buffer.byteLength` stops agreeing with `string.length`, because
/// the encoded form no longer fits in a V8 string.
pub(crate) const MAX_STRING_LENGTH: i64 = 536_870_888;

/// `Buffer.poolSize`.
///
/// Reported for the shape, never used: this host gives every buffer its
/// own `ArrayBuffer` — measured, and true on Node too, where
/// `Buffer.alloc(3).buffer !== Buffer.alloc(3).buffer` — so there is no
/// pool to size.
pub(crate) const POOL_SIZE: i64 = 8192;

/// `INSPECT_MAX_BYTES` — how many bytes `inspect` shows before it elides
/// the rest.
pub(crate) const INSPECT_MAX_BYTES: i64 = 50;

/// An error an op reports, in the shape [`super::url::UrlError`] uses.
///
/// The bridge throws a plain `Error` carrying a `code`, and the install
/// script rebuilds the `TypeError` / `RangeError` that Node would have
/// thrown, so the two can be one type here.
#[derive(Debug)]
pub(crate) struct BufferError {
    /// The `code` property the thrown error carries.
    pub(crate) code: &'static str,
    /// The message, already shaped the way Node shapes it.
    pub(crate) message: String,
}

impl BufferError {
    /// A `code`-and-message pair, for the malformed-envelope cases.
    fn invalid(message: impl Into<String>) -> Self {
        Self {
            code: "ERR_INVALID_ARG_VALUE",
            message: message.into(),
        }
    }
}

/// The data the install script needs once, at boot.
///
/// Everything here is a constant, so it is fetched a single time and read
/// into closures. A bridge round-trip per `toString` call to learn that
/// `MAX_LENGTH` is `2^53 - 1` would be absurd.
pub(crate) fn params() -> Value {
    json!({
        "encodings": Value::Array(
            ENCODINGS
                .iter()
                .map(|(name, encoding)| json!([name, canonical_name(*encoding)]))
                .collect::<Vec<_>>(),
        ),
        "maxLength": MAX_LENGTH,
        "maxStringLength": MAX_STRING_LENGTH,
        "poolSize": POOL_SIZE,
        "inspectMaxBytes": INSPECT_MAX_BYTES,
    })
}

/// The engine-independent half of the module: everything that turns bytes
/// into text or text into bytes.
///
/// UTF-8 is absent from this list on purpose — see the module docs for why
/// the prelude's `TextEncoder` / `TextDecoder` own it instead. Neither is
/// an engine intrinsic; both are classes this repository publishes, and
/// both call the `buffer` ops below.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Encoding {
    /// UTF-8. Present in the table because
    /// `isEncoding("utf8")` is `true` and `toString("utf8")` has to
    /// resolve to a name, but no op ever accepts it: the install script
    /// hands UTF-8 to `TextEncoder` / `TextDecoder` and never here, and
    /// [`parse`] refusing it is how that stays true.
    Utf8,
    /// One byte per UTF-16 code unit, low byte first.
    Latin1,
    /// One byte per UTF-16 code unit — on the way *out*. Node's `ascii`
    /// is `latin1` when writing and `latin1 & 0x7f` when reading, which
    /// is measured, not assumed: `Buffer.from("hé", "ascii")` is `68 E9`
    /// while `Buffer.from([0x68, 0xe9]).toString("ascii")` is `"hi"` and
    /// `Buffer.from([0xff]).toString("ascii")` is `"\x7f"`.
    Ascii,
    /// Two hex digits per byte, as ASCII. The direction `hexWrite` runs
    /// in, and therefore the direction `write(..., "hex")` runs in.
    Hex,
    /// Base64 as ASCII, padded. `base64Write`'s direction.
    Base64,
    /// Base64url as ASCII, unpadded. `base64urlWrite`'s direction.
    Base64Url,
    /// Two bytes per UTF-16 code unit, low byte first.
    Utf16Le,
}

/// Node's `encodings` object: twelve spellings for six codecs.
///
/// This is not an alias *chain* — `utf16le`, `ucs2` and `ucs-2` are three
/// separate keys pointing at the same codec — and there is no
/// `iso-8859-1` even though every other runtime has one. Both facts are
/// measured (`Buffer.isEncoding("iso-8859-1")` is `false`).
const ENCODINGS: &[(&str, Encoding)] = &[
    ("utf8", Encoding::Utf8),
    ("utf-8", Encoding::Utf8),
    ("latin1", Encoding::Latin1),
    ("binary", Encoding::Latin1),
    ("ascii", Encoding::Ascii),
    ("hex", Encoding::Hex),
    ("base64", Encoding::Base64),
    ("base64url", Encoding::Base64Url),
    ("ucs2", Encoding::Utf16Le),
    ("ucs-2", Encoding::Utf16Le),
    ("utf16le", Encoding::Utf16Le),
    ("utf-16le", Encoding::Utf16Le),
];

/// The canonical name the install script uses for a codec.
const fn canonical_name(encoding: Encoding) -> &'static str {
    match encoding {
        Encoding::Utf8 => "utf8",
        Encoding::Latin1 => "latin1",
        Encoding::Ascii => "ascii",
        Encoding::Hex => "hex",
        Encoding::Base64 => "base64",
        Encoding::Base64Url => "base64url",
        Encoding::Utf16Le => "utf16le",
    }
}

/// A text ready to be encoded, as UTF-16 code units.
///
/// `utf16le` is the only encoding for which a lone surrogate changes the
/// answer: Node writes the raw code unit (`Buffer.from("\ud800",
/// "utf16le")` is `00 D8`) where every other encoding writes U+FFFD. A
/// Rust `String` cannot hold an unpaired surrogate, so the install script
/// sends this form for `utf16le` and an ordinary JSON string for the rest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Text {
    /// Well-formed text, sent as a JSON string.
    Str(String),
    /// Arbitrary UTF-16, sent as a JSON array of code units.
    Units(Vec<u16>),
}

impl Text {
    /// The text's code units, for the codecs that consume them one at a
    /// time.
    fn units(&self) -> Vec<u16> {
        match self {
            Self::Str(text) => text.encode_utf16().collect(),
            Self::Units(units) => units.clone(),
        }
    }
}

/// A decoded byte string, in whichever form survives the bridge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Decoded {
    /// Ordinary text, returnable as a Rust `String`.
    Text(String),
    /// UTF-16 code units, for the one encoding that can produce an
    /// unpaired surrogate.
    Utf16(Vec<u16>),
}

impl serde::Serialize for Decoded {
    /// The `(kind, value)` pair the install script reads back.
    ///
    /// The tag is not decoration: the script has to know which of the two
    /// forms it got before it can build a string, and a lone surrogate
    /// cannot survive the trip as one. The same shape as
    /// [`super::string_decoder::Decoded`], for the same reason.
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

/// `buffer.encode` — a string to the bytes `Buffer.from(text, encoding)`,
/// `write`, `fill` and `alloc` all produce.
///
/// One function, one direction, because they are all the same direction.
/// The apparent exception is hex and base64, where the name suggests the
/// other one: `write("61", 0, 4, "hex")` writes the single byte `0x61`,
/// not the two ASCII characters `61`, because Node's `hexWrite` is
/// `fromString`'s hex branch and not a renderer. Getting this backwards
/// yields plausible bytes rather than an error, which is why the fixture
/// records both `write` rows and the `*Slice` rows.
///
/// `max` is `write`'s `length` argument: a byte budget that truncates at a
/// character boundary rather than mid-character. Measured: `write("日", 0,
/// 2)` writes nothing and returns `0`; `write("日", 0, 3, "utf16le")`
/// writes two bytes rather than splitting the code unit.
pub(crate) fn encode(
    encoding: &str,
    text: &Text,
    max: Option<usize>,
) -> Result<Vec<u8>, BufferError> {
    let mut out: Vec<u8> = Vec::new();
    match parse(encoding)? {
        // The one codec with a real answer for an ill-formed input, and
        // the reason it cannot be anyone else's: an unpaired surrogate has
        // no UTF-8 form, and Node's answer for it is U+FFFD rather than
        // the three-byte WTF-8 a naive encoder emits.
        Encoding::Utf8 => {
            for character in characters(text) {
                if max.is_some_and(|budget| out.len() + character.len_utf8() > budget) {
                    break;
                }
                let mut encoded = [0u8; 4];
                out.extend_from_slice(character.encode_utf8(&mut encoded).as_bytes());
            }
        }
        // One byte per code unit, keeping the low byte. Node does not
        // range-check: `write("😀", 0, 4, "latin1")` writes `3D 00`, which
        // is the two surrogate halves truncated one byte each.
        Encoding::Latin1 | Encoding::Ascii => {
            for unit in text.units() {
                if spent(&out, max) {
                    break;
                }
                out.push((unit & 0xff) as u8);
            }
        }
        // Two bytes per code unit, and the budget is checked *before* the
        // pair is written, because a code unit is indivisible here.
        Encoding::Utf16Le => {
            for unit in text.units() {
                if max.is_some_and(|budget| out.len() + 2 > budget) {
                    break;
                }
                out.extend_from_slice(&unit.to_le_bytes());
            }
        }
        // Both text-shaped codecs read their input as the encoded form, and
        // both are the *same* walk `decode` runs from the other side — so
        // they go through the same functions rather than through a second
        // copy of the rule here. What differs between them is only how
        // they treat a character they cannot use, and the difference is
        // the whole reason this is not one function:
        //
        // * hex **stops**. `Buffer.from("6a6g", "hex")` is `6a` and
        //   `Buffer.from("zz61", "hex")` is empty.
        // * base64 **skips** everything outside the alphabet and stops
        //   only at the padding. `Buffer.from("héllo wörld", "base64")`
        //   is `865968c2b95d` — the eleven characters become the eight
        //   that are in the alphabet, and the three that are not
        //   (including the space) simply do not count.
        //
        // Getting the second one wrong is invisible on a well-formed
        // payload and wrong on every real one, because a base64 payload
        // that has been through a URL or a line-wrapped body is exactly
        // the case this tolerance exists for.
        Encoding::Hex => {
            let units = text.units();
            let mut index = 0;
            while index + 1 < units.len() {
                if spent(&out, max) {
                    break;
                }
                let (Some(high), Some(low)) =
                    (hex_digit(units[index]), hex_digit(units[index + 1]))
                else {
                    break;
                };
                out.push((high << 4) | low);
                index += 2;
            }
        }
        Encoding::Base64 | Encoding::Base64Url => {
            // A code unit above 0xFF cannot be in either alphabet, so the
            // latin1 view of the text is enough to decide: the decoder
            // skips what it does not recognise, and `0x100`-and-above
            // truncates to a byte that is equally unrecognised. Measured
            // on Node: `Buffer.from("Ł", "base64")` — whose low byte is
            // `A` — is empty, not one byte.
            let units = text.units();
            let raw: Vec<u8> = units.iter().map(|unit| (*unit & 0xff) as u8).collect();
            for byte in base64_decode(&raw) {
                if spent(&out, max) {
                    break;
                }
                out.push(byte);
            }
        }
    }
    Ok(out)
}

/// `buffer.decode` — bytes to the text `toString` returns, and the bytes
/// `Buffer.from(text, encoding)` produces.
///
/// The two source kinds are the codec running in opposite directions, and
/// which one is meant is decided by the caller rather than by the name:
/// `Buffer.from("6162", "hex")` decodes *text*, while
/// `toString("hex")` decodes *bytes* and `hexSlice(0, 2)` re-encodes
/// them. Getting it backwards yields plausible bytes rather than an error.
pub(crate) fn decode(encoding: &str, bytes: &[u8]) -> Result<Decoded, BufferError> {
    Ok(match parse(encoding)? {
        // The WHATWG "maximal subpart" rule, which is also what Node does:
        // an ill-formed sequence becomes ONE U+FFFD standing for the longest
        // prefix that could still have been the start of a character, and
        // the byte that broke it is re-examined from scratch. Consuming the
        // lead byte's nominal length instead is the same answer on
        // well-formed input and a different one everywhere else — `E2 82 41`
        // is one U+FFFD and an `A` under this rule and three replacements
        // under that one, because the `41` is ASCII and must not be
        // swallowed by a character that failed.
        Encoding::Utf8 => Decoded::Text(utf8_decode(bytes)),
        Encoding::Latin1 => Decoded::Text(bytes.iter().map(|byte| char::from(*byte)).collect()),
        // The read direction of `ascii` clears the top bit, unlike the
        // write direction in `encode`, which does not: `toString("ascii")`
        // on `[0x68, 0xe9]` is `"hi"` while `Buffer.from("hé", "ascii")` is
        // `68 e9`.
        Encoding::Ascii => {
            Decoded::Text(bytes.iter().map(|byte| char::from(byte & 0x7f)).collect())
        }
        // These two *render*. `toString("hex")` is the hex of the bytes and
        // `toString("base64")` is the base64 of them, which is the opposite
        // of what `Buffer.from(text, "hex")` does with the same name.
        Encoding::Hex => Decoded::Text(hex::encode(bytes)),
        Encoding::Base64 => Decoded::Text(BASE64.encode(bytes)),
        Encoding::Base64Url => Decoded::Text(BASE64_URL.encode(bytes)),
        // A trailing odd byte is dropped rather than replaced: Node's
        // `ucs2Slice` on a one-byte buffer answers `""`.
        Encoding::Utf16Le => Decoded::Utf16(
            bytes
                .chunks_exact(2)
                .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
                .collect(),
        ),
    })
}

/// `buffer.byteLength` — how many bytes `Buffer.from(text, encoding)`
/// would produce, without producing them.
///
/// UTF-8 is the only encoding whose length is not a function of the UTF-16
/// length, which is why it is not in this function: the install script
/// asks `TextEncoder` instead.
pub(crate) fn byte_length(encoding: &str, text: &Text) -> Result<usize, BufferError> {
    let units = text.units();
    let len = units.len();
    Ok(match parse(encoding)? {
        // The only encoding whose length is not a function of the UTF-16
        // length, because one code point is one to four bytes. The install
        // script asks `TextEncoder` instead — this arm is the
        // same answer for the case where something reaches it anyway, and
        // it agrees with `encode` because both walk `characters`.
        Encoding::Utf8 => characters(text)
            .iter()
            .map(|character| character.len_utf8())
            .sum(),
        Encoding::Latin1 | Encoding::Ascii => len,
        Encoding::Utf16Le => len * 2,
        // Node's `hexByteLength` is `str.length >>> 1` with no validation
        // at all: `byteLength("6g", "hex")` is 1, not 0.
        Encoding::Hex => len >> 1,
        // `base64ByteLength`: the length with up to two trailing `=`
        // removed, times 3/4, truncated. It counts *every* character,
        // whitespace included, which is why `byteLength("aGV s bG8=",
        // "base64")` is 6 rather than the 5 the decoder produces.
        Encoding::Base64 | Encoding::Base64Url => {
            let mut valid = len;
            while valid > 0 && units[valid - 1] == u16::from(b'=') {
                valid -= 1;
            }
            (valid * 3) / 4
        }
    })
}

/// `buffer.compare` — Node's byte order, for two buffers in one payload.
pub(crate) fn compare(left: &[u8], right: &[u8]) -> i32 {
    // `Ord for [u8]` is lexicographic over bytes with a shorter prefix
    // ordering first, which is exactly Node's `Buffer.compare`.
    match left.cmp(right) {
        std::cmp::Ordering::Less => -1,
        std::cmp::Ordering::Equal => 0,
        std::cmp::Ordering::Greater => 1,
    }
}

/// `buffer.indexOf` — the first or last position of a needle.
///
/// `windows` is the whole implementation, and it is the right one: Node's
/// own search is a memmem, and this is the difference between one and a
/// naive nested loop for the `indexOf("\n", from)` scan that reads a
/// chunked file, which is what the corpus does with a `Buffer`.
pub(crate) fn index_of(haystack: &[u8], needle: &[u8], from: usize, last: bool) -> Option<usize> {
    if needle.is_empty() {
        return Some(from.min(haystack.len()));
    }
    if needle.len() > haystack.len() {
        return None;
    }
    // The last position a needle of this length can start at, which is
    // also where a forward search gives up: a needle that would run past
    // the end cannot be found at all.
    let last_start = haystack.len() - needle.len();
    let hit = |at: usize| &haystack[at..at + needle.len()] == needle;
    // A backwards search starts at `from` and walks *down*: the range is
    // `0..=from`, not `from..=last_start`, and getting that backwards is
    // what made `Buffer.from("hello").lastIndexOf("l", 4)` answer `-1`
    // where Node answers `3`.
    if last {
        (0..=from.min(last_start)).rev().find(|at| hit(*at))
    } else {
        (from..=last_start).find(|at| hit(*at))
    }
}

/// `buffer.isAscii` — every byte below 0x80.
pub(crate) fn is_ascii(bytes: &[u8]) -> bool {
    bytes.is_ascii()
}

/// `buffer.isUtf8` — whether `std`'s validator accepts the bytes.
///
/// `str::from_utf8` *is* the well-formed half of the rule
/// [`decode`]'s `TextDecoder` implements, so this is the library
/// answering rather than a hand-rolled second opinion.
pub(crate) fn is_utf8(bytes: &[u8]) -> bool {
    std::str::from_utf8(bytes).is_ok()
}

/// The `spans` array: the length of each buffer packed into one payload.
///
/// Two buffers cannot both be a borrowed `&[u8]`, so the install script
/// concatenates them and says where the seam is. One `Uint8Array.set` per
/// side is a native memcpy, which is why `compare` and `indexOf` do not
/// need a base64 round-trip through the JSON envelope the way `zlib`'s
/// codec calls still do.
pub(crate) fn spans(args: &Value, count: usize) -> Result<Vec<usize>, BufferError> {
    let raw = args
        .get("spans")
        .and_then(|value| value.as_array())
        .ok_or_else(|| BufferError::invalid("`spans` is missing or not an array"))?;
    if raw.len() != count {
        return Err(BufferError::invalid(format!(
            "`spans` has {} entries, expected {count}",
            raw.len()
        )));
    }
    raw.iter()
        .map(|value| {
            value
                .as_u64()
                .and_then(|length| usize::try_from(length).ok())
                .ok_or_else(|| BufferError::invalid("a `spans` entry is not a length"))
        })
        .collect()
}

/// The text an op was handed, in whichever of the two forms the install
/// script chose for it.
pub(crate) fn text_arg(args: &Value) -> Result<Text, BufferError> {
    if let Some(units) = args.get("units") {
        let raw = units
            .as_array()
            .ok_or_else(|| BufferError::invalid("`units` is not an array"))?;
        let mut out = Vec::with_capacity(raw.len());
        for value in raw {
            let unit = value
                .as_u64()
                .and_then(|unit| u16::try_from(unit).ok())
                .ok_or_else(|| BufferError::invalid("a `units` entry is not a UTF-16 code unit"))?;
            out.push(unit);
        }
        return Ok(Text::Units(out));
    }
    match args.get("text").and_then(|value| value.as_str()) {
        Some(text) => Ok(Text::Str(text.to_string())),
        None => Err(BufferError::invalid("`text` is missing or not a string")),
    }
}

/// The `max` an op was handed: `write`'s byte budget, when it has one.
pub(crate) fn max_arg(args: &Value) -> Result<Option<usize>, BufferError> {
    match args.get("max") {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_u64()
            .and_then(|max| usize::try_from(max).ok())
            .map(Some)
            .ok_or_else(|| BufferError::invalid("`max` is not a byte count")),
    }
}

/// The `encoding` an op was handed.
pub(crate) fn encoding_arg(args: &Value) -> Result<&str, BufferError> {
    args.get("encoding")
        .and_then(|value| value.as_str())
        .ok_or_else(|| BufferError::invalid("`encoding` is missing or not a string"))
}

/// The canonical name for a codec, from a script-supplied string.
///
/// The script has already lowercased and validated the name against the
/// table [`params`] handed it, so an unknown one here is a bug in the
/// script rather than a caller's mistake — and it is reported as one
/// rather than silently defaulting to a codec that would answer with the
/// wrong bytes.
fn parse(name: &str) -> Result<Encoding, BufferError> {
    match name {
        "utf8" => Ok(Encoding::Utf8),
        "latin1" => Ok(Encoding::Latin1),
        "ascii" => Ok(Encoding::Ascii),
        "hex" => Ok(Encoding::Hex),
        "base64" => Ok(Encoding::Base64),
        "base64url" => Ok(Encoding::Base64Url),
        "utf16le" => Ok(Encoding::Utf16Le),
        other => Err(BufferError::invalid(format!(
            "install script asked for the unknown encoding `{other}`"
        ))),
    }
}

/// The text's scalar values, in order, as `char`.
///
/// `char` rather than a `u32` because every consumer wants a `char`: the
/// encoder needs `encode_utf8`, `byte_length` needs `len_utf8`, and a Rust
/// `char` is by construction a scalar value, so the U+FFFD substitution
/// below is the only place a bad one can be handled.
///
/// A code-unit array is walked by hand so that an unpaired surrogate is
/// *recognised* rather than silently combined: `Text::Str` can be iterated
/// directly because a Rust `str` is already well-formed, and the two paths
/// have to agree, since the script sends the array form for exactly the
/// strings whose surrogates are data.
fn characters(text: &Text) -> Vec<char> {
    let units = text.units();
    let mut out: Vec<char> = Vec::with_capacity(units.len());
    let mut index = 0;
    while index < units.len() {
        let unit = u32::from(units[index]);
        if (0xd800..0xdc00).contains(&unit) && index + 1 < units.len() {
            let low = u32::from(units[index + 1]);
            if (0xdc00..0xe000).contains(&low) {
                let scalar = 0x10000 + ((unit - 0xd800) << 10) + (low - 0xdc00);
                // A well-formed pair always lands in the scalar range, and
                // `from_u32` makes that a fact rather than an assumption.
                out.push(char::from_u32(scalar).unwrap_or(char::REPLACEMENT_CHARACTER));
                index += 2;
                continue;
            }
        }
        // A surrogate that is not half of a pair is not a scalar value at
        // all, and Node writes U+FFFD for it rather than failing.
        out.push(char::from_u32(unit).unwrap_or(char::REPLACEMENT_CHARACTER));
        index += 1;
    }
    out
}

/// Decode UTF-8 the way Node's `toString("utf8")` does: one U+FFFD per
/// maximal subpart, and the byte that broke the subpart re-examined.
fn utf8_decode(bytes: &[u8]) -> String {
    const REPLACEMENT: char = '\u{fffd}';
    let mut out = String::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let lead = bytes[index];
        if lead < 0x80 {
            out.push(char::from(lead));
            index += 1;
            continue;
        }
        // A stray continuation byte, `C0`/`C1` (never a lead), or `F5`..`FF`
        // (past U+10FFFF): each is a maximal subpart of its own.
        let Some((width, low, high)) = utf8_lead(lead) else {
            out.push(REPLACEMENT);
            index += 1;
            continue;
        };
        // The lead byte's own payload bits, so the walk below only has to
        // fold in the continuations: five for a two-byte character, four
        // for three, three for four.
        let mut scalar = u32::from(lead) & (0x1f >> (width - 2));
        let mut taken = 1;
        let mut complete = true;
        while taken < width {
            let Some(&byte) = bytes.get(index + taken) else {
                complete = false;
                break;
            };
            // The range restriction applies to the byte right after the
            // lead only — it is what rejects the overlong forms and the
            // surrogate range — and the rest are plain continuations.
            let (low, high) = if taken == 1 {
                (low, high)
            } else {
                (0x80, 0xbf)
            };
            if byte < low || byte > high {
                complete = false;
                break;
            }
            scalar = (scalar << 6) | u32::from(byte & 0x3f);
            taken += 1;
        }
        if complete {
            // The ranges above already exclude everything `char` would
            // reject, so this cannot be `None`; `unwrap_or` rather than
            // `expect` because a future range edit should not be a panic.
            out.push(char::from_u32(scalar).unwrap_or(REPLACEMENT));
            index += width;
        } else {
            // The maximal subpart is the lead plus the continuations that
            // were acceptable, so a truncated character and one broken by a
            // stray ASCII byte both collapse to a *single* replacement —
            // and the ASCII byte is then read again as ASCII.
            out.push(REPLACEMENT);
            index += taken;
        }
    }
    out
}

/// A lead byte's character width and the range its second byte must fall
/// in, or `None` for a byte that cannot lead a character at all.
fn utf8_lead(lead: u8) -> Option<(usize, u8, u8)> {
    match lead {
        0xc2..=0xdf => Some((2, 0x80, 0xbf)),
        // `E0 80..9F` would be an overlong three-byte form.
        0xe0 => Some((3, 0xa0, 0xbf)),
        0xe1..=0xec => Some((3, 0x80, 0xbf)),
        // `ED A0..BF` would be a surrogate, which UTF-8 cannot carry.
        0xed => Some((3, 0x80, 0x9f)),
        0xee..=0xef => Some((3, 0x80, 0xbf)),
        // `F0 80..8F` would be an overlong four-byte form.
        0xf0 => Some((4, 0x90, 0xbf)),
        0xf1..=0xf3 => Some((4, 0x80, 0xbf)),
        // `F4 90..` would be past U+10FFFF.
        0xf4 => Some((4, 0x80, 0x8f)),
        _ => None,
    }
}

/// Whether the byte budget `write`'s `length` argument sets is spent.
fn spent(out: &[u8], max: Option<usize>) -> bool {
    max.is_some_and(|budget| out.len() >= budget)
}

/// A byte string as a JSON-safe latin1 `String`: one code unit per byte.
///
/// The install script widens it back with a `charCodeAt` loop, and this is
/// the only JSON shape that carries all 256 byte values without inventing
/// an alphabet for them: `serde_json` escapes 0x00 and encodes 0x80..0xFF
/// as two-byte UTF-8, and `charCodeAt` reads both back as the byte they
/// were.
pub(crate) fn latin1(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| char::from(*byte)).collect()
}

/// A hex digit's value, in either case, or `None`.
fn hex_digit(unit: u16) -> Option<u8> {
    match unit {
        0x30..=0x39 => Some((unit - 0x30) as u8),
        0x61..=0x66 => Some((unit - 0x61 + 10) as u8),
        0x41..=0x46 => Some((unit - 0x41 + 10) as u8),
        _ => None,
    }
}

/// A base64 character's value, in either alphabet and either case.
///
/// Both alphabets are accepted for both codecs, which is measured rather
/// than convenient: `Buffer.from("a+b/", "base64url")` is `6be6ff`, so the
/// url decoder takes `+` and `/` as well as `-` and `_`. Those four extra
/// characters are what distinguishes a base64 payload that arrived
/// URL-mangled from one that is corrupt, and refusing the payload is the
/// worse answer.
fn base64_digit(unit: u16) -> Option<u8> {
    match unit {
        0x41..=0x5a => Some((unit - 0x41) as u8),
        0x61..=0x7a => Some((unit - 0x61 + 26) as u8),
        0x30..=0x39 => Some((unit - 0x30 + 52) as u8),
        0x2b | 0x2d => Some(62),
        0x2f | 0x5f => Some(63),
        _ => None,
    }
}

/// Decode base64 or base64url bytes, tolerantly.
///
/// Node's decoder is not a validator, and the two things it tolerates are
/// not the same thing:
///
/// * a character **outside the alphabet is skipped**, not a stop —
///   `Buffer.from("héllo wörld", "base64")` is `865968c2b95d`, the eight
///   in-alphabet characters of eleven, with the space and the two
///   accented letters simply not counting. `"a z q"` is `6b3a` for the
///   same reason, and `"!az"` is `6b`.
///
/// * the padding `=` **does** end the stream — `Buffer.from("aG=xx",
///   "base64")` is `68` and not the three bytes `"xx"` would add — and so
///   does a `=` anywhere, even a leading one: `Buffer.from("a=G=")` is
///   empty.
///
/// and a trailing group too short to hold a byte is discarded, so
/// `Buffer.from("a", "base64")` is empty rather than an error.
///
/// Nothing here throws, and nothing here may. `Buffer.from(garbage,
/// "base64")` returning the readable prefix is the behaviour an extension
/// depends on when a payload arrives truncated.
fn base64_decode(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len() * 3 / 4 + 3);
    let mut group = 0u32;
    let mut held = 0usize;
    for byte in raw {
        // Padding ends the stream, wherever it appears.
        if *byte == b'=' {
            break;
        }
        // Everything else outside the alphabet does not count. Node does
        // not even special-case whitespace here: the space in `"a z q"`
        // takes the same path as the `é` in `"héllo wörld"`, and one
        // `if` for both is the whole rule.
        let Some(value) = base64_digit(u16::from(*byte)) else {
            continue;
        };
        group = (group << 6) | u32::from(value);
        held += 1;
        if held == 4 {
            out.push((group >> 16) as u8);
            out.push((group >> 8) as u8);
            out.push(group as u8);
            group = 0;
            held = 0;
        }
    }
    // A group of three is two bytes and a group of two is one; a group of
    // one is nothing at all, which is why `Buffer.from("a", "base64")` is
    // empty rather than an error.
    match held {
        3 => {
            out.push((group >> 10) as u8);
            out.push((group >> 2) as u8);
        }
        2 => out.push((group >> 4) as u8),
        _ => {}
    }
    out
}

/// The object the host publishes at boot.
///
/// The split between this script and the ops is the module's central
/// design decision, so it is worth stating where it falls:
///
/// * **Rust** owns the codecs, the byte order, the search, the two
///   validity predicates, and the constant table. Those are pure functions
///   of bytes, they are where the correctness risk is, and none of them
///   needs to know what a JavaScript value is.
/// * **This script** owns every *judgement* about an argument, because
///   every one of those errors has to render the value that failed —
///   `Received type string ('3')` needs `typeof` and `String(value)`, and a
///   Rust op only ever sees JSON, where the number `3` and the string
///   `"3"` are the same number and a `Date` has already lost its class.
/// * **The engine** owns UTF-8 and every integer width, for the reasons in
///   the module docs.
///
/// What crosses the bridge is therefore only data: strings one way, a
/// borrowed `&[u8]` the other.
const INSTALL_SCRIPT: &str = r#"
(() => {
  const call = (op, args, payload) => globalThis.__pi_node_call(op, args, payload);
  const P = call("buffer.params", {});
  const ENCODINGS = new Map(P.encodings);

  // -- Node's "Received ..." renderer ---------------------------------------
  // Measured against v24.16.0. These strings are the module's only
  // user-visible contract, so the shape is the feature.
  function describe(value) {
    if (value === null) return "null";
    const type = typeof value;
    if (type === "undefined") return "undefined";
    if (type === "function") return value.name ? "function " + value.name : "function ";
    if (type === "object") {
      const name = value.constructor && value.constructor.name;
      return name ? "an instance of " + name : "an instance of Object";
    }
    if (type === "symbol") return "type symbol (" + String(value) + ")";
    if (type === "bigint") return "type bigint (" + String(value) + "n)";
    return "type " + type + " (" + inspectValue(value) + ")";
  }

  function inspectValue(value) {
    if (typeof value === "string") {
      let quote = "'";
      if (value.indexOf("'") !== -1) {
        quote = value.indexOf('"') === -1 ? '"' : value.indexOf("`") === -1 ? "`" : "'";
      }
      const body = value
        .replace(/\\/g, "\\\\")
        .replace(/\n/g, "\\n")
        .replace(/\r/g, "\\r")
        .replace(/\t/g, "\\t")
        .split(quote)
        .join("\\" + quote);
      return quote + body + quote;
    }
    return String(value);
  }

  // Node's `addNumericalSeparator` (`internal/errors.js`): an underscore
  // every three characters from the end, stopping before the first three,
  // so a short number is untouched and a negative keeps its sign attached.
  // It is string-shaped rather than digit-shaped on purpose —
  // `String(1e21)` is `"1e+21"` and Node renders the received value as
  // `1e_+21`, which no digit rule produces.
  function grouped(text) {
    let out = "";
    let at = text.length;
    const start = text[0] === "-" ? 1 : 0;
    for (; at >= start + 4; at -= 3) {
      out = "_" + text.slice(at - 3, at) + out;
    }
    return text.slice(0, at) + out;
  }
  // The *received* half of an `ERR_OUT_OF_RANGE`, and only that half: the
  // interval the message quotes is the caller's own text and is never
  // separated. Measured, and both spellings appear in one message —
  // `Buffer.alloc(2 ** 53)` is
  // `>= 0 && <= 9007199254740991. Received 9_007_199_254_740_992`.
  function numberText(value) {
    if (typeof value === "bigint") {
      const text = String(value);
      return (value > 4294967296n || value < -4294967296n ? grouped(text) : text) + "n";
    }
    if (Number.isInteger(value) && Math.abs(value) > 4294967296) {
      return grouped(String(value));
    }
    return String(value);
  }
  function invalidArgType(message) {
    const error = new TypeError(message);
    error.code = "ERR_INVALID_ARG_TYPE";
    throw error;
  }
  function invalidArgValue(message) {
    const error = new TypeError(message);
    error.code = "ERR_INVALID_ARG_VALUE";
    throw error;
  }
  function outOfRange(message) {
    const error = new RangeError(message);
    error.code = "ERR_OUT_OF_RANGE";
    throw error;
  }
  // `ERR_BUFFER_OUT_OF_BOUNDS` is Node's error for an 8-byte access that
  // runs off the end, and it is the only code in this module that is not
  // one of the four `ERR_INVALID_ARG_*` / `ERR_OUT_OF_RANGE` shapes.
  function bufferOutOfBounds() {
    const error = new RangeError("Attempt to access memory outside buffer bounds");
    error.code = "ERR_BUFFER_OUT_OF_BOUNDS";
    throw error;
  }
  function invalidBufferSize(message) {
    const error = new RangeError(message);
    error.code = "ERR_INVALID_BUFFER_SIZE";
    throw error;
  }
  function unknownEncoding(value) {
    const error = new TypeError("Unknown encoding: " + String(value));
    error.code = "ERR_UNKNOWN_ENCODING";
    throw error;
  }

  // -- the two encoding rules ----------------------------------------------
  // `Buffer.from` and `buf.toString` do not agree about a non-string
  // encoding, and the fixture records both. See the module docs.
  function lenientEncoding(value) {
    // Anything falsy, and anything that is not a string at all, means
    // "no encoding". Only a string can be wrong.
    if (!value || typeof value !== "string") return "utf8";
    return lookupEncoding(value);
  }
  function strictEncoding(value) {
    if (value === undefined) return "utf8";
    // The strict rule *stringifies* first, so an object with a `toString`
    // naming a codec works here and is ignored by `from`.
    return lookupEncoding(String(value));
  }
  function lookupEncoding(value) {
    const canonical = ENCODINGS.get(String(value).toLowerCase());
    if (canonical === undefined) unknownEncoding(value);
    return canonical;
  }

  // -- across the bridge ----------------------------------------------------
  // Bytes come back from Rust as a latin1 string: one code unit per byte.
  // `serde_json` escapes 0x00 and encodes 0x80..0xFF as two-byte UTF-8,
  // and `charCodeAt` reads both back as the byte they were.
  function widen(text) {
    const out = new Uint8Array(text.length);
    for (let index = 0; index < text.length; index++) out[index] = text.charCodeAt(index);
    return out;
  }

  // A decoded string arrives tagged, because UTF-16LE is the one codec that
  // can produce an unpaired surrogate and no JSON string can hold one.
  function fromResult(result) {
    if (result.kind !== "units") return result.text;
    const units = result.units;
    let out = "";
    for (let index = 0; index < units.length; index++) out += String.fromCharCode(units[index]);
    return out;
  }

  // A lone surrogate is data for `utf16le` and for `latin1`/`ascii` (Node
  // keeps its low byte) and an error for every other codec. `units`
  // carries it; `text` cannot, so the well-formed case — which is every
  // real string — takes the cheap form and only the ill-formed one pays
  // for the array.
  function textArg(text) {
    if (text.isWellFormed()) return { text: text };
    const units = new Array(text.length);
    for (let index = 0; index < text.length; index++) units[index] = text.charCodeAt(index);
    return { units: units };
  }

  /**
   * A string to the bytes `from` / `write` / `fill` / `alloc` produce.
   *
   * UTF-8 is one of the six codecs here and not a special case, which is
   * the whole point: `TextEncoder` is a *prelude polyfill* built on
   * `BufferCtor.from` (`runtime/prelude.mjs`, the `TextEncoder` class), so
   * calling it from this script made `Buffer.from("hi")` recurse into
   * itself until the stack ran out. The codec Rust already had — the one
   * that writes U+FFFD for a lone surrogate rather than the three-byte
   * WTF-8 form Node rejects — is the answer, and going through the bridge
   * is what breaks the cycle.
   */
  function textToBytes(text, encoding, max) {
    const args = { encoding: encoding };
    const carried = textArg(text);
    if (carried.text !== undefined) args.text = carried.text;
    else args.units = carried.units;
    if (max !== undefined) args.max = max;
    return widen(call("buffer.encode", args).bytes);
  }

  /** Bytes to the text `toString` answers. */
  function bytesToText(bytes, encoding) {
    return fromResult(call("buffer.decode", { encoding: encoding }, bytes));
  }

  /** `Buffer.byteLength`, without materialising the bytes. */
  function byteLengthOf(text, encoding) {
    const args = { encoding: encoding };
    const carried = textArg(text);
    if (carried.text !== undefined) args.text = carried.text;
    else args.units = carried.units;
    return call("buffer.byteLength", args).length;
  }

  // -- windows --------------------------------------------------------------
  // `toString`'s window and `slice`'s window are *different rules*, and
  // conflating them was one of the five bugs. Measured on a 16-byte
  // buffer: `slice(-2)` is the last two bytes, `toString("utf8", -2)` is
  // the whole buffer, and `toString("utf8", 2, -2)` is empty.
  function textWindow(length, start, end) {
    return [
      start === undefined ? 0 : clampIndex(start, length),
      end === undefined ? length : clampIndex(end, length),
    ];
  }
  function clampIndex(value, length) {
    // `Number` rather than `| 0`, because `Infinity | 0` is 0 and
    // `toString("utf8", 0, Infinity)` is the whole buffer.
    const index = Math.trunc(Number(value));
    if (!(index > 0)) return 0;
    return index > length ? length : index;
  }
  function sliceWindow(length, start, end) {
    return [
      start === undefined ? 0 : sliceIndex(start, length),
      end === undefined ? length : sliceIndex(end, length),
    ];
  }
  // Node's `adjustOffset`. `NaN` is none of zero, negative or below the
  // length, so it falls through to the length — which is why `slice(NaN)`
  // is the whole buffer where `toString("utf8", NaN)` is empty.
  function sliceIndex(value, length) {
    const index = Math.trunc(Number(value));
    if (index === 0) return 0;
    if (index < 0) {
      const shifted = index + length;
      return shifted > 0 ? shifted : 0;
    }
    if (index < length) return index;
    return length;
  }

  // The search offset is a *different* rule from the slice one, and the
  // difference is one clamp: a negative index is shifted once and floored
  // at zero, where `slice` shifts it and floors at zero as well but keeps
  // everything above it. `NaN` means "the whole buffer" in the direction's
  // own sense — zero going forward, the length going back.
  function searchOffset(value, length, last) {
    const raw = value === undefined ? NaN : Number(value);
    if (Number.isNaN(raw)) return last ? length : 0;
    let index = Math.trunc(raw);
    if (index < 0) index += length;
    if (index < 0) return 0;
    return index > length ? length : index;
  }

  // -- the numeric family ---------------------------------------------------
  // The byte-level work is `DataView`'s, which is native and exact. What
  // is here is the *judgement*, and that is the whole contract: Node
  // checks the offset's type, then its integrality, then its range, in
  // that order, and each failure has its own message. `readUInt16BE(0)`
  // on a one-byte buffer is a *range* error while `readUInt16BE(1.7)` is an
  // *integer* error, and a caller switching on `code` sees the same
  // `ERR_OUT_OF_RANGE` for both but a different message.
  const NUMERIC = {
    UInt8: { get: "getUint8", set: "setUint8", width: 1, little: false, min: 0, max: 255 },
    Int8: { get: "getInt8", set: "setInt8", width: 1, little: false, min: -128, max: 127 },
    UInt16LE: { get: "getUint16", set: "setUint16", width: 2, little: true, min: 0, max: 65535 },
    UInt16BE: { get: "getUint16", set: "setUint16", width: 2, little: false, min: 0, max: 65535 },
    Int16LE: { get: "getInt16", set: "setInt16", width: 2, little: true, min: -32768, max: 32767 },
    Int16BE: { get: "getInt16", set: "setInt16", width: 2, little: false, min: -32768, max: 32767 },
    UInt32LE: { get: "getUint32", set: "setUint32", width: 4, little: true, min: 0, max: 4294967295 },
    UInt32BE: { get: "getUint32", set: "setUint32", width: 4, little: false, min: 0, max: 4294967295 },
    Int32LE: { get: "getInt32", set: "setInt32", width: 4, little: true, min: -2147483648, max: 2147483647 },
    Int32BE: { get: "getInt32", set: "setInt32", width: 4, little: false, min: -2147483648, max: 2147483647 },
    FloatLE: { get: "getFloat32", set: "setFloat32", width: 4, little: true, float: true },
    FloatBE: { get: "getFloat32", set: "setFloat32", width: 4, little: false, float: true },
    DoubleLE: { get: "getFloat64", set: "setFloat64", width: 8, little: true, float: true },
    DoubleBE: { get: "getFloat64", set: "setFloat64", width: 8, little: false, float: true },
    BigUInt64LE: { get: "getBigUint64", set: "setBigUint64", width: 8, little: true, big: "unsigned" },
    BigUInt64BE: { get: "getBigUint64", set: "setBigUint64", width: 8, little: false, big: "unsigned" },
    BigInt64LE: { get: "getBigInt64", set: "setBigInt64", width: 8, little: true, big: "signed" },
    BigInt64BE: { get: "getBigInt64", set: "setBigInt64", width: 8, little: false, big: "signed" },
  };

  // The legacy spellings, which Node keeps as the *same function object*:
  // `Buffer.prototype.readUint8 === Buffer.prototype.readUInt8` is true
  // there, so an extension comparing them sees one function here too.
  const NUMERIC_ALIASES = {
    readUint8: "readUInt8",
    readUint16LE: "readUInt16LE",
    readUint16BE: "readUInt16BE",
    readUint32LE: "readUInt32LE",
    readUint32BE: "readUInt32BE",
    readIntLE: "readInt32LE",
    readIntBE: "readInt32BE",
    readBigUint64LE: "readBigUInt64LE",
    readBigUint64BE: "readBigUInt64BE",
    writeUint8: "writeUInt8",
    writeUint16LE: "writeUInt16LE",
    writeUint16BE: "writeUInt16BE",
    writeUint32LE: "writeUInt32LE",
    writeUint32BE: "writeUInt32BE",
    writeIntLE: "writeInt32LE",
    writeIntBE: "writeInt32BE",
    writeBigUint64LE: "writeBigUInt64LE",
    writeBigUint64BE: "writeBigUInt64BE",
  };

  // -- the variable-width family -------------------------------------------
  // `readUIntLE(offset, byteLength)` is a dispatcher in Node rather than a
  // function, and both halves of that are contract: the width is an
  // argument, a width outside 1..6 is its own error naming `byteLength`,
  // and a width above four bytes changes the *shape* of the range message.
  // These eight names are the only ones the fixed-width loop could not
  // publish, and the reason `Object.getOwnPropertyNames(Buffer.prototype)`
  // was short by eight.
  const WIDTHS = {
    1: 0xff,
    2: 0xffff,
    3: 0xffffff,
    4: 0xffffffff,
    5: 0xffffffffff,
    6: 0xffffffffffff,
  };
  // Node's `boundsError(byteLength, 6, 'byteLength')`: the width is
  // validated as an integer first, then against `1..6` — and the interval
  // is written with `>= 1`, not `>= 0`, because a zero-width integer is
  // the thing the error is for.
  function widthLimit(byteLength) {
    const highest = WIDTHS[byteLength];
    if (highest !== undefined) return highest;
    if (Math.floor(byteLength) !== byteLength) {
      if (typeof byteLength !== "number") {
        invalidArgType(
          'The "byteLength" argument must be of type number. Received ' + describe(byteLength),
        );
      }
      outOfRange(
        'The value of "byteLength" is out of range. It must be an integer. Received ' +
          numberText(byteLength),
      );
    }
    outOfRange(
      'The value of "byteLength" is out of range. It must be >= 1 and <= 6. Received ' +
        numberText(byteLength),
    );
  }
  function readWide(buffer, offset, byteLength, little, signed) {
    // Unlike every fixed width, this family has no default offset: Node's
    // `readUIntLE` refuses `undefined` before it looks at the width.
    if (offset === undefined) {
      invalidArgType('The "offset" argument must be of type number. Received undefined');
    }
    widthLimit(byteLength);
    const at = checkOffset(offset, buffer.length - byteLength);
    let value = 0;
    if (little) {
      for (let index = byteLength - 1; index >= 0; index--) value = value * 256 + buffer[at + index];
    } else {
      for (let index = 0; index < byteLength; index++) value = value * 256 + buffer[at + index];
    }
    if (!signed) return value;
    // Six bytes is the widest this family goes and `2 ** 48` is exact, so
    // the sign is arithmetic rather than a shift that would go through
    // int32.
    const top = 2 ** (byteLength * 8 - 1);
    return value >= top ? value - top * 2 : value;
  }
  function writeWide(buffer, value, offset, byteLength, little, signed) {
    const highest = widthLimit(byteLength);
    const bits = byteLength * 8;
    const min = signed ? -(2 ** (bits - 1)) : 0;
    const max = signed ? 2 ** (bits - 1) - 1 : highest;
    // Node's `checkInt` writes the interval as `>= min and <= max` for
    // widths up to four bytes and in the power form above that, so the
    // same bound has two spellings and the width picks which.
    const range =
      byteLength > 4
        ? signed
          ? ">= -(2 ** " + (bits - 1) + ") and < 2 ** " + (bits - 1)
          : ">= 0 and < 2 ** " + bits
        : ">= " + min + " and <= " + max;
    if (typeof value === "bigint") cannotConvert();
    const number = Number(value);
    if (number < min || number > max) {
      outOfRange(
        'The value of "value" is out of range. It must be ' + range + ". Received " + numberText(number),
      );
    }
    if (offset === undefined) {
      invalidArgType('The "offset" argument must be of type number. Received undefined');
    }
    const at = checkOffset(offset, buffer.length - byteLength);
    const mod = 2 ** bits;
    let held = Math.trunc(number);
    if (held < 0) held += mod;
    for (let index = 0; index < byteLength; index++) {
      const shift = little ? index : byteLength - 1 - index;
      buffer[at + index] = Math.floor(held / 2 ** (shift * 8)) % 256;
    }
    return at + byteLength;
  }
  // Published as four pairs of the *same* function object, because that is
  // what Node's `proto.readUintLE = readUIntLE` line does.
  const READ_UINT_LE = function (offset, byteLength) {
    return readWide(this, offset, byteLength, true, false);
  };
  const READ_UINT_BE = function (offset, byteLength) {
    return readWide(this, offset, byteLength, false, false);
  };
  const READ_INT_LE = function (offset, byteLength) {
    return readWide(this, offset, byteLength, true, true);
  };
  const READ_INT_BE = function (offset, byteLength) {
    return readWide(this, offset, byteLength, false, true);
  };
  const WRITE_UINT_LE = function (value, offset, byteLength) {
    return writeWide(this, value, offset, byteLength, true, false);
  };
  const WRITE_UINT_BE = function (value, offset, byteLength) {
    return writeWide(this, value, offset, byteLength, false, false);
  };
  const WRITE_INT_LE = function (value, offset, byteLength) {
    return writeWide(this, value, offset, byteLength, true, true);
  };
  const WRITE_INT_BE = function (value, offset, byteLength) {
    return writeWide(this, value, offset, byteLength, false, true);
  };

  // The offset gate. Every width of read and write shares it, and the one
  // split inside it is not "read versus write" but "ceiling below zero
  // versus everything else": `readDoubleLE(5)` on a nine-byte buffer is
  // `ERR_OUT_OF_RANGE "It must be >= 0 and <= 1"` while
  // `Buffer.alloc(4).readDoubleLE(0)` is `ERR_BUFFER_OUT_OF_BOUNDS`,
  // because there is no offset that could work. Both were measured, on a
  // nine-byte and a four-byte buffer, because a shim that used one rule
  // for the whole family would be wrong for a third of it.
  function checkOffset(offset, highest) {
    if (offset === undefined) return 0;
    if (typeof offset !== "number") {
      invalidArgType('The "offset" argument must be of type number. Received ' + describe(offset));
    }
    if (!Number.isInteger(offset)) {
      outOfRange('The value of "offset" is out of range. It must be an integer. Received ' + numberText(offset));
    }
    if (offset < 0 || offset > highest) {
      // `highest` is `length - width`, and Node's `boundsError` reads a
      // negative ceiling as the engine's own bounds check rather than the
      // argument check: `Buffer.alloc(4).writeUIntLE(1, 0, 6)` is
      // `ERR_BUFFER_OUT_OF_BOUNDS`, not `ERR_OUT_OF_RANGE`, and so is
      // `Buffer.alloc(0).readUInt8(0)`. The rule is on the ceiling and not
      // on the width, which is why there is no flag to pass.
      if (highest < 0) bufferOutOfBounds();
      outOfRange(
        'The value of "offset" is out of range. It must be >= 0 and <= ' + highest +
          ". Received " + numberText(offset),
      );
    }
    return offset;
  }

  // Node's two *type* errors for the numeric family, and neither carries a
  // `code`: measured, `e.code` is `undefined` on both, so an extension that
  // switches on `code` sees `undefined` rather than a Node error code. They
  // are `TypeError` and not `ERR_INVALID_ARG_TYPE`, which is a fourth
  // message shape the family does not use.
  function cannotMix() {
    throw new TypeError("Cannot mix BigInt and other types, use explicit conversions");
  }
  function cannotConvert() {
    throw new TypeError("Cannot convert a BigInt value to a number");
  }

  // The value gate. A BigInt is refused before anything else, because
  // `Number(1n)` is `1` and the answer has to be the error rather than the
  // value. Then the range, then the store truncates: `writeUInt8(1.9)`
  // writes `1` and `writeUInt8(NaN)` writes `0`, while `writeUInt8(-1.9)`
  // is a range error — the check is on the raw value, not on what it
  // truncates to. `Infinity` is the one value the range check lets
  // through, because `Infinity <= max` is false and `Infinity >= min` is
  // true, so it lands in the store and the store answers `0`.
  function numberValue(value, min, max) {
    if (typeof value === "bigint") cannotConvert();
    const number = Number(value);
    if (number < min || number > max) {
      outOfRange(
        'The value of "value" is out of range. It must be >= ' + numberText(min) +
          " and <= " + numberText(max) + ". Received " + numberText(number),
      );
    }
    return number;
  }

  // The float gate, which is `numberValue` without a range: `writeDoubleBE
  // (1e400)` is `Infinity` and not an error.
  function floatValue(value) {
    if (typeof value === "bigint") cannotConvert();
    return Number(value);
  }

  // The BigInt gate lives in `writeNumber`, because Node's gate is the
  // *value* range check and it runs before the bounds check — see there.

  function viewOf(buffer) {
    return new DataView(buffer.buffer, buffer.byteOffset, buffer.byteLength);
  }

  function readNumber(spec, buffer, offset) {
    const at = checkOffset(offset, buffer.length - spec.width);
    return viewOf(buffer)[spec.get](at, spec.little);
  }

  // Returns `offset + width`, which is Node's return and *not* the number of
  // bytes written — the distinction is invisible at offset 0 and wrong
  // everywhere else, so it is worth naming. Measured: `Buffer.alloc(16)
  // .writeInt8(1, 2)` is `3`, not `1`, and `.writeDoubleBE(1, 2)` is `10`,
  // not `8`. It is the offset a *subsequent* write would use.
  function writeNumber(spec, buffer, value, offset) {
    // Node's `checkInt` runs the *value* gate before the bounds gate, in
    // that order, and the two orders disagree when both arguments are
    // wrong. It also compares across types: `writeBigUInt64LE(-1)` is a
    // range error while `writeBigInt64LE(-1)` is in range there and only
    // fails on the `&` inside the writer, which is the "mix" message.
    const highest = buffer.length - spec.width;
    if (spec.big) {
      const signed = spec.big === "signed";
      const min = signed ? -(2n ** 63n) : 0n;
      const max = signed ? 2n ** 63n - 1n : 2n ** 64n - 1n;
      if (value > max || value < min) {
        outOfRange(
          'The value of "value" is out of range. It must be ' +
            (signed ? ">= -(2n ** 63n) and < 2n ** 63n" : ">= 0n and < 2n ** 64n") +
            ". Received " + numberText(value),
        );
      }
      const at = checkOffset(offset, highest);
      if (typeof value !== "bigint") cannotMix();
      viewOf(buffer)[spec.set](at, value, spec.little);
      return at + spec.width;
    }
    const number = spec.float ? floatValue(value) : numberValue(value, spec.min, spec.max);
    const at = checkOffset(offset, highest);
    viewOf(buffer)[spec.set](at, number, spec.little);
    return at + spec.width;
  }

  // -- argument gates shared by several methods -----------------------------
  function sizedBuffer(value, name) {
    if (!(value instanceof Uint8Array)) {
      invalidArgType(
        'The "' + name + '" argument must be an instance of Buffer or Uint8Array. Received ' +
          describe(value),
      );
    }
    return value;
  }

  /** The bytes of a `byteLength` / `isAscii` / `isUtf8` argument. */
  function viewBytes(value, name) {
    if (typeof value === "string") return textToBytes(value, "utf8");
    if (value instanceof ArrayBuffer) return new Uint8Array(value);
    if (ArrayBuffer.isView(value)) return new Uint8Array(value.buffer, value.byteOffset, value.byteLength);
    invalidArgType(
      'The "' + name + '" argument must be of type string or an instance of Buffer or ArrayBuffer. Received ' +
        describe(value),
    );
  }

  /**
   * Node's `validateInteger` / `validateNumber` bound: `>= min && <= max`,
   * with the interval written from the raw numbers and only the received
   * value separated.
   */
  function checkedOffset(value, length, name) {
    const what = name === undefined ? "offset" : name;
    if (typeof value !== "number") {
      invalidArgType('The "' + what + '" argument must be of type number. Received ' + describe(value));
    }
    if (!Number.isInteger(value)) {
      outOfRange('The value of "' + what + '" is out of range. It must be an integer. Received ' + numberText(value));
    }
    if (value < 0 || value > length) {
      outOfRange(
        'The value of "' + what + '" is out of range. It must be >= 0 && <= ' + length +
          ". Received " + numberText(value),
      );
    }
    return value;
  }

  /** A `fill` / `alloc` / `concat` size: bounded by `kMaxLength`. */
  function checkedSize(value, name, highest) {
    if (typeof value !== "number") {
      invalidArgType('The "' + name + '" argument must be of type number. Received ' + describe(value));
    }
    if (!Number.isFinite(value) || value < 0 || value > highest) {
      outOfRange(
        'The value of "' + name + '" is out of range. It must be >= 0 && <= ' + highest +
          ". Received " + numberText(value),
      );
    }
    return Math.trunc(value);
  }

  // -- the fill pattern -----------------------------------------------------
  // A string or a buffer is a *repeating pattern*, not a single byte, and
  // the two run the string through the same decoder `Buffer.from` uses.
  // That is why `fill("é")` is `C3 A9 C3` and not `C3 C3 C3`: the pattern
  // is the two utf8 bytes, and the third byte restarts it.
  function fillPattern(value, encoding) {
    if (typeof value === "string") {
      const bytes = textToBytes(value, strictEncoding(encoding));
      // Node refuses a string that names no bytes at all under a codec
      // that reads text, but accepts an empty one. Measured:
      // `fill("z", "hex")` is ERR_INVALID_ARG_VALUE, `fill("", "hex")` is
      // three zero bytes.
      if (bytes.length === 0 && value.length !== 0) {
        invalidArgValue("The argument 'value' is invalid. Received '" + value + "'");
      }
      return bytes;
    }
    if (ArrayBuffer.isView(value)) {
      return new Uint8Array(value.buffer, value.byteOffset, value.byteLength);
    }
    if (value instanceof ArrayBuffer) return new Uint8Array(value);
    return null;
  }

  function applyFill(buffer, value, start, end, encoding) {
    const pattern = fillPattern(value, encoding);
    if (pattern === null) {
      // A number is a byte, not a pattern, and Node does not range-check
      // it: `fill(-300)` is `D4` and `fill(NaN)` is `00`.
      const byte = Number(value) & 0xff;
      for (let at = start; at < end; at++) buffer[at] = byte;
      return buffer;
    }
    for (let at = start; at < end; at++) buffer[at] = pattern[(at - start) % pattern.length];
    return buffer;
  }

  // -- the class ------------------------------------------------------------
  class BufferBase extends Uint8Array {
    constructor(value, encodingOrOffset, length) {
      super(sourceOf(value, encodingOrOffset, length));
    }
  }
  Object.defineProperty(BufferBase, "name", { value: "Buffer" });

  // What `new Buffer(...)` hands to `super`. The deprecated form still has
  // to work, because Node allows it, and the arity is the whole of its
  // behaviour: a number is a size, an `ArrayBuffer` is a window onto one,
  // and anything else is array-like and copied.
  function sourceOf(value, encodingOrOffset, length) {
    if (typeof value === "number") return value >>> 0;
    if (value instanceof ArrayBuffer) {
      const at = encodingOrOffset === undefined ? 0 : encodingOrOffset >>> 0;
      return length === undefined
        ? new Uint8Array(value, at)
        : new Uint8Array(value, at, length >>> 0);
    }
    if (ArrayBuffer.isView(value)) {
      return new Uint8Array(value.buffer, value.byteOffset, value.byteLength);
    }
    return value;
  }

  // Node's `Buffer` is callable without `new`, which a class cannot be, and
  // `B.constructor.name` has to be `"Buffer"`. A proxy over the class gives
  // both, and forwards the statics and the prototype unchanged.
  const Buffer = new Proxy(BufferBase, {
    apply(target, _thisArg, args) {
      return Reflect.construct(target, args);
    },
  });

  // -- statics --------------------------------------------------------------
  function from(value, encodingOrOffset, length) {
    if (typeof value === "string") {
      return new Buffer(textToBytes(value, lenientEncoding(encodingOrOffset)));
    }
    if (value instanceof ArrayBuffer) {
      const at = encodingOrOffset === undefined ? 0 : encodingOrOffset >>> 0;
      return new Buffer(
        length === undefined ? new Uint8Array(value, at) : new Uint8Array(value, at, length >>> 0),
      );
    }
    // A `Uint8Array` — and therefore a `Buffer` — is copied as bytes. Any
    // *other* typed array is not: Node reads it as an array-like and takes
    // one byte per element, so `Buffer.from(new Float64Array([1.5]))` is
    // one byte, `01`, not the eight bytes of the double. A `DataView` has
    // no `length` at all and answers empty.
    if (value instanceof Uint8Array) return new Buffer(value);
    if (ArrayBuffer.isView(value)) return new Buffer(arrayLikeBytes(value));
    if (Array.isArray(value) || (value !== null && typeof value === "object" && typeof value.length === "number")) {
      return new Buffer(arrayLikeBytes(value));
    }
    invalidArgType(
      "The first argument must be of type string or an instance of Buffer, ArrayBuffer, or Array " +
        "or an Array-like Object. Received " + describe(value),
    );
  }

  // One byte per element, by `& 0xff`. A BigInt element is where Node's
  // "Cannot mix BigInt and other types" comes from, and it is left to
  // happen rather than caught.
  function arrayLikeBytes(value) {
    const out = new Uint8Array(value.length);
    for (let at = 0; at < value.length; at++) out[at] = value[at] & 0xff;
    return out;
  }

  function alloc(size, fill, encoding) {
    const length = checkedSize(size, "size", P.maxLength);
    const buffer = new Buffer(new Uint8Array(length));
    if (fill !== undefined) applyFill(buffer, fill, 0, length, encoding);
    return buffer;
  }

  function allocUnsafe(size) {
    return new Buffer(new Uint8Array(checkedSize(size, "size", P.maxLength)));
  }

  // Node's `byteLength` is the one gate in the module that *shrugs*: an
  // encoding it does not know is measured as utf8 rather than refused, and
  // the empty string is answered before the encoding is looked at at all.
  // Two measured lines, because a caller that switches on a throw here
  // would take a different path than on Node: `byteLength("abc", "nope")`
  // is `3` and `byteLength("", "nope")` is `0`.
  function byteLength(value, encoding) {
    if (typeof value === "string") {
      if (value.length === 0) return 0;
      const known =
        typeof encoding === "string" && isEncoding(encoding) ? lookupEncoding(encoding) : "utf8";
      return byteLengthOf(value, known);
    }
    return viewBytes(value, "string").byteLength;
  }

  function concat(list, totalLength) {
    if (!Array.isArray(list)) {
      invalidArgType('The "list" argument must be an instance of Array. Received ' + describe(list));
    }
    // An empty list is a zero-length buffer whatever `totalLength` says.
    // Measured: `Buffer.concat([], 5).length` is `0`, while
    // `Buffer.concat([Buffer.from("a")], 3)` is three bytes.
    if (list.length === 0) return new Buffer(0);
    let length = 0;
    for (let index = 0; index < list.length; index++) {
      length += sizedBuffer(list[index], "list[" + index + "]").length;
    }
    if (totalLength !== undefined) {
      if (typeof totalLength !== "number") {
        invalidArgType('The "length" argument must be of type number. Received ' + describe(totalLength));
      }
      if (!Number.isInteger(totalLength)) {
        outOfRange('The value of "length" is out of range. It must be an integer. Received ' + numberText(totalLength));
      }
      if (totalLength < 0 || totalLength > P.maxLength) {
        outOfRange(
          'The value of "length" is out of range. It must be >= 0 && <= ' + P.maxLength +
            ". Received " + numberText(totalLength),
        );
      }
      length = totalLength;
    }
    const buffer = new Buffer(new Uint8Array(length));
    let at = 0;
    for (let index = 0; index < list.length && at < length; index++) {
      const part = list[index];
      const take = Math.min(part.length, length - at);
      buffer.set(part.subarray(0, take), at);
      at += take;
    }
    return buffer;
  }

  function compare(one, other) {
    const left = sizedBuffer(one, "buf1");
    const right = sizedBuffer(other, "buf2");
    if (left.length === 0 && right.length === 0) return 0;
    // Two buffers cannot both be a borrowed view, so they travel as one
    // payload with the seam spelled out. `set` is a native memcpy, which
    // is why this does not need a base64 round-trip through the envelope.
    const both = new Uint8Array(left.length + right.length);
    both.set(left, 0);
    both.set(right, left.length);
    return call("buffer.compare", { spans: [left.length, right.length] }, both).result;
  }

  function isBuffer(value) {
    // Not `instanceof`: `Buffer.isBuffer(new Uint8Array(1))` is `false` in
    // Node, and an extension that branches on it would take the wrong path.
    return value instanceof Buffer;
  }

  function isEncoding(value) {
    if (typeof value !== "string") return false;
    return ENCODINGS.has(value.toLowerCase());
  }

  function of() {
    const out = new Uint8Array(arguments.length);
    for (let at = 0; at < arguments.length; at++) out[at] = Number(arguments[at]) & 0xff;
    return new Buffer(out);
  }

  /** Node's internal copy helper, kept because `Buffer` publishes it. */
  function copyBytesFrom(target, targetStart, source, sourceStart, length) {
    if (typeof length !== "number") {
      invalidArgType('The "length" argument must be of type number. Received ' + describe(length));
    }
    const bytes = source instanceof Uint8Array ? source : viewBytes(source, "source");
    target.set(bytes.subarray(sourceStart >>> 0, (sourceStart >>> 0) + length), targetStart >>> 0);
  }

  // Assigned rather than declared `static`, because a class's own methods
  // are non-enumerable and Node's twelve statics are not: `Object.keys
  // (Buffer)` lists all twelve there, and an extension that enumerates them
  // sees the difference here otherwise.
  Buffer.alloc = alloc;
  Buffer.allocUnsafe = allocUnsafe;
  Buffer.allocUnsafeSlow = allocUnsafe;
  Buffer.byteLength = byteLength;
  Buffer.compare = compare;
  Buffer.concat = concat;
  Buffer.copyBytesFrom = copyBytesFrom;
  Buffer.from = from;
  Buffer.isBuffer = isBuffer;
  Buffer.isEncoding = isEncoding;
  Buffer.of = of;
  Buffer.poolSize = P.poolSize;
  // Node publishes no `Buffer.constants`; `constants` is on the module.
  // Assigning `undefined` would add a name to `Object.getOwnPropertyNames
  // (Buffer)` that Node does not have, so it is left off.

  // -- the prototype --------------------------------------------------------
  function toString(encoding, start, end) {
    const [from, to] = textWindow(this.length, start, end);
    return bytesToText(this.subarray(from, to), strictEncoding(encoding));
  }

  function equals(other) {
    // Node names this argument `otherBuffer` where the shared compare
    // helper names its second one `buf2`. Both strings are contract, so
    // the gate is repeated here rather than inherited.
    if (!(other instanceof Uint8Array)) {
      invalidArgType(
        'The "otherBuffer" argument must be an instance of Buffer or Uint8Array. Received ' +
          describe(other),
      );
    }
    return compare(this, other) === 0;
  }

  // Node's `slice` *is* `subarray` — a view, not a copy, and it has been
  // since the two were unified. Copying here hands a caller a stale
  // buffer the first time it writes through either name.
  function slice(start, end) {
    return subarray.call(this, start, end);
  }

  function subarray(start, end) {
    const [from, to] = sliceWindow(this.length, start, end);
    // A view, not a copy: `subarray(0, 1)[0] = 9` is visible in the
    // parent, and a caller that copies where Node aliases gets a stale
    // buffer instead of the edit it made.
    //
    // Built by hand rather than through the engine's `subarray`, which
    // reaches the species constructor: `BufferBase`'s constructor is
    // `(value, encodingOrOffset, length)`, so the engine asks for
    // `new BufferBase(sharedArrayBuffer, 0, 1)`, `sourceOf` answers a
    // one-byte `Uint8Array` *view* onto the shared buffer, and
    // `super(view)` then **copies** it. The copy looks right — the same
    // prototype, a plausible offset — and is silently detached, which is
    // exactly the bug the differential probe recorded.
    //
    // `BufferBase`, not `Buffer`: the proxy has no `setPrototypeOf` trap,
    // so `Object.setPrototypeOf(view, Buffer)` would set the *class's*
    // prototype to the proxy and make every lookup on it recurse.
    const view = new Uint8Array(
      this.buffer,
      this.byteOffset + from,
      to > from ? to - from : 0,
    );
    Object.setPrototypeOf(view, BufferBase.prototype);
    return view;
  }

  function toJSON() {
    return { type: "Buffer", data: Array.prototype.slice.call(this) };
  }

  // Node's `_fill` shifts its own arguments when the value is a string and
  // only then: `fill("61", "hex")` is `fill(value, 0, length, "hex")` and
  // `fill("61", 1, "hex")` is `fill(value, 1, length, "hex")`, while
  // `fill(7, "utf8")` is an offset type error. The encoding gate runs
  // before either bound, which is why `fill("61", "0", "hex")` is
  // `ERR_UNKNOWN_ENCODING` and not an offset error.
  function fill(value, start, end, encoding) {
    let from = start;
    let to = end;
    let codec;
    if (typeof value === "string") {
      if (from === undefined || typeof from === "string") {
        codec = from;
        from = 0;
        to = this.length;
      } else if (typeof to === "string") {
        codec = to;
        to = this.length;
      }
      codec = codec === undefined || codec === null ? "utf8" : lookupEncoding(codec);
    }
    const offset = from === undefined ? 0 : checkedSize(from, "offset", P.maxLength);
    const finish = to === undefined ? this.length : checkedSize(to, "end", this.length);
    return applyFill(this, value, offset, finish < offset ? offset : finish, codec);
  }

  function copy(target, targetStart, sourceStart, sourceEnd) {
    if (!(target instanceof Uint8Array)) {
      invalidArgType(
        'The "target" argument must be an instance of Buffer or Uint8Array. Received ' + describe(target),
      );
    }
    // `targetStart` is bounded below and by nothing else, which is why its
    // message has no upper bound where `write`'s does.
    const at = targetStart === undefined ? 0 : Number(targetStart);
    if (!(at >= 0)) {
      outOfRange('The value of "targetStart" is out of range. It must be >= 0. Received ' + numberText(targetStart));
    }
    const from = sourceStart === undefined ? 0 : Math.trunc(Number(sourceStart));
    const until = sourceEnd === undefined ? this.length : Math.trunc(Number(sourceEnd));
    const first = Math.max(from, 0);
    const take = Math.min(Math.max(until - from, 0), this.length - first, target.length - at);
    if (take <= 0) return 0;
    target.set(this.subarray(first, first + take), at);
    return take;
  }

  /** Writes `string` and returns how many bytes fit: a byte budget, not a
   * character count, and Node's four-argument shift is the whole body. */
  function write(string, offset, length, encoding) {
    let at = offset;
    let budget = length;
    let codec = encoding;
    if (at === undefined) {
      // `write(string)` is exactly `utf8Write(string, 0, this.length)` in
      // Node, so the other three arguments are not read at all and a bad
      // encoding here cannot throw.
      at = 0;
      budget = this.length;
      codec = "utf8";
    } else if (budget === undefined && typeof at === "string") {
      codec = at;
      at = 0;
      budget = this.length;
    } else {
      at = checkedOffset(at, this.length);
      const remaining = this.length - at;
      if (budget === undefined) {
        budget = remaining;
      } else if (typeof budget === "string") {
        codec = budget;
        budget = remaining;
      } else {
        budget = checkedOffset(budget, this.length, "length");
        if (budget > remaining) budget = remaining;
      }
    }
    // `!encoding` is utf8, and an encoding that names no codec is checked
    // last — after both bounds — which is the order Node's own `write`
    // has and the reason `write("hi", 0, "utf8", "nope")` returns 2.
    if (!codec || codec === "utf8") codec = "utf8";
    else codec = lookupEncoding(codec);
    const bytes = textToBytes(String(string), codec, budget);
    this.set(bytes, at);
    return bytes.length;
  }

  /**
   * The deprecated `*Write` pair, which is the encoding op itself rather
   * than `write`: `latin1Write(string)` writes the whole string as latin1
   * where `write(string, 0, "latin1")` would too, but `hexWrite("6869")`
   * counts *bytes* and the offset is not shifted from a string.
   */
  function encodingWrite(buffer, string, offset, length, encoding) {
    const at = offset === undefined ? 0 : checkedOffset(offset, buffer.length);
    const room = buffer.length - at;
    const budget =
      length === undefined ? room : Math.max(0, Math.min(Math.trunc(Number(length)), room));
    const bytes = textToBytes(String(string), encoding, budget);
    buffer.set(bytes, at);
    return bytes.length;
  }

  // Node's `bidirectionalIndexOf` is one function behind `indexOf`,
  // `lastIndexOf` and `includes`, and its argument order is worth
  // keeping: a *string* `byteOffset` is the encoding, an encoding is
  // consulted only when the needle is a string, and a needle that is
  // neither a number, a string nor a view has its own message.
  function bidirectionalIndexOf(haystack, value, byteOffset, encoding, last) {
    let from = byteOffset;
    let codec = encoding;
    if (typeof from === "string") {
      codec = from;
      from = undefined;
    }
    const at = searchOffset(from, haystack.length, last);
    if (typeof value === "number") {
      // A number is a byte, and `Uint8Array`'s own search already refuses
      // the ones that cannot be one: `indexOf(300)` and `indexOf(-1)` are
      // both `-1`.
      return last
        ? Uint8Array.prototype.lastIndexOf.call(haystack, value, at)
        : Uint8Array.prototype.indexOf.call(haystack, value, at);
    }
    if (typeof value === "string") {
      const needle = textToBytes(value, codec === undefined ? "utf8" : lookupEncoding(codec));
      return search(haystack, needle, at, last);
    }
    if (value instanceof Uint8Array) return search(haystack, value, at, last);
    invalidArgType(
      'The "value" argument must be one of type number or string or an instance of Buffer ' +
        "or Uint8Array. Received " + describe(value),
    );
  }

  function indexOf(value, byteOffset, encoding) {
    return bidirectionalIndexOf(this, value, byteOffset, encoding, false);
  }

  function lastIndexOf(value, byteOffset, encoding) {
    return bidirectionalIndexOf(this, value, byteOffset, encoding, true);
  }

  function includes(value, byteOffset, encoding) {
    return bidirectionalIndexOf(this, value, byteOffset, encoding, true) !== -1;
  }

  // The haystack is a parameter rather than `this`, because this is
  // reached as a plain call from `indexOf` / `lastIndexOf` and a module's
  // top level is strict: `this` would be `undefined` there, and
  // `this.length` would be the first thing to fail.
  function search(haystack, needle, from, last) {
    // One payload, because the op reads a borrowed `&[u8]` and two
    // buffers cannot both be one. `spans` says where the seam is.
    const both = new Uint8Array(haystack.length + needle.length);
    both.set(haystack, 0);
    both.set(needle, haystack.length);
    const found = call(
      "buffer.indexOf",
      { spans: [haystack.length, needle.length], from: from, last: last },
      both,
    ).index;
    return found < 0 ? -1 : found;
  }

  function swap(width) {
    if (this.length % width !== 0) {
      invalidBufferSize("Buffer size must be a multiple of " + width * 8 + "-bits");
    }
    for (let at = 0; at < this.length; at += width) {
      for (let left = 0, right = width - 1; left < right; left++, right--) {
        const held = this[at + left];
        this[at + left] = this[at + right];
        this[at + right] = held;
      }
    }
    return this;
  }

  /** `<Buffer 61 62>`, eliding after `INSPECT_MAX_BYTES` bytes. */
  function inspect() {
    const shown = Math.min(this.length, P.inspectMaxBytes);
    const parts = [];
    for (let at = 0; at < shown; at++) {
      parts.push(this[at].toString(16).padStart(2, "0"));
    }
    if (shown < this.length) parts.push("...");
    return "<Buffer " + (parts.length ? parts.join(" ") : "") + ">";
  }

  const proto = BufferBase.prototype;
  proto.toString = toString;
  proto.equals = equals;
  proto.compare = function (other) {
    return compare(this, other);
  };
  proto.slice = slice;
  proto.subarray = subarray;
  proto.toJSON = toJSON;
  proto.toLocaleString = function () {
    return Uint8Array.prototype.toLocaleString.apply(this, arguments);
  };
  proto.fill = fill;
  proto.copy = copy;
  proto.write = write;
  proto.indexOf = indexOf;
  proto.lastIndexOf = lastIndexOf;
  proto.includes = includes;
  proto.swap16 = function () {
    return swap.call(this, 2);
  };
  proto.swap32 = function () {
    return swap.call(this, 4);
  };
  proto.swap64 = function () {
    return swap.call(this, 8);
  };
  proto.inspect = inspect;
  // Two own properties Node keeps and this host cannot mean anything by.
  // They are declared so that `Object.getOwnPropertyNames(Buffer
  // .prototype)` has the same ninety-five names, and both are `undefined`
  // there too.
  proto.offset = undefined;
  proto.parent = undefined;

  for (const name of Object.keys(NUMERIC)) {
    const spec = NUMERIC[name];
    proto["read" + name] = function (offset) {
      return readNumber(spec, this, offset);
    };
    proto["write" + name] = function (value, offset) {
      return writeNumber(spec, this, value, offset);
    };
  }
  for (const legacy of Object.keys(NUMERIC_ALIASES)) {
    proto[legacy] = proto[NUMERIC_ALIASES[legacy]];
  }
  proto.readUIntLE = READ_UINT_LE;
  proto.readUIntBE = READ_UINT_BE;
  proto.readUintLE = READ_UINT_LE;
  proto.readUintBE = READ_UINT_BE;
  proto.readIntLE = READ_INT_LE;
  proto.readIntBE = READ_INT_BE;
  proto.writeUIntLE = WRITE_UINT_LE;
  proto.writeUIntBE = WRITE_UINT_BE;
  proto.writeUintLE = WRITE_UINT_LE;
  proto.writeUintBE = WRITE_UINT_BE;
  proto.writeIntLE = WRITE_INT_LE;
  proto.writeIntBE = WRITE_INT_BE;

  // The deprecated `*Slice` / `*Write` pairs, which are `toString` and
  // `write` under their encoding's other spelling. `hexSlice` renders and
  // `hexWrite` reads, and that asymmetry is Node's, not a simplification.
  const SLICE = {
    ascii: "ascii",
    base64: "base64",
    base64url: "base64url",
    hex: "hex",
    latin1: "latin1",
    ucs2: "utf16le",
    utf8: "utf8",
  };
  for (const name of Object.keys(SLICE)) {
    const encoding = SLICE[name];
    proto[name + "Slice"] = function (start, end) {
      return toString.call(this, encoding, start, end);
    };
    proto[name + "Write"] = function (string, offset, length) {
      return encodingWrite(this, string, offset, length, encoding);
    };
  }

  // Node's `SlowBuffer` is a plain function rather than a class, and its
  // prototype chain is rewired to `Uint8Array` — so `SlowBuffer.from` is
  // `Uint8Array.from` and `SlowBuffer.from("ab")` is `0000`, two `NaN`
  // elements, where inheriting `Buffer.from` would copy the string.
  // `Object.getOwnPropertyNames(SlowBuffer.prototype)` stays exactly
  // `["constructor"]` because nothing is ever added to it.
  function SlowBuffer(size) {
    return new Buffer(new Uint8Array(checkedSize(size, "size", P.maxLength)));
  }
  Object.setPrototypeOf(SlowBuffer.prototype, Uint8Array.prototype);
  Object.setPrototypeOf(SlowBuffer, Uint8Array);

  // -- the module -----------------------------------------------------------
  function isAscii(value) {
    return call("buffer.isAscii", {}, viewBytes(value, "buffer")).result;
  }
  function isUtf8(value) {
    return call("buffer.isUtf8", {}, viewBytes(value, "buffer")).result;
  }

  /**
   * Node's low-level transcoder.
   *
   * The recorded Node is a small-icu build whose converter cannot transcode
   * at all — it answers `U_ILLEGAL_ARGUMENT_ERROR` for every pair of
   * distinct encodings — so the only comparable case is the equal-encoding
   * one, which is a copy. This host does the real thing.
   */
  function transcode(source, fromEncoding, toEncoding) {
    const bytes = sizedBuffer(source, "source");
    const from = lookupEncoding(String(fromEncoding));
    const to = lookupEncoding(String(toEncoding));
    if (from === to) return new Buffer(bytes);
    return new Buffer(textToBytes(bytesToText(bytes, from), to));
  }

  // Node registers no `buffer:` URL here, so this answers the same thing
  // Node's does for an unknown id: a promise for `undefined`.
  function resolveObjectURL() {
    return Promise.resolve(undefined);
  }

  const mod = {
    // The web classes are re-exported so a `buffer:` URL can be resolved,
    // and this host has neither. Publishing a stub would make an
    // extension's `typeof Blob === "function"` take a path that cannot
    // work, so the name is present and the value is absent.
    Blob: typeof globalThis.Blob === "undefined" ? undefined : globalThis.Blob,
    Buffer: Buffer,
    File: typeof globalThis.File === "undefined" ? undefined : globalThis.File,
    INSPECT_MAX_BYTES: P.inspectMaxBytes,
    SlowBuffer: SlowBuffer,
    atob: globalThis.atob,
    btoa: globalThis.btoa,
    constants: Object.freeze({ MAX_LENGTH: P.maxLength, MAX_STRING_LENGTH: P.maxStringLength }),
    isAscii: isAscii,
    isUtf8: isUtf8,
    kMaxLength: P.maxLength,
    kStringMaxLength: P.maxStringLength,
    resolveObjectURL: resolveObjectURL,
    transcode: transcode,
  };
  mod.default = mod;
  // Deliberately not frozen — see the note above `globalThis.__pi_virtual_modules`.
  globalThis.__pi_virtual_modules["node:buffer"] = mod;
  globalThis.__pi_virtual_modules["buffer"] = mod;
  // `Buffer` is a Node global as well as an export: `subagent/index.ts` in
  // the example corpus reads `Buffer.byteLength` without importing it, and
  // the prelude cannot install it any more now that this script owns the
  // class. Only when nothing else claimed the name.
  if (typeof globalThis.Buffer === "undefined") {
    globalThis.Buffer = Buffer;
  }
})();
"#;

#[cfg(test)]
mod tests {
    use super::*;

    /// The backwards range is the one that was wrong. Node's
    /// `lastIndexOf("l", 4)` on `hello` is `3`, and a search that starts at
    /// `from` and looks *up* can only ever answer `-1` there.
    #[test]
    fn a_backwards_search_walks_down_from_the_offset() {
        let hello = b"hello";
        assert_eq!(index_of(hello, b"l", 4, true), Some(3));
        assert_eq!(index_of(hello, b"l", 3, true), Some(3));
        assert_eq!(index_of(hello, b"l", 2, true), Some(2));
        assert_eq!(index_of(hello, b"l", 0, true), None);
        assert_eq!(index_of(hello, b"l", 1, true), None);
        // A needle that runs past the end cannot start later than
        // `len - needle.len()`, so the backward walk begins there rather
        // than at the offset.
        assert_eq!(index_of(hello, b"ll", 4, true), Some(2));
        assert_eq!(index_of(hello, b"hello", 4, true), Some(0));
        assert_eq!(index_of(hello, b"ello", 1, true), Some(1));
        assert_eq!(index_of(hello, b"ello", 0, true), None);
    }

    #[test]
    fn a_forward_search_starts_at_the_offset_and_stops_where_a_needle_fits() {
        let hello = b"hello";
        assert_eq!(index_of(hello, b"l", 0, false), Some(2));
        assert_eq!(index_of(hello, b"l", 3, false), Some(3));
        assert_eq!(index_of(hello, b"l", 4, false), None);
        assert_eq!(index_of(hello, b"o", 99, false), None);
        assert_eq!(index_of(hello, b"ll", 0, false), Some(2));
        assert_eq!(index_of(hello, b"olleh", 0, false), None);
    }

    /// An empty needle is found wherever the caller asked, clamped to the
    /// haystack — which is why `indexOf("")` is `0` and `lastIndexOf("")`
    /// on a five-byte buffer is `5`.
    #[test]
    fn an_empty_needle_is_found_at_the_clamped_offset() {
        let hello = b"hello";
        assert_eq!(index_of(hello, b"", 0, false), Some(0));
        assert_eq!(index_of(hello, b"", 99, false), Some(5));
        assert_eq!(index_of(hello, b"", 4, true), Some(4));
        assert_eq!(index_of(hello, b"", 99, true), Some(5));
    }

    #[test]
    fn compare_is_lexicographic_with_the_shorter_prefix_first() {
        assert_eq!(compare(b"a", b"a"), 0);
        assert_eq!(compare(b"a", b"b"), -1);
        assert_eq!(compare(b"b", b"a"), 1);
        assert_eq!(compare(b"ab", b"abc"), -1);
        assert_eq!(compare(b"", b""), 0);
    }

    #[test]
    fn is_ascii_and_is_utf8_are_the_librarys_answer() {
        assert!(is_ascii(b"hi"));
        assert!(!is_ascii(&[0x80]));
        assert!(is_utf8("日本語".as_bytes()));
        assert!(!is_utf8(&[0xff]));
        // Overlong and surrogate encodings are not UTF-8 and `std` says so,
        // where a hand-written decoder often accepts them.
        assert!(!is_utf8(&[0xc0, 0x80]));
        assert!(!is_utf8(&[0xed, 0xa0, 0x80]));
    }

    #[test]
    fn spans_reads_the_seam_or_names_what_is_wrong() {
        let args = json!({ "spans": [2, 3] });
        assert_eq!(spans(&args, 2).expect("spans"), vec![2, 3]);
        assert!(spans(&args, 1).is_err());
        assert!(spans(&json!({}), 2).is_err());
        assert!(spans(&json!({ "spans": [1, -2] }), 2).is_err());
        assert!(spans(&json!({ "spans": [1, 1.5] }), 2).is_err());
    }
}
