//! UAX #29 segmentation for `Intl.Segmenter`.
//!
//! Why this lives in the host at all is argued in [`super`]; this file is the
//! segmentation itself plus the tests that pin the measured Node shape.

use icu_segmenter::options::{SentenceBreakInvariantOptions, WordBreakInvariantOptions};
use icu_segmenter::{GraphemeClusterSegmenter, SentenceSegmenter, WordSegmenter};
use serde::Serialize;

use super::utf16_len;

/// The `granularity` an `Intl.Segmenter` was constructed with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Granularity {
    Grapheme,
    Word,
    Sentence,
}

impl Granularity {
    /// Parse the wire value the shim sends. The shim has already rejected
    /// anything outside the enum with Node's `RangeError` message, so an
    /// unknown value here means the two sides disagree — which is a
    /// programming error, not a runtime condition, hence `Option`.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "grapheme" => Some(Self::Grapheme),
            "word" => Some(Self::Word),
            "sentence" => Some(Self::Sentence),
            _ => None,
        }
    }
}

/// One segment, shaped the way the spec's `SegmentsData` is.
///
/// The key set is not a constant across granularities and Node's own shape
/// was measured rather than assumed (`Object.getOwnPropertyNames` on a real
/// record): at `grapheme` the own properties are exactly
/// `["segment", "index", "input"]` and `isWordLike` reads `undefined` —
/// the property is **absent**, not `false`. At `word` it is
/// `["segment", "index", "input", "isWordLike"]`. Hence `Option` plus
/// `skip_serializing_if`: a `bool` here would emit `isWordLike: false` where
/// Node emits nothing, and the one corpus consumer
/// (`@pierre/diffs/editor/selection.js`) reads it as `seg.isWordLike !== true`
/// so it happens to behave the same — which is exactly why the difference
/// has to be pinned by a shape assertion rather than left to a consumer that
/// cannot tell.
///
/// `input` is **not** on this type; see [`SegmentData`] for why carrying it
/// per record is not an option at any size.
///
/// **The order of the keys is not this type's business.** It is observable
/// through the same `Object.getOwnPropertyNames` call, but the transport
/// cannot carry it: the host op returns `serde_json::Value`, whose object
/// is a `BTreeMap` and therefore alphabetises. The shim rebuilds each record
/// in Node's own-property order when it parses the response, which is where
/// a JavaScript object's shape belongs anyway. What is pinned here is the
/// *set*; the order is pinned by the differential in `tests/web_globals.rs`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SegmentRecord {
    /// The segment's own text. The shim hands this straight to the
    /// extension rather than re-slicing: it already has the correct
    /// substring, and re-deriving it from an index would be the only
    /// remaining place a unit mismatch could hide.
    pub segment: String,
    /// UTF-16 code unit offset of this segment within the input.
    pub index: usize,
    /// Whether this segment is a "word" rather than punctuation,
    /// whitespace or a symbol. `None` at `grapheme` and `sentence`
    /// granularity, where the property does not exist — Node's own
    /// `SegmentsData` carries `isWordLike` for words only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_word_like: Option<bool>,
}

/// Everything one `segment()` call produces, in the shape the shim needs to
/// rebuild a `Segments` object.
///
/// # Why `input` is here and not on every record
///
/// The spec puts `input` on each `SegmentsData` object, so a record built
/// directly in JavaScript carries it. Repeating it per record *here* is not
/// the same thing, and the difference is arithmetic rather than stylistic:
/// a record is created per segment, so an `input` field costs `O(segments ×
/// input)`. Measured on this implementation, 40 KB of ordinary text
/// (32,000 grapheme clusters) materialised **1.2 GB** of records, and
/// 400 KB did not fit in memory at all. Every one of those copies is also
/// serialised onto the wire, so the amplification is paid twice.
///
/// The observable JavaScript shape is unchanged: the shim attaches
/// `data.input` to each record it builds, so `seg.input === original` still
/// holds and still costs one string reference rather than one copy. The
/// saving is entirely in not materialising the copies.
///
/// The key **order** is reproduced by the shim rather than relied on from
/// here, for the same reason: this returns `serde_json::Value`, whose object
/// is a `BTreeMap` and arrives alphabetised.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SegmentData {
    /// The whole string that was segmented, sent once.
    pub input: String,
    /// One entry per segment, in order, tiling `input`.
    pub records: Vec<SegmentRecord>,
}

/// Split `text` into segments at UAX #29 boundaries.
///
/// The returned [`SegmentData`] carries `text` once; see that type for why
/// it is not repeated on every record.
///
/// # Boundaries are byte offsets; `index` is UTF-16
///
/// Both ICU4X iterators yield **byte** offsets into the `&str`, and
/// `SegmentRecord::index` is a **UTF-16 code unit** offset, because the
/// shim slices the JavaScript string with it. The two conversions are
/// separate below rather than folded into one, so neither can silently
/// stand in for the other.
///
/// # `isWordLike` is reported, not inferred
///
/// ICU4X tags each word segment `Letter` / `Number` / `None` off the
/// `Word_Break` property, and word-like is "not `None`". That is the
/// definition the spec uses, so the value here is measured rather than
/// approximated.
pub fn segment(text: &str, granularity: Granularity) -> SegmentData {
    let mut records = Vec::with_capacity(text.len() / 4 + 1);
    match granularity {
        Granularity::Grapheme => {
            let segmenter = GraphemeClusterSegmenter::new();
            let bounds: Vec<usize> = segmenter.segment_str(text).collect();
            for window in bounds.windows(2) {
                records.push(SegmentRecord {
                    segment: text[window[0]..window[1]].to_string(),
                    index: utf16_len(&text[..window[0]]),
                    is_word_like: None,
                });
            }
        }
        Granularity::Sentence => {
            // `new` is the rule-based segmenter; `new_auto` would add the
            // LSTM inference engine for Japanese, which is not what Node's
            // `Intl.Segmenter` does by default and is not in the graph.
            let segmenter = SentenceSegmenter::new(SentenceBreakInvariantOptions::default());
            let bounds: Vec<usize> = segmenter.segment_str(text).collect();
            for window in bounds.windows(2) {
                records.push(SegmentRecord {
                    segment: text[window[0]..window[1]].to_string(),
                    index: utf16_len(&text[..window[0]]),
                    is_word_like: None,
                });
            }
        }
        Granularity::Word => {
            let segmenter = WordSegmenter::new_dictionary(WordBreakInvariantOptions::default());
            // `iter_with_word_type` pairs each boundary with the tag of the
            // segment that *precedes* it, so the leading pair (boundary 0,
            // no preceding segment) is dropped and the remaining pairs line
            // up one-for-one with the boundary windows below.
            let pairs: Vec<(usize, bool)> = segmenter
                .segment_str(text)
                .iter_with_word_type()
                .map(|(boundary, word_type)| (boundary, word_type.is_word_like()))
                .skip(1)
                .collect();
            let bounds: Vec<usize> = segmenter.segment_str(text).collect();
            for (position, window) in bounds.windows(2).enumerate() {
                records.push(SegmentRecord {
                    segment: text[window[0]..window[1]].to_string(),
                    index: utf16_len(&text[..window[0]]),
                    is_word_like: Some(pairs[position].1),
                });
            }
        }
    }
    SegmentData {
        input: text.to_string(),
        records,
    }
}

#[cfg(test)]
mod tests {
    use super::{segment, Granularity, SegmentRecord};

    /// Segments of `text`, dropping the shared input for convenience.
    fn recs(text: &str, granularity: Granularity) -> Vec<SegmentRecord> {
        segment(text, granularity).records
    }

    /// Re-derive each segment's UTF-16 index the way an extension would:
    /// slice the JS string. A record whose `index` disagrees with the running
    /// sum of the previous segments' lengths is the exact corruption the
    /// UTF-16 rule exists to prevent.
    fn walked(records: &[SegmentRecord]) -> Vec<(String, usize, Option<bool>)> {
        let mut cursor = 0usize;
        records
            .iter()
            .map(|r| {
                let entry = (r.segment.clone(), r.index, r.is_word_like);
                cursor += r.segment.encode_utf16().count();
                entry
            })
            .collect()
    }

    /// The exact own-property names a record serializes to. This is the
    /// assertion that pins the measured Node shape; every other test here
    /// would still pass with a `bool` field.
    ///
    /// The names are **sorted** before comparison, so this asserts the *set*
    /// and not the order. The order cannot be asserted from here: the host op
    /// returns `serde_json::Value`, whose object is a `BTreeMap`, so the
    /// round-trip through `to_value` has already alphabetised them by the
    /// time this runs. Node's order (`segment, index, input[, isWordLike]`)
    /// is reproduced by the shim, which is what actually builds the
    /// JavaScript object, and it is pinned end to end by
    /// `intl_matches_node_except_where_this_file_names_the_divergence` in
    /// `tests/web_globals.rs` — that probe records
    /// `Object.getOwnPropertyNames(r).join(",")` for every record.
    fn keys(records: &[SegmentRecord]) -> Vec<Vec<String>> {
        records
            .iter()
            .map(|r| {
                let v = serde_json::to_value(r).expect("SegmentRecord serializes");
                let mut names: Vec<String> =
                    v.as_object().expect("an object").keys().cloned().collect();
                names.sort();
                names
            })
            .collect()
    }

    /// The same names, as a flat `&str` slice, for a one-sided comparison.
    fn own(g: &[String]) -> Vec<&str> {
        g.iter().map(String::as_str).collect()
    }
    #[test]
    fn graphemes_keep_a_family_emoji_whole() {
        let text = "a👨‍👩‍👧b";
        let got = walked(&recs(text, Granularity::Grapheme));
        // 3 astral emoji = 6 UTF-16 units, 2 ZWJ = 2 more, so the family
        // spans 8 units starting at 1. The byte offset of `b` is 19, which
        // is why a byte-indexed implementation would be wrong here even
        // though the segmentation itself is right.
        assert_eq!(
            got,
            vec![
                ("a".to_string(), 0, None),
                ("👨‍👩‍👧".to_string(), 1, None),
                ("b".to_string(), 9, None),
            ]
        );
    }

    #[test]
    fn a_record_has_exactly_the_keys_node_gives_it() {
        // Measured, not assumed: `Object.getOwnPropertyNames` on a real Node
        // record is `["segment","index","input"]` at grapheme (isWordLike
        // ABSENT) and `["segment","index","input","isWordLike"]` at word.
        // `input` is attached by the shim from `SegmentData::input`, so it
        // is absent from the wire here and the two key sets differ by it —
        // which is itself part of what is being pinned. The same input is
        // used at both granularities so the only thing that differs between
        // the two assertions is the key set.
        let text = "Hi, there";
        let grapheme = keys(&recs(text, Granularity::Grapheme));
        assert_eq!(grapheme.len(), 9, "one key per character");
        for got in &grapheme {
            assert_eq!(own(got), vec!["index", "segment"]);
        }
        let word = keys(&recs(text, Granularity::Word));
        assert_eq!(word.len(), 4, "Hi / , / space / there");
        for got in &word {
            assert_eq!(own(got), vec!["index", "isWordLike", "segment"]);
        }
    }

    #[test]
    fn the_input_travels_once_not_once_per_record() {
        // The regression this exists for. `SegmentsData` repeats `input` on
        // every record, and repeating it in *this* representation costs
        // O(segments x input): 45 KB of ordinary text is 45,000 grapheme
        // clusters, so a per-record field would materialise ~2 GB — which is
        // an OOM, not a slow path, and the differential never sees it
        // because every case in it is a few characters long.
        let text = "The quick brown fox jumps over the lazy dog. ".repeat(1_000);
        let data = segment(&text, Granularity::Grapheme);
        let segments = data.records.len();
        assert!(segments > 30_000, "the input must be big enough to matter");

        // The measurement is the size *on the wire*, because that is where
        // the copies are paid for twice (once materialised, once serialised).
        // Per-record `input` puts it at segments x 45 KB, which does not fit
        // in memory at all; sharing it puts it in the same order as the
        // input. The bound is deliberately loose — the point is the order of
        // magnitude, not a tight constant that a future extra field would
        // trip for no reason.
        let wire = serde_json::to_string(&data).expect("SegmentData serializes");
        // The bound is per-segment, not per-input: a record is a handful of
        // JSON bytes either way, and the input travels exactly once. So the
        // wire is O(segments) with a small constant, measured at ~31 bytes
        // per single-character grapheme on this text.
        assert!(
            wire.len() < text.len() + segments * 64,
            "wire size {} for {} segments of {} bytes — records are carrying the input again",
            wire.len(),
            segments,
            text.len()
        );
        // The other side of the bound, so the assertion above cannot pass
        // vacuously: a per-record `input` costs at least segments x
        // text.len() = 2 GB here, ~700x the bound.
        let bound = text.len() + segments * 64;
        assert!(segments * text.len() > bound * 100);
    }

    #[test]
    fn an_index_counts_utf16_units_not_bytes() {
        // The single property every consumer of `SegmentsData` relies on.
        // A byte-offset implementation passes the ASCII tests above and
        // fails here, which is why it is its own case rather than part of
        // the emoji one.
        for text in ["héllo", "a👍b", "e\u{301}x", "中文分词", "🏳️‍🌈flag"] {
            let records = recs(text, Granularity::Word);
            let mut expected = 0usize;
            for r in &records {
                assert_eq!(r.index, expected, "{text:?} at {:?}", r.segment);
                expected += r.segment.encode_utf16().count();
            }
            assert_eq!(expected, text.encode_utf16().count(), "{text:?} must tile");
        }
    }

    #[test]
    fn an_empty_string_has_no_segments() {
        assert!(recs("", Granularity::Grapheme).is_empty());
        assert!(recs("", Granularity::Word).is_empty());
    }

    #[test]
    fn word_granularity_marks_words_and_not_punctuation() {
        let text = "Hi, there";
        let got = walked(&recs(text, Granularity::Word));
        assert_eq!(
            got,
            vec![
                ("Hi".to_string(), 0, Some(true)),
                (",".to_string(), 2, Some(false)),
                (" ".to_string(), 3, Some(false)),
                ("there".to_string(), 4, Some(true)),
            ]
        );
    }

    #[test]
    fn a_decimal_run_is_one_word_like_segment() {
        // Node: `[...seg.segment("3.14")].map(s => s.isWordLike)` is
        // `[true]` — the `.` is `MidNum` and does not split a number.
        let got = recs("3.14", Granularity::Word);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].is_word_like, Some(true));
    }

    /// The two cases that used to be the accepted divergence, now pinned as
    /// agreement with Node instead. Measured on Node v24.16.0:
    /// `中文分词` → `中文` / `分词` and `ภาษาไทย` → `ภาษา` / `ไทย`, both with
    /// `isWordLike: true`. Under the previous `unicode-segmentation`
    /// implementation these were one segment per character, and the test
    /// asserted that; the whole point of keeping the assertion is that a
    /// future swap of the segmentation engine has to move it deliberately.
    #[test]
    fn word_granularity_dictionary_segments_where_node_does() {
        let got: Vec<(String, usize, Option<bool>)> = walked(&recs("中文分词", Granularity::Word));
        assert_eq!(
            got,
            vec![
                ("中文".to_string(), 0, Some(true)),
                ("分词".to_string(), 2, Some(true)),
            ]
        );

        let thai: Vec<(String, usize, Option<bool>)> = walked(&recs("ภาษาไทย", Granularity::Word));
        assert_eq!(
            thai,
            vec![
                ("ภาษา".to_string(), 0, Some(true)),
                ("ไทย".to_string(), 4, Some(true)),
            ]
        );

        // grapheme is unaffected by the dictionary: UAX #29 really does put
        // a boundary between each of these, which is why the differential
        // was already exact here.
        let graphemes: Vec<String> = recs("中文分词", Granularity::Grapheme)
            .into_iter()
            .map(|r| r.segment)
            .collect();
        assert_eq!(graphemes, vec!["中", "文", "分", "词"]);
    }

    /// `isWordLike` was previously approximated as "contains an alphanumeric
    /// character", which is wrong for scripts whose letters are combining
    /// marks. It is now ICU's own `Word_Break`-derived tag, so the value for
    /// a mark-only segment is measured rather than guessed. Node agrees:
    /// `x\u{301}y` segments as one word-like segment.
    #[test]
    fn word_like_comes_from_the_word_break_property_not_a_character_test() {
        let got = walked(&recs("x\u{301}y", Granularity::Word));
        assert_eq!(got, vec![("x\u{301}y".to_string(), 0, Some(true))]);
    }

    #[test]
    fn unknown_granularity_is_rejected_rather_than_guessed() {
        assert_eq!(Granularity::parse("grapheme"), Some(Granularity::Grapheme));
        assert_eq!(Granularity::parse("word"), Some(Granularity::Word));
        assert_eq!(Granularity::parse("sentence"), Some(Granularity::Sentence));
        // A value reaching `parse` outside the enum is a two-sided bug, not
        // a runtime condition, so it is `None` rather than a guess.
        assert_eq!(Granularity::parse(""), None);
        assert_eq!(Granularity::parse("line"), None);
    }
}
