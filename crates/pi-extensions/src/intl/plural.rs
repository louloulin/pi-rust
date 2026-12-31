//! CLDR plural rules for `Intl.PluralRules`.
//!
//! The operand derivation is the subtle part and it is argued on
//! [`plural_operands`]; the rest is an ordered mapping from `icu_plurals` to
//! the strings that cross the bridge.

use fixed_decimal::{Decimal, FloatPrecision};
use icu_locale_core::Locale;
use icu_plurals::{PluralCategory, PluralRules, PluralRulesPreferences};

/// Which plural rule set a `PluralRules` object was constructed with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PluralKind {
    Cardinal,
    Ordinal,
}

impl PluralKind {
    /// The inverse of [`Self::parse`], kept so the test can assert the
    /// mapping is total rather than one-directional.
    #[cfg(test)]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cardinal => "cardinal",
            Self::Ordinal => "ordinal",
        }
    }

    /// Parse the wire value the shim sends. The shim has already rejected
    /// anything outside the enum with Node's own `RangeError`, so an unknown
    /// value here is a two-sided bug rather than a runtime condition.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "cardinal" => Some(Self::Cardinal),
            "ordinal" => Some(Self::Ordinal),
            _ => None,
        }
    }
}

/// The CLDR name of a plural category.
///
/// `PluralCategory` has no `Display` and no `as_str`, and the *string* is
/// what crosses the bridge — `select` returns `"one"`, not a tag. The order
/// of this match is irrelevant; [`plural_categories`] decides order.
fn category_name(category: PluralCategory) -> &'static str {
    match category {
        PluralCategory::Zero => "zero",
        PluralCategory::One => "one",
        PluralCategory::Two => "two",
        PluralCategory::Few => "few",
        PluralCategory::Many => "many",
        PluralCategory::Other => "other",
    }
}

/// Build the rule set for `locale`.
///
/// `locale` is a canonical BCP #47 tag; only the language subtag selects
/// plural data, which is why the shim resolves to the language before it
/// gets here. A tag ICU4X cannot parse — or a language with no CLDR data —
/// resolves to CLDR root, whose only category is `other`. That is the same
/// answer Node gives for a tag it has no data for, so it is a fallback
/// rather than an error path.
fn rules_for(locale: &str, kind: PluralKind) -> PluralRules {
    let parsed: Locale = locale.parse().unwrap_or(Locale::UNKNOWN);
    let preferences = PluralRulesPreferences::from(parsed);
    let built = match kind {
        PluralKind::Cardinal => PluralRules::try_new_cardinal(preferences),
        PluralKind::Ordinal => PluralRules::try_new_ordinal(preferences),
    };
    built.expect("icu_plurals ships baked data for the CLDR root locale")
}

/// Derive the plural operands from a JavaScript number.
///
/// # Why this is not `Decimal::try_from_f64(v, Magnitude(-3))`
///
/// ECMA-402 does not pass the double to the rules. It formats the value
/// with the rules object's own `NumberFormat` — which carries
/// `maximumFractionDigits: 3` — and derives `n`, `i`, `v` and `f` from
/// *that string*. So the rounding has to happen on the decimal the double
/// prints as, not on its exact binary value:
///
/// | input | exact binary value | rounded to 3 places | Node |
/// |---|---|---|---|
/// | `1.005` | `1.00499999999999989…` | `1.00` | `1.01` |
/// | `0.15` | `0.1499999999999999944…` | `0.15` | `0.2` |
///
/// `FloatPrecision::RoundTrip` is the shortest decimal representation that
/// prints back as the same double, so `1.005` becomes exactly `1.005` and
/// rounding *that* gives `1.005` — the same digits Node formats. Rounding
/// the binary value directly reproduces the `toFixed` column of the table
/// in the module docs, which is the failure this function exists to avoid.
///
/// `trim_end` then drops trailing zeros, because `v` counts *significant*
/// fraction digits: `1.500` is `v = 1`, not `v = 3`.
///
/// A non-finite value has no operands. Node answers `"other"` for `NaN` and
/// ±`Infinity` rather than throwing, so that is what `None` becomes.
fn plural_operands(value: f64) -> Option<Decimal> {
    if !value.is_finite() {
        return None;
    }
    let mut decimal = Decimal::try_from_f64(value, FloatPrecision::RoundTrip).ok()?;
    // `round` takes a *magnitude* (a power of ten), not a fraction-digit
    // count, so three fraction digits is `-3`.
    decimal.round(-3);
    decimal.trim_end();
    Some(decimal)
}

/// The CLDR plural category for `value` under `locale`'s rules.
///
/// Returns the category name, or `"other"` for a value with no operands.
pub fn plural_select(locale: &str, kind: PluralKind, value: f64) -> &'static str {
    match plural_operands(value) {
        Some(operands) => category_name(rules_for(locale, kind).category_for(&operands)),
        None => "other",
    }
}

/// The categories `locale` actually distinguishes, in CLDR declaration order.
///
/// This is **not** sorted, and it must not be: Node returns
/// `["one","two","few","other"]` for `en` ordinal but
/// `["one","few","many","other"]` for `ru` cardinal, which is the order the
/// locale's own rule list is written in. Sorting would match `en` by luck
/// and break every other locale. Measured across `en` / `ru` / `fr` / `ar` /
/// `lt` / `pl` / `cy` / `ja`, `PluralRules::categories` reproduces Node's
/// order exactly in all eight.
pub fn plural_categories(locale: &str, kind: PluralKind) -> Vec<&'static str> {
    rules_for(locale, kind)
        .categories()
        .map(category_name)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{plural_categories, plural_select, PluralKind};

    /// Every value here was measured on Node v24.16.0 with
    /// `new Intl.PluralRules("en-US").select(n)`. A restatement of the rule
    /// rather than a measurement would pass just as well and would be the
    /// thing that silently drifts when CLDR changes.
    const NODE_EN_SELECT: &[(&str, PluralKind, f64, &str)] = &[
        ("0", PluralKind::Cardinal, 0.0, "other"),
        ("1", PluralKind::Cardinal, 1.0, "one"),
        // `i` is the absolute integer part, so `-1` is `one` too.
        ("-1", PluralKind::Cardinal, -1.0, "one"),
        ("2", PluralKind::Cardinal, 2.0, "other"),
        ("1.5", PluralKind::Cardinal, 1.5, "other"),
        ("0.15", PluralKind::Cardinal, 0.15, "other"),
        // The two cases that separate "round the shortest decimal" from
        // "round the binary value". `1.0000000001` formats to `1` at three
        // fraction digits, so `v = 0` and it is `one`; `1.005` is exactly
        // `1.005`, so `v = 3` and it is `other`. Rounding the binary
        // values instead would make the first `other` (its exact value is
        // `0.99999999989…`) and the second `one`.
        ("1.0000000001", PluralKind::Cardinal, 1.0000000001, "one"),
        ("1.005", PluralKind::Cardinal, 1.005, "other"),
        ("11", PluralKind::Ordinal, 11.0, "other"),
        ("12", PluralKind::Ordinal, 12.0, "other"),
        ("13", PluralKind::Ordinal, 13.0, "other"),
        ("21", PluralKind::Ordinal, 21.0, "one"),
        ("22", PluralKind::Ordinal, 22.0, "two"),
        ("23", PluralKind::Ordinal, 23.0, "few"),
        // Every distinguished ordinal category needs `v = 0`.
        ("1.5", PluralKind::Ordinal, 1.5, "other"),
        ("2.5", PluralKind::Ordinal, 2.5, "other"),
    ];

    #[test]
    fn plural_selection_matches_node_for_english() {
        for (label, kind, value, expected) in NODE_EN_SELECT {
            assert_eq!(
                plural_select("en", *kind, *value),
                *expected,
                "select({label}) as {kind:?}",
            );
        }
    }

    #[test]
    fn a_non_finite_value_is_other_rather_than_an_error() {
        // Node answers `other` for `NaN` and both infinities. Throwing here
        // would turn a value a formatter has to handle into a crash.
        for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert_eq!(plural_select("en", PluralKind::Cardinal, value), "other");
        }
    }

    #[test]
    fn plural_categories_are_in_cldr_order_and_not_sorted() {
        // Node: `["one","two","few","other"]` for `en` ordinal and
        // `["one","few","many","other"]` for `ru` cardinal. Sorting would
        // match the first by luck and break the second, which is why this
        // asserts order rather than membership.
        assert_eq!(
            plural_categories("en", PluralKind::Ordinal),
            vec!["one", "two", "few", "other"]
        );
        assert_eq!(
            plural_categories("en", PluralKind::Cardinal),
            vec!["one", "other"]
        );
        assert_eq!(
            plural_categories("ru", PluralKind::Cardinal),
            vec!["one", "few", "many", "other"]
        );
        // A language with no distinct rules is `other` only — the same
        // answer root gives, and a case a "is the set non-empty" test
        // would have mistaken for missing data.
        assert_eq!(plural_categories("ja", PluralKind::Cardinal), vec!["other"]);
    }

    #[test]
    fn a_language_with_no_rules_falls_back_to_cldr_root() {
        // `xx` is a well-formed tag with no CLDR data. Node answers `other`
        // for it rather than throwing, and so does this: the fallback is
        // root's rule set, not a guess and not an error.
        assert_eq!(plural_select("xx", PluralKind::Cardinal, 1.0), "other");
        assert_eq!(plural_categories("xx", PluralKind::Cardinal), vec!["other"]);
        // Not a tag at all, which the shim would have rejected before it
        // got here. Named because a fallback that only covers well-formed
        // tags is not a fallback.
        assert_eq!(plural_select("!!", PluralKind::Cardinal, 1.0), "other");
    }

    #[test]
    fn plural_rules_are_not_english_rules() {
        // The point of moving to CLDR. English and French disagree about
        // `0` and `1.5` in both directions, so a table written for `en`
        // would be wrong for `fr` in a way no self-test would notice.
        assert_eq!(plural_select("en", PluralKind::Cardinal, 0.0), "other");
        assert_eq!(plural_select("fr", PluralKind::Cardinal, 0.0), "one");
        assert_eq!(plural_select("en", PluralKind::Cardinal, 1.5), "other");
        assert_eq!(plural_select("fr", PluralKind::Cardinal, 1.5), "one");
        // `ru` has a `many` category `en` does not have at all.
        assert_eq!(plural_select("ru", PluralKind::Cardinal, 5.0), "many");
    }

    #[test]
    fn an_unknown_plural_type_is_rejected_rather_than_guessed() {
        assert_eq!(PluralKind::parse("cardinal"), Some(PluralKind::Cardinal));
        assert_eq!(PluralKind::parse("ordinal"), Some(PluralKind::Ordinal));
        assert_eq!(PluralKind::parse(""), None);
        assert_eq!(PluralKind::parse("Cardinal"), None);
        assert_eq!(PluralKind::as_str(PluralKind::Cardinal), "cardinal");
    }
}
