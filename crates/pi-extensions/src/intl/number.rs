//! CLDR number formatting for `Intl.NumberFormat`.
//!
//! # What the libraries give and what this file still owns
//!
//! ICU4X 2.3 has no ECMA-402-shaped "number formatter", and the data it does
//! have is split across two crates: `icu_decimal` owns decimal and compact
//! notation, and `icu_experimental::dimension` owns currency, percent and
//! units. Everything locale-specific — the grouping separator, the decimal
//! separator, the digits of the numbering system, the currency symbol, the
//! compact `K` / `M` suffixes — comes from there and from nowhere else.
//!
//! What stays here is what a formatting crate cannot produce: ECMA-402's
//! *options*. `DecimalFormatterOptions` is `#[non_exhaustive]` and has exactly
//! one field, `grouping_strategy`, so `minimumFractionDigits`,
//! `maximumSignificantDigits`, `roundingMode` and the rest have to be applied
//! to the **number** before it reaches a formatter. That is
//! [`apply_digit_options`], and it is the reason this file exists at all.
//!
//! # The sign is applied here, not by the pattern
//!
//! Every formatter is handed the *magnitude* of the value and the sign is
//! prepended afterwards. That is not a stylistic choice:
//!
//! * `signDisplay` is an ECMA-402 option with five values and no counterpart
//!   in any of the formatters, so it has to be applied outside them anyway.
//! * CLDR's negative-currency pattern for `en` is `¤-#,##0.00`, which renders
//!   `$-1,234.50`. Node renders `-$1,234.50`, because V8 keeps the sign
//!   outside the currency affix. Formatting the magnitude and prepending is
//!   what makes the two agree, and it is why the sign never depends on which
//!   locale's pattern got selected.
//!
//! # `formatToParts` comes from `WriteWithParts`, not from string surgery
//!
//! A `FormattedDecimal` reports which byte range is the integer, the group
//! separator, the decimal point, the fraction and the sign. Those part names
//! are already ECMA-402's part names (`integer`, `group`, `decimal`,
//! `fraction`, `minusSign`, `plusSign`), so decimal and compact notation need
//! no mapping at all.
//!
//! The three style formatters do **not** implement `WriteWithParts` — they
//! compose an affix around a formatted number and return a plain `Writeable`.
//! For those, [`affix_split`] splits the rendered string at the formatted
//! number, which is contiguous inside the affix by construction. That split is
//! the one heuristic in this file; see [`currency_affix_split`] for its bound.

use std::fmt;

use fixed_decimal::{Decimal, FloatPrecision, Sign};
use icu_decimal::options::{DecimalFormatterOptions, GroupingStrategy};
use icu_decimal::preferences::DecimalFormatterPreferences;
use icu_decimal::provider::{DecimalDigitsV1, DecimalSymbolsV1};
use icu_decimal::{CompactDecimalFormatter, DecimalFormatter};
use icu_experimental::dimension::currency::formatter::{
    CurrencyFormatter, CurrencyFormatterPreferences,
};
use icu_experimental::dimension::currency::options::{CurrencyFormatterOptions, CurrencyUsage};
use icu_experimental::dimension::currency::CurrencyType;
use icu_experimental::dimension::percent::formatter::{
    PercentFormatter, PercentFormatterPreferences,
};
use icu_experimental::dimension::units::categorized_formatter::{
    CategorizedFormatter, CategorizedUnitsFormatterPreferences,
};
use icu_experimental::dimension::units::options::{UnitsFormatterOptions, Width};
use icu_experimental::measure::category::{
    CategorizedMeasureUnit, Duration, Length, Mass, MeasureUnitCategory, Volume,
};
use icu_locale_core::Locale;
use icu_plurals::provider::PluralsCardinalV1;
use icu_provider::prelude::{
    DataIdentifierBorrowed, DataLocale, DataMarker, DataMarkerAttributes, DataProvider,
    DataRequest, DataResponse,
};
use serde::Serialize;
use writeable::{Part, PartsWrite, Writeable};

/// The `style` an `Intl.NumberFormat` was constructed with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NumberStyle {
    Decimal,
    Percent,
    Currency,
    Unit,
}

impl NumberStyle {
    /// Parse the wire value the shim sends. The shim has already rejected
    /// anything outside the enum with Node's own `RangeError`, so an unknown
    /// value here is a two-sided bug, not a runtime condition.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "decimal" => Some(Self::Decimal),
            "percent" => Some(Self::Percent),
            "currency" => Some(Self::Currency),
            "unit" => Some(Self::Unit),
            _ => None,
        }
    }
}

/// The `notation` an `Intl.NumberFormat` was constructed with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Notation {
    Standard,
    Compact,
    Scientific,
}

impl Notation {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "standard" => Some(Self::Standard),
            "compact" => Some(Self::Compact),
            "scientific" => Some(Self::Scientific),
            _ => None,
        }
    }
}

/// ECMA-402's five `signDisplay` values. The same five exist on
/// `fixed_decimal::SignDisplay`, but the formatter never sees the sign, so the
/// decision is made here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignDisplay {
    Auto,
    Always,
    Never,
    ExceptZero,
    Negative,
}

impl SignDisplay {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "auto" => Some(Self::Auto),
            "always" => Some(Self::Always),
            "never" => Some(Self::Never),
            "exceptZero" => Some(Self::ExceptZero),
            "negative" => Some(Self::Negative),
            _ => None,
        }
    }
}

/// ECMA-402's `useGrouping`, reduced to the states a formatter takes.
/// `true` and `"always"` both mean group, `false` / `"false"` / `"never"` both
/// mean do not, and the shim has already collapsed those pairs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UseGrouping {
    Auto,
    Never,
    Min2,
    Always,
}

impl UseGrouping {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "auto" => Some(Self::Auto),
            "never" => Some(Self::Never),
            "min2" => Some(Self::Min2),
            "always" => Some(Self::Always),
            _ => None,
        }
    }
}

/// ECMA-402's `roundingPriority`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoundingPriority {
    Auto,
    MorePrecision,
    LessPrecision,
}

impl RoundingPriority {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "auto" => Some(Self::Auto),
            "morePrecision" => Some(Self::MorePrecision),
            "lessPrecision" => Some(Self::LessPrecision),
            _ => None,
        }
    }
}

/// ECMA-402's nine `roundingMode` values, which are exactly
/// `fixed_decimal::SignedRoundingMode`'s variants. The mapping is a rename,
/// not a translation, which is why no arm in it computes anything.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoundingMode {
    Ceil,
    Floor,
    Expand,
    Trunc,
    HalfCeil,
    HalfFloor,
    HalfTrunc,
    HalfExpand,
    HalfEven,
}

impl RoundingMode {
    pub fn parse(value: &str) -> Option<Self> {
        let mode = match value {
            "ceil" => Self::Ceil,
            "floor" => Self::Floor,
            "expand" => Self::Expand,
            "trunc" => Self::Trunc,
            "halfCeil" => Self::HalfCeil,
            "halfFloor" => Self::HalfFloor,
            "halfTrunc" => Self::HalfTrunc,
            "halfExpand" => Self::HalfExpand,
            "halfEven" => Self::HalfEven,
            _ => return None,
        };
        Some(mode)
    }

    /// The nine ECMA-402 modes map one-to-one onto `fixed_decimal`'s five
    /// signed variants plus its five unsigned ones. Four of the nine are
    /// "round toward" modes that only exist for signed values, and the other
    /// five are magnitude-relative — which is exactly the split
    /// `SignedRoundingMode::Unsigned` exists to express.
    fn to_fixed_decimal(self) -> fixed_decimal::SignedRoundingMode {
        use fixed_decimal::{SignedRoundingMode, UnsignedRoundingMode};
        match self {
            Self::Ceil => SignedRoundingMode::Ceil,
            Self::Floor => SignedRoundingMode::Floor,
            Self::HalfCeil => SignedRoundingMode::HalfCeil,
            Self::HalfFloor => SignedRoundingMode::HalfFloor,
            Self::Expand => SignedRoundingMode::Unsigned(UnsignedRoundingMode::Expand),
            Self::Trunc => SignedRoundingMode::Unsigned(UnsignedRoundingMode::Trunc),
            Self::HalfTrunc => SignedRoundingMode::Unsigned(UnsignedRoundingMode::HalfTrunc),
            Self::HalfExpand => SignedRoundingMode::Unsigned(UnsignedRoundingMode::HalfExpand),
            Self::HalfEven => SignedRoundingMode::Unsigned(UnsignedRoundingMode::HalfEven),
        }
    }

    /// The `roundingIncrement` values `fixed_decimal` can express directly.
    ///
    /// The crate's `RoundingIncrement` is a four-variant enum — multiples of
    /// 1, 2, 5 and 25 — while ECMA-402 allows fifteen values. The four are
    /// served by the library; the rest are [`NumberError::UnsupportedIncrement`]
    /// rather than an approximation, because "round to the next multiple of
    /// 500" is not the same operation as "round the third digit".
    fn to_increment(
        self,
        increment: u32,
    ) -> Result<Option<fixed_decimal::RoundingIncrement>, NumberError> {
        use fixed_decimal::RoundingIncrement;
        let mapped = match increment {
            1 => RoundingIncrement::MultiplesOf1,
            2 => RoundingIncrement::MultiplesOf2,
            5 => RoundingIncrement::MultiplesOf5,
            25 => RoundingIncrement::MultiplesOf25,
            _ => return Err(NumberError::UnsupportedIncrement),
        };
        Ok(Some(mapped))
    }
}

/// One element of a formatted number, shaped the way ECMA-402's
/// `formatToParts` shapes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NumberPart {
    /// The part type. ICU4X's part constants and the specification's are the
    /// same strings, so nothing maps this.
    #[serde(rename = "type")]
    pub r#type: &'static str,
    pub value: String,
}

/// Everything one `format()` call needs. The shim resolves the options — that
/// is ECMA-402's `SetNumberFormatDigitOptions` and its option *order*, both
/// observable through `resolvedOptions()` — and sends the result here, so this
/// type never has to know what order the specification reads them in.
#[derive(Debug, Clone)]
pub struct NumberFormatOptions {
    pub locale: String,
    pub style: NumberStyle,
    pub notation: Notation,
    pub sign_display: SignDisplay,
    pub use_grouping: UseGrouping,
    pub min_fraction_digits: u8,
    pub max_fraction_digits: u8,
    pub min_integer_digits: u8,
    pub min_significant_digits: Option<u8>,
    pub max_significant_digits: Option<u8>,
    pub rounding_mode: RoundingMode,
    pub rounding_increment: u32,
    pub rounding_priority: RoundingPriority,
    /// `true` when the shim resolved `trailingZeroDisplay` to `trimIfInteger`,
    /// the only non-default value and the only one that changes anything.
    pub trim_trailing_zeros: bool,
    /// The ISO 4217 code for `style: "currency"`.
    pub currency: Option<String>,
    /// The sanctioned unit identifier for `style: "unit"`.
    pub unit: Option<String>,
    /// `short` / `narrow` / `long`. Compact notation's `compactDisplay` and
    /// the unit formatter's `unitDisplay` share the vocabulary.
    pub display: String,
    /// `true` for `currencySign: "accounting"`, which writes a negative amount
    /// in parentheses instead of a minus sign. CLDR has the pattern for it
    /// (`(#,##0.00)`) but ICU4X's currency formatter exposes no way to select
    /// it, so the host applies the shape itself — see [`accounting`].
    pub currency_accounting: bool,
}

/// The parentheses `currencySign: "accounting"` puts around a negative amount.
const ACCOUNTING_OPEN: &str = "(";
/// The closing half of [`ACCOUNTING_OPEN`].
const ACCOUNTING_CLOSE: &str = ")";

/// A format request this host cannot serve from CLDR data.
///
/// Every variant is a *named* gap, not a failure: the shim turns it into the
/// same `intlUnsupported` error it raises for the other unimplemented `Intl`
/// surfaces, so an extension sees one consistent message instead of whatever
/// `DataError` happened to say.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NumberError {
    /// `notation: "scientific"`. No CLDR scientific formatter exists in any
    /// Rust crate; `fixed_decimal::ScientificDecimal` is a numeric type with
    /// no formatter behind it.
    ScientificNotation,
    /// A `style: "unit"` identifier `icu_experimental` exposes no
    /// constructor for. That crate ships sixteen `CategorizedMeasureUnit`
    /// constructors; ECMA-402 sanctions more than that.
    UnsupportedUnit,
    /// A currency identifier `CurrencyType` rejects — anything that is not
    /// three ASCII letters. The shim has already checked the shape, so this
    /// is a two-sided bug rather than user input.
    InvalidCurrency,
    /// A `roundingIncrement` outside the four `fixed_decimal` can express.
    /// ECMA-402 allows fifteen; `RoundingIncrement` is a four-variant enum.
    UnsupportedIncrement,
    /// The locale parsed but ICU4X has no data at all for it, not even root.
    /// Baked data always has root, so this is unreachable in practice and
    /// exists so a future provider swap cannot turn into a panic.
    NoData,
}

impl fmt::Display for NumberError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::ScientificNotation => {
                "Intl.NumberFormat.prototype.format with notation scientific"
            }
            Self::UnsupportedUnit => "Intl.NumberFormat with this unit",
            Self::UnsupportedIncrement => "Intl.NumberFormat with this roundingIncrement",
            Self::InvalidCurrency => "Intl.NumberFormat with this currency",
            Self::NoData => "Intl.NumberFormat for this locale",
        };
        f.write_str(message)
    }
}

impl std::error::Error for NumberError {}

// ---------------------------------------------------------------------------
// Parts capture
// ---------------------------------------------------------------------------

/// A `fmt::Write` that records where each part landed.
///
/// This is the same shape as `writeable`'s own test helper, minus the test: a
/// `Writeable` calls `with_part` around each region it writes, the regions
/// tile the output in order, and `(start, end)` pairs are enough to rebuild
/// the part list without re-parsing the string.
struct PartSink {
    text: String,
    /// The spans in *entry* order, so a parent always precedes its children.
    spans: Vec<(&'static str, usize, usize)>,
}

impl PartSink {
    fn new() -> Self {
        Self {
            text: String::new(),
            spans: Vec::new(),
        }
    }

    /// The spans as a flat, non-overlapping part list.
    ///
    /// ICU4X nests its regions and ECMA-402 does not: `FormattedUnsignedDecimal`
    /// wraps the whole integer in one `integer` part with a `group` part around
    /// each separator inside it, so the outer span's text *contains* the inner
    /// spans'. Handing those spans to an extension as parts would report the
    /// separators twice — `integer: "1,234"`, `group: ","` concatenates to
    /// `1,234,` — which is why the nesting has to be undone here rather than
    /// at every call site.
    ///
    /// The rule is the one the specification states: a part is a maximal run of
    /// one kind, so a parent's run stops at every child and resumes after it.
    fn into_parts(self) -> Vec<NumberPart> {
        let mut out = Vec::new();
        for index in 0..self.spans.len() {
            if is_nested(&self.spans, index) {
                continue;
            }
            self.push_flat(index, &mut out);
        }
        out
    }

    /// Emit `spans[index]` and everything inside it, splitting the parent
    /// around each child so no two emitted parts overlap.
    fn push_flat(&self, index: usize, out: &mut Vec<NumberPart>) {
        let (kind, start, end) = self.spans[index];
        let mut cursor = start;
        for child in index + 1..self.spans.len() {
            let (_, child_start, child_end) = self.spans[child];
            if child_start < cursor || child_end > end {
                continue;
            }
            // A grandchild is emitted by its own parent, so only the outermost
            // children are walked here.
            if is_nested_between(&self.spans, index, child) {
                continue;
            }
            if child_start > cursor {
                push_part(out, kind, &self.text[cursor..child_start]);
            }
            self.push_flat(child, out);
            cursor = child_end;
        }
        if cursor < end {
            push_part(out, kind, &self.text[cursor..end]);
        }
    }
}

fn push_part(out: &mut Vec<NumberPart>, kind: &'static str, value: &str) {
    if !value.is_empty() {
        out.push(NumberPart {
            r#type: kind,
            value: value.to_string(),
        });
    }
}

/// Whether `index` sits inside an earlier span, which is what makes a span a
/// child rather than a sibling.
fn is_nested(spans: &[(&'static str, usize, usize)], index: usize) -> bool {
    let (_, start, end) = spans[index];
    (0..index).any(|outer| {
        let (_, outer_start, outer_end) = spans[outer];
        outer_start <= start && end <= outer_end
    })
}

/// Whether span `index` sits inside a span opened after `parent` — that is,
/// whether walking `parent`'s direct children would reach it twice.
fn is_nested_between(spans: &[(&'static str, usize, usize)], parent: usize, index: usize) -> bool {
    let (_, start, end) = spans[index];
    let first = parent.saturating_add(1);
    (first..index).any(|outer| {
        let (_, outer_start, outer_end) = spans[outer];
        outer_start <= start && end <= outer_end
    })
}

impl fmt::Write for PartSink {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        self.text.push_str(s);
        Ok(())
    }
}

impl PartsWrite for PartSink {
    type SubPartsWrite = PartSink;

    /// Records a region *before* recursing into it.
    ///
    /// The obvious implementation — write, then push `(part, start, end)` —
    /// records the parts in the wrong order, because the regions nest: the
    /// integer part wraps the group separators inside it, so pushing on the
    /// way out puts `group` before the `integer` that contains it. Reserving
    /// the slot on the way in fixes the order: a parent's index is always lower
    /// than any child's, which is what [`PartSink::into_parts`] relies on.
    fn with_part(
        &mut self,
        part: Part,
        mut write: impl FnMut(&mut Self::SubPartsWrite) -> fmt::Result,
    ) -> fmt::Result {
        let start = self.text.len();
        let slot = self.spans.len();
        self.spans.push((part.value, start, start));
        write(self)?;
        let end = self.text.len();
        // An empty region carries no text, so a part for it would be a part
        // the extension could observe and not read. ICU4X emits one for the
        // sign of a positive number; the shim would then have to filter it,
        // and a filter is where this kind of bug lives.
        if end == start {
            self.spans.remove(slot);
        } else {
            self.spans[slot] = (part.value, start, end);
        }
        Ok(())
    }
}

/// Render a `Writeable` into marked parts.
///
/// `Writeable::write_to_parts` has a default body that forwards to
/// `write_to`, so a writeable without parts simply produces no spans. That is
/// the correct answer for the style formatters, which do not implement it.
fn parts_of(writeable: &impl Writeable) -> Vec<NumberPart> {
    let mut sink = PartSink::new();
    // A `Writeable` into a `String` cannot fail; a `fmt::Write` that returned
    // an error here would mean the sink lied about its own capacity.
    writeable
        .write_to_parts(&mut sink)
        .expect("writing into a String cannot fail");
    sink.into_parts()
}

fn text_of(writeable: &impl Writeable) -> String {
    writeable.write_to_string().into_owned()
}

// ---------------------------------------------------------------------------
// Locale, preferences and the plain decimal formatter
// ---------------------------------------------------------------------------

/// The locale, or CLDR root when the tag cannot be parsed.
///
/// Baked data always contains the root locale, so this is a fallback rather
/// than an error path: a locale with no CLDR data formats with root's
/// patterns, which is the honest answer for "we have no data for this
/// language", and it is what [`super::plural`] already does.
pub fn locale_of(tag: &str) -> Locale {
    tag.parse().unwrap_or(Locale::UNKNOWN)
}

fn decimal_preferences(locale: &Locale) -> DecimalFormatterPreferences {
    DecimalFormatterPreferences::from(honored_locale(locale))
}

fn grouping_strategy(grouping: UseGrouping) -> GroupingStrategy {
    match grouping {
        UseGrouping::Auto => GroupingStrategy::Auto,
        UseGrouping::Never => GroupingStrategy::Never,
        UseGrouping::Min2 => GroupingStrategy::Min2,
        UseGrouping::Always => GroupingStrategy::Always,
    }
}

fn currency_preferences(locale: &Locale) -> CurrencyFormatterPreferences {
    CurrencyFormatterPreferences::from(honored_locale(locale))
}

fn percent_preferences(locale: &Locale) -> PercentFormatterPreferences {
    PercentFormatterPreferences::from(honored_locale(locale))
}

fn unit_preferences(locale: &Locale) -> CategorizedUnitsFormatterPreferences {
    CategorizedUnitsFormatterPreferences::from(honored_locale(locale))
}

/// `DecimalFormatterOptions` is `#[non_exhaustive]`, which rules out a struct
/// expression *including* functional update syntax. `Default` plus an
/// assignment is the only construction a dependent crate gets, and it is why
/// `grouping_strategy` is the single field this function sets.
fn formatter_options(options: &NumberFormatOptions) -> DecimalFormatterOptions {
    let mut bag = DecimalFormatterOptions::default();
    bag.grouping_strategy = Some(grouping_strategy(options.use_grouping));
    bag
}

/// The plain decimal formatter for `options` — the one every style is built
/// on top of, and the one whose parts are the numeric ones.
fn decimal_formatter(
    options: &NumberFormatOptions,
    locale: &Locale,
) -> Result<DecimalFormatter, NumberError> {
    DecimalFormatter::try_new(decimal_preferences(locale), formatter_options(options))
        .map_err(|_| NumberError::NoData)
}

// ---------------------------------------------------------------------------
// The digit-option pipeline
// ---------------------------------------------------------------------------

/// Whether the digit options select the significant-digit path.
///
/// `roundingPriority: "auto"` is significant when `mnsd` or `mxsd` is present
/// and nothing else. `minimumIntegerDigits` is *not* one of them: it is a
/// floor applied after whichever rounding ran, and treating it as a switch
/// would round `1` at twenty-one significant digits and answer
/// `1.00000000000000000000`. It joins the significant path only when a
/// significant option is already there, which is where the shim's
/// `roundingPriority` default puts it.
fn uses_significant_digits(options: &NumberFormatOptions) -> bool {
    options.min_significant_digits.is_some() || options.max_significant_digits.is_some()
}

/// Fraction digits a rounding kept, for the `roundingPriority` comparison.
///
/// `magnitude_range` is the span of exponents that survive the rounding, so a
/// negative end is the number of fraction digits and a non-negative end is an
/// integer.
fn fraction_digits_of(decimal: &Decimal) -> i32 {
    let range: std::ops::RangeInclusive<i16> = decimal.absolute.magnitude_range();
    i32::from(*range.end().min(&0))
}

/// Significant digits a rounding kept, the tie-break for the same comparison.
fn significant_digits_of(decimal: &Decimal) -> i32 {
    let range: std::ops::RangeInclusive<i16> = decimal.absolute.magnitude_range();
    i32::from(*range.end() - *range.start())
}

/// Round to the fraction-digit options.
///
/// The order is the whole of this function. `round_with_mode` *widens* the
/// value's magnitude range to the rounding position — `1234.5` rounded to three
/// fraction digits becomes `1234.500` with a range of `-3..=3` — so the trim
/// and the pad have to follow it. Trimming first would be undone by the
/// rounding; padding without trimming first would render `1.500` where the
/// specification says `1.50`.
fn round_to_fraction_digits(
    decimal: &mut Decimal,
    options: &NumberFormatOptions,
) -> Result<(), NumberError> {
    let position = -(options.max_fraction_digits as i16);
    let mode = options.rounding_mode.to_fixed_decimal();
    match RoundingMode::HalfExpand.to_increment(options.rounding_increment)? {
        // The mode is the caller's, not the one whose `to_increment` was used;
        // only the increment is read from that call.
        Some(increment) => decimal.round_with_mode_and_increment(position, mode, increment),
        None => decimal.round_with_mode(position, mode),
    }
    let minimum = -(options.min_fraction_digits as i16);
    if minimum == 0 {
        // `trailingZeroDisplay: "auto"` drops the fraction digits nobody asked
        // for, which is why `format(1.5)` is `1.5` and not `1.500` at the
        // default `maximumFractionDigits: 3`. `trimIfInteger` keeps them while
        // the value is not an integer, which is the only difference between the
        // two settings that anything can observe.
        if options.trim_trailing_zeros {
            decimal.absolute.trim_end_if_integer();
        } else {
            decimal.absolute.trim_end();
        }
        return Ok(());
    }
    // Down to nothing, then back up to the floor: the two operations in this
    // order leave exactly `minimum` fraction digits however many the rounding
    // happened to produce.
    decimal.absolute.trim_end();
    decimal.absolute.pad_end(minimum);
    Ok(())
}

/// Round to the significant-digit options.
///
/// Significant digits are *relative*, and `fixed_decimal` rounds at an
/// absolute magnitude, so the magnitude has to come from the value: the
/// significant-digit count is measured down from the leading digit, which is
/// `nonzero_magnitude_start`. Rounding at `maximum - 1` instead — which is
/// what the same code reads like when the units are forgotten — rounds at
/// tens, and `format(1)` at two significant digits answers `0`.
fn round_to_significant_digits(decimal: &mut Decimal, options: &NumberFormatOptions) {
    let maximum = options.max_significant_digits.unwrap_or(21) as i16;
    let minimum = options.min_significant_digits.unwrap_or(1) as i16;
    if minimum > maximum {
        // ECMA-402 rejects this combination in the shim. The early return is
        // unreachable and exists so the arithmetic below cannot panic if it
        // ever becomes reachable.
        return;
    }
    if decimal.is_zero() {
        // Zero has no leading digit to measure the significant digits down
        // from, and the specification counts them as the *minimum*: `0` at a
        // minimum of three is `0.00`. Rounding from a leading zero instead
        // would answer the twenty digits a maximum of twenty-one asks for,
        // every one of them a zero.
        decimal.absolute.pad_end(-(minimum - 1));
        return;
    }
    let leading = decimal.absolute.nonzero_magnitude_start();
    let position = leading - (maximum - 1);
    decimal.round_with_mode(position, options.rounding_mode.to_fixed_decimal());
    // `round_with_mode` widens the magnitude range to the rounding position,
    // so a value shorter than the maximum comes back padded: `1` at three
    // significant digits is `1.00` unless the zeros are dropped again. The
    // drop is a trim rather than a round, because the rounding already
    // happened — and it stops at the floor, which is measured from the same
    // leading digit, so a minimum of three keeps `0.00` and `1.50`.
    let floor = leading - (minimum - 1);
    if position < floor {
        decimal.absolute.trim_end();
    }
    if decimal.absolute.magnitude_range().end() > &floor {
        decimal.absolute.pad_end(floor);
    }
}

/// Apply every digit option.
///
/// `roundingPriority` is what makes this a choice rather than a sequence:
/// `auto` picks one strategy, and `morePrecision` / `lessPrecision` compute
/// both and keep the one with more or fewer digits. Computing both and
/// comparing is the only way to get that right, so this does.
fn apply_digit_options(
    value: Decimal,
    options: &NumberFormatOptions,
) -> Result<Decimal, NumberError> {
    let priority = options.rounding_priority;
    let significant = match priority {
        RoundingPriority::Auto => uses_significant_digits(options),
        RoundingPriority::MorePrecision | RoundingPriority::LessPrecision => true,
    };
    if !significant {
        let mut decimal = value;
        round_to_fraction_digits(&mut decimal, options)?;
        return Ok(decimal);
    }
    let mut by_significant = value.clone();
    round_to_significant_digits(&mut by_significant, options);
    if priority == RoundingPriority::Auto {
        return Ok(by_significant);
    }
    let mut by_fraction = value;
    round_to_fraction_digits(&mut by_fraction, options)?;
    // More fraction digits wins; equal fraction digits are broken by more
    // significant digits, which is the order the specification states.
    let significant_is_more = (
        fraction_digits_of(&by_significant),
        significant_digits_of(&by_significant),
    ) > (
        fraction_digits_of(&by_fraction),
        significant_digits_of(&by_fraction),
    );
    let keep_significant = match priority {
        RoundingPriority::MorePrecision => significant_is_more,
        RoundingPriority::LessPrecision => !significant_is_more,
        RoundingPriority::Auto => unreachable!("`auto` returned above"),
    };
    Ok(if keep_significant {
        by_significant
    } else {
        by_fraction
    })
}

// ---------------------------------------------------------------------------
// Affix composition
// ---------------------------------------------------------------------------

/// The two pieces of text a style formatter wrapped around the number.
struct AffixSplit<'a> {
    before: &'a str,
    after: &'a str,
}

/// Split a style affix into its literal and its identifier.
///
/// CLDR puts the currency symbol, the unit name and the compact token on
/// either side of the number depending on the locale — `en` writes `$1,234.50`
/// and `de` writes `1.234,50 $` — and always separates the two with a space
/// (U+0020, U+00A0 or U+202F depending on the locale and the width). So the
/// identifier is the run with no whitespace and no digit in it: the longest
/// such prefix when the identifier leads, everything after the last such
/// character when it trails. A currency symbol containing whitespace would
/// break the rule and no CLDR symbol does.
/// A trailing affix whose identifier is a phrase rather than a token.
///
/// `currencyDisplay: "name"` is the only case: an ISO code, a currency symbol,
/// a unit abbreviation and a compact token are all one word with no space in
/// it, so "the last word is the identifier" answers them. A localized name is
/// not — `US dollars` is two — and splitting it would report the space as part
/// of the literal and the last word as the currency, which is the right answer
/// to the wrong question.
fn affix_identifier(affix: &str, leading: bool, phrase: bool) -> (String, String) {
    if phrase && !leading {
        // A name affix is a literal, a phrase, and possibly another literal.
        // The two runs are peeled from the ends, because a pattern's literal
        // is written next to the number and a trailing one is the pattern's
        // own trailing literal: ` US dollars ` gives `US dollars` and the two
        // spaces, where the single-word rule would answer `dollars` and
        // ` US `.
        let start = affix
            .char_indices()
            .find(|(_, c)| !is_affix_literal(*c))
            .map_or(affix.len(), |(index, _)| index);
        let end = affix
            .char_indices()
            .rfind(|(_, c)| !is_affix_literal(*c))
            .map_or(0, |(index, c)| index + c.len_utf8());
        if end <= start {
            // Nothing between the two literal runs: the affix is a literal.
            return (affix.to_string(), String::new());
        }
        // Returned in the same order as the arm below: the literal first, then
        // the identifier, which is how [`style_affix`] destructures a trailing
        // affix.
        return (
            format!("{}{}", &affix[..start], &affix[end..]),
            affix[start..end].to_string(),
        );
    }
    let split = if leading {
        affix.find(is_affix_literal).unwrap_or(affix.len())
    } else {
        affix
            .char_indices()
            .rev()
            .find(|(_, c)| is_affix_literal(*c))
            .map_or(0, |(index, c)| index + c.len_utf8())
    };
    let (identifier, gap) = (affix[..split].to_string(), affix[split..].to_string());
    if !identifier.is_empty() {
        return (identifier, gap);
    }
    // An affix that is a literal at both ends — `‎%‎`, which is what
    // `icu_experimental`'s percent formatter writes for `ar` — has an empty
    // identifier under the one-sided rule. The other end is the right guess:
    // the parts still add up to the string, and an extension that reads only
    // `format()` sees no difference, while one that walks the parts gets the
    // mark and the sign apart instead of a single `literal` holding both.
    if leading {
        let end = affix
            .char_indices()
            .rfind(|(_, c)| is_affix_literal(*c))
            .map_or(0, |(index, c)| index + c.len_utf8());
        (affix[end..].to_string(), affix[..end].to_string())
    } else {
        let start = affix
            .char_indices()
            .find(|(_, c)| !is_affix_literal(*c))
            .map_or(affix.len(), |(index, _)| index);
        (affix[..start].to_string(), affix[start..].to_string())
    }
}

/// Whether an affix character belongs to the literal rather than the
/// identifier.
///
/// Whitespace and digits are the obvious cases. The bidi controls are the
/// less obvious one: CLDR writes an RLM in front of the currency symbol for
/// every right-to-left locale, and Node reports that mark as a `literal` part
/// of its own rather than as the first character of the `currency` — so a
/// predicate that stops at whitespace alone folds it into the identifier and
/// the parts stop adding up to the string.
fn is_affix_literal(c: char) -> bool {
    c.is_whitespace() || c.is_numeric() || is_bidi_control(c)
}

/// The parts a style affix contributes, split around the number.
struct StyleAffix {
    /// Parts that precede the number, in document order.
    before: Vec<NumberPart>,
    /// Parts that follow it, in document order.
    after: Vec<NumberPart>,
}

/// Whether the style's identifier is a phrase rather than a single token.
///
/// Only `currencyDisplay: "name"` writes one: a symbol, an ISO code, a unit
/// abbreviation and a compact token never contain a space, so the split rule
/// in [`affix_identifier`] treats them uniformly, and a localized name is the
/// one identifier where that is wrong.
fn name_display(options: &NumberFormatOptions) -> bool {
    options.style == NumberStyle::Currency && options.display == "name"
}

/// Where a style affix puts its identifier, which is what decides the order.
///
/// A currency affix can also carry a trailing literal after its identifier —
/// CLDR has both `¤#,##0.00` and `¤#,##0.00 ¤` — so the leading arm keeps
/// `after` whole instead of splitting it, which would invent a second
/// `currency` part out of a literal.
fn style_affix(split: &AffixSplit<'_>, kind: &'static str, phrase: bool) -> StyleAffix {
    if split.before.is_empty() {
        let (gap, identifier) = affix_identifier(split.after, false, phrase);
        StyleAffix {
            before: Vec::new(),
            after: literal(&gap)
                .into_iter()
                .chain(typed(kind, &identifier))
                .collect(),
        }
    } else {
        let (identifier, gap) = affix_identifier(split.before, true, phrase);
        StyleAffix {
            before: typed(kind, &identifier)
                .into_iter()
                .chain(literal(&gap))
                .collect(),
            after: literal(split.after).into_iter().collect(),
        }
    }
}

/// The digits [`PROBE`] is written with, in its own order.
///
/// The mapping is positional, not `glyph - '0'`: the probe reads `1,0,2,3,4,
/// 5,6,7,8,9` out of its own rendering, because the first group of
/// `1023456789` is one digit long. Treating that as `0`–`9` would make every
/// parsed number come back with its digits permuted, which is silent — a
/// `1.2` reads back as `0.2` and the fallback below blames the wrong thing.
const PROBE: &str = "1023456789";

/// The locale's decimal and grouping separators, and its ten digit glyphs.
///
/// The separators come from the symbols payload rather than out of a probe
/// rendering, because a probe cannot produce both: an integer has no decimal
/// point, and a rendering that had one would have to guess the probe's
/// fraction. Guessing from "the last separator wins" is the trap here — in
/// `de-DE` the last separator of `1.234,5` is the decimal one, but in
/// `en-US` the last separator of `1,234.5` is too only by accident, and a
/// currency rendering ends in an affix that contains neither.
///
/// The glyphs are still read out of a rendering, because CLDR lists a
/// numbering system's name and not the characters it writes: rendering
/// [`PROBE`] and dropping the group separators yields the ten glyphs in the
/// order [`PROBE`] spells them.
fn locale_characters(formatter: &DecimalFormatter, locale: &Locale) -> LocaleCharacters {
    let probe = Decimal::try_from_str(PROBE).unwrap_or_else(|_| zero());
    let glyphs: Vec<char> = text_of(&formatter.format(&probe))
        .chars()
        .filter(|c: &char| c.is_numeric())
        .collect();
    let (decimal, grouping) = separators(locale);
    LocaleCharacters {
        decimal,
        grouping,
        glyphs,
    }
}

/// What a locale's own symbols are: two separators and ten digit glyphs.
struct LocaleCharacters {
    /// The character between the integer and fraction parts.
    decimal: char,
    /// The character between groups of the integer part.
    grouping: char,
    /// The ten glyphs, indexed by the digit of [`PROBE`] they write.
    glyphs: Vec<char>,
}

impl LocaleCharacters {
    /// Whether a character can be part of the number itself.
    fn is_number(&self, c: char) -> bool {
        c.is_numeric() || c == self.decimal || c == self.grouping
    }

    /// The ASCII digit a glyph writes, or the character itself when it is one.
    fn ascii(&self, c: char) -> char {
        match self.glyphs.iter().position(|glyph| *glyph == c) {
            Some(index) => PROBE.as_bytes()[index] as char,
            None => c,
        }
    }
}

/// Split `full` at its number: everything that is a digit or one of the
/// locale's separators, maximal run.
///
/// The digit run is what distinguishes the number from an affix in every case
/// where the two cannot be compared directly — a non-finite value has no
/// number to compare against, and a compact rendering rescales the value
/// before it is rendered. CLDR's affixes contain no digits, so the run cannot
/// run past the end of the number.
fn digit_split<'a>(full: &'a str, characters: &LocaleCharacters) -> Option<AffixSplit<'a>> {
    let start = full.find(|c| characters.is_number(c))?;
    let end = full[start..]
        .char_indices()
        .find(|(_, c)| !characters.is_number(*c))
        .map_or(full.len(), |(index, _)| start + index);
    Some(AffixSplit {
        before: &full[..start],
        after: &full[end..],
    })
}

/// Read a rendered number back into a decimal, undoing the locale's symbols.
///
/// `Decimal::try_from_str` takes ASCII digits and CLDR's Arabic-Indic and
/// Devanagari ones are not ASCII, so the locale's ten digits are mapped back
/// to `0`–`9` on the way in. Only the decimal separator splits the text; the
/// grouping one is dropped, because a `Decimal` is written without it.
fn parse_locale_number(text: &str, characters: &LocaleCharacters) -> Option<Decimal> {
    let point = text.find(characters.decimal);
    let (integer, fraction) = match point {
        Some(index) => (
            &text[..index],
            Some(&text[index + characters.decimal.len_utf8()..]),
        ),
        None => (text, None),
    };
    let mut normalized = String::with_capacity(text.len());
    normalized.extend(
        integer
            .chars()
            .filter(|c: &char| *c != characters.grouping)
            .map(|c| characters.ascii(c)),
    );
    if let Some(fraction) = fraction {
        normalized.push('.');
        normalized.extend(fraction.chars().map(|c| characters.ascii(c)));
    }
    Decimal::try_from_str(&normalized).ok()
}

fn literal(value: &str) -> Option<NumberPart> {
    if value.is_empty() {
        return None;
    }
    Some(NumberPart {
        r#type: "literal",
        value: value.to_string(),
    })
}

/// The fallback for a rendering whose affix could not be located.
///
/// One part, one kind, and the concatenation is exactly the string the
/// formatter produced — so an extension that only reads `format()` is
/// unaffected, and one that reads parts sees one part rather than parts that
/// do not add up.
fn whole(value: String) -> Vec<NumberPart> {
    vec![NumberPart {
        r#type: "literal",
        value,
    }]
}

fn typed(kind: &'static str, value: &str) -> Option<NumberPart> {
    if value.is_empty() {
        return None;
    }
    Some(NumberPart {
        r#type: kind,
        value: value.to_string(),
    })
}

// ---------------------------------------------------------------------------
// Style rendering
// ---------------------------------------------------------------------------

/// The width a style formatter should use, from `display` / `compactDisplay`
/// / `unitDisplay`. An unrecognised value is `short`, which is what the shim
/// resolved it to before sending it.
/// `UnitsFormatterOptions` is `#[non_exhaustive]` too, so it is built the same
/// way [`formatter_options`] builds its bag.
fn unit_options(width: Width) -> UnitsFormatterOptions {
    let mut bag = UnitsFormatterOptions::default();
    bag.width = width;
    bag
}

/// The width a display option names.
///
/// `currencyDisplay` spells its narrow value `"narrowSymbol"` and the other
/// two options spell theirs `"narrow"`, so both are accepted: the option is
/// the caller's, and a shim that renamed it would be inventing a vocabulary
/// the specification does not have.
fn width_of(display: &str) -> Width {
    match display {
        "narrow" | "narrowSymbol" => Width::Narrow,
        "long" => Width::Long,
        _ => Width::Short,
    }
}

fn render_number(
    options: &NumberFormatOptions,
    locale: &Locale,
    value: &Decimal,
) -> Result<Vec<NumberPart>, NumberError> {
    let preferences = decimal_preferences(locale);
    let compact_preferences =
        icu_decimal::preferences::CompactDecimalFormatterPreferences::from(honored_locale(locale));
    let bag = formatter_options(options);
    match options.notation {
        Notation::Standard => {
            let formatter =
                DecimalFormatter::try_new(preferences, bag).map_err(|_| NumberError::NoData)?;
            let parts = parts_of(&formatter.format(value));
            Ok(parts)
        }
        Notation::Compact => {
            // `compactDisplay` is the same vocabulary as `unitDisplay`, so the
            // two share one width mapping rather than each inventing one.
            let compact_options: icu_decimal::options::CompactDecimalFormatterOptions = bag.into();
            let formatter = if width_of(&options.display) == Width::Long {
                CompactDecimalFormatter::try_new_long(compact_preferences, compact_options)
            } else {
                CompactDecimalFormatter::try_new_short(compact_preferences, compact_options)
            }
            .map_err(|_| NumberError::NoData)?;
            let full = text_of(&formatter.format(value));
            Ok(compact_parts(
                &full,
                &decimal_formatter(options, locale)?,
                locale,
            ))
        }
        // Rejected in `number_format` before any formatter is built.
        Notation::Scientific => Err(NumberError::ScientificNotation),
    }
}

/// The parts of a compact rendering.
///
/// `CompactDecimalFormatter` is the one formatter in the tree that does not
/// report parts: its `Writeable` interpolates the pattern's literal around an
/// inner formatted decimal, and a pattern writeable forwards its parts only if
/// the element it interpolates reports them — so the parts are dropped one
/// level above the only place that could have produced them.
///
/// The number is therefore read back out of the rendering and re-rendered
/// through the plain formatter, which does report parts. The re-rendering is
/// verified against the text it was read from, and a mismatch falls back to a
/// single literal: a compact pattern that broke the assumptions above would
/// then cost an extension its parts, not a correct `format()`.
fn compact_parts(full: &str, plain: &DecimalFormatter, locale: &Locale) -> Vec<NumberPart> {
    let characters = locale_characters(plain, locale);
    let Some(split) = digit_split(full, &characters) else {
        return whole(full.to_string());
    };
    let number = &full[split.before.len()..full.len() - split.after.len()];
    let Some(decimal) = parse_locale_number(number, &characters) else {
        return whole(full.to_string());
    };
    let rendered = plain.format(&decimal);
    if text_of(&rendered) != number {
        return whole(full.to_string());
    }
    let affix = style_affix(&split, "compact", false);
    affix
        .before
        .into_iter()
        .chain(parts_of(&rendered))
        .chain(affix.after)
        .collect()
}

/// Render `style: "unit"` for one category.
///
/// The category is a type parameter because `CategorizedFormatter` is: the
/// crate's `CategorizedMeasureUnit<T>` names the data marker, so the sixteen
/// unit constructors each instantiate a different `C` and cannot be returned
/// from one function. The `match` in [`unit_of`] is what fans them back out.
fn render_unit_of<C>(
    preferences: CategorizedUnitsFormatterPreferences,
    unit: CategorizedMeasureUnit<C>,
    width: Width,
    value: &Decimal,
) -> Result<String, NumberError>
where
    C: MeasureUnitCategory,
    icu_experimental::provider::Baked: icu_provider::DataProvider<C::DataMarkerCore>,
{
    let formatter = CategorizedFormatter::<C>::try_new_core(preferences, unit, unit_options(width))
        .map_err(|_| NumberError::UnsupportedUnit)?;
    Ok(text_of(&formatter.format_fixed_decimal(value)))
}

/// Map a sanctioned unit identifier to the one constructor that exists for it.
///
/// `icu_experimental` 0.6 exposes fourteen `CategorizedMeasureUnit`
/// constructors and no way to name a unit by its CLDR id, so each of them
/// formats as *its own* symbol and nothing else: `Length::meter()` renders
/// `m` for every length, and there is no constructor that renders `km`. The
/// table is therefore the fourteen identifiers those constructors stand for
/// and nothing else — mapping `kilometer` onto `Length::meter()` would answer
/// `5 m` to a caller who asked for kilometres, which is a number in the wrong
/// unit rather than an error, and the harder kind of wrong to see.
///
/// Every other sanctioned identifier is [`NumberError::UnsupportedUnit`].
fn render_unit(
    options: &NumberFormatOptions,
    locale: &Locale,
    value: &Decimal,
) -> Result<String, NumberError> {
    let preferences = unit_preferences(locale);
    let width = width_of(&options.display);
    let name = options.unit.as_deref().unwrap_or("");
    // Each arm is a distinct monomorphisation, which is the price of the
    // crate's typed unit constructors: the category is a type parameter
    // because it names the data marker the formatter looks the unit up in.
    match name {
        "meter" => render_unit_of(preferences, Length::meter(), width, value),
        "gram" => render_unit_of(preferences, Mass::gram(), width, value),
        "kilogram" => render_unit_of(preferences, Mass::kilogram(), width, value),
        "liter" => render_unit_of(preferences, Volume::liter(), width, value),
        "millisecond" => render_unit_of(preferences, Duration::millisecond(), width, value),
        "microsecond" => render_unit_of(preferences, Duration::microsecond(), width, value),
        "nanosecond" => render_unit_of(preferences, Duration::nanosecond(), width, value),
        "second" => render_unit_of(preferences, Duration::second(), width, value),
        "minute" => render_unit_of(preferences, Duration::minute(), width, value),
        "hour" => render_unit_of(preferences, Duration::hour(), width, value),
        "day" => render_unit_of(preferences, Duration::day(), width, value),
        // `week`, `month` and `year` have constructors too and are
        // deliberately absent: CLDR files them as *outliers* and
        // `CategorizedMeasureUnit<Duration>` looks its data up in the core
        // marker, so the lookup is a data error rather than a symbol.
        _ => Err(NumberError::UnsupportedUnit),
    }
}

/// Render `style: "currency"` and the parts that describe it.
fn render_currency(
    options: &NumberFormatOptions,
    locale: &Locale,
    value: &Decimal,
) -> Result<(String, &'static str), NumberError> {
    let code = options.currency.as_deref().unwrap_or("");
    // `CurrencyType` is lower-case by construction; the ISO code the caller
    // passed is upper-case, and the shim has already checked its shape.
    let currency = CurrencyType::try_from_str(&code.to_ascii_lowercase())
        .map_err(|_| NumberError::InvalidCurrency)?;
    let preferences = currency_preferences(locale);
    let mut bag = CurrencyFormatterOptions::default();
    bag.usage = CurrencyUsage::Standard;
    let compact = options.notation == Notation::Compact;
    let display = options.display.as_str();
    // The eight constructors are the cross product of four widths and two
    // notations; writing them out is clearer than a nested match that would
    // have to name the same types twice.
    // Each arm formats immediately rather than returning the formatter:
    // `CurrencyFormatter<V>` is generic over the inner decimal formatter, so
    // the standard and compact arms are different types and a `match` cannot
    // hold both. Rendering inside the arm is the smaller fix than boxing.
    let render = match (compact, display) {
        (false, "code") => {
            CurrencyFormatter::<DecimalFormatter>::try_new_code(preferences, currency, bag)
                .map(|f| text_of(&f.format_fixed_decimal(value)))
        }
        (false, "name") => {
            CurrencyFormatter::<DecimalFormatter>::try_new_name(preferences, currency)
                .map(|f| text_of(&f.format_fixed_decimal(value)))
        }
        (false, display) if width_of(display) == Width::Narrow => {
            CurrencyFormatter::<DecimalFormatter>::try_new_symbol_narrow(preferences, currency, bag)
                .map(|f| text_of(&f.format_fixed_decimal(value)))
        }
        (false, _) => {
            CurrencyFormatter::<DecimalFormatter>::try_new_symbol(preferences, currency, bag)
                .map(|f| text_of(&f.format_fixed_decimal(value)))
        }
        (true, "code") => CurrencyFormatter::<CompactDecimalFormatter>::try_new_compact_code(
            preferences,
            currency,
            bag,
        )
        .map(|f| text_of(&f.format_fixed_decimal(value))),
        (true, "name") => CurrencyFormatter::<CompactDecimalFormatter>::try_new_compact_name(
            preferences,
            currency,
        )
        .map(|f| text_of(&f.format_fixed_decimal(value))),
        (true, display) if width_of(display) == Width::Narrow => CurrencyFormatter::<
            CompactDecimalFormatter,
        >::try_new_compact_symbol_narrow(
            preferences, currency, bag
        )
        .map(|f| text_of(&f.format_fixed_decimal(value))),
        (true, _) => CurrencyFormatter::<CompactDecimalFormatter>::try_new_compact_symbol(
            preferences,
            currency,
            bag,
        )
        .map(|f| text_of(&f.format_fixed_decimal(value))),
    };
    let rendered = render.map_err(|_| NumberError::NoData)?;
    Ok((rendered, "currency"))
}

// ---------------------------------------------------------------------------
// The entry point
// ---------------------------------------------------------------------------

/// The magnitude of `value` as an exact decimal.
///
/// `FloatPrecision::RoundTrip` is the shortest decimal that prints back as the
/// same double, which is what `ToIntlMathematicalValue` produces for a
/// JavaScript number and therefore what the rest of the pipeline has to see.
/// Rounding the exact binary value instead reproduces the `toFixed` column of
/// the table on [`super::plural::plural_operands`] — `1.005` would become
/// `1.00` where Node answers `1.01`.
fn zero() -> Decimal {
    Decimal::from(0u32)
}

fn magnitude(value: f64) -> Decimal {
    if !value.is_finite() {
        // The infinity and `NaN` spellings are the formatter's; the digit
        // pipeline never sees a non-finite value, so a zero is the right
        // stand-in here and the real answer comes from the style below.
        return zero();
    }
    // The sign is kept through the rounding and stripped at the end of
    // [`magnitude_with_digits`], because `ceil` and `floor` are defined
    // against the signed value: `ceil` of `-0.0001` is `-0`, which a rounding
    // of the absolute value cannot express.
    Decimal::try_from_f64(value, FloatPrecision::RoundTrip).unwrap_or_else(|_| zero())
}

/// The numbering system a locale formats in, as CLDR names it.
///
/// `DecimalFormatter` resolves this internally and never reports it, but
/// `resolvedOptions().numberingSystem` is an observable string and a locale
/// whose default is not `latn` — every Arabic and Indic one — would otherwise
/// be told it formats in digits it does not use. The resolution is the
/// formatter's own: the `-u-nu-` the tag asked for when ICU4X has digits for
/// it, and the locale's own system otherwise. Asking the wrong question shows
/// up in both directions — `en-US-u-nu-arab` formats in Arabic-Indic digits, and
/// `en-US-u-nu-bogus` formats in Latin ones despite naming a system.
pub fn numbering_system(locale: &Locale) -> String {
    symbols(locale).map_or_else(|| "latn".to_string(), |symbols| symbols.numsys)
}

/// The locale's decimal and grouping separators, as CLDR data has them.
///
/// The payload is asked for with the same numbering system
/// `DecimalFormatter` resolved, because the two differ whenever `-u-nu-`
/// names one: `ar-EG` writes a decimal point as U+066B in Arabic-Indic
/// digits and as `.` in Latin ones, and reading the wrong one puts every part
/// boundary in the wrong place.
fn separators(locale: &Locale) -> (char, char) {
    symbols(locale).map_or(('.', ','), |symbols| (symbols.decimal, symbols.grouping))
}

/// What a locale's decimal symbols say, read out of CLDR.
struct LocaleSymbols {
    /// The numbering system the payload was loaded for.
    numsys: String,
    /// The character between the integer and fraction parts.
    decimal: char,
    /// The character between groups of the integer part.
    grouping: char,
    /// What a locale writes before a negative sign.
    minus_prefix: Option<String>,
    /// What a locale writes after a negative sign.
    minus_suffix: Option<String>,
    /// What a locale writes before a positive sign.
    plus_prefix: Option<String>,
    /// What a locale writes after a positive sign.
    plus_suffix: Option<String>,
}

/// The symbols for a locale, under the numbering system it resolves to.
///
/// The two halves come from different payloads because CLDR stores them
/// separately: `DecimalDigitsV1` is keyed by numbering system alone, so it is
/// what answers "which system does this tag resolve to", while
/// `DecimalSymbolsV1` is keyed by locale, so it is what answers "which
/// separators and sign affixes go with them". A payload that does not load is
/// retried bare, which is what answers a system ICU4X has no digits for.
///
/// A locale the host does not know loads nothing at all, and that is the
/// answer rather than an error: `xx-YY` resolves to `en-US` in Node, extension
/// and all, so `xx-YY-u-nu-arab` reports and formats as `latn`.
fn symbols(locale: &Locale) -> Option<LocaleSymbols> {
    let data_locale: DataLocale = locale.into();
    // A bare load, and it is the gate rather than a fallback: it is how "does
    // this host have data for this language" is answered. `DecimalSymbolsV1`
    // is keyed by locale alone, so a `-u-nu-` cannot reach it — that is
    // ICU4X's shape, and it is why `en-US-u-nu-arab` writes Arabic-Indic
    // digits in Latin separators here and in Arabic ones in Node.
    let response = load::<DecimalSymbolsV1>(&data_locale, None)?;
    let locale = if has_own_data(&data_locale) {
        locale.clone()
    } else {
        without_extensions(locale)
    };
    let strings = &response.payload.get().strings;
    let affix = |value: &str| (!value.is_empty()).then(|| value.to_string());
    Some(LocaleSymbols {
        numsys: resolved_numbering_system(&data_locale, &locale, strings.numsys()),
        decimal: first_char(strings.decimal_separator()),
        grouping: first_char(strings.grouping_separator()),
        minus_prefix: affix(strings.minus_sign_prefix()),
        minus_suffix: affix(strings.minus_sign_suffix()),
        plus_prefix: affix(strings.plus_sign_prefix()),
        plus_suffix: affix(strings.plus_sign_suffix()),
    })
}

/// The locale a formatter is built from, with an extension it cannot honor
/// taken off.
///
/// A language the host has no data for is one Node resolves to its fallback
/// and then reports as that fallback, extension and all: `xx-YY-u-nu-arab` is
/// `en-US` there. Formatting it in Arabic-Indic digits would be the host
/// answering a request for a language it has nothing for by guessing at the
/// one extension that does not need language data.
fn honored_locale(locale: &Locale) -> Locale {
    let data_locale: DataLocale = locale.into();
    if has_own_data(&data_locale) {
        return locale.clone();
    }
    without_extensions(locale)
}

/// The tag with its Unicode extension taken off.
fn without_extensions(locale: &Locale) -> Locale {
    let mut stripped = locale.clone();
    stripped.extensions.unicode = icu_locale_core::extensions::unicode::Unicode::default();
    stripped
}

/// Whether the host has its own data for this language, or only a fallback.
///
/// The baked provider walks the fallback chain itself, so asking it for `xx`
/// succeeds and answers with root's data: a successful load says nothing about
/// the language. The locale it landed on is what tells the two apart — `en-US`
/// resolves to `en` and is still English, `xx-YY` resolves to `und` and is not
/// `xx`.
///
/// Plural rules are the marker asked, not symbols, because the symbols data is
/// deduplicated: `en` writes root's separators in root's numbering system, so
/// its entry was never generated and asking about symbols answers `und` for
/// English. Every language CLDR has plural rules for is a language the host
/// formats, which is the question being asked.
fn has_own_data(data_locale: &DataLocale) -> bool {
    <icu_plurals::provider::Baked as DataProvider<PluralsCardinalV1>>::load(
        &icu_plurals::provider::Baked,
        DataRequest {
            id: DataIdentifierBorrowed::for_locale(data_locale),
            ..Default::default()
        },
    )
    .is_ok_and(|response| {
        response
            .metadata
            .locale
            .as_ref()
            .is_none_or(|resolved| resolved.language == data_locale.language)
    })
}

/// The `-u-nu-` a tag asked for, as CLDR spells it.
fn requested_numbering_system(locale: &Locale) -> Option<String> {
    locale
        .extensions
        .unicode
        .keywords
        .get(
            &"nu"
                .parse::<icu_locale_core::extensions::unicode::Key>()
                .expect("a valid key"),
        )
        .and_then(|value| value.clone().into_iter().next())
        .map(|subtag| subtag.to_string())
}

/// Which numbering system the tag resolves to, and why the locale's own
/// answer is not always it.
///
/// The tag's `-u-nu-` wins when `DecimalDigitsV1` has digits under it, because
/// that is the payload `DecimalFormatter` writes the number with; otherwise the
/// locale's default stands. `bogus` is a well-formed subtag that names no
/// numbering system, so it parses as attributes and then fails to load, which
/// is the whole reason this asks the data instead of echoing the tag.
fn resolved_numbering_system(data_locale: &DataLocale, locale: &Locale, fallback: &str) -> String {
    let Some(attributes) = requested_numbering_system(locale)
        .and_then(|tag| DataMarkerAttributes::try_from_string(tag).ok())
    else {
        return fallback.to_string();
    };
    if load::<DecimalDigitsV1>(data_locale, Some(&attributes)).is_some() {
        attributes.to_string()
    } else {
        fallback.to_string()
    }
}

/// One baked lookup, with the attribute string joined to the locale.
fn load<M>(
    data_locale: &DataLocale,
    attributes: Option<&DataMarkerAttributes>,
) -> Option<DataResponse<M>>
where
    M: DataMarker + 'static,
    icu_decimal::provider::Baked: DataProvider<M>,
{
    let id = match attributes {
        Some(attributes) => {
            DataIdentifierBorrowed::for_marker_attributes_and_locale(attributes, data_locale)
        }
        None => DataIdentifierBorrowed::for_locale(data_locale),
    };
    <icu_decimal::provider::Baked as DataProvider<M>>::load(
        &icu_decimal::provider::Baked,
        DataRequest {
            id,
            ..Default::default()
        },
    )
    .ok()
}

/// The first character of a one-or-two-character CLDR symbol.
fn first_char(symbol: &str) -> char {
    symbol.chars().next().unwrap_or('.')
}

/// The fraction digits a currency formats with when the caller named none.
///
/// ISO 4217's exponent, not a constant: `JPY` formats `¥1,235` and `UYW`
/// formats `UYW 1,234.5000`, so a shim that answered `2` for both would be
/// wrong for every currency that is not the one the corpus happens to use.
///
/// It is read back out of a rendering rather than looked up, because
/// `CurrencyEssentials` carries the patterns and not the exponent: the
/// currency formatter already applied the right one when it rendered, and
/// counting the digits it produced is the only way to see it.
pub fn currency_fraction_digits(
    options: &NumberFormatOptions,
    locale: &Locale,
) -> Result<u8, NumberError> {
    let plain = decimal_formatter(options, locale)?;
    let characters = locale_characters(&plain, locale);
    let (full, _) = render_currency(options, locale, &Decimal::from(0u32))?;
    let point = full
        .find(characters.decimal)
        .map(|index| index + characters.decimal.len_utf8());
    // Counted up to the first non-digit: the affix that follows the number
    // contains a space and a symbol, so counting to the end of the string
    // would count the currency code's digits in `UYW 0.0000`.
    Ok(point.map_or(0, |start| {
        full[start..]
            .chars()
            .take_while(char::is_ascii_digit)
            .count() as u8
    }))
}

/// A locale's two sign glyphs, each split into affix and sign.
///
/// CLDR writes a sign as up to three pieces — a prefix, the sign itself and a
/// suffix — and in a right-to-left locale the prefix is a directional mark
/// rather than punctuation: `ar` writes U+061C before its minus. Node reports
/// that mark as a `literal` of its own, and so does this: a `minusSign` part
/// whose value is `"؜-"` would be one part where the specification says there
/// are two, and an extension that highlights literals would highlight the
/// sign.
struct SignGlyphs {
    minus: SignGlyph,
    plus: SignGlyph,
}

/// One sign, with the affixes the locale puts around it.
struct SignGlyph {
    before: Option<String>,
    sign: String,
    after: Option<String>,
}

impl SignGlyph {
    /// The parts a sign of this shape contributes, outermost first.
    fn parts(&self, kind: &'static str) -> Vec<NumberPart> {
        self.before
            .as_deref()
            .and_then(literal)
            .into_iter()
            .chain(typed(kind, &self.sign))
            .chain(self.after.as_deref().and_then(literal))
            .collect()
    }
}

/// The locale's minus and plus glyphs, as the parts they would have.
///
/// The glyph is read back out of a `DecimalFormatter` rather than written
/// down, because it is CLDR data: `fr` uses U+2212 and `en` uses ASCII `-`.
/// Formatting zero with each sign and taking the first part is the cheapest
/// way to ask the data the only question there is. The affixes come from the
/// symbols payload, which is where CLDR keeps them, and the two are joined by
/// removing the affixes from the rendered glyph — a rendering that disagreed
/// with its own symbols would be a formatter bug, and dropping an unmatched
/// affix is better than emitting it twice.
fn sign_glyphs(options: &NumberFormatOptions, locale: &Locale) -> Result<SignGlyphs, NumberError> {
    let formatter = decimal_formatter(options, locale)?;
    let symbols = symbols(locale);
    let rendered = |sign: Sign| {
        parts_of(&formatter.format(&Decimal::from(0u32).with_sign(sign)))
            .into_iter()
            .next()
            .map(|part| part.value)
            .unwrap_or_default()
    };
    // The affixes are only stripped when they are a *strict* affix of what was
    // rendered. A locale with no affix at all stores its sign in the prefix
    // field — `en`'s symbols carry `minus_sign_prefix: "-"` and an empty sign —
    // so an equality test is the difference between "the mark goes before the
    // minus" and "there is no mark at all". Stripping is undone if it would
    // leave nothing behind, which is the same test seen from the other side.
    let split = |sign: Sign, prefix: Option<&str>, suffix: Option<&str>| {
        let text = rendered(sign);
        let mut sign_text = text.clone();
        let mut before = None;
        let mut after = None;
        for (affix, slot) in [(prefix, &mut before), (suffix, &mut after)] {
            let Some(affix) = affix.filter(|affix| !affix.is_empty() && *affix != text) else {
                continue;
            };
            if let Some(rest) = sign_text.strip_prefix(affix) {
                sign_text = rest.to_string();
                *slot = Some(affix.to_string());
            } else if let Some(rest) = sign_text.strip_suffix(affix) {
                sign_text = rest.to_string();
                *slot = Some(affix.to_string());
            }
        }
        if sign_text.is_empty() {
            return SignGlyph {
                before: None,
                sign: text,
                after: None,
            };
        }
        // A directional mark is not part of a sign: `ar-EG` writes U+061C
        // around its minus, Node reports it as a `literal` of its own, and a
        // `minusSign` whose value is `"؜-"` would be one part where the
        // specification says there are two. The symbols payload does not
        // always separate them — for `ar` the prefix field holds the whole
        // glyph — so the marks are peeled here, where the glyph is in hand.
        while let Some(mark) = leading_bidi_mark(&sign_text) {
            before = Some(format!("{mark}{}", before.unwrap_or_default()));
            sign_text = sign_text[mark.len_utf8()..].to_string();
        }
        while let Some(mark) = trailing_bidi_mark(&sign_text) {
            after = Some(format!("{}{mark}", after.unwrap_or_default()));
            sign_text.truncate(sign_text.len() - mark.len_utf8());
        }
        SignGlyph {
            before,
            sign: sign_text,
            after,
        }
    };
    Ok(SignGlyphs {
        minus: split(
            Sign::Negative,
            symbols.as_ref().and_then(|s| s.minus_prefix.as_deref()),
            symbols.as_ref().and_then(|s| s.minus_suffix.as_deref()),
        ),
        plus: split(
            Sign::Positive,
            symbols.as_ref().and_then(|s| s.plus_prefix.as_deref()),
            symbols.as_ref().and_then(|s| s.plus_suffix.as_deref()),
        ),
    })
}

/// Which sign, if any, the rounded value gets under `signDisplay`.
///
/// `zero` is the *rounded* magnitude, not the input, and that is the whole
/// point: `format(1e-7)` under `exceptZero` is `"0"` because one thousandth of
/// a percent is nothing, and a sign decided on the input would answer `"+0"`.
/// It is also why `negative` drops the sign on `-0` while `auto` keeps it —
/// `auto` asks whether the input was negative, and the other two ask whether
/// what will be printed is.
///
/// `NaN` is signed only by `always`, which is the one display that has no
/// "unless" in it: every other value of the option answers `"NaN"`.
fn sign_part(
    sign_display: SignDisplay,
    value: f64,
    zero: bool,
    glyphs: &SignGlyphs,
) -> Vec<NumberPart> {
    let nan = value.is_nan();
    let negative = value.is_sign_negative();
    let (kind, glyph) = match sign_display {
        SignDisplay::Never => return Vec::new(),
        SignDisplay::Always => {
            if negative {
                ("minusSign", &glyphs.minus)
            } else {
                ("plusSign", &glyphs.plus)
            }
        }
        SignDisplay::Auto if !negative => return Vec::new(),
        SignDisplay::Auto => ("minusSign", &glyphs.minus),
        SignDisplay::Negative if negative && !zero => ("minusSign", &glyphs.minus),
        SignDisplay::Negative => return Vec::new(),
        SignDisplay::ExceptZero if zero => return Vec::new(),
        SignDisplay::ExceptZero if negative => ("minusSign", &glyphs.minus),
        SignDisplay::ExceptZero => ("plusSign", &glyphs.plus),
    };
    if nan && sign_display != SignDisplay::Always {
        return Vec::new();
    }
    glyph.parts(kind)
}

/// Format `value` and return the ECMA-402 parts.
///
/// The pipeline is the one the specification describes, in the order it
/// describes it: scale, round, render the *notation*, then wrap the style's
/// affix around it. Keeping the notation inside and the style outside is what
/// makes `style: "percent", notation: "compact"` come out as `1.2M%` rather
/// than as a compact number with a percent sign somewhere else — and it is
/// why the two concerns are two functions here instead of one.
pub fn number_format(
    options: &NumberFormatOptions,
    value: f64,
) -> Result<Vec<NumberPart>, NumberError> {
    if options.notation == Notation::Scientific {
        return Err(NumberError::ScientificNotation);
    }
    if !value.is_finite() {
        return non_finite(options, value);
    }
    let locale = locale_of(&options.locale);
    let body = magnitude_with_digits(options, value)?;
    let numeric = render_number(options, &locale, &body)?;
    let parts = wrap_style(options, &locale, numeric)?;
    let glyphs = sign_glyphs(options, &locale)?;
    let sign = sign_part(options.sign_display, value, body.is_zero(), &glyphs);
    let out = assemble(options, &sign, parts);
    Ok(out)
}

/// Join a sign and a body into the parts `formatToParts` reports.
///
/// `currencySign: "accounting"` is the one place where the sign and the body
/// are not merely adjacent: a negative amount loses its minus sign and gains a
/// pair of parentheses, and the literals go where the sign was rather than
/// around the affixes — `($1,234.50)`, not `$(1,234.50)`. The closing
/// parenthesis is the last part, after a bidi mark the locale writes at the
/// end of the pattern.
fn assemble(
    options: &NumberFormatOptions,
    sign: &[NumberPart],
    mut body: Vec<NumberPart>,
) -> Vec<NumberPart> {
    let negative = sign.iter().any(|part| part.r#type == "minusSign");
    if !options.currency_accounting || options.style != NumberStyle::Currency || !negative {
        return sign.iter().cloned().chain(body).collect();
    }
    let mut out: Vec<NumberPart> = sign
        .iter()
        .filter(|part| part.r#type != "minusSign")
        .cloned()
        .collect();
    if !out.is_empty() {
        // The minus sign is between the mark and the number in a
        // right-to-left locale, so the opening parenthesis goes before both.
        out[0] = NumberPart {
            r#type: "literal",
            value: format!("{ACCOUNTING_OPEN}{}", out[0].value),
        };
    } else {
        out.push(literal(ACCOUNTING_OPEN).expect("a non-empty literal"));
    }
    out.append(&mut body);
    out.push(literal(ACCOUNTING_CLOSE).expect("a non-empty literal"));
    out
}

/// The magnitude of `value` after the digit options, as an exact decimal.
fn magnitude_with_digits(
    options: &NumberFormatOptions,
    value: f64,
) -> Result<Decimal, NumberError> {
    // The style's own scaling happens before the digit options, because
    // `maximumFractionDigits` counts the digits the caller sees: a percent of
    // `0.1505` at one fraction digit is `15.1%`, not `15%`.
    let mut decimal = magnitude(value);
    if options.style == NumberStyle::Percent {
        decimal.multiply_pow10(2);
        // `multiply_pow10` shifts the digits and leaves the leading zero of
        // `0.15` in place as a digit of its own, so the value prints as `015`
        // with a magnitude one higher than it has digits. The formatter would
        // render that zero, and the grouping would then be measured from the
        // wrong magnitude.
        decimal.absolute.trim_start();
    }
    let mut rounded = apply_digit_options(decimal, options)?;
    // `minimumIntegerDigits` is a floor on the integer part, applied to
    // whichever rounding ran: `0` is `00` and `1` is `01`, and neither is a
    // rounding the digit options above could have made.
    rounded
        .absolute
        .pad_start(options.min_integer_digits as i16);
    if rounded.is_zero() {
        // ECMA-402 keeps negative zero: `format(-0.001)` at two fraction
        // digits is `-0.00`, not `0.00`.
        rounded = rounded.with_sign(if value.is_sign_negative() {
            Sign::Negative
        } else {
            Sign::None
        });
    }
    // The formatter sees the magnitude; the sign is applied by the caller of
    // this function. See the module docs for why.
    Ok(rounded.with_sign(Sign::None))
}

/// The number a style formatter is given when the real one is not a number.
///
/// Any single-magnitude value would do; `7` is chosen because it is one
/// character, cannot be confused with a currency code, and formats ungrouped
/// at every grouping setting.
fn sentinel() -> Decimal {
    Decimal::from(7u32)
}

/// Wrap the style's affix around the number the notation rendered.
///
/// The affix is probed with a sentinel number rather than read off the real
/// rendering, because the style formatter renders the number *itself* — with
/// its own notation, its own digit options, and for `currency` a fraction
/// digit count that comes from ISO 4217 rather than from the caller. Locating
/// that number and discarding it is what leaves exactly the affix, and it is
/// the same reason [`non_finite`] can reuse this: a value with no number to
/// format still has a style around it.
fn wrap_style(
    options: &NumberFormatOptions,
    locale: &Locale,
    numeric: Vec<NumberPart>,
) -> Result<Vec<NumberPart>, NumberError> {
    if options.style == NumberStyle::Decimal {
        return Ok(numeric);
    }
    let characters = locale_characters(&decimal_formatter(options, locale)?, locale);
    let full = match options.style {
        NumberStyle::Percent => percent_text(options, locale, &sentinel())?,
        NumberStyle::Currency => render_currency(options, locale, &sentinel())?.0,
        NumberStyle::Unit => render_unit(options, locale, &sentinel())?,
        NumberStyle::Decimal => return Ok(numeric),
    };
    let Some(split) = digit_split(&full, &characters) else {
        return Ok(whole(full));
    };
    // `percentSign` is the part name for a percent sign under standard
    // notation and `unit` under compact notation — measured on Node, and not
    // something to guess: the compact path composes the sign as a unit.
    let kind = match options.style {
        NumberStyle::Percent if options.notation == Notation::Compact => "unit",
        NumberStyle::Percent => "percentSign",
        NumberStyle::Currency => "currency",
        _ => "unit",
    };
    let affix = style_affix(&split, kind, name_display(options));
    Ok(affix
        .before
        .into_iter()
        .chain(numeric)
        .chain(affix.after)
        .collect())
}

/// Render `style: "percent"` as text, for the affix probe.
fn percent_text(
    options: &NumberFormatOptions,
    locale: &Locale,
    value: &Decimal,
) -> Result<String, NumberError> {
    let formatter = PercentFormatter::try_new_with_decimal_formatter(
        percent_preferences(locale),
        decimal_formatter(options, locale)?,
        Default::default(),
    )
    .map_err(|_| NumberError::NoData)?;
    Ok(text_of(&formatter.format(value)))
}

/// `NaN` and the infinities, which never reach the digit pipeline.
///
/// The symbols are not CLDR lookups because no ICU4X crate carries them:
/// `DecimalSymbolsStrs` has the separators, the affixes and the numbering
/// system, and nothing else. `∞` is the value CLDR gives every locale whose
/// decimal data ICU4X ships, and `NaN` is what ECMA-402 mandates for every
/// locale but the handful — `ar`, `ru`, `fa`, `my` and their neighbours — that
/// CLDR translates.
///
/// The style's affix still applies, which is why this probes the formatter with
/// a sentinel number and then replaces it: `-$∞` needs the currency symbol on
/// the *left* of the infinity even though CLDR's own negative-currency pattern
/// would have put it on the right.
fn non_finite(options: &NumberFormatOptions, value: f64) -> Result<Vec<NumberPart>, NumberError> {
    let locale = locale_of(&options.locale);
    let marker = NumberPart {
        r#type: if value.is_nan() { "nan" } else { "infinity" },
        value: if value.is_nan() { "NaN" } else { "\u{221e}" }.to_string(),
    };
    let parts = wrap_style(options, &locale, vec![marker])?;
    let glyphs = sign_glyphs(options, &locale)?;
    // Infinity is not zero, however it is displayed, so `exceptZero` signs it.
    let sign = sign_part(options.sign_display, value, false, &glyphs);
    Ok(assemble(options, &sign, parts))
}

/// The directional mark at the front of a sign glyph, if there is one.
fn leading_bidi_mark(glyph: &str) -> Option<char> {
    glyph.chars().next().filter(|c| is_bidi_control(*c))
}

/// The directional mark at the end of a sign glyph, if there is one.
fn trailing_bidi_mark(glyph: &str) -> Option<char> {
    glyph.chars().next_back().filter(|c| is_bidi_control(*c))
}

/// Whether a character only affects the direction of the text around it.
fn is_bidi_control(c: char) -> bool {
    matches!(
        c,
        '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
    )
}

/// Every unit identifier ECMA-402 sanctions, from the specification's
/// "Sanctioned Unit Identifiers" table plus its compound `per` forms.
///
/// Measured rather than restated: the list is what `Intl.NumberFormat` accepts
/// a `unit` option as, and an identifier outside it is a `RangeError` in Node
/// where one inside it is data the host may or may not have. Owning it here
/// rather than in the shim is what lets the host answer both questions — is
/// this identifier real, and can this host render it — without the shim
/// carrying a copy of either list.
pub const SANCTIONED_UNITS: &[&str] = &[
    "acre",
    "bit",
    "bit-per-second",
    "byte",
    "byte-per-second",
    "celsius",
    "centimeter",
    "day",
    "degree",
    "degree-per-second",
    "fahrenheit",
    "fluid-ounce",
    "foot",
    "gallon",
    "gigabit",
    "gigabyte",
    "gram",
    "hectare",
    "hour",
    "inch",
    "kilobit",
    "kilobyte",
    "kilogram",
    "kilometer",
    "kilometer-per-hour",
    "kilometer-per-liter",
    "liter",
    "liter-per-kilometer",
    "megabit",
    "megabyte",
    "meter",
    "meter-per-second",
    "microsecond",
    "mile",
    "mile-per-hour",
    "mile-scandinavian",
    "milliliter",
    "millimeter",
    "millisecond",
    "minute",
    "month",
    "nanosecond",
    "ounce",
    "percent",
    "percent-per-year",
    "petabyte",
    "pound",
    "second",
    "stone",
    "terabit",
    "terabyte",
    "week",
    "yard",
    "year",
];

#[cfg(test)]
mod tests {
    use super::{
        currency_fraction_digits, locale_of, number_format, numbering_system, render_unit,
        sentinel, symbols, Notation, NumberError, NumberFormatOptions, NumberStyle, RoundingMode,
        RoundingPriority, SignDisplay, UseGrouping, SANCTIONED_UNITS,
    };

    /// The resolved options for `new Intl.NumberFormat("en-US")` with no
    /// options object, which is the case every Node measurement below was
    /// taken with.
    fn en_defaults() -> NumberFormatOptions {
        NumberFormatOptions {
            locale: "en-US".to_string(),
            style: NumberStyle::Decimal,
            notation: Notation::Standard,
            sign_display: SignDisplay::Auto,
            use_grouping: UseGrouping::Auto,
            min_fraction_digits: 0,
            max_fraction_digits: 3,
            min_integer_digits: 1,
            min_significant_digits: None,
            max_significant_digits: None,
            rounding_mode: RoundingMode::HalfExpand,
            rounding_increment: 1,
            rounding_priority: RoundingPriority::Auto,
            trim_trailing_zeros: false,
            currency: None,
            unit: None,
            display: "short".to_string(),
            currency_accounting: false,
        }
    }

    /// The formatted text, which is what `format()` returns.
    fn text(options: &NumberFormatOptions, value: f64) -> String {
        number_format(options, value)
            .expect("this case is supported")
            .iter()
            .map(|part| part.value.as_str())
            .collect()
    }

    /// `"type:value"`, which is how the probe records a part list.
    fn parts(options: &NumberFormatOptions, value: f64) -> String {
        number_format(options, value)
            .expect("this case is supported")
            .iter()
            .map(|part| format!("{}:{}", part.r#type, part.value))
            .collect::<Vec<_>>()
            .join("|")
    }

    /// Every value in the left column was measured on Node v24.16.0 with
    /// `new Intl.NumberFormat("en-US").format(n)`. A restatement of the
    /// rounding rule rather than a measurement would pass just as well and
    /// would be the thing that drifts when CLDR changes.
    #[test]
    fn decimal_defaults_match_node() {
        let options = en_defaults();
        for (value, expected) in [
            (0.0, "0"),
            (-0.0, "-0"),
            (1.0, "1"),
            (1.5, "1.5"),
            (2.675, "2.675"),
            (1.115, "1.115"),
            (8.835, "8.835"),
            (1234.5, "1,234.5"),
            (1_234_567.0, "1,234,567"),
            (1e21, "1,000,000,000,000,000,000,000"),
            (1.2345678e21, "1,234,567,800,000,000,000,000"),
            (f64::NAN, "NaN"),
            (f64::INFINITY, "\u{221e}"),
            (f64::NEG_INFINITY, "-\u{221e}"),
        ] {
            assert_eq!(text(&options, value), expected, "format({value})");
        }
    }

    #[test]
    fn decimal_parts_match_node() {
        let options = en_defaults();
        assert_eq!(
            parts(&options, 1234.5),
            "minusSign:-|integer:1|group:,|integer:234|decimal:.|fraction:5"
                .replace("minusSign:-|", "")
        );
        assert_eq!(
            parts(&options, -1234.5),
            "minusSign:-|integer:1|group:,|integer:234|decimal:.|fraction:5"
        );
        assert_eq!(parts(&options, 1e21), "integer:1|group:,|integer:000|group:,|integer:000|group:,|integer:000|group:,|integer:000|group:,|integer:000|group:,|integer:000|group:,|integer:000");
        assert_eq!(parts(&options, f64::NAN), "nan:NaN");
        assert_eq!(
            parts(&options, f64::NEG_INFINITY),
            "minusSign:-|infinity:\u{221e}"
        );
    }

    /// The three locales the probe pins. `fr` separates with U+202F, which is
    /// what CLDR moved to and is the single character an English-shaped
    /// implementation gets wrong.
    #[test]
    fn other_locales_use_their_own_separators() {
        let mut fr = en_defaults();
        fr.locale = "fr".to_string();
        assert_eq!(text(&fr, 1234.5), "1\u{202f}234,5");
        let mut de = en_defaults();
        de.locale = "de-DE".to_string();
        assert_eq!(text(&de, 1234.5), "1.234,5");
        let mut sr = en_defaults();
        sr.locale = "sr-latn-rs".to_string();
        assert_eq!(text(&sr, 1234.5), "1.234,5");
    }

    /// A `-u-nu-` is one question with three answers, and getting any one of
    /// them wrong still formats correctly — it only reports a numbering system
    /// the digits are not written in.
    #[test]
    fn a_numbering_system_extension_is_resolved_or_ignored() {
        // Asked for and available: reported, and the digits follow.
        assert_eq!(numbering_system(&locale_of("en-US-u-nu-arab")), "arab");
        assert_eq!(numbering_system(&locale_of("en-US-u-nu-thai")), "thai");
        let mut arab = en_defaults();
        arab.locale = "en-US-u-nu-arab".to_string();
        assert_eq!(text(&arab, 1234.5), "\u{661},\u{662}\u{663}\u{664}.\u{665}");
        // Asked for and *not* available: `bogus` is a well-formed subtag, so
        // the only way to know is to ask the data. Echoing the tag back would
        // report a system nothing is written in.
        assert_eq!(numbering_system(&locale_of("en-US-u-nu-bogus")), "latn");
        // Asked for on a language the host has no data for at all: Node
        // resolves `xx-YY-u-nu-arab` to `en-US`, extension and all.
        assert_eq!(numbering_system(&locale_of("xx-YY-u-nu-arab")), "latn");
        let mut unknown = en_defaults();
        unknown.locale = "xx-YY-u-nu-arab".to_string();
        assert_eq!(text(&unknown, 1234.5), "1,234.5");
        // Not asked for: the locale's own, which is not always `latn`.
        assert_eq!(numbering_system(&locale_of("ar-EG")), "arab");
        assert_eq!(numbering_system(&locale_of("en-US")), "latn");
    }

    #[test]
    fn minimum_fraction_digits_pads_and_disables_the_trim() {
        let mut options = en_defaults();
        options.min_fraction_digits = 2;
        assert_eq!(text(&options, 1.5), "1.50");
        assert_eq!(text(&options, 1234.5), "1,234.50");
        assert_eq!(parts(&options, 0.15), "integer:0|decimal:.|fraction:15");
    }

    #[test]
    fn grouping_can_be_turned_off() {
        let mut options = en_defaults();
        options.use_grouping = UseGrouping::Never;
        assert_eq!(text(&options, 1234567.0), "1234567");
    }

    #[test]
    fn min2_groups_only_from_five_digits() {
        let mut options = en_defaults();
        options.use_grouping = UseGrouping::Min2;
        // The first group needs two digits in front of it, so `1234.5` has
        // none and the seven-figure value keeps all of its groups.
        assert_eq!(text(&options, 1234.5), "1234.5");
        assert_eq!(
            text(&options, 1.2345678e21),
            "1,234,567,800,000,000,000,000"
        );
        assert_eq!(text(&options, 1e21), "1,000,000,000,000,000,000,000");
    }

    #[test]
    fn sign_display_always_forces_a_plus() {
        let mut options = en_defaults();
        options.sign_display = SignDisplay::Always;
        assert_eq!(text(&options, 0.0), "+0");
        assert_eq!(text(&options, 1.0), "+1");
        assert_eq!(text(&options, -1.0), "-1");
    }

    #[test]
    fn percent_scales_by_a_hundred_then_rounds() {
        let mut options = en_defaults();
        options.style = NumberStyle::Percent;
        options.max_fraction_digits = 0;
        assert_eq!(text(&options, 1.0), "100%");
        assert_eq!(text(&options, 1.5), "150%");
        assert_eq!(text(&options, -0.15), "-15%");
        assert_eq!(text(&options, 10000.0), "1,000,000%");
        assert_eq!(parts(&options, 0.0), "integer:0|percentSign:%");
        assert_eq!(
            parts(&options, f64::NEG_INFINITY),
            "minusSign:-|infinity:\u{221e}|percentSign:%"
        );
    }

    #[test]
    fn currency_renders_the_symbol_outside_the_sign() {
        let mut options = en_defaults();
        options.style = NumberStyle::Currency;
        options.min_fraction_digits = 2;
        options.max_fraction_digits = 2;
        options.currency = Some("USD".to_string());
        assert_eq!(text(&options, 1.0), "$1.00");
        assert_eq!(text(&options, -1234.5), "-$1,234.50");
        assert_eq!(
            parts(&options, -1234.5),
            "minusSign:-|currency:$|integer:1|group:,|integer:234|decimal:.|fraction:50"
        );
        assert_eq!(
            parts(&options, f64::NEG_INFINITY),
            "minusSign:-|currency:$|infinity:\u{221e}"
        );
        assert_eq!(text(&options, -0.0), "-$0.00");
    }

    /// `currencySign: "accounting"` moves the parentheses outside the affixes.
    ///
    /// CLDR has the pattern and ICU4X exposes no way to select it, so the
    /// host applies the shape itself: the minus sign is dropped, an opening
    /// parenthesis goes where it was, and the closing one goes last.
    #[test]
    fn accounting_brackets_a_negative_amount_instead_of_signing_it() {
        let mut options = en_defaults();
        options.style = NumberStyle::Currency;
        options.min_fraction_digits = 2;
        options.max_fraction_digits = 2;
        options.currency = Some("USD".to_string());
        options.currency_accounting = true;
        assert_eq!(text(&options, 1234.5), "$1,234.50");
        assert_eq!(text(&options, -1234.5), "($1,234.50)");
        // A negative zero is a negative amount for accounting even though it
        // is a zero for `exceptZero`.
        assert_eq!(text(&options, -0.0), "($0.00)");
        assert_eq!(
            parts(&options, -1234.5),
            "literal:(|currency:$|integer:1|group:,|integer:234|decimal:.|fraction:50|literal:)"
        );
    }

    /// The sign follows the value that will be *printed*.
    ///
    /// `format(1e-7)` under `exceptZero` is `"0"`, and the sign is decided
    /// after rounding, so the input is not the question. `-0` is the case
    /// that separates the three: `auto` asks whether the input was negative
    /// and keeps the sign, the other two ask what is being printed.
    #[test]
    fn the_sign_follows_the_rounded_value() {
        for (display, negative_zero, rounded_negative, positive_zero) in [
            (SignDisplay::Auto, "-0", "-0", "0"),
            (SignDisplay::Always, "-0", "-0", "+0"),
            (SignDisplay::ExceptZero, "0", "0", "0"),
            (SignDisplay::Negative, "0", "0", "0"),
            (SignDisplay::Never, "0", "0", "0"),
        ] {
            let mut options = en_defaults();
            options.sign_display = display;
            assert_eq!(text(&options, -0.0), negative_zero, "{display:?} on -0");
            assert_eq!(
                text(&options, -1e-7),
                rounded_negative,
                "{display:?} on -1e-7"
            );
            assert_eq!(text(&options, 0.0), positive_zero, "{display:?} on 0");
        }
    }

    /// `NaN` is signed by `always` and by nothing else.
    #[test]
    fn only_always_signs_a_not_a_number() {
        let mut options = en_defaults();
        options.sign_display = SignDisplay::Always;
        assert_eq!(text(&options, f64::NAN), "+NaN");
        options.sign_display = SignDisplay::Auto;
        assert_eq!(text(&options, f64::NAN), "NaN");
        options.sign_display = SignDisplay::ExceptZero;
        assert_eq!(text(&options, f64::NAN), "NaN");
    }

    /// `minimumIntegerDigits` is a floor, not a rounding mode.
    ///
    /// It used to select the significant-digit path, which answered
    /// `1.00000000000000000000` for `1` at the default maximum of twenty-one
    /// significant digits, and it was never applied at all on the fraction
    /// path, which answered `0` where the specification says `00`.
    #[test]
    fn the_integer_digit_floor_pads_without_rounding() {
        let mut options = en_defaults();
        options.min_integer_digits = 2;
        assert_eq!(text(&options, 0.0), "00");
        assert_eq!(text(&options, 1.0), "01");
        assert_eq!(text(&options, 1.5), "01.5");
        assert_eq!(text(&options, 0.001), "00.001");
        assert_eq!(text(&options, 1234.5), "1,234.5");
        // With a significant option as well, the two are the same floor.
        options.min_significant_digits = Some(3);
        assert_eq!(text(&options, 1.0), "01.00");
        assert_eq!(text(&options, 0.0), "00.00");
    }

    /// Rounding to significant digits must not leave the padding behind.
    #[test]
    fn a_significant_maximum_does_not_pad() {
        let mut options = en_defaults();
        options.max_significant_digits = Some(3);
        assert_eq!(text(&options, 1.0), "1");
        assert_eq!(text(&options, 1.2345), "1.23");
        options.min_significant_digits = Some(3);
        assert_eq!(text(&options, 1.5), "1.50");
        assert_eq!(text(&options, 0.0), "0.00");
    }

    /// `ceil` and `floor` are defined against the signed value.
    #[test]
    fn the_directional_modes_round_towards_their_end() {
        let mut options = en_defaults();
        options.rounding_mode = RoundingMode::Ceil;
        assert_eq!(text(&options, -0.0001), "-0");
        assert_eq!(text(&options, 0.0001), "0.001");
        options.rounding_mode = RoundingMode::Floor;
        assert_eq!(text(&options, -0.0001), "-0.001");
        assert_eq!(text(&options, 0.0001), "0");
    }

    /// A localized currency name is a phrase, and its two spaces are literals.
    #[test]
    fn a_currency_name_is_one_part_whatever_its_length() {
        let mut options = en_defaults();
        options.style = NumberStyle::Currency;
        options.display = "name".to_string();
        options.min_fraction_digits = 2;
        options.max_fraction_digits = 2;
        options.currency = Some("USD".to_string());
        assert_eq!(text(&options, 1234.5), "1,234.50 US dollars");
        assert_eq!(
            parts(&options, 1234.5),
            "integer:1|group:,|integer:234|decimal:.|fraction:50|literal: |currency:US dollars"
        );
    }

    /// A right-to-left locale writes a directional mark around its sign, and
    /// the mark is a literal of its own rather than part of the sign.
    #[test]
    fn a_directional_mark_is_a_literal_part() {
        let mut options = en_defaults();
        options.locale = "ar-EG".to_string();
        assert_eq!(
            parts(&options, -1234.5),
            "literal:\u{61c}|minusSign:-|integer:١|group:\u{066c}|integer:٢٣٤|decimal:\u{066b}|fraction:٥"
        );
    }

    #[test]
    fn an_unknown_currency_falls_back_to_its_code_and_a_space() {
        let mut options = en_defaults();
        options.style = NumberStyle::Currency;
        options.min_fraction_digits = 2;
        options.max_fraction_digits = 2;
        options.currency = Some("XYZ".to_string());
        assert_eq!(text(&options, 1.0), "XYZ\u{a0}1.00");
        assert_eq!(
            parts(&options, 1.0),
            "currency:XYZ|literal:\u{a0}|integer:1|decimal:.|fraction:00"
        );
    }

    #[test]
    fn compact_notation_uses_the_locale_abbreviation() {
        let mut options = en_defaults();
        options.notation = Notation::Compact;
        assert_eq!(text(&options, 1234.0), "1.2K");
    }

    /// The compact parts come from reading the rendering back, so the cases
    /// that exercise that are the ones where a compact pattern does something
    /// other than append a suffix: a locale whose token is preceded by a
    /// non-breaking space, and a value the compact formatter rounds up a
    /// magnitude (`12M` has no fraction part at all).
    #[test]
    fn compact_parts_match_node() {
        let mut options = en_defaults();
        options.notation = Notation::Compact;
        assert_eq!(
            parts(&options, 1234.0),
            "integer:1|decimal:.|fraction:2|compact:K"
        );
        assert_eq!(parts(&options, 12345678.0), "integer:12|compact:M");
        let mut french = options.clone();
        french.locale = "fr".to_string();
        assert_eq!(
            parts(&french, 1234.0),
            "integer:1|decimal:,|fraction:2|literal:\u{a0}|compact:k"
        );
    }

    /// `icu_experimental` 0.6 has three `Width` values and one rendering, so
    /// `unitDisplay` is accepted and ignored. Fixing the test rather than the
    /// behaviour would leave the gap unnamed.
    #[test]
    fn unit_display_width_is_not_yet_distinguished() {
        let mut options = en_defaults();
        options.style = NumberStyle::Unit;
        options.unit = Some("meter".to_string());
        let mut rendered = Vec::new();
        for display in ["short", "long", "narrow"] {
            options.display = display.to_string();
            rendered.push(text(&options, 5.0));
        }
        assert_eq!(rendered, ["5 m", "5 m", "5 m"]);
    }

    /// Every sanctioned identifier is either served or a named gap, and the
    /// set that is served is exactly the arms of [`render_unit`].
    ///
    /// The list is spelled out here rather than exported as a constant so the
    /// assertion is about behaviour: a unit that stops rendering fails this
    /// test, and so does one that starts rendering without anyone adding it.
    /// The short names are Node v24.16.0's, with the two data differences
    /// fixed by `a_unit_icu4x_cannot_construct_is_a_named_gap` and the
    /// microsecond test: CLDR writes `L` and U+00B5 where the unit formatter
    /// writes `l` and U+03BC.
    #[test]
    fn the_served_units_are_exactly_the_ones_with_constructors() {
        let served = [
            ("meter", "m"),
            ("gram", "g"),
            ("kilogram", "kg"),
            ("liter", "l"),
            ("millisecond", "ms"),
            ("microsecond", "\u{3bc}s"),
            ("nanosecond", "ns"),
            ("second", "sec"),
            ("minute", "min"),
            ("hour", "hr"),
            ("day", "days"),
        ];
        for (unit, short) in served {
            let mut options = en_defaults();
            options.style = NumberStyle::Unit;
            options.unit = Some(unit.to_string());
            assert_eq!(text(&options, 1.0), format!("1 {short}"), "{unit}");
        }
        for unit in SANCTIONED_UNITS {
            if served.iter().any(|(served, _)| served == unit) {
                continue;
            }
            let mut options = en_defaults();
            options.style = NumberStyle::Unit;
            options.unit = Some((*unit).to_string());
            assert!(
                render_unit(&options, &locale_of("en-US"), &sentinel()).is_err(),
                "{unit} is sanctioned and was expected to be a named gap, but it rendered"
            );
        }
    }

    /// The notation is rendered inside and the style wraps around it, so
    /// every style has to compose with `compact` — measured on Node.
    ///
    /// The compact options carry **no** significant-digit bounds, and that is
    /// load-bearing rather than an omission: `CompactDecimalFormatter` applies
    /// CLDR's own "two digits, or drop the fraction" rule, and pre-rounding to
    /// `maximumSignificantDigits: 2` first turns `123456` into `120K` where
    /// Node answers `123K`. The shim reports the resolved significant digits
    /// in `resolvedOptions()` and sends none to the host.
    #[test]
    fn a_style_composes_with_compact_notation() {
        let mut percent = en_defaults();
        percent.style = NumberStyle::Percent;
        percent.notation = Notation::Compact;
        percent.use_grouping = UseGrouping::Min2;
        assert_eq!(text(&percent, 12345.0), "1.2M%");
        // Node types the percent sign as `unit` here rather than
        // `percentSign`; the compact path composes it as one.
        assert_eq!(
            parts(&percent, 12345.0),
            "integer:1|decimal:.|fraction:2|compact:M|unit:%"
        );

        let mut unit = en_defaults();
        unit.style = NumberStyle::Unit;
        unit.unit = Some("meter".to_string());
        unit.notation = Notation::Compact;
        unit.use_grouping = UseGrouping::Min2;
        assert_eq!(text(&unit, 12345.0), "12K m");
        assert_eq!(
            parts(&unit, 12345.0),
            "integer:12|compact:K|literal: |unit:m"
        );

        let mut currency = en_defaults();
        currency.style = NumberStyle::Currency;
        currency.currency = Some("USD".to_string());
        currency.notation = Notation::Compact;
        currency.use_grouping = UseGrouping::Min2;
        assert_eq!(text(&currency, 12345.0), "$12K");
        assert_eq!(parts(&currency, 12345.0), "currency:$|integer:12|compact:K");

        let mut plain = en_defaults();
        plain.notation = Notation::Compact;
        plain.use_grouping = UseGrouping::Min2;
        for (value, expected) in [
            (0.0, "0"),
            (1.0, "1"),
            (12.0, "12"),
            (120.0, "120"),
            (1200.0, "1.2K"),
            (12345.0, "12K"),
            (123456.0, "123K"),
            (1234567.0, "1.2M"),
            (999999.0, "1M"),
        ] {
            assert_eq!(text(&plain, value), expected, "compact {value}");
        }
    }

    #[test]
    fn scientific_notation_is_a_named_gap() {
        let mut options = en_defaults();
        options.notation = Notation::Scientific;
        assert_eq!(
            number_format(&options, 1234.0),
            Err(NumberError::ScientificNotation)
        );
    }

    /// The three ways a sanctioned identifier can still be unrenderable:
    /// a category ICU4X has no constructor for, a duration CLDR files as an
    /// outlier, and an identifier the library never heard of. All three are
    /// the same named gap rather than three different failures.
    #[test]
    fn a_unit_icu4x_cannot_construct_is_a_named_gap() {
        for unit in ["byte", "week", "kilometer-per-hour"] {
            let mut options = en_defaults();
            options.style = NumberStyle::Unit;
            options.unit = Some(unit.to_string());
            assert_eq!(
                number_format(&options, 5.0),
                Err(NumberError::UnsupportedUnit),
                "unit {unit}"
            );
        }
    }

    #[test]
    fn rounding_increment_outside_the_library_is_a_named_gap() {
        let mut options = en_defaults();
        options.rounding_increment = 500;
        assert_eq!(
            number_format(&options, 1234.0),
            Err(NumberError::UnsupportedIncrement)
        );
        // The four the library does express keep working.
        for increment in [1, 2, 5, 25] {
            let mut ok = en_defaults();
            ok.rounding_increment = increment;
            assert!(number_format(&ok, 1234.0).is_ok(), "increment {increment}");
        }
    }

    /// The two questions only the host can answer, both measured on Node
    /// v24.16.0 with `resolvedOptions()`.
    ///
    /// Neither is a lookup table: the numbering system is whichever system the
    /// digits actually came from, and the exponent is counted out of a currency
    /// rendering. `JPY` is the case that makes the second worth a test — an
    /// answer of `2` would be right for `USD` and wrong for every currency
    /// that is not the one the corpus happens to use.
    #[test]
    fn the_constructor_asks_the_host_for_two_answers() {
        let mut usd = en_defaults();
        usd.style = NumberStyle::Currency;
        usd.currency = Some("USD".to_string());
        assert_eq!(currency_fraction_digits(&usd, &locale_of("en-US")), Ok(2));
        let mut jpy = usd.clone();
        jpy.currency = Some("JPY".to_string());
        assert_eq!(currency_fraction_digits(&jpy, &locale_of("en-US")), Ok(0));
        let mut kwd = usd.clone();
        kwd.currency = Some("KWD".to_string());
        assert_eq!(currency_fraction_digits(&kwd, &locale_of("en-US")), Ok(3));

        // The symbols payload is the fallback, and the digits decide the
        // answer: `en-US` has no symbols entry of its own — its separators
        // are root's — so the payload alone would say `latn` for a tag that
        // resolves to `arab`.
        assert_eq!(
            symbols(&locale_of("en-US-u-nu-arab")).map(|symbols| symbols.numsys),
            Some("arab".to_string())
        );
        assert_eq!(
            symbols(&locale_of("en-US-u-nu-bogus")).map(|symbols| symbols.numsys),
            Some("latn".to_string())
        );
    }
}
