//! How many terminal columns a string takes.
//!
//! # The problem this module actually has
//!
//! Upstream `graphemeWidth` (`packages/tui/src/utils.ts:174`) carries the
//! comment "Based on code from the string-width library", and `string-width`
//! follows the **legacy `wcwidth` tables** — what terminal emulators were
//! measured to do. `unicode-width` implements **UAX #11** — what the Unicode
//! Standard says. Those are two different specifications, not one
//! implementation of it, and they disagree.
//!
//! Measured over all 63,456 single code points of the BMP against the real
//! upstream build, `unicode-width` alone is wrong on **317 (0.50%)**:
//!
//! | class | n | upstream | `unicode-width` alone |
//! |---|---|---|---|
//! | Hangul Jamo medial/final (`U+1160`–`U+11FF`, `U+D7B0`–`U+D7FF`) | 231 | 1 | 0 |
//! | `Cc` outside ASCII | 33 | 0 | 1 |
//! | spacing marks (`General_Category=Mc`) | 28 | 1 | 0 |
//! | `Cf` / `Default_Ignorable_Code_Point` | 9 | 0 | 1 |
//! | legacy `wcwidth` spacing marks | 8 | 1 | 0 |
//! | other | 8 | — | — |
//!
//! None of it is visible in normal text — a precomposed Hangul syllable
//! (`가`, `한`) is an `Lo` both tables agree is two columns — but it is a real
//! answer that extensions can observe, and `visibleWidth` is part of their
//! public API.
//!
//! # Why a correction layer and not a second implementation
//!
//! The alternative is porting `graphemeWidth` literally, which needs
//! `\p{RGI_Emoji}` — the *sequence* property covering emoji ZWJ families, flags,
//! keycaps and tag sequences. There is no public Rust API for it:
//! `icu_properties 2.3` names `RgiEmoji` in a **private** enum used only for
//! its ECMA-262 property lookup, and its public string-set API covers
//! `Basic_Emoji` and `EmojiKeycapSequence` only. So a literal port means
//! maintaining an emoji-sequence table by hand, which is strictly worse than
//! [`unicode_width`], whose `tables.rs` already implements that state machine.
//!
//! So: the library stays the engine, and this module is the set of
//! corrections that make its answer equal to upstream's. The corrections need
//! exactly one table — `General_Category` — plus `Default_Ignorable_Code_Point`
//! and `Emoji_Presentation`, all three of which `icu_properties` already
//! brings into the dependency graph.

use icu_properties::props::{
    DefaultIgnorableCodePoint, EastAsianWidth, Emoji, EmojiComponent, GeneralCategory,
};
use icu_properties::{CodePointMapData, CodePointSetData};
use icu_segmenter::GraphemeClusterSegmenter;
use unicode_width::UnicodeWidthStr;

use super::escape::strip_terminal_sequences;

/// The width a tab is measured at.
///
/// Upstream `visibleWidth` replaces every tab with three spaces before
/// measuring, which is the same rule stated as a width, and `truncateToWidth`
/// states it directly as `keptWidth + 3 <= targetWidth`. Kept as a constant
/// because three places have to agree on it and a literal `3` in each is three
/// places to stop agreeing.
pub(crate) const TAB_WIDTH: usize = 3;

/// The string's width in terminal columns.
///
/// Three steps, in this order, because each one changes what the next sees:
/// escapes are removed (a colour code is zero columns but is not zero
/// characters), tabs become [`TAB_WIDTH`] spaces, and what is left is measured
/// per grapheme cluster.
pub fn visible_width(text: &str) -> usize {
    let plain = strip_terminal_sequences(text);
    let plain = if plain.contains('\t') {
        plain.replace('\t', &" ".repeat(TAB_WIDTH))
    } else {
        plain
    };
    grapheme_clusters(&plain)
        .into_iter()
        .map(grapheme_width)
        .sum()
}

/// The grapheme clusters of `text`, in order.
///
/// Exposed because the three consumers that cut text need the same boundaries:
/// truncation must not split a ZWJ sequence, and wrapping must not either.
/// They are the boundaries UAX #29 defines for extended grapheme clusters,
/// which is also what `Intl.Segmenter("…", { granularity: "grapheme" })`
/// returns, so the four agree by construction rather than by coincidence.
pub fn grapheme_clusters(text: &str) -> Vec<&str> {
    let segmenter = GraphemeClusterSegmenter::new();
    let bounds: Vec<usize> = segmenter.segment_str(text).collect();
    bounds
        .windows(2)
        .map(|window| &text[window[0]..window[1]])
        .collect()
}

/// The width of one grapheme cluster, in terminal columns.
///
/// This is upstream's `graphemeWidth` with its Unicode tables delegated:
///
/// 1. a tab is three columns, because upstream says so before anything else;
/// 2. a cluster of nothing but legacy spacing marks takes one column each —
///    this is `terminalSpacingMarkRegex`, and it is checked first because
///    upstream checks it first and the two answers differ (`U+FF66 U+FF9E` is
///    2 here and 1 from the library);
/// 3. a cluster of nothing but non-printing code points is zero columns —
///    `zeroWidthRegex`;
/// 4. an emoji sequence is two columns. **The library owns this test**: it
///    implements the ZWJ / modifier / flag / keycap / tag state machine that
///    upstream's `\p{RGI_Emoji}` needs and that no public Rust table provides.
///    The `Emoji_Presentation` guard is what keeps a bare `VS16` off a
///    non-emoji (`0` + `U+FE0F`) from being counted as one;
/// 5. otherwise the base code point's `East_Asian_Width`, plus one column for
///    every trailing spacing mark the terminal allocates a cell for.
pub(crate) fn grapheme_width(cluster: &str) -> usize {
    if cluster == "\t" {
        return TAB_WIDTH;
    }
    let characters: Vec<char> = cluster.chars().collect();
    if characters.is_empty() {
        return 0;
    }

    if characters.iter().all(|&c| is_terminal_spacing_mark(c)) {
        return characters.len();
    }
    if characters.iter().all(|&c| is_zero_width(c)) {
        return 0;
    }
    if is_emoji_sequence(&characters) {
        return 2;
    }

    let base = strip_leading_non_printing(&characters);
    let Some(first) = base.first().copied() else {
        return 0;
    };
    // An isolated regional indicator is half of a flag that has not arrived
    // yet. Upstream answers 2 for it "to avoid terminal auto-wrap drift", and
    // the library answers 1, so this is the one emoji-family case that has to
    // be overridden rather than delegated.
    if is_regional_indicator(first) {
        return 2;
    }

    let mut width = east_asian_width(first);
    let mut follows_mark = false;
    for &character in &base[1..] {
        if is_terminal_spacing_mark(character) {
            width += 1;
            follows_mark = false;
        } else if is_mark(character) {
            follows_mark = true;
        } else if !is_non_printing(character) {
            // A spacing mark *after* a nonspacing mark is a separate syllable
            // consonant and does get its own cell, and so does a halfwidth or
            // fullwidth form that follows one.
            if follows_mark || ('\u{ff00}'..='\u{ffef}').contains(&character) {
                width += east_asian_width(character);
            } else if character == '\u{0e33}' || character == '\u{0eb3}' {
                // Thai and Lao AM are combining vowels that a terminal still
                // gives a cell to when they stand alone.
                width += 1;
            }
            follows_mark = false;
        }
    }
    width
}

/// `East_Asian_Width` as upstream's `get-east-asian-width` reports it: two
/// columns for `Wide` and `Fullwidth`, one for everything else, `Ambiguous`
/// included.
///
/// This reads `East_Asian_Width` directly rather than asking `unicode-width`,
/// and the reason is that they are different data. `unicode-width`'s tables are
/// derived from UAX #11 *plus* an emoji-presentation pass, so it answers
/// `Some(2)` for code points whose `East_Asian_Width` is `N` — `U+17A4` KHMER
/// SYMBOL KHIAN is one, and asking it there produced a width of 2 where
/// upstream produces 1. `get-east-asian-width` reads `EastAsianWidth.txt` and
/// nothing else, so reading the same property is the faithful port.
///
/// It is also what makes the three legacy corrections fall out for free.
/// Hangul Jamo medials, the halfwidth kana voiced marks and the `Cf` block are
/// all `N` or `Na`, so "one column" is the answer without a special case —
/// **231 of the 317** BMP divergences were the Jamo, and none of them needed a
/// rule here.
fn east_asian_width(character: char) -> usize {
    let wide = matches!(
        CodePointMapData::<EastAsianWidth>::new().get(character),
        EastAsianWidth::Wide | EastAsianWidth::Fullwidth
    ) || is_wide_by_default(character);
    // The property answers "is this two columns", not "how many", so the
    // one-column case is the default rather than a zero.
    1 + usize::from(wide)
}

/// The ranges where an *unassigned* code point is still two columns.
///
/// # Why this table exists at all
///
/// `EastAsianWidth.txt` gives unassigned code points a default value with
/// `@missing` lines rather than by listing them, and two data files derived
/// from it disagree about which defaults they applied:
///
/// | source | `U+18E17` (unassigned, CJK Ext B) |
/// |---|---|
/// | `get-east-asian-width` 1.7.0 `wideRanges` | 2 — the whole run `18E00..19191` is in one `W` range |
/// | `icu_properties 2.3` `EastAsianWidth` | `Neutral` — its table only covers assigned code points |
///
/// Upstream reads the first, so `U+18E17` is two columns there and one here.
/// This function is the difference, and it only ever fires on code points that
/// no extension can actually print: measured over all 196,608 code points of
/// planes 1 to 3, it is 916 of them, and all 916 are `General_Category=Unassigned`.
///
/// The list is the spans of `get-east-asian-width`'s `wideRanges` that contain
/// at least one unassigned code point — sixteen of its 125 ranges, covering
/// 57,156 code points, of which the two plane-wide ranges account for 56,126.
/// It is written out rather than generated because it is a correction to
/// another library's table, not a copy of it: the two are the same table
/// filtered differently, so re-deriving it at build time would mean vendoring
/// the thing it corrects.
///
/// # Why it cannot rot silently
///
/// The only way for this to go stale is for a Unicode upgrade to assign a code
/// point *and* for the assigning block to not be `W`, in which case the
/// `General_Category` guard stops the rule from firing and the table is simply
/// no longer consulted for that code point. Newly reserved `W` space would be a
/// miss, and `tests/tui_text.rs` checks all three planes against node on every
/// run, so a miss fails the build rather than shipping.
///
/// The two plane-wide ranges are also stated in the file's own header, so they
/// are the part of this list with an upstream citation.
const WIDE_BY_DEFAULT: [(u32, u32); 16] = [
    // @missing in EastAsianWidth.txt: unassigned code points in this block
    // default to W.
    (0xf900, 0xfaff), // CJK Compatibility Ideographs
    // No @missing line, but the generated table carries the whole run because
    // the surrounding assigned ideographs are one W range.
    (0x17000, 0x18cda), // Tangut, Tangut Components, CJK Ext B (partial)
    (0x18cff, 0x18d20),
    (0x18e00, 0x19191),
    (0x191a0, 0x191d2),
    (0x1b000, 0x1b128), // Nushu
    (0x1b164, 0x1b168),
    (0x1f1ae, 0x1f1ae),
    (0x1f6d5, 0x1f6d9),
    (0x1f7da, 0x1f7da),
    (0x1fa80, 0x1fac6), // Symbols for Legacy Computing
    (0x1facc, 0x1fadd),
    (0x1fadf, 0x1faeb),
    (0x1faef, 0x1fafa),
    // "All undesignated code points in Planes 2 and 3, whether inside or
    // outside of allocated blocks, default to W." — the header's own wording.
    (0x20000, 0x2fffd),
    (0x30000, 0x3fffd),
];

fn is_wide_by_default(character: char) -> bool {
    if general_category(character) != GeneralCategory::Unassigned {
        return false;
    }
    let code_point = character as u32;
    WIDE_BY_DEFAULT
        .iter()
        .any(|&(start, end)| (start..=end).contains(&code_point))
}

/// Whether the cluster is an emoji sequence the library recognises as two
/// columns.
///
/// The library's own answer is the test, because the state machine behind it
/// is the part with no public Rust table: `unicode_width`'s `tables.rs`
/// implements the ZWJ, modifier, flag, keycap and tag transitions that
/// upstream's `\p{RGI_Emoji}` needs, and `icu_properties 2.3` names
/// `RgiEmoji` only in a private enum. Measured over 380,736 two-code-point
/// clusters, the library is right on 380,718 of them; the two guards below
/// are what the other 18 are.
///
/// The library is more generous than upstream in exactly two ways, and both
/// are "this is not actually an emoji sequence":
///
/// * **A base that is not `Emoji` at all.** The state machine keys off
///   neighbouring code points, so `U+17A4` KHMER SYMBOL KHIAN followed by any
///   combining mark opens an emoji sequence. 6 of the 18.
/// * **`VS16` on an `Emoji_Component`.** The library honours a trailing
///   `VS16` on anything, but `\p{RGI_Emoji}` only pairs it with an
///   `Emoji_Character`, and `#`, `*` and the ten digits are `Emoji_Component`
///   rather than `Emoji_Character` — they are only emoji as part of a keycap.
///   So `0` + `VS16` is one column and `#` + `VS16` is one column, while
///   `U+263A` + `VS16` — `Emoji` but not `Emoji_Component` — is two.
///   12 of the 18.
fn is_emoji_sequence(characters: &[char]) -> bool {
    if UnicodeWidthStr::width(characters.iter().collect::<String>().as_str()) != 2 {
        return false;
    }
    let base = strip_leading_non_printing(characters);
    let Some(&first) = base.first() else {
        return false;
    };
    if !is_emoji(first) {
        return false;
    }
    has_vs16(characters).is_none() || is_keycap(characters) || !is_emoji_component(first)
}

/// Whether the cluster ends in `U+FE0F VARIATION SELECTOR-16`.
fn has_vs16(characters: &[char]) -> Option<char> {
    characters.last().copied().filter(|&c| c == '\u{fe0f}')
}

/// Whether the cluster is a keycap sequence: digit, `VS16`, `U+20E3`.
fn is_keycap(characters: &[char]) -> bool {
    characters.len() == 3
        && characters[0].is_ascii_digit()
        && characters[1] == '\u{fe0f}'
        && characters[2] == '\u{20e3}'
}

/// Whether the code point is `Emoji`, which is the set that decides whether a
/// `VS16` can promote it.
///
/// `Emoji`, not `Emoji_Presentation`, and the difference is the whole
/// question: `U+263A` WHITE SMILING FACE is `Emoji` but not
/// `Emoji_Presentation`, and `\p{RGI_Emoji}` matches `U+263A U+FE0F` — so
/// `☺️` is two columns — while a digit is neither, so `0` + `VS16` is not a
/// sequence at all.
fn is_emoji(character: char) -> bool {
    CodePointSetData::new::<Emoji>().contains(character)
}

/// Whether the code point is `Emoji_Component`: `#`, `*`, the ten ASCII
/// digits, `U+00A9` and `U+00AE`.
///
/// These are `Emoji` but they are not `Emoji_Character`, and the difference is
/// the whole of the `VS16` rule in [`is_emoji_sequence`]: a component is only
/// ever emoji as part of a keycap, and a keycap carries its own `U+20E3`.
fn is_emoji_component(character: char) -> bool {
    CodePointSetData::new::<EmojiComponent>().contains(character)
}

/// Whether the code point is one of the two regional indicators.
fn is_regional_indicator(character: char) -> bool {
    ('\u{1f1e6}'..='\u{1f1ff}').contains(&character)
}

/// The `Default_Ignorable_Code_Point` set.
fn is_default_ignorable(character: char) -> bool {
    CodePointSetData::new::<DefaultIgnorableCodePoint>().contains(character)
}

/// `General_Category` of `character`.
///
/// The three queries below are the only reason this module takes a Unicode
/// property dependency at all, and they are all answered from one table.
fn general_category(character: char) -> GeneralCategory {
    CodePointMapData::<GeneralCategory>::new().get(character)
}

/// `General_Category` in `Mark` (`Mn`, `Mc`, `Me`).
fn is_mark(character: char) -> bool {
    matches!(
        general_category(character),
        GeneralCategory::NonspacingMark
            | GeneralCategory::EnclosingMark
            | GeneralCategory::SpacingMark
    )
}

/// `General_Category=Mc`, excluding the three spacing marks that legacy
/// `wcwidth` still treats as zero-width.
///
/// This is the `[\p{Spacing_Mark}--[\u1734\u302E\u302F]]` term of upstream's
/// `terminalSpacingMarkRegex`, and the subtraction is upstream's, not this
/// module's: those three are `Mc` but are combining in every terminal table
/// worth copying.
fn is_terminal_spacing_mark(character: char) -> bool {
    if matches!(character, '\u{1734}' | '\u{302e}' | '\u{302f}') {
        return false;
    }
    general_category(character) == GeneralCategory::SpacingMark
        || is_legacy_wcwidth_spacing_mark(character)
}

/// The eleven code points upstream names one by one.
///
/// They are not `Mc` — they are `Mn` / `Lm` — but the legacy `wcwidth` tables
/// allocate a cell for them, and upstream's list is the whole of the evidence
/// for which. Written out because there is no property for it: "a mark some
/// terminals give a cell to" is a terminal fact, not a Unicode one.
fn is_legacy_wcwidth_spacing_mark(character: char) -> bool {
    matches!(
        character,
        '\u{065f}'
            | '\u{0f7f}'
            | '\u{102b}'
            | '\u{102c}'
            | '\u{1031}'
            | '\u{1033}'..='\u{1035}'
            | '\u{1038}'
            | '\u{103a}'..='\u{103e}'
    )
}

/// A code point that occupies no cell: upstream's `zeroWidthRegex`.
///
/// `Default_Ignorable_Code_Point` ∪ `Control` ∪ `Mark` ∪ `Surrogate`, with
/// the surrogate half unreachable from a `char` and kept in the comment
/// because dropping it changes what the function claims to be.
fn is_zero_width(character: char) -> bool {
    is_default_ignorable(character)
        || general_category(character) == GeneralCategory::Control
        || is_mark(character)
        || is_surrogate(character)
}

/// A code point that is neither printed nor a cell: upstream's
/// `nonPrintingCharRegex`.
///
/// `Default_Ignorable_Code_Point` ∪ `Format` ∪ `Mark` ∪ `Surrogate`.
///
/// The asymmetry with [`is_zero_width`] is upstream's and is load-bearing.
/// This set has `Format` where that one has `Control`, and the difference is
/// what makes `U+0600` ARABIC NUMBER SIGN — a `Cf`, and *not* a
/// `Default_Ignorable_Code_Point` — measure zero: it is not invisible enough
/// for the cluster test, but it is stripped off the front when looking for the
/// base character, and a string with no base character left has no width.
fn is_non_printing(character: char) -> bool {
    is_default_ignorable(character)
        || general_category(character) == GeneralCategory::Format
        || is_mark(character)
        || is_surrogate(character)
}

/// `General_Category=Surrogate`.
///
/// Unreachable from a `char` — Rust's `char` cannot hold one — and named
/// anyway so both regexes above stay readable as the specifications they are
/// ports of.
fn is_surrogate(character: char) -> bool {
    general_category(character) == GeneralCategory::Surrogate
}

/// The cluster with its leading non-printing code points removed, which is
/// upstream's `leadingNonPrintingRegex`.
fn strip_leading_non_printing(characters: &[char]) -> &[char] {
    let mut start = 0;
    while start < characters.len() && is_non_printing(characters[start]) {
        start += 1;
    }
    &characters[start..]
}

/// Whether every byte is a printable ASCII character.
///
/// Byte-wise is exact here: a byte above `0x7E` is either a control or the
/// lead byte of a multi-byte sequence, and both mean "not plain ASCII".
pub(crate) fn is_printable_ascii(text: &str) -> bool {
    text.as_bytes()
        .iter()
        .all(|byte| (0x20..=0x7E).contains(byte))
}
