//! UTS #35 canonicalization and `Intl.Locale`.
//!
//! # Why this is a thin layer over `icu_locale`
//!
//! This file used to not exist. `runtime/prelude.mjs` carried a ~300-line
//! hand-written BCP #47 parser — `__pi_canonical_locale`,
//! `__pi_canonical_unicode_extension` and `__pi_is_extension_singleton` — that
//! re-derived case normalization, script and region recognition, variant
//! parsing, extension-singleton scanning and the `u`-extension's
//! attributes-before-keywords ordering by hand.
//!
//! Two reasons it had to go:
//!
//! 1. **It was wrong.** Measured against Node v24.16.0, on the cases in
//!    [`tests`]:
//!
//!    | tag | Node | the hand-written parser |
//!    |---|---|---|
//!    | `sl-rozaj-biske` | `sl-biske-rozaj` | `sl-rozaj-biske` — variants unsorted |
//!    | `root` | `RangeError` | `root` — accepted, because `root` matches `/^[A-Za-z]{2,8}$/` as a language |
//!    | `getCanonicalLocales(5)` | `[]` | `TypeError` |
//!
//!    Every one of the three is the failure mode of a hand-rolled table: a
//!    rule that is *nearly* the rule, and diverges exactly where nobody
//!    looked.
//!
//! 2. **The library is the same library Node uses.** `LocaleCanonicalizer`
//!    is ICU's UTS #35 implementation; Node's `Intl` is built on ICU. Adopting
//!    it is not "a better parser", it is *the* parser, and it agrees with
//!    Node on all 28 cases in [`canonicalize_matches_node`] for free.
//!
//! What is left here is genuinely not the library's job: the two distinct
//! `RangeError`s V8 raises (below), and the legacy `posix` lift.
//!
//! # The two `RangeError`s
//!
//! ICU reports a single [`ParseError`]. V8 reports two different messages,
//! and an extension that catches one and not the other behaves differently:
//!
//! | message | when |
//! |---|---|
//! | `Invalid language tag: <tag>` | the extension sequence is malformed |
//! | `Incorrect locale information provided` | the language identifier is malformed |
//!
//! [`ParseError::InvalidExtension`] is exactly the first case, so that half is
//! a mapping. The second half is not: ICU returns `InvalidSubtag` both for
//! `en-US-@@@` (V8: *Incorrect locale*) and for `en-US-` (V8: *Invalid
//! language tag*), so the variant alone cannot decide. The rule that fits all
//! fifteen measured error cases is in [`classify`]; it is stated there with
//! the data it was fitted to rather than presented as self-evident.

use icu_locale::{LocaleCanonicalizer, LocaleExpander};
use icu_locale_core::extensions::unicode::{key, value, Key, Value};
use icu_locale_core::subtags::Variants;
use icu_locale_core::Locale;
use icu_locale_core::ParseError;

/// The two ways a language tag can be refused, kept apart because V8 keeps
/// them apart and an extension's error handling branches on which one it got.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocaleError {
    /// The language identifier is malformed — `Incorrect locale information
    /// provided`.
    BadLocale,
    /// The tag parses up to the extension sequence and fails there —
    /// `Invalid language tag: <tag>`, lowercased the way V8 lowercases it.
    InvalidTag(String),
}

impl LocaleError {
    /// The text Node puts on the `RangeError`.
    pub fn message(&self) -> String {
        match self {
            Self::BadLocale => "Incorrect locale information provided".to_string(),
            Self::InvalidTag(tag) => format!("Invalid language tag: {}", tag.to_lowercase()),
        }
    }
}

/// Decide which of V8's two refusals a parse failure is.
///
/// `ParseError::InvalidExtension` is unambiguous: ICU rejects a tag there only
/// when the language identifier is already good, which is the same boundary
/// V8 draws, so it maps straight across.
///
/// The rest is a rule fitted to fifteen measured tags, and this is the
/// statement of it — a rule presented without its data is indistinguishable
/// from a guess:
///
/// * `en-US-u-a-nu-arab`, `en-US-u-@@@` → *Invalid language tag*.
///   (the `InvalidExtension` arm)
/// * `en-US-`, `en-` → *Invalid language tag*. (trailing `-`, prefix good)
/// * `en-US-@@@`, `en-US-abc-`, `ca-gregory-nu-arab`, `zh-cmn-Hans-CN`,
///   `en-US@calendar=gregorian`, `u-nu-arab-ca-gregory`, `x-private`,
///   `i-klingon`, `e`, `toolongsubtag`, `root`, `!!!` → *Incorrect locale*.
///
/// The discriminator is **a trailing hyphen over a well-formed prefix**. A
/// dangling `-` is a truncated tag rather than a bad subtag, which is the one
/// distinction the single `InvalidSubtag` variant cannot carry:
///
/// * `en-US-` → prefix `en-US` is a valid language identifier → *tag*.
/// * `en-US-abc-` → prefix `en-US-abc` is **not**, because `abc` is a
///   three-letter subtag that cannot be a variant. It falls through to
///   *locale*, which is what Node answers. The malformed subtag outranks the
///   trailing hyphen, so testing "ends with `-`" alone would get this one
///   wrong.
///
/// The rest need no rule: none of them end in `-`, so they are *locale*.
fn classify(tag: &str, err: ParseError) -> LocaleError {
    if err == ParseError::InvalidExtension {
        return LocaleError::InvalidTag(tag.to_string());
    }
    let dangling = tag
        .strip_suffix('-')
        .is_some_and(|prefix| icu_locale_core::LanguageIdentifier::try_from_str(prefix).is_ok());
    if dangling {
        LocaleError::InvalidTag(tag.to_string())
    } else {
        LocaleError::BadLocale
    }
}

/// Parse and canonicalize `tag` the way `Intl` does, or refuse it.
///
/// The canonical form is ICU's; the legacy `posix` lift is this crate's, and
/// it is the one place the two disagree. UTS #35 makes `en-US-posix` and
/// `en-US-u-va-posix` the same locale, so Node's canonical form is
/// `en-US-u-va-posix`; ICU's canonicalizer leaves the variant in place
/// (measured: it answers `en-US-posix`). The rule is three lines because it
/// is three lines — one variant name, one rewrite, and a merge when the tag
/// already carries a `u` extension.
pub fn canonicalize(tag: &str) -> Result<String, LocaleError> {
    let mut parsed = Locale::try_from_str(tag).map_err(|err| classify(tag, err))?;
    LocaleCanonicalizer::new_extended().canonicalize(&mut parsed);
    lift_posix(&mut parsed);
    Ok(parsed.to_string())
}

/// Move the legacy `posix` variant into the `u` extension's `va` keyword, in
/// place, so every surface that canonicalizes a tag agrees on the form.
///
/// This runs before [`LocaleInfo::from`] reads `toString()` / `baseName`,
/// because `Intl.Locale("en-US-posix")` reports both as the lifted tag.
///
/// The rewrite goes through the parsed locale rather than the rendered string
/// so that ICU orders the result. A tag that already has a `u` extension has
/// to *merge* the keyword, and string surgery would produce
/// `en-US-u-ca-buddhist-u-va-posix` — two `u` runs, a tag no parser accepts.
fn lift_posix(parsed: &mut Locale) {
    if !parsed.id.variants.iter().any(|v| v.as_str() == "posix") {
        return;
    }
    let kept: Vec<_> = parsed
        .id
        .variants
        .iter()
        .filter(|v| v.as_str() != "posix")
        .cloned()
        .collect();
    parsed.id.variants = Variants::from_vec_unchecked(kept);
    let mut keywords: Vec<(Key, Value)> = parsed
        .extensions
        .unicode
        .keywords
        .iter()
        .map(|(k, v)| (*k, v.clone()))
        .collect();
    keywords.push((key!("va"), value!("posix")));
    parsed.extensions.unicode.keywords = keywords.into_iter().collect();
}

/// Everything `Intl.Locale`'s getters read.
///
/// Serialized as the host op's payload, so the field names are the shim's
/// contract rather than Rust's — [`Self::tag`] is `toString()`,
/// [`Self::base_name`] is `baseName`.
///
/// `numeric` is a boolean and every other keyword is a string, because that
/// is the split Node makes: `kn` is a flag (`-u-kn` with no value) while
/// `ca` / `co` / `hc` / `nu` / `kf` / `fw` / `rg` carry values.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LocaleInfo {
    pub tag: String,
    pub base_name: String,
    /// `undefined` on Node when the tag's language is the unknown `und`, even
    /// though `tag` / `baseName` keep the literal `"und"`. Measured on
    /// v24.16.0: `new Intl.Locale("und").language` is `undefined` while
    /// `.baseName` is `"und"`.
    pub language: Option<String>,
    pub script: Option<String>,
    pub region: Option<String>,
    pub variants: Vec<String>,
    pub calendar: Option<String>,
    pub collation: Option<String>,
    pub hour_cycle: Option<String>,
    pub numbering_system: Option<String>,
    pub case_first: Option<String>,
    pub numeric: bool,
    pub weekday: Option<String>,
    pub era: Option<String>,
}

impl LocaleInfo {
    /// Read every getter off an already-canonicalized locale.
    fn from(parsed: &Locale) -> Self {
        // `va-posix` is the one `u` keyword that counts toward `baseName`.
        // Measured across Node v24.16.0: `en-US-posix` has
        // `baseName === "en-US-u-va-posix"` while `en-US-u-ca-buddhist` and
        // `en-US-t-de` both have `baseName === "en-US"`. V8 treats the
        // variant keyword as a variant and the rest as extensions.
        let variant_keyword = keyword(parsed, "va");
        let mut base_name = parsed.id.to_string();
        if let Some(value) = &variant_keyword {
            base_name.push_str("-u-va-");
            base_name.push_str(&value.to_string());
        }
        Self {
            tag: parsed.to_string(),
            base_name,
            language: if parsed.id.language.is_unknown() {
                None
            } else {
                Some(parsed.id.language.to_string())
            },
            script: parsed.id.script.map(|script| script.to_string()),
            region: parsed.id.region.map(|region| region.to_string()),
            variants: parsed
                .id
                .variants
                .iter()
                .map(|variant| variant.as_str().to_string())
                .collect(),
            // `-u-kn` carries no value and ICU renders that absence as the
            // empty string, so presence is the whole test.
            numeric: keyword(parsed, "kn").is_some(),
            calendar: keyword(parsed, "ca").map(|value| value.to_string()),
            collation: keyword(parsed, "co").map(|value| value.to_string()),
            hour_cycle: keyword(parsed, "hc").map(|value| value.to_string()),
            numbering_system: keyword(parsed, "nu").map(|value| value.to_string()),
            case_first: keyword(parsed, "kf").map(|value| value.to_string()),
            weekday: keyword(parsed, "fw").map(|value| value.to_string()),
            era: keyword(parsed, "rg").map(|value| value.to_string()),
        }
    }
}

/// The `u` keyword `key`, or `None` when the tag does not carry it.
fn keyword(parsed: &Locale, key: &str) -> Option<Value> {
    let parsed_key = Key::try_from_str(key).ok()?;
    parsed.extensions.unicode.keywords.get(&parsed_key).cloned()
}

/// Every getter of an `Intl.Locale`, for a tag that is already canonical.
pub fn info(tag: &str) -> Result<LocaleInfo, LocaleError> {
    let parsed = parse_canonical(tag)?;
    Ok(LocaleInfo::from(&parsed))
}

/// CLDR's root likely-subtag entry: the maximized form of the unknown
/// language. ICU4X's expander fills a bare `und` from `und-S` / `und-R` /
/// `und-SR` but has no `und` → language row, so it returns `und` unchanged
/// (measured). Node — and ICU-C, which Node's `Intl` is built on — expands the
/// root to `en-Latn-US`. This is one CLDR constant, not a table.
const ROOT_MAXIMIZED: &str = "en-Latn-US";

/// `Intl.Locale.prototype.maximize`.
///
/// Only the language identifier is maximized; a maximized tag keeps its
/// extensions, because `maximize` fills in likely subtags and does not remove
/// what the caller asked for.
pub fn maximize(tag: &str) -> Result<LocaleInfo, LocaleError> {
    Ok(LocaleInfo::from(&maximize_locale(tag)?))
}

/// The maximized [`Locale`] itself, so [`minimize`] can run the expander's
/// removal pass on it without a second parse.
fn maximize_locale(tag: &str) -> Result<Locale, LocaleError> {
    let mut parsed = parse_canonical(tag)?;
    LocaleExpander::new_extended().maximize(&mut parsed.id);
    // The bare unknown language expands to the CLDR root entry, which the
    // expander does not carry.
    if parsed.id.language.is_unknown() && parsed.id.script.is_none() && parsed.id.region.is_none() {
        if let Ok(root) = Locale::try_from_str(ROOT_MAXIMIZED) {
            parsed.id.language = root.id.language;
            parsed.id.script = root.id.script;
            parsed.id.region = root.id.region;
        }
    }
    Ok(parsed)
}

/// `Intl.Locale.prototype.minimize`.
///
/// ECMA-402 defines `minimize` as *maximize, then remove likely subtags*, not
/// as a removal over the caller's tag — and the two orders differ exactly where
/// it matters. Running the expander's removal over the raw tag leaves a bare
/// `und` as `und`, because ICU4X's expander has no `und` → language row to
/// remove toward; maximizing first turns it into `en-Latn-US`, whose removal is
/// `en`, which is Node's answer (measured on v24.16.0). The non-`und` rows are
/// unchanged by the reorder, since for a tag whose language is already known
/// `maximize` only adds subtags the removal pass then takes back.
pub fn minimize(tag: &str) -> Result<LocaleInfo, LocaleError> {
    let mut parsed = maximize_locale(tag)?;
    LocaleExpander::new_extended().minimize(&mut parsed.id);
    Ok(LocaleInfo::from(&parsed))
}

/// The parse → canonicalize → posix-lift pipeline every `Intl.Locale` surface
/// runs. `canonicalize` is this plus the string render.
fn parse_canonical(tag: &str) -> Result<Locale, LocaleError> {
    let mut parsed = Locale::try_from_str(tag).map_err(|err| classify(tag, err))?;
    LocaleCanonicalizer::new_extended().canonicalize(&mut parsed);
    lift_posix(&mut parsed);
    Ok(parsed)
}

#[cfg(test)]
mod tests {
    use super::{canonicalize, classify, LocaleError};
    use icu_locale_core::ParseError;

    /// Every row measured on Node v24.16.0 with `Intl.getCanonicalLocales`:
    /// `(tag, canonical form, refusal)`. A refusal is one of the two V8
    /// messages; `""` means the tag is accepted.
    ///
    /// Written as a restatement of the Node answers rather than of UTS #35,
    /// because Node is what this host has to match.
    const NODE_CANONICAL: &[(&str, &str, &str)] = &[
        // Case normalization, and script/region recognition.
        ("en-us", "en-US", ""),
        ("EN", "en", ""),
        ("zh-hans-cn", "zh-Hans-CN", ""),
        ("es-419", "es-419", ""),
        ("und", "und", ""),
        ("und-Latn-US", "und-Latn-US", ""),
        // The `u` extension is kept and its keywords sorted; a repeated key
        // keeps the first reading rather than merging.
        ("de-DE-u-co-phonebk", "de-DE-u-co-phonebk", ""),
        (
            "en-US-u-nu-arab-ca-gregory-nu-thai",
            "en-US-u-ca-gregory-nu-arab",
            "",
        ),
        (
            "en-Latn-US-u-ca-buddhist-nu-thai",
            "en-Latn-US-u-ca-buddhist-nu-thai",
            "",
        ),
        // Variants sort alphabetically. This is the row the hand-written
        // parser got wrong.
        ("sl-rozaj-biske", "sl-biske-rozaj", ""),
        // The legacy POSIX spelling lifts into the `va` keyword.
        ("en-US-posix", "en-US-u-va-posix", ""),
        ("en-US-u-va-posix", "en-US-u-va-posix", ""),
        // `Invalid language tag`: the extension run, or a dangling `-`.
        (
            "en-US-u-a-nu-arab",
            "",
            "Invalid language tag: en-us-u-a-nu-arab",
        ),
        ("en-US-u-@@@", "", "Invalid language tag: en-us-u-@@@"),
        ("en-US-", "", "Invalid language tag: en-us-"),
        ("en-", "", "Invalid language tag: en-"),
        // `Incorrect locale information provided`: the language identifier.
        ("u-nu-arab-ca-gregory", "", BAD_LOCALE),
        ("ca-gregory-nu-arab", "", BAD_LOCALE),
        ("en-US-@@@", "", BAD_LOCALE),
        ("en-US-abc-", "", BAD_LOCALE),
        ("zh-cmn-Hans-CN", "", BAD_LOCALE),
        ("x-private", "", BAD_LOCALE),
        ("i-klingon", "", BAD_LOCALE),
        ("e", "", BAD_LOCALE),
        ("toolongsubtag", "", BAD_LOCALE),
        ("root", "", BAD_LOCALE),
        ("en-US@calendar=gregorian", "", BAD_LOCALE),
        ("!!!", "", BAD_LOCALE),
    ];

    /// Node's other message, named so the table above reads as prose rather
    /// than as twelve copies of the same string.
    const BAD_LOCALE: &str = "Incorrect locale information provided";

    #[test]
    fn canonicalize_matches_node() {
        for (tag, canonical, refusal) in NODE_CANONICAL {
            match canonicalize(tag) {
                Ok(got) => assert_eq!(got, *canonical, "{tag}"),
                Err(err) => assert_eq!(err.message(), *refusal, "{tag}"),
            }
        }
    }

    #[test]
    fn a_refusal_carries_nodes_own_message() {
        // An extension that string-matches on this sees what it sees on Node.
        assert_eq!(
            canonicalize("en-US-u-@@@").unwrap_err().message(),
            "Invalid language tag: en-us-u-@@@",
        );
        assert_eq!(canonicalize("en-US-@@@").unwrap_err().message(), BAD_LOCALE,);
    }

    /// Node's `Intl.Locale` getters, measured on v24.16.0. Only the
    /// non-`undefined` fields are listed, because `undefined` is the
    /// assertion for "the tag does not carry this keyword".
    #[test]
    fn locale_getters_match_node() {
        use super::{info, maximize, minimize};

        let en = info("en-US").expect("en-US");
        assert_eq!(en.tag, "en-US");
        assert_eq!(en.base_name, "en-US");
        assert_eq!(en.language.as_deref(), Some("en"));
        assert_eq!(en.script, None);
        assert_eq!(en.region.as_deref(), Some("US"));
        assert!(!en.numeric);
        assert_eq!(en.calendar, None);

        let zh = info("zh-hans-cn").expect("zh-hans-cn");
        assert_eq!(zh.tag, "zh-Hans-CN");
        assert_eq!(zh.script.as_deref(), Some("Hans"));
        assert_eq!(zh.region.as_deref(), Some("CN"));

        // The `u` keywords are read off the extension, and none of them
        // count toward `baseName`.
        let de = info("de-DE-u-co-phonebk").expect("de-DE-u-co-phonebk");
        assert_eq!(de.base_name, "de-DE");
        assert_eq!(de.collation.as_deref(), Some("phonebk"));
        assert_eq!(de.calendar, None);

        let buddhist = info("en-US-u-ca-buddhist-nu-thai").expect("thai");
        assert_eq!(buddhist.base_name, "en-US");
        assert_eq!(buddhist.calendar.as_deref(), Some("buddhist"));
        assert_eq!(buddhist.numbering_system.as_deref(), Some("thai"));
        assert!(!buddhist.numeric);

        // ...except `va`, which V8 treats as a variant. This is the one row
        // where `baseName` is *not* `tag` minus its `u` extension.
        let posix = info("en-US-posix").expect("posix");
        assert_eq!(posix.tag, "en-US-u-va-posix");
        assert_eq!(posix.base_name, "en-US-u-va-posix");

        // `-u-kn` is a flag with no value; presence is the whole answer.
        assert!(info("en-US-u-kn").expect("kn").numeric);
        assert!(!info("en-US").expect("plain").numeric);

        // `und` maximizes to the CLDR likely-subtags entry, which is the same
        // answer `en-US` gets — `en` and `und` are the same locale.
        assert_eq!(maximize("und").expect("und").tag, "en-Latn-US");
        assert_eq!(maximize("en-US").expect("en-US").tag, "en-Latn-US");
        assert_eq!(
            maximize("und-Latn-US").expect("und-Latn-US").tag,
            "en-Latn-US",
        );
        assert_eq!(minimize("en-Latn-US").expect("min").tag, "en");

        // The unknown language reports `undefined` for `language` but keeps
        // `"und"` in `tag` / `baseName`, and minimizes toward the CLDR root.
        let und = info("und").expect("und");
        assert_eq!(und.language, None);
        assert_eq!(und.base_name, "und");
        assert_eq!(minimize("und").expect("min und").tag, "en");
        // A known language is unaffected by the maximize-then-remove order.
        assert_eq!(minimize("zh-Hant-TW").expect("min zh").tag, "zh-TW");

        assert!(info("en-US-@@@").is_err());
    }

    #[test]
    fn a_dangling_hyphen_is_only_a_tag_error_over_a_good_prefix() {
        // `classify` is the fitted rule, so it is tested where it is fragile:
        // the two tags that differ only in whether the prefix parses.
        assert_eq!(
            classify("en-US-", ParseError::InvalidSubtag),
            LocaleError::InvalidTag("en-US-".into()),
        );
        assert_eq!(
            classify("en-US-abc-", ParseError::InvalidSubtag),
            LocaleError::BadLocale,
        );
        // And the arm that needs no rule at all.
        assert_eq!(
            classify("en-US-u-@@@", ParseError::InvalidExtension),
            LocaleError::InvalidTag("en-US-u-@@@".into()),
        );
    }
}
