//! Terminal text measurement for the `@earendil-works/pi-tui` surface.
//!
//! # What is here and why
//!
//! `visibleWidth` / `stripTerminalSequences` / `truncateToWidth` /
//! `wrapTextWithAnsi` are public exports of the `pi-tui` SDK module, so an
//! extension can call them directly. They were implemented in the prelude as a
//! ~30-range approximation of UAX #11 `East_Asian_Width` plus a per-code-point
//! loop, and [`docs/SDK_MODULES.md`] recorded the approximation as a known
//! divergence from upstream.
//!
//! They are here instead because they are pure text algorithms with no engine
//! state, no host state, and no `Date` / `Math.random` in the answer — the
//! same reasons `intl` is in the host. Nothing in this module imports
//! `rquickjs`, so every rule below is reachable from a plain `cargo test`.
//!
//! # Shape
//!
//! The four exports are ports of four functions in one upstream file
//! (`packages/tui/src/utils.ts`) that share three pieces of machinery. The
//! modules are split along those seams, so each one owns one question and the
//! dependency arrow only ever points down:
//!
//! ```text
//!   escape ──▶ width ──▶ truncate
//!      │           └──▶ wrap
//!      └──────────────────┘
//! ```
//!
//! | module | owns | borrowed from |
//! |---|---|---|
//! | [`escape`] | where a sequence starts and ends, and what an OSC 8 means | — |
//! | [`width`] | how many columns a grapheme cluster takes | `escape`, `icu_properties`, `unicode-width` |
//! | [`truncate`] | cutting to a budget, discarding state at the cut | `escape`, `width` |
//! | [`wrap`] | breaking a line, carrying state across the break | `escape`, `width` |
//!
//! The one asymmetry is deliberate: [`truncate`] depends on [`escape`] but not
//! on the tracker in [`wrap`], because truncation's whole point is throwing
//! the state away. Sharing the tracker there would have been tidier and
//! wrong.
//!
//! [`escape`] has exactly one grammar, on purpose: upstream's
//! `stripTerminalSequences` and `truncateToWidth` both reach for the same
//! narrow `extractAnsiCode`, so a second, wider scanner here would make
//! `visibleWidth` disagree with the renderer that produced the string. See
//! that module for the three inputs where the narrowness is observable.
//!
//! # The one thing a range table cannot express
//!
//! Width is a property of a *grapheme cluster*, not of a code point.
//! `👨‍👩‍👧` is seven code points, one emoji and two columns; `e` + U+0301 is
//! two code points, one letter and one column. A per-code-point table has to
//! pick one of those wrong, which is why the prelude's version was a
//! divergence and this one is not. See [`width`] for what it took to get the
//! other 0.50% right as well.

pub mod escape;
pub mod truncate;
pub mod width;
pub mod wrap;

pub use escape::strip_terminal_sequences;
pub use truncate::truncate_to_width;
pub use width::{grapheme_clusters, visible_width};
pub use wrap::wrap_text;

#[cfg(test)]
mod tests {
    use super::*;

    /// Width is measured per cluster, and this is the whole reason the
    /// prelude's range table was a divergence: a code-point table cannot
    /// answer any of the first four.
    #[test]
    fn width_is_measured_in_columns_not_code_points() {
        assert_eq!(visible_width(""), 0);
        assert_eq!(visible_width("hello"), 5);
        // Two code points, one letter, one column.
        assert_eq!(visible_width("e\u{301}"), 1);
        // Seven code points, one glyph, two columns.
        assert_eq!(
            visible_width("\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}"),
            2
        );
        // U+1F680 sits between the two ranges the old table listed and
        // measured one column there.
        assert_eq!(visible_width("\u{1f680}"), 2);
        // Regional indicators render as one flag.
        assert_eq!(visible_width("\u{1f1e6}\u{1f1e7}"), 2);
        // Full-width forms, and the half-width block.
        assert_eq!(visible_width("中文"), 4);
        assert_eq!(visible_width("ｱｲｳ"), 3);
        // A tab is three columns because it is measured as three spaces.
        assert_eq!(visible_width("a\tb"), 5);
    }

    /// The five classes where `unicode-width` alone answers differently from
    /// upstream. Each one is a real answer an extension can observe, and each
    /// was measured against the upstream build rather than reasoned about.
    #[test]
    fn width_corrections_match_the_legacy_wcwidth_tables() {
        // Hangul Jamo medial and final: UAX #11 makes them zero-width because
        // they combine, terminals give them a cell. 231 code points.
        //
        // `U+1160` is *not* in this group even though it looks like it: it is
        // a `Default_Ignorable_Code_Point` and so is zero, which is why the
        // range starts one code point later.
        assert_eq!(visible_width("\u{1160}"), 0);
        assert_eq!(visible_width("\u{1161}"), 1);
        assert_eq!(visible_width("\u{11ff}"), 1);
        assert_eq!(visible_width("\u{d7b0}"), 1);
        assert_eq!(visible_width("\u{d7ff}"), 1);
        // C0/C1 controls outside ASCII occupy no cell. 33 code points.
        assert_eq!(visible_width("\u{85}"), 0);
        assert_eq!(visible_width("\u{9f}"), 0);
        // Spacing marks, `General_Category=Mc`. 28 code points.
        assert_eq!(visible_width("\u{09be}"), 1);
        assert_eq!(visible_width("\u{0d7e}"), 1);
        // Format characters and `Default_Ignorable_Code_Point`. 9 code points.
        assert_eq!(visible_width("\u{0600}"), 0);
        assert_eq!(visible_width("\u{200b}"), 0);
        // The eleven legacy spacing marks, which are not `Mc` at all.
        assert_eq!(visible_width("\u{065f}"), 1);
        assert_eq!(visible_width("\u{0f7f}"), 1);
        assert_eq!(visible_width("\u{1033}"), 1);
        assert_eq!(visible_width("\u{ff9e}"), 1);
        // A cluster of nothing but spacing marks takes one column each.
        assert_eq!(visible_width("\u{ff66}\u{ff9e}"), 2);
        // A lone regional indicator is half a flag that has not arrived yet,
        // and upstream answers 2 "to avoid terminal auto-wrap drift".
        assert_eq!(visible_width("\u{1f1e6}"), 2);
        // `VS16` on a character that is not already an emoji is not an emoji
        // presentation, so the width stays the character's own.
        assert_eq!(visible_width("0\u{fe0f}"), 1);
        // ...but on one that is, it is.
        assert_eq!(visible_width("\u{2764}\u{fe0f}"), 2);
        // A keycap's digit is not `Emoji_Presentation` either, and the whole
        // sequence is two columns because it is a sequence.
        assert_eq!(visible_width("1\u{fe0f}\u{20e3}"), 2);
    }

    #[test]
    fn escapes_are_zero_columns() {
        assert_eq!(visible_width("\u{1b}[31mred\u{1b}[0m"), 3);
        assert_eq!(
            visible_width("\u{1b}]8;;https://x\u{1b}\\link\u{1b}]8;;\u{1b}\\"),
            4
        );
        // The APC form `pi-tui` emits as its cursor marker.
        assert_eq!(visible_width("\u{1b}_pi:c\u{7}text"), 4);
        // A parameter with an intermediate byte still ends at its final byte.
        assert_eq!(visible_width("\u{1b}[38;2;1;2;3mX"), 1);
        // `J` is a final byte this grammar knows, so a screen clear is zero
        // columns wide.
        assert_eq!(visible_width("a\u{1b}[2Jclear"), 6);

        // What follows is the part that is *not* an escape, and it is here
        // because it is the surprising half. `extractAnsiCode` only knows the
        // final bytes `m G K H J`, and it is the one scanner
        // `stripTerminalSequences` uses, so:
        //
        // * `ESC [ b` has no known final byte, so it stays visible — the `b`
        //   and the introducer are measured, and only the introducer is free
        //   (`ESC` is a `Cc`).
        assert_eq!(visible_width("a\u{1b}[b"), 3);
        // * an unterminated `ESC [ 1;2` is not a sequence at all.
        assert_eq!(visible_width("a\u{1b}[1;2"), 5);
        // * the 8-bit spelling of a CSI is not a spelling upstream has, so
        //   `C1 9B` is measured as the `Cc` it is and the rest is text.
        assert_eq!(visible_width("\u{9b}1mbold\u{9b}0m"), 8);
    }

    #[test]
    fn stripping_keeps_ordinary_text_and_drops_the_escape() {
        assert_eq!(strip_terminal_sequences("plain"), "plain");
        assert_eq!(strip_terminal_sequences("\u{1b}[1mbold\u{1b}[0m"), "bold");
        assert_eq!(strip_terminal_sequences("a\u{1b}]0;t\u{7}b"), "ab");
        assert_eq!(strip_terminal_sequences("a\u{1b}]0;t\u{1b}\\b"), "ab");
        // A CSI ends only at `m`, `G`, `K`, `H` or `J`. `ESC [ b` has none of
        // them, so the whole thing survives and stays visible — upstream's
        // answer, and the reason `visible_width("a\x1b[b")` is 3 and not 1.
        assert_eq!(strip_terminal_sequences("a\u{1b}[b"), "a\u{1b}[b");
        // An *unterminated* one is not a sequence, so it survives whole.
        assert_eq!(strip_terminal_sequences("a\u{1b}[1;2"), "a\u{1b}[1;2");
        // `J` and `K` are known finals, so those two are dropped.
        assert_eq!(strip_terminal_sequences("a\u{1b}[2Jclear"), "aclear");
        assert_eq!(strip_terminal_sequences("a\u{1b}[0Kb"), "ab");
        // The 8-bit CSI is not in the grammar at all.
        assert_eq!(
            strip_terminal_sequences("\u{9b}1mbold\u{9b}0m"),
            "\u{9b}1mbold\u{9b}0m"
        );
        // A bare ESC is not an escape on its own.
        assert_eq!(strip_terminal_sequences("a\u{1b}"), "a\u{1b}");
        // Multi-byte text around an escape survives intact.
        assert_eq!(strip_terminal_sequences("中\u{1b}[0m文"), "中文");
    }

    #[test]
    fn truncation_measures_the_budget_in_columns() {
        // Text that fits is returned unchanged — no reset, because nothing
        // was cut and there is nothing to close.
        assert_eq!(truncate_to_width("hello", 10, "...", false), "hello");
        assert_eq!(truncate_to_width("hello", 5, "...", false), "hello");
        // A cut is closed with a reset on both sides of the ellipsis, so the
        // ellipsis cannot inherit the colour of the text it replaced.
        assert_eq!(
            truncate_to_width("hello world", 8, "...", false),
            "hello\u{1b}[0m...\u{1b}[0m"
        );
        // An ellipsis wider than the whole budget does not get to overflow
        // the line: it is clipped to the budget instead, and `...` at two
        // columns is `..`.
        assert_eq!(
            truncate_to_width("hello", 2, "...", false),
            "\u{1b}[0m..\u{1b}[0m"
        );
        // One column of budget is one column of ellipsis, not one of text.
        assert_eq!(
            truncate_to_width("hello", 1, "...", false),
            "\u{1b}[0m.\u{1b}[0m"
        );
        // Cells, not characters: two full-width glyphs are four columns.
        assert_eq!(
            truncate_to_width("中文", 3, "…", false),
            "中\u{1b}[0m…\u{1b}[0m"
        );
        // A cluster is never split, so the result can be narrower than the
        // budget rather than equal to it.
        assert_eq!(
            truncate_to_width("\u{1f680}\u{1f680}", 3, "…", false),
            "\u{1f680}\u{1b}[0m…\u{1b}[0m"
        );
        // `pad` left-aligns to exactly the budget.
        assert_eq!(truncate_to_width("ab", 5, "...", true), "ab   ");
        assert_eq!(
            truncate_to_width("hello world", 8, "...", true),
            "hello\u{1b}[0m...\u{1b}[0m"
        );
        // Zero is not a budget.
        assert_eq!(truncate_to_width("hello", 0, "...", false), "");
    }

    #[test]
    fn truncation_counts_escapes_as_nothing() {
        // The colour set before the cut is re-emitted; the reset that would
        // have closed it is held back and replaced by the truncating one.
        assert_eq!(
            truncate_to_width("\u{1b}[31mhello world\u{1b}[0m", 8, "...", false),
            "\u{1b}[31mhello\u{1b}[0m...\u{1b}[0m"
        );
        // A colour set *after* the cut is dropped, so the kept prefix does not
        // inherit it.
        assert_eq!(
            truncate_to_width("hello \u{1b}[31mworld", 8, "...", false),
            "hello\u{1b}[0m...\u{1b}[0m"
        );
    }

    #[test]
    fn wrapping_breaks_on_whitespace_and_cuts_long_words() {
        assert_eq!(wrap_text("one two", 100), vec!["one two"]);
        assert_eq!(wrap_text("one two three", 7), vec!["one two", "three"]);
        // A single word longer than the line is cut, not overflowed.
        assert_eq!(wrap_text("abcdefgh", 3), vec!["abc", "def", "gh"]);
        // Whitespace at a break is dropped rather than leading the next line.
        assert_eq!(wrap_text("aa bb", 2), vec!["aa", "bb"]);
        // The three line terminators, each counted once.
        assert_eq!(wrap_text("a\nb\r\nc\rd", 10), vec!["a", "b", "c", "d"]);
        // An empty input is one empty line, not zero lines.
        assert_eq!(wrap_text("", 10), vec![""]);
        // A blank line in the middle is a line.
        assert_eq!(wrap_text("a\n\nb", 10), vec!["a", "", "b"]);
        // Width 0 is not clamped. Upstream has no guard and answers
        // `["", "a", "b"]`: a word that fits in no columns at all becomes an
        // empty line plus one line per column.
        assert_eq!(wrap_text("ab", 0), vec!["", "a", "b"]);
        assert_eq!(wrap_text("", 0), vec![""]);
    }

    #[test]
    fn wrapping_counts_cells_for_full_width_text() {
        assert_eq!(wrap_text("中文中文", 4), vec!["中文", "中文"]);
        assert_eq!(wrap_text("中文 中文", 4), vec!["中文", "中文"]);
    }

    /// The three rules the prelude's wrapper did not have, each with the
    /// upstream output it now produces.
    #[test]
    fn wrapping_carries_ansi_state_across_the_break() {
        // 1. The colour is re-opened at the start of the continuation line.
        assert_eq!(
            wrap_text("\u{1b}[31mone two three four\u{1b}[0m", 10),
            vec!["\u{1b}[31mone two", "\u{1b}[31mthree four\u{1b}[0m"]
        );
        // 2. An underline is closed at the end of a broken line with `24`,
        // not `0`, so the background survives into the next line.
        assert_eq!(
            wrap_text("\u{1b}[4munderlined words here\u{1b}[24m", 8),
            vec![
                "\u{1b}[4munderlin\u{1b}[24m",
                "\u{1b}[4med words\u{1b}[24m",
                "\u{1b}[4mhere\u{1b}[24m",
            ]
        );
        // A background-only line is closed with no reset at all, because
        // nothing about a background needs closing.
        assert_eq!(
            wrap_text("\u{1b}[41mone two three\u{1b}[0m", 7),
            vec!["\u{1b}[41mone two", "\u{1b}[41mthree\u{1b}[0m"]
        );
        // 3. A colour change mid-line is folded into the re-opened state, in
        // upstream's own code order rather than the order it was written.
        assert_eq!(
            wrap_text("a\u{1b}[31mb\u{1b}[32mc d e f g h\u{1b}[0m", 4),
            vec![
                "a\u{1b}[31mb\u{1b}[32mc",
                "\u{1b}[32md e",
                "\u{1b}[32mf g",
                "\u{1b}[32mh\u{1b}[0m",
            ]
        );
        // A 256-colour background is re-emitted as the 256-colour code, not
        // as a truecolour triple.
        assert_eq!(
            wrap_text("\u{1b}[41m\u{1b}[97mhigh contrast bg\u{1b}[0m", 6),
            vec![
                "\u{1b}[41m\u{1b}[97mhigh",
                "\u{1b}[97;41mcontra",
                "\u{1b}[97;41mst bg\u{1b}[0m",
            ]
        );
    }

    #[test]
    fn wrapping_reopens_a_hyperlink_with_the_terminator_it_opened_with() {
        // BEL-terminated, because that is what pi's OAuth URLs use and some
        // terminals only make BEL-terminated links clickable.
        assert_eq!(
            wrap_text(
                "\u{1b}]8;;https://x.dev\u{7}link text here\u{1b}]8;;\u{7}",
                6
            ),
            vec![
                "\u{1b}]8;;https://x.dev\u{7}link\u{1b}]8;;\u{7}",
                "\u{1b}]8;;https://x.dev\u{7}text\u{1b}]8;;\u{7}",
                "\u{1b}]8;;https://x.dev\u{7}here\u{1b}]8;;\u{7}",
            ]
        );
        // ST-terminated, closed the same way.
        assert_eq!(
            wrap_text(
                "\u{1b}]8;;https://x.dev\u{1b}\\link text\u{1b}]8;;\u{1b}\\",
                6
            ),
            vec![
                "\u{1b}]8;;https://x.dev\u{1b}\\link\u{1b}]8;;\u{1b}\\",
                "\u{1b}]8;;https://x.dev\u{1b}\\text\u{1b}]8;;\u{1b}\\",
            ]
        );
    }

    #[test]
    fn wrapping_breaks_between_cjk_characters() {
        // Every ideograph is its own break opportunity, so a CJK sentence
        // wraps like a word-wrapped Latin one instead of being cut mid-word.
        assert_eq!(
            wrap_text("中文 中文 中文 中文", 5),
            vec!["中文", "中文", "中文", "中文"]
        );
        // With no spaces at all, it still breaks between characters.
        assert_eq!(wrap_text("中文中文中文", 4), vec!["中文", "中文", "中文"]);
        // Kana and hangul are break opportunities too. Each kana is two
        // columns, so a three-column line holds one of them — the point is
        // that it breaks *between* characters rather than refusing to break
        // and cutting mid-cluster.
        assert_eq!(
            wrap_text("ひらがなカタカナ", 3),
            vec!["ひ", "ら", "が", "な", "カ", "タ", "カ", "ナ"]
        );
        assert_eq!(
            wrap_text("ひらがなカタカナ", 5),
            vec!["ひら", "がな", "カタ", "カナ"]
        );
        // Latin text is unaffected: it still breaks on whitespace only.
        assert_eq!(wrap_text("abcdef gh", 4), vec!["abcd", "ef", "gh"]);
    }

    #[test]
    fn wrapping_carries_state_across_a_literal_newline() {
        // A newline in the source text is not a terminal control sequence, so
        // the style set on line 1 is still active on line 2.
        assert_eq!(
            wrap_text("\u{1b}[31mred line\u{1b}[0m plain continuation text", 12),
            vec![
                "\u{1b}[31mred line\u{1b}[0m",
                "plain",
                "continuation",
                "text",
            ]
        );
    }

    #[test]
    fn clusters_are_the_ones_intl_segmenter_reports() {
        assert_eq!(
            grapheme_clusters("a\u{1f468}\u{200d}\u{1f469}b"),
            vec!["a", "\u{1f468}\u{200d}\u{1f469}", "b"]
        );
        assert_eq!(grapheme_clusters(""), Vec::<&str>::new());
    }
}
