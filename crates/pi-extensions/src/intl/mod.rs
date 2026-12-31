//! ECMA-402 (`Intl`) for the extension host: segmentation, plural rules
//! and number formatting.
//!
//! # Why this lives in the host instead of the shim
//!
//! QuickJS has no `Intl` intrinsic. The `rquickjs-core` intrinsics list
//! (`context/builder.rs`) is `Date / Eval / RegExpCompiler / RegExp / Json /
//! Proxy / MapSet / TypedArrays / Promise / BigInt / WeakRef`, and
//! `rquickjs-sys` exposes no `CONFIG_INTL` build flag — upstream
//! QuickJS only compiles `Intl` with ICU. So `Intl` is a shim-level global
//! whose boundary computation has to come from somewhere, and this crate is
//! that somewhere: the checks live in Rust, the shim only transports.
//!
//! # What the corpus actually needs
//!
//! Measured across `/tmp/piagent-real/npm/node_modules` and the upstream
//! examples: `Intl.Segmenter` (grapheme + word), one `Intl.PluralRules("en-US")`
//! and one `Intl.NumberFormat()`. All three are in the host now; what stays
//! in the shim is the ECMA-402 *shape* — option validation order, the key set
//! and order of `resolvedOptions()`, the JavaScript object that wraps a
//! `SegmentsData` — because that shape is observable and is not something a
//! formatting crate produces.
//!
//! `isWordLike` is the one value here that is an approximation — see
//! [`segment`].
//!
//! # Why ICU4X, and not `unicode-segmentation`
//!
//! This file used to segment with `unicode-segmentation` and to document a
//! two-case divergence. That was a measured decision at the time and it is
//! now reversed, because the thing it declined — a heavyweight dependency
//! with its own data files — is the whole answer to the question this host
//! has to answer.
//!
//! UAX #29 defines **boundaries**; it does not segment CJK/Thai/Khmer/
//! Lao/Myanmar into *words*. `unicode-segmentation` implements the former,
//! so at `granularity: "word"` it emitted one segment per character where
//! Node (ICU) emits whole words:
//!
//! | input | Node | `unicode-segmentation` |
//! |---|---|---|
//! | `中文分词` | `中文` / `分词` | `中` `文` `分` `词` |
//! | `ภาษาไทย` | `ภาษา` / `ไทย` | one segment per character |
//!
//! `icu_segmenter` is the same Unicode data Node's ICU is built from, so
//! adopting it is not "a better library", it is *the* library. A
//! differential run of this file's own probe cases against Node v24.16.0
//! now gives **42/42 agree at both granularities** — the two rows above
//! included — where the previous implementation gave 40/42.
//!
//! Two properties of the crate make the swap cheap rather than a new
//! dependency problem:
//!
//! * `WordSegmenter::new_dictionary` is a word-list tailoring, so it is
//!   deterministic and needs no inference. The LSTM alternative
//!   (`new_auto`) is a different, slower engine; it is not enabled
//!   (`default-features = false`), which also keeps `core_maths` out of the
//!   graph.
//! * `compiled_data` bakes the tables in, so there is no runtime data
//!   directory to locate, no `DataProvider` plumbing, and no failure mode
//!   where segmentation silently degrades because a blob was missing.
//!
//! The third gain is `isWordLike`. It used to be approximated as "does this
//! segment contain an alphanumeric character", which is wrong for a script
//! whose letters are combining marks. `icu_segmenter` reports the real
//! `Word_Break`-derived tag, so the value is now measured rather than
//! inferred.
//!
//! # Why `index` is UTF-16, not bytes
//!
//! `SegmentsData` objects are consumed by slicing the *JavaScript* string:
//! `str.slice(s.index, s.index + s.segment.length)`, and by
//! `string.substring(0, s.index)` to walk up the input. A JS string is a
//! sequence of UTF-16 code units, so `index` has to count in code units —
//! returning a byte offset would make every non-ASCII input slice at the
//! wrong place, and the resulting text would be a silent corruption rather
//! than an error.
//!
//! Rust's `char` iterates `u32` scalars, which is a third unit. `len_utf16`
//! is the conversion, and it is exact: an astral character counts 2, a
//! combining mark counts 1, an unpaired surrogate cannot appear in a `str`
//! at all (Rust strings are well-formed by construction, which is stronger
//! than the JavaScript guarantee and therefore cannot disagree with it).

// ---------------------------------------------------------------------------
// Module layout
// ---------------------------------------------------------------------------
//
// Four ECMA-402 surfaces, one file each. They share the *reason* they exist —
// the JS engine has no `Intl`, so the host owns it — and nothing else: no
// shared context, no shared cache, no cross-module call. The shim reaches each
// one through its own host op (`intl.segment`, `intl.plural`, `intl.number`,
// `intl.locale`, `intl.list`), so a change to number formatting cannot reach
// segmentation.

mod list;
mod locale;
mod number;
mod plural;
mod segment;

pub use list::{
    format_list, list_format_parts, ListError, ListFormatOptions, ListLength, ListType,
};
pub use locale::{canonicalize, info, maximize, minimize, LocaleError};
pub use number::{
    currency_fraction_digits, locale_of, number_format, numbering_system, Notation,
    NumberFormatOptions, NumberStyle, RoundingMode, RoundingPriority, SignDisplay, UseGrouping,
    SANCTIONED_UNITS,
};
pub use plural::{plural_categories, plural_select, PluralKind};
pub use segment::{segment, Granularity};

/// UTF-16 code unit count of a `&str` prefix.
///
/// `text[..byte]` is a `char` boundary by construction here (the byte
/// offsets come from the segmenter, which only yields them between
/// characters), and `encode_utf16` is the exact conversion: an astral
/// character counts 2 and a combining mark counts 1, which is what a
/// JavaScript string does.
fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}
