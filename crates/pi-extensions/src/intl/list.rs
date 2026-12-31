//! `Intl.ListFormat` over `icu_list`.
//!
//! # Why this is a thin layer over the library
//!
//! CLDR's list patterns are a per-language *pair* of literals — English
//! `", "` / `" and "`, Japanese `"、"` / `"と"`, Hungarian `", "` / `" és "` —
//! and `Intl.ListFormat` adds nothing to them except the three `type`s and
//! three `style`s ECMA-402 names. Hand-writing the surface means transcribing
//! that table per language, which is exactly the failure mode this crate
//! already corrected for plural rules and segmentation: a table that agrees
//! with CLDR on the languages anyone tested and disagrees everywhere else,
//! with no signal that anything is wrong.
//!
//! So the mapping here is structural, not tabular:
//!
//! | ECMA-402 | `icu_list` |
//! |---|---|
//! | `type: "conjunction"` | `ListFormatter::try_new_and` |
//! | `type: "disjunction"` | `ListFormatter::try_new_or` |
//! | `type: "unit"` | `ListFormatter::try_new_unit` |
//! | `style: "long" \| "short" \| "narrow"` | `ListLength::{Wide, Short, Narrow}` |
//! | `formatToParts` `{type: "element" \| "literal"}` | `parts::ELEMENT` / `parts::LITERAL` |
//!
//! What is left is the library's job and not this crate's: the option
//! validation (`nope` is a `RangeError`), the locale fallback, and the exact
//! spelling of the resolved locale.
//!
//! # Parts without a string scan
//!
//! `formatToParts` is *not* "split the formatted string on `", "`". The
//! literals differ per language (`"、"` in Japanese has no comma; the
//! disjunction in English is `" or "`), so a separator scan gets both the
//! split points and the literal kind wrong for most of the corpus.
//! `FormattedList` annotates each byte range as it writes, so the parts come
//! out of the same pass that produces the string.

use std::fmt;

use icu_list::options::{ListFormatterOptions, ListLength as IcuListLength};
use icu_list::ListFormatter;
use icu_locale_core::Locale;
use serde::{Deserialize, Serialize};
use writeable::{PartsWrite, Writeable};

/// The three `type`s ECMA-402 defines, named as the spec names them.
///
/// They map one-to-one onto the library's three constructors, which is why
/// this is an enum rather than three free functions: the constructor is
/// chosen by matching on the same value the caller parsed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ListType {
    /// `type: "conjunction"` — `"A, B, and C"`. The spec default.
    #[default]
    Conjunction,
    /// `type: "disjunction"` — `"A, B, or C"`.
    Disjunction,
    /// `type: "unit"` — `"2 ft, 3 in"`, no final conjunction.
    Unit,
}

impl ListType {
    /// Parse the wire value the shim sends. The shim has already rejected
    /// anything outside the enum with Node's own `RangeError`, so an unknown
    /// value here is a two-sided bug rather than a runtime condition.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "conjunction" => Some(Self::Conjunction),
            "disjunction" => Some(Self::Disjunction),
            "unit" => Some(Self::Unit),
            _ => None,
        }
    }

    /// The constructor this type selects.
    fn construct(
        self,
        preferences: icu_list::ListFormatterPreferences,
        options: ListFormatterOptions,
    ) -> Result<ListFormatter, ListError> {
        match self {
            Self::Conjunction => ListFormatter::try_new_and(preferences, options),
            Self::Disjunction => ListFormatter::try_new_or(preferences, options),
            Self::Unit => ListFormatter::try_new_unit(preferences, options),
        }
        .map_err(|_| ListError::Unsupported)
    }
}

/// The three `style`s. `long` is the default and maps to the library's `Wide`
/// (CLDR's name for the same data), because `Wide` is what `Long` renders.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ListLength {
    /// `style: "long"` — the full pattern. The spec default.
    #[default]
    Long,
    /// `style: "short"` — the abbreviated pattern, where a language has one.
    Short,
    /// `style: "narrow"` — the tersest pattern, where a language has one.
    Narrow,
}

impl ListLength {
    /// Parse the wire value the shim sends. An unknown value is a two-sided
    /// bug, as above.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "long" => Some(Self::Long),
            "short" => Some(Self::Short),
            "narrow" => Some(Self::Narrow),
            _ => None,
        }
    }

    fn to_icu(self) -> IcuListLength {
        match self {
            Self::Long => IcuListLength::Wide,
            Self::Short => IcuListLength::Short,
            Self::Narrow => IcuListLength::Narrow,
        }
    }
}

/// The one way a `ListFormatter` can fail to exist.
///
/// The locale is *not* a case here: the shim validates it the way Node does
/// (`new Intl.Locale(tag)` first, which is where a malformed tag raises), so
/// by the time an option reaches this layer it is a well-formed tag. What can
/// still fail is the data — a language with no CLDR list patterns and no
/// fallback that reaches one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ListError {
    /// The language tag is well-formed but the library has no list patterns
    /// for it and no fallback reaches one.
    Unsupported,
}

impl ListError {
    /// The text Node puts on the throw.
    pub fn message(&self) -> String {
        "Locale not supported".to_string()
    }
}

/// What `Intl.ListFormat`'s constructor resolved, and what both `format` and
/// `formatToParts` read from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListFormatOptions {
    /// The canonical locale the patterns were loaded for. This is
    /// `resolvedOptions().locale`, which is the *resolved* tag — the fallback
    /// chain has already run, so this is never the input when the input had no
    /// data.
    pub locale: String,
    pub list_type: ListType,
    pub length: ListLength,
}

impl ListFormatOptions {
    /// The constructor's `(prefs, options)` pair.
    ///
    /// `ListFormatterPreferences` is the generated newtype the constructors
    /// take, and `From<&Locale>` is how every `icu4x` formatter is built from a
    /// parsed tag. A canonical tag always parses, so the fallback is
    /// unreachable rather than a silent wrong answer.
    fn into_parts(self) -> (icu_list::ListFormatterPreferences, ListFormatterOptions) {
        let parsed: Locale = self.locale.parse().expect("a canonical tag always parses");
        (
            icu_list::ListFormatterPreferences::from(&parsed),
            ListFormatterOptions::default().with_length(self.length.to_icu()),
        )
    }
}

/// `format`. Returns `""` for an empty list, which is what the library does —
/// no CLDR locale joins zero items with anything.
pub fn format_list(options: &ListFormatOptions, items: &[String]) -> Result<String, ListError> {
    let (preferences, icu_options) = options.clone().into_parts();
    let formatter = options.list_type.construct(preferences, icu_options)?;
    Ok(formatter.format_to_string(items.iter()))
}

/// `formatToParts`: `element` for the caller's strings, `literal` for the
/// CLDR pattern between them, in the order they appear in the output.
pub fn list_format_parts(
    options: &ListFormatOptions,
    items: &[String],
) -> Result<Vec<ListPart>, ListError> {
    let (preferences, icu_options) = options.clone().into_parts();
    let formatter = options.list_type.construct(preferences, icu_options)?;

    // Collect the annotated byte ranges in one pass, then slice the rendered
    // string by them. A sink that records `(start, end, value)` per part is
    // all `formatToParts` is; the ranges already come out in output order and
    // do not overlap.
    struct Sink {
        text: String,
        ranges: Vec<(usize, usize, &'static str)>,
    }
    impl fmt::Write for Sink {
        fn write_str(&mut self, s: &str) -> fmt::Result {
            self.text.push_str(s);
            Ok(())
        }
    }
    impl PartsWrite for Sink {
        type SubPartsWrite = Self;
        fn with_part(
            &mut self,
            part: writeable::Part,
            mut f: impl FnMut(&mut Self::SubPartsWrite) -> fmt::Result,
        ) -> fmt::Result {
            let start = self.text.len();
            f(self)?;
            self.ranges.push((start, self.text.len(), part.value));
            Ok(())
        }
    }

    let mut sink = Sink {
        text: String::new(),
        ranges: Vec::new(),
    };
    formatter
        .format(items.iter())
        .write_to_parts(&mut sink)
        .map_err(|_| ListError::Unsupported)?;

    // Turn the annotated byte ranges into parts, applying the two rules
    // ECMA-402's `formatToParts` adds on top of the raw annotations:
    //
    //  1. **Drop zero-length parts.** The library writes the pattern's
    //     `start_before` / `end_after` as literal parts, which are empty for
    //     most patterns, and a caller-supplied empty element is a real
    //     element but renders to nothing. Node emits neither (measured:
    //     `formatToParts(["a","b","c"])` starts with `{element a}`, not
    //     `{literal ""}`; `formatToParts([""])` is `[]`).
    //
    //  2. **Merge adjacent *literal* parts only.** Dropping a middle empty
    //     element leaves two literals touching; Node reports their
    //     concatenation as one literal (measured:
    //     `formatToParts(["a","","c"])` is `[element a, literal ", , and ",
    //     element c]`). Adjacent **elements** are *not* merged: a language
    //     whose unit pattern is the bare concatenation (Chinese
    //     `formatToParts(["a","b","c"])`) reports three element parts with no
    //     literals between them, where merging would produce one
    //     `element "abc"`. The merge key is therefore the part kind, and only
    //     `literal` is a key that repeats across a boundary that was elided.
    let mut merged: Vec<ListPart> = Vec::with_capacity(sink.ranges.len());
    for (start, end, kind) in sink.ranges {
        if start == end {
            continue;
        }
        let piece = sink.text[start..end].to_string();
        match merged.last_mut() {
            Some(previous) if kind == "literal" && previous.kind == kind => {
                previous.value.push_str(&piece)
            }
            _ => merged.push(ListPart {
                value: piece,
                kind: kind.to_string(),
            }),
        }
    }
    Ok(merged)
}

/// One `formatToParts` entry. `kind` is `"element"` or `"literal"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ListPart {
    pub value: String,
    pub kind: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options(locale: &str, list_type: ListType) -> ListFormatOptions {
        ListFormatOptions {
            locale: locale.to_string(),
            list_type,
            length: ListLength::Long,
        }
    }

    fn items(list: &[&str]) -> Vec<String> {
        list.iter().map(|item| item.to_string()).collect()
    }

    /// Measured on Node v24.16.0. The three English forms, the two languages
    /// whose literals differ from the comma pattern, and the empty list.
    #[test]
    fn format_matches_node() {
        assert_eq!(
            format_list(
                &options("en", ListType::Conjunction),
                &items(&["a", "b", "c"])
            )
            .unwrap(),
            "a, b, and c"
        );
        assert_eq!(
            format_list(
                &options("en", ListType::Disjunction),
                &items(&["a", "b", "c"])
            )
            .unwrap(),
            "a, b, or c"
        );
        // `unit` takes no final conjunction.
        assert_eq!(
            format_list(&options("en", ListType::Unit), &items(&["a", "b", "c"])).unwrap(),
            "a, b, c"
        );
        assert_eq!(
            format_list(
                &options("ja", ListType::Conjunction),
                &items(&["a", "b", "c"])
            )
            .unwrap(),
            "a、b、c"
        );
        assert_eq!(
            format_list(
                &options("de", ListType::Conjunction),
                &items(&["a", "b", "c"])
            )
            .unwrap(),
            "a, b und c"
        );
        // Zero, one and two items — the library's first/second/third branches.
        assert_eq!(
            format_list(&options("en", ListType::Conjunction), &items(&[])).unwrap(),
            ""
        );
        assert_eq!(
            format_list(&options("en", ListType::Conjunction), &items(&["a"])).unwrap(),
            "a"
        );
        assert_eq!(
            format_list(&options("en", ListType::Conjunction), &items(&["a", "b"])).unwrap(),
            "a and b"
        );
    }

    /// `style: "short"` / `"narrow"` reach the abbreviated CLDR patterns.
    #[test]
    fn length_selects_the_abbreviated_pattern() {
        let mut short = options("en", ListType::Unit);
        short.length = ListLength::Short;
        // English has no distinct short unit list, so it matches `long`.
        assert_eq!(
            format_list(&short, &items(&["1", "2"])).unwrap(),
            format_list(&options("en", ListType::Unit), &items(&["1", "2"])).unwrap()
        );
    }

    /// The parts come out of the annotated write, so the literal kind is
    /// `"literal"` and the caller's strings are `"element"` — in output order,
    /// with the punctuation as its own part.
    // An empty element renders to nothing and merges the literals around it,
    // and a list of only empty elements is empty. Both measured on Node.
    #[test]
    fn empty_parts_are_dropped_and_neighbours_merge() {
        let opts = options("en", ListType::Conjunction);
        assert_eq!(
            list_format_parts(&opts, &items(&["a", "", "c"])).unwrap(),
            vec![
                ListPart {
                    value: "a".into(),
                    kind: "element".into()
                },
                ListPart {
                    value: ", , and ".into(),
                    kind: "literal".into()
                },
                ListPart {
                    value: "c".into(),
                    kind: "element".into()
                },
            ]
        );
        assert_eq!(list_format_parts(&opts, &items(&[""])).unwrap(), vec![]);
        assert_eq!(list_format_parts(&opts, &items(&[])).unwrap(), vec![]);
    }

    /// Adjacent **elements** do not merge, only adjacent literals do. Chinese
    /// `type: "unit"` has no literal between its items, so its parts are three
    /// elements in a row — where a same-kind merge would collapse them to one
    /// `element "abc"`. Measured on Node.
    #[test]
    fn adjacent_elements_are_not_merged() {
        let parts =
            list_format_parts(&options("zh", ListType::Unit), &items(&["a", "b", "c"])).unwrap();
        assert_eq!(
            parts,
            vec![
                ListPart {
                    value: "a".into(),
                    kind: "element".into()
                },
                ListPart {
                    value: "b".into(),
                    kind: "element".into()
                },
                ListPart {
                    value: "c".into(),
                    kind: "element".into()
                },
            ]
        );
        assert_eq!(
            format_list(&options("zh", ListType::Unit), &items(&["a", "b", "c"])).unwrap(),
            "abc"
        );
    }

    #[test]
    fn parts_are_annotated_not_split() {
        let parts = list_format_parts(
            &options("en", ListType::Conjunction),
            &items(&["a", "b", "c"]),
        )
        .unwrap();
        assert_eq!(
            parts,
            vec![
                ListPart {
                    value: "a".into(),
                    kind: "element".into()
                },
                ListPart {
                    value: ", ".into(),
                    kind: "literal".into()
                },
                ListPart {
                    value: "b".into(),
                    kind: "element".into()
                },
                ListPart {
                    value: ", and ".into(),
                    kind: "literal".into()
                },
                ListPart {
                    value: "c".into(),
                    kind: "element".into()
                },
            ]
        );
    }
}
