//! Terminal column measurement — the crate's single width rule.
//!
//! Upstream measures every laid-out string with `visibleWidth`
//! (`packages/tui/src/utils.ts`): an East Asian Wide / Fullwidth code point or
//! an emoji occupies **two** terminal columns, a combining mark or a zero-width
//! joiner occupies **none**, a tab is normalised to three, and there is no
//! other exception. That rule is not cosmetic — it is what decides where a
//! paragraph wraps, how wide a select-list cell is, and how much padding a
//! composer row needs.
//!
//! Before this module the Rust port measured *characters*: every glyph was one
//! column (`message::display_width`, `markdown::styled_width`,
//! `visual_text::display_width`, `selector::display_width`, …). For ASCII that
//! is the same number, which is why the port looked correct in every test and
//! screenshot taken so far. For CJK — the very content a Chinese-language
//! session is made of — it is wrong by a factor of two: a wrapped row is then
//! twice as wide as the terminal, the terminal hard-wraps it *again*, and every
//! row below the wrap is drawn on the wrong line. This module is the one place
//! that rule lives now, so the transcript, the composer, the selectors and the
//! table layout cannot drift apart again.
//!
//! # Relationship to upstream's `visibleWidth`
//!
//! Implemented here:
//!
//! * `\t` → 3 columns (upstream normalises tabs before measuring).
//! * `\r` and every other control code → 0 columns.
//! * East Asian Wide / Fullwidth → 2 columns, East Asian Ambiguous → 1
//!   (the `unicode-width` default, matching upstream's `eastAsianWidth`
//!   default of 1 for Ambiguous).
//! * Emoji presentation → 2 columns (delegated to `unicode-width`, which
//!   implements UTS #51 presentation selection).
//! * Combining marks / zero-width joiners / variation selectors → 0 columns.
//!
//! * **Grapheme clustering.** Width is measured per extended grapheme cluster
//!   (UAX #29, `unicode-segmentation`), like upstream's `Intl.Segmenter` loop:
//!   a ZWJ emoji family, a flag, a keycap or `e` + U+0301 is **one** glyph and
//!   occupies the columns the terminal draws for it ([`grapheme_columns`]).
//!   The editor keeps its per-`char` cursor model through [`char_widths`],
//!   which attributes a cluster's width to its first `char` and `0` to the
//!   rest, so a per-`char` wrap loop sums to exactly [`columns`] and can never
//!   force-break inside a cluster (a zero-width step never overflows a row).
//!
//! Deliberately **not** implemented, and why:
//!
//! * **ANSI / OSC stripping.** Callers whose text may carry escape sequences
//!   (`hyperlink`, `image`) strip them first and then call this module, which
//!   is the same split upstream makes (`visibleWidth` strips, `graphemeWidth`
//!   does not).
//! * **A width cache.** Upstream memoises `visibleWidth` because it re-measures
//!   the whole frame every keystroke. Layout here already measures once per
//!   render into pre-wrapped `String`s, so a cache would be allocation without
//!   a measured win; the pure function stays trivially testable instead.

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// Columns one character occupies.
///
/// This is the primitive the wrap loops call per character while they
/// accumulate a row.
pub fn char_columns(ch: char) -> usize {
    match ch {
        // Upstream normalises tabs to three spaces before measuring, so a tab
        // is three columns everywhere downstream of that normalisation.
        '\t' => 3,
        // A CRLF paste keeps its `\r` in the buffer but must not consume a
        // column (it is invisible next to the `\n` that follows it).
        '\r' => 0,
        c if c.is_control() => 0,
        c => UnicodeWidthChar::width(c).unwrap_or(0),
    }
}

/// Upstream's `couldBeEmoji` pre-filter (`packages/tui/src/utils.ts`): the
/// cluster starts in an emoji/pictograph block, carries VS16, or is a
/// multi-code-point sequence (ZWJ, skin tone, keycap, flag).
fn could_be_emoji(cluster: &str) -> bool {
    let Some(first) = cluster.chars().next() else {
        return false;
    };
    let cp = first as u32;
    (0x1f000..=0x1fbff).contains(&cp)
        || (0x2300..=0x23ff).contains(&cp)
        || (0x2600..=0x27bf).contains(&cp)
        || (0x2b50..=0x2b55).contains(&cp)
        || cluster.contains('\u{fe0f}')
        || cluster.encode_utf16().count() > 2
}

/// Columns one extended grapheme cluster occupies.
///
/// The port of upstream's `graphemeWidth`:
///
/// * printable ASCII is one column, a tab three;
/// * a cluster made only of controls, marks and default-ignorables is zero;
/// * an emoji cluster (ZWJ family, modifier, keycap, VS16 presentation,
///   flag) is two — `unicode-width`'s string rules implement the RGI emoji
///   ligatures, and anything emoji-shaped wider than two is clamped to two,
///   because the terminal draws one glyph;
/// * a lone regional indicator is two (upstream keeps it conservative so a
///   half-streamed flag cannot drift the row);
/// * everything else is the `unicode-width` string width of the cluster with
///   control characters dropped (base glyph plus any spacing marks).
pub fn grapheme_columns(cluster: &str) -> usize {
    let mut chars = cluster.chars();
    let Some(first) = chars.next() else {
        return 0;
    };
    let regional_indicator = (0x1f1e6..=0x1f1ff).contains(&(first as u32));
    if chars.as_str().is_empty() {
        // Upstream keeps even a lone regional indicator at two columns.
        return if regional_indicator {
            2
        } else {
            char_columns(first)
        };
    }
    if cluster.chars().all(|c| char_columns(c) == 0) {
        return 0;
    }
    if regional_indicator {
        return 2;
    }
    let width = if cluster.chars().any(char::is_control) {
        cluster
            .chars()
            .filter(|c| !c.is_control())
            .collect::<String>()
            .width()
    } else {
        cluster.width()
    };
    if could_be_emoji(cluster) && width >= 2 {
        return 2;
    }
    width
}

/// Columns `text` occupies on screen, measured per grapheme cluster.
///
/// `columns("你好") == 4`, `columns("😀") == 2`, `columns("a\tb") == 5`,
/// `columns("👨\u{200d}👩\u{200d}👧") == 2`.
pub fn columns(text: &str) -> usize {
    if text.is_ascii() {
        return text.chars().map(char_columns).sum();
    }
    text.graphemes(true).map(grapheme_columns).sum()
}

/// Per-`char` column widths of `text` that agree with [`columns`].
///
/// A grapheme cluster's width is attributed to its **first** `char`; every
/// following `char` of the cluster gets `0`. Summing any prefix that ends on
/// a cluster boundary therefore gives the cluster-accurate width, and a
/// per-`char` wrap loop never overflows (so never force-breaks) on a
/// continuation `char`.
pub fn char_widths(text: &str) -> Vec<usize> {
    if text.is_ascii() {
        return text.chars().map(char_columns).collect();
    }
    let mut out = Vec::with_capacity(text.len());
    for cluster in text.graphemes(true) {
        let mut first = true;
        for _ in cluster.chars() {
            out.push(if first { grapheme_columns(cluster) } else { 0 });
            first = false;
        }
    }
    out
}

/// [`char_widths`] for a line already split into `char`s.
pub fn char_slice_widths(chars: &[char]) -> Vec<usize> {
    if chars.iter().all(char::is_ascii) {
        return chars.iter().copied().map(char_columns).collect();
    }
    char_widths(&chars.iter().collect::<String>())
}

/// Terminal column at which the character at `char_index` starts.
///
/// This is the cell-column half of the pointer mapping: a selection column
/// produced by the layout (a character offset) is turned into the cell range
/// it covers by [`columns_before`]`(text, from)..`[`columns_before`]`(text, to)`.
/// An index past the end of `text` measures the whole string, so a caller can
/// clamp first and convert afterwards without a second bounds check.
///
/// `columns_before("a你", 1) == 1`, `columns_before("a你", 2) == 3`.
pub fn columns_before(text: &str, char_index: usize) -> usize {
    char_widths(text).into_iter().take(char_index).sum()
}

/// Character index of the glyph occupying terminal column `column`.
///
/// The cell-column half of the pointer mapping — upstream's
/// `getGraphemeCellRange(line, column).start`
/// (`packages/tui/src/utils.ts:320`), which snaps a pointer cell to the
/// **whole** glyph drawn there rather than to a character offset that could
/// land in the middle of a wide glyph. A column in the second cell of a wide
/// glyph therefore resolves to that glyph's index, and a column past the end
/// of `text` resolves to its character count.
///
/// Zero-width characters (combining marks, joiners) own no cell, so a pointer
/// never resolves to them; they follow the glyph they attach to.
///
/// `char_index_at_column("a你", 1) == 1`, `char_index_at_column("a你", 2) == 1`,
/// `char_index_at_column("你", 1) == 0`, `char_index_at_column("你", 2) == 1`.
pub fn char_index_at_column(text: &str, column: usize) -> usize {
    let widths = char_widths(text);
    let mut used = 0usize;
    for (index, width) in widths.iter().copied().enumerate() {
        if width > 0 && column < used + width {
            return index;
        }
        used += width;
    }
    widths.len()
}

/// The longest prefix of `text` whose column width does not exceed `max`.
///
/// Cuts only on grapheme-cluster boundaries. Returns the prefix and the
/// columns it occupies, so a caller that also needs to pad the remainder does
/// not measure twice.
pub fn prefix_columns(text: &str, max: usize) -> (&str, usize) {
    let mut used = 0usize;
    for (offset, cluster) in text.grapheme_indices(true) {
        let next = used + grapheme_columns(cluster);
        if next > max {
            return (&text[..offset], used);
        }
        used = next;
    }
    (text, used)
}

/// `text` truncated to at most `max` columns, dropping the tail.
///
/// A wide glyph that would straddle `max` is dropped rather than half-drawn:
/// a terminal cannot render half a glyph, and keeping it would push the row
/// past its region.
pub fn truncate_columns(text: &str, max: usize) -> &str {
    prefix_columns(text, max).0
}

/// Whether `ch` allows a line break on either side of it, by the CJK rule.
///
/// Upstream's second wrap-opportunity rule
/// (`packages/tui/src/components/editor.ts:194-203`,
/// `cjkBreakRegex` in `packages/tui/src/utils.ts:54`) allows a break between
/// any two adjacent characters when **either** side is written in a script
/// that has no inter-word spaces:
///
/// ```text
/// /[\p{Script_Extensions=Han}\p{Script_Extensions=Hiragana}\p{Script_Extensions=Katakana}
///   \p{Script_Extensions=Hangul}\p{Script_Extensions=Bopomofo}]/u
/// ```
///
/// Rust has no `Script_Extensions` table in-tree, so this is the same rule
/// expressed over the script blocks those properties resolve to. It is an
/// over-approximation at the edges (a Han character that also has a Latin
/// `Script_Extensions` entry is still a break opportunity, which is what
/// upstream wants) and deliberately **wide**: the cost of allowing one break
/// too many is a shorter row, while the cost of missing one is a paragraph of
/// CJK that cannot wrap at all until the force-break fires.
pub fn is_cjk_break(ch: char) -> bool {
    matches!(ch as u32,
        // Han (CJK Unified Ideographs and the extension blocks terminals
        // actually render).
        0x2E80..=0x2EFF   // CJK Radicals Supplement
        | 0x2F00..=0x2FDF // Kangxi Radicals
        | 0x3005          // IDEOGRAPHIC ITERATION MARK
        | 0x3007          // IDEOGRAPHIC NUMBER ZERO
        | 0x3021..=0x3029 // Hangzhou numerals
        | 0x3038..=0x303B // Hangzhou numerals, continued
        | 0x3400..=0x4DBF // CJK Extension A
        | 0x4E00..=0x9FFF // CJK Unified Ideographs
        | 0xF900..=0xFAFF // CJK Compatibility Ideographs
        | 0x20000..=0x2FA1F // Extensions B..F and compatibility supplement
        // Hiragana / Katakana, including the Katakana Phonetic Extensions.
        | 0x3040..=0x309F
        | 0x30A0..=0x30FF
        | 0x31F0..=0x31FF
        // Hangul (Jamo, compatibility Jamo, syllables).
        | 0x1100..=0x11FF
        | 0x3130..=0x318F
        | 0xAC00..=0xD7AF
        // Bopomofo, including the extended block.
        | 0x3100..=0x312F
        | 0x31A0..=0x31BF
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ascii_is_one_column_per_character() {
        assert_eq!(columns("hello"), 5);
        assert_eq!(columns(""), 0);
    }

    #[test]
    fn cjk_is_two_columns_per_character() {
        assert_eq!(columns("你好"), 4);
        assert_eq!(columns("世界你好"), 8);
        assert_eq!(columns("a中b"), 4);
    }

    #[test]
    fn fullwidth_and_halfwidth_forms_measure_by_the_unicode_table() {
        // U+FF21 FULLWIDTH LATIN CAPITAL A is Wide; U+FF61 is Halfwidth.
        assert_eq!(columns("\u{ff21}"), 2);
        assert_eq!(columns("\u{ff61}"), 1);
    }

    #[test]
    fn east_asian_ambiguous_stays_narrow() {
        // Upstream's `eastAsianWidth` returns 1 for Ambiguous (it is not the
        // CJK variant), so `unicode-width`'s default `width()` — not
        // `width_cjk()` — is the matching call.
        assert_eq!(columns("±"), 1);
        assert_eq!(columns("→"), 1);
    }

    #[test]
    fn emoji_presentation_is_two_columns() {
        assert_eq!(columns("😀"), 2);
        assert_eq!(columns("🎉"), 2);
    }

    #[test]
    fn grapheme_clusters_measure_as_one_glyph() {
        // ZWJ family, skin-tone modifier, VS16 presentation, keycap, flag.
        assert_eq!(columns("\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}"), 2);
        assert_eq!(columns("\u{1f44d}\u{1f3fd}"), 2);
        assert_eq!(columns("\u{2764}\u{fe0f}"), 2);
        assert_eq!(columns("1\u{fe0f}\u{20e3}"), 2);
        assert_eq!(columns("\u{1f1e8}\u{1f1f3}"), 2);
        // A lone regional indicator stays conservative.
        assert_eq!(columns("\u{1f1e8}"), 2);
        // Per-char widths attribute the cluster to its first char.
        assert_eq!(char_widths("a\u{1f44d}\u{1f3fd}b"), vec![1, 2, 0, 1]);
        assert_eq!(char_widths("e\u{301}"), vec![1, 0]);
        assert_eq!(
            prefix_columns("\u{1f44d}\u{1f3fd}x", 2),
            ("\u{1f44d}\u{1f3fd}", 2)
        );
    }

    #[test]
    fn combining_marks_and_joiners_are_zero_columns() {
        // "e" + COMBINING ACUTE ACCENT.
        assert_eq!(columns("e\u{301}"), 1);
        // ZERO WIDTH JOINER, and a variation selector.
        assert_eq!(columns("\u{200d}"), 0);
        assert_eq!(columns("\u{fe0f}"), 0);
    }

    #[test]
    fn tabs_are_three_columns_and_cr_is_none() {
        assert_eq!(columns("a\tb"), 5);
        assert_eq!(columns("a\rb"), 2);
        assert_eq!(columns("a\nb"), 2, "the newline itself owns no column");
        assert_eq!(char_columns('\t'), 3);
        assert_eq!(char_columns('\r'), 0);
    }

    #[test]
    fn prefix_columns_never_straddles_a_wide_glyph() {
        assert_eq!(prefix_columns("你好", 3), ("你", 2));
        assert_eq!(prefix_columns("你好", 4), ("你好", 4));
        assert_eq!(prefix_columns("abc", 99), ("abc", 3));
        assert_eq!(prefix_columns("你好", 0), ("", 0));
        assert_eq!(prefix_columns("a中", 1), ("a", 1));
    }

    #[test]
    fn columns_before_counts_the_cells_a_prefix_covers() {
        assert_eq!(columns_before("a你b", 0), 0);
        assert_eq!(columns_before("a你b", 1), 1);
        assert_eq!(columns_before("a你b", 2), 3);
        assert_eq!(columns_before("a你b", 3), 4);
        // Past the end measures the whole string, so a caller can clamp in
        // character offsets and convert afterwards.
        assert_eq!(columns_before("a你b", 99), 4);
        assert_eq!(columns_before("", 0), 0);
    }

    #[test]
    fn char_index_at_column_snaps_into_the_glyph_under_the_cell() {
        // Both cells of a wide glyph resolve to the glyph itself, which is
        // what makes a click on the right half select the whole character.
        assert_eq!(char_index_at_column("你好", 0), 0);
        assert_eq!(char_index_at_column("你好", 1), 0);
        assert_eq!(char_index_at_column("你好", 2), 1);
        assert_eq!(char_index_at_column("你好", 3), 1);
        // Past the end is the character count.
        assert_eq!(char_index_at_column("你好", 4), 2);
        assert_eq!(char_index_at_column("你好", 99), 2);
        // ASCII is the identity mapping.
        assert_eq!(char_index_at_column("abc", 1), 1);
        // A zero-width mark owns no cell: `e` + U+0301 + `x` puts `x` at 1.
        assert_eq!(char_index_at_column("e\u{301}x", 0), 0);
        assert_eq!(char_index_at_column("e\u{301}x", 1), 2);
        // An orphan combining mark is skipped rather than matched.
        assert_eq!(char_index_at_column("\u{301}x", 0), 1);
        assert_eq!(char_index_at_column("", 0), 0);
    }

    #[test]
    fn the_pointer_mapping_round_trips_over_a_mixed_line() {
        let line = "a你b好c";
        for (index, ch) in line.chars().enumerate() {
            let at = columns_before(line, index);
            if char_columns(ch) > 0 {
                assert_eq!(char_index_at_column(line, at), index);
            }
            assert_eq!(columns_before(line, char_index_at_column(line, at)), at);
        }
    }

    #[test]
    fn truncate_columns_reports_the_prefix() {
        assert_eq!(truncate_columns("你好世界", 5), "你好");
        assert_eq!(truncate_columns("你好世界", 4), "你好");
        assert_eq!(truncate_columns("ascii", 3), "asc");
    }

    #[test]
    fn cjk_break_covers_the_scripts_upstream_names() {
        for ch in ['你', '好', 'あ', 'ア', '한', 'ㄅ', '々', 'あ'] {
            assert!(is_cjk_break(ch), "{ch:?} must allow a break");
        }
        // ASCII letters and punctuation keep upstream's first rule only.
        for ch in ['a', 'Z', '.', '-', ' ', 'é'] {
            assert!(!is_cjk_break(ch), "{ch:?} must not allow a CJK break");
        }
    }
}
