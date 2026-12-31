// `Intl` differential probe — the one source of truth for both ends of the
// comparison. `tests/web_globals.rs` includes these bytes verbatim as the
// body of a probe extension and diffs the result against
// `tests/fixtures/intl_node.json`, which was recorded by running this exact
// file under Node with a `console.log(JSON.stringify(__pi_intl_differential()))`
// appended. Changing anything here without re-recording the fixture makes
// the test fail, which is the point: the fixture is a measurement, not a
// restatement.
function __pi_intl_differential() {
// shows up as a diff rather than as a gap nobody noticed.
const CASES = [
  "a", "ab", "Hello, world", "Hi, there", "3.14",
  "héllo", "e\u{301}x", "中文分词", "a👍b", "👨‍👩‍👧b",
  "🏳️‍🌈flag", "don't stop", "snake_case_name", "3.14 and 1,000",
  "  leading", "trailing  ", "", "a\nb\tc", "🇯🇵🇺🇸",
  "ｆｕｌｌｗｉｄｔｈ", "x́y",
];

const NUMBERS = [
  0, -0, 1, -1, 2, 1.5, -1.5, 2.5, 0.15, 0.25, 0.35, 0.45,
  1.005, 2.675, 1.115, 8.835, 1234, -1234.5, 0.25, 1234567,
  1e21, 1e-7, NaN, Infinity, -Infinity, 100, 1.0000000001,
  1234.5678, 123456789012345678901234567890, -0.0001,
];

const NUMBER_OPTIONS = [
  undefined,
  { minimumFractionDigits: 2 },
  { maximumFractionDigits: 0 },
  { minimumIntegerDigits: 2 },
  { useGrouping: false },
  { useGrouping: "min2" },
  { useGrouping: "always" },
  { style: "percent" },
  { style: "currency", currency: "USD" },
  { style: "currency", currency: "EUR" },
  { style: "currency", currency: "XYZ" },
  { signDisplay: "always" },
  { signDisplay: "never" },
  { signDisplay: "exceptZero" },
  { signDisplay: "negative" },
  { style: "unit", unit: "meter" },
  { style: "unit", unit: "kilometer-per-hour" },
  { style: "unit", unit: "meter", unitDisplay: "long" },
  { style: "unit", unit: "meter", unitDisplay: "narrow" },
  { notation: "compact" },
  { notation: "compact", compactDisplay: "long" },
  { notation: "compact", style: "currency", currency: "USD" },
  { style: "currency", currency: "USD", currencyDisplay: "code" },
  { style: "currency", currency: "USD", currencyDisplay: "name" },
  { style: "currency", currency: "USD", currencyDisplay: "narrowSymbol" },
  { style: "currency", currency: "USD", currencySign: "accounting" },
  { minimumSignificantDigits: 3 },
  { maximumSignificantDigits: 3 },
  { maximumSignificantDigits: 2, minimumFractionDigits: 2, roundingPriority: "morePrecision" },
  { roundingMode: "ceil" },
  { roundingMode: "floor" },
  { roundingMode: "trunc" },
  { roundingMode: "halfCeil" },
  { roundingMode: "halfFloor" },
  { roundingMode: "halfExpand" },
  { roundingMode: "halfTrunc" },
  { roundingMode: "halfEven" },
  { roundingMode: "expand" },
  { roundingIncrement: 5, minimumFractionDigits: 5, maximumFractionDigits: 5 },
  { notation: "scientific" },
];

const LOCALES = [
  undefined, "en", "en-US", "en-us", "EN", "fr", "fr-FR",
  "zh-hans-cn", "sr-latn-rs", "de-DE-u-co-phonebk",
  "!!not a locale!!", "en_US", "x-private", "i-klingon", "!!", "toolongsubtag9",
];

const attempt = (fn) => {
  try { return { ok: fn() }; } catch (e) { return { err: e.name + ": " + e.message }; }
};

const out = {
  segmenter: {},
  pluralRules: {},
  numberFormat: {},
  locales: {},
  shapes: {},
};

for (const text of CASES) {
  for (const granularity of ["grapheme", "word", "sentence"]) {
    out.segmenter[granularity + "|" + text] = attempt(() => {
      const records = [...new Intl.Segmenter("en", { granularity }).segment(text)];
      return records.map((r) => [
        r.segment,
        r.index,
        r.input,
        "isWordLike" in r ? r.isWordLike : "<absent>",
        Object.getOwnPropertyNames(r).join(","),
      ]);
    });
  }
  out.segmenter["containing|" + text] = attempt(() => {
    const segments = new Intl.Segmenter("en", { granularity: "grapheme" }).segment(text);
    return [0, 1, 2, 0.5, -1, text.length, text.length + 1, 1e9].map(
      (i) => (segments.containing(i) === undefined ? "<undefined>" : segments.containing(i).index),
    );
  });
  out.segmenter["reiterate|" + text] = attempt(() => {
    const segments = new Intl.Segmenter("en", { granularity: "grapheme" }).segment(text);
    return [...segments].length + [...segments].length;
  });
  out.segmenter["coerce|" + text] = attempt(() =>
    [...new Intl.Segmenter("en").segment(12345)].map((r) => r.segment),
  );
  out.segmenter["walk|" + text] = attempt(() => {
    // The property consumers actually use: slicing the *JavaScript* string
    // at `index` and re-walking from it.
    const segments = new Intl.Segmenter("en", { granularity: "grapheme" }).segment(text);
    return [...segments].map((s) => text.slice(s.index, s.index + s.segment.length));
  });
}

out.shapes.segmenterProto = attempt(() =>
  Object.getOwnPropertyNames(Intl.Segmenter.prototype).sort().join(","),
);
out.shapes.segmenterTag = attempt(() => Intl.Segmenter.prototype[Symbol.toStringTag]);
out.shapes.segmentsOwn = attempt(() =>
  Object.getOwnPropertyNames(new Intl.Segmenter("en").segment("ab")).join(",") || "<empty>",
);
out.shapes.segmentsProto = attempt(() =>
  Object.getOwnPropertyNames(Object.getPrototypeOf(new Intl.Segmenter("en").segment("ab"))).sort().join(","),
);
out.shapes.segmentsIsSegmenterProto = attempt(() =>
  Object.getPrototypeOf(new Intl.Segmenter("en").segment("ab")) === Intl.Segmenter.prototype,
);
out.shapes.segmentsSymbolIterator = attempt(() =>
  typeof Object.getPrototypeOf(new Intl.Segmenter("en").segment("ab"))[Symbol.iterator],
);
out.shapes.recordProtoIsObject = attempt(() =>
  Object.getPrototypeOf([...new Intl.Segmenter("en").segment("a")][0]) === Object.prototype,
);
out.shapes.noNew = attempt(() => Intl.Segmenter("en"));
out.shapes.badGranularity = attempt(() => new Intl.Segmenter("en", { granularity: "nope" }));
out.shapes.granularityUndefined = attempt(() =>
  [...new Intl.Segmenter("en", { granularity: undefined }).segment("a b")].map((r) => r.segment),
);
out.shapes.resolved = attempt(() => new Intl.Segmenter(undefined, { granularity: "word" }).resolvedOptions());
out.shapes.resolvedDefault = attempt(() => new Intl.Segmenter("en-US").resolvedOptions());
out.shapes.resolvedFr = attempt(() => new Intl.Segmenter("fr").resolvedOptions());
out.shapes.segmentsSymbolIterator = attempt(() =>
  typeof new Intl.Segmenter("en").segment("a")[Symbol.iterator],
);

out.pluralRules.select = {};
for (const n of [...NUMBERS, "1", "1.0", "1.5", 11, 12, 13, 21, 22, 23, 101, 111]) {
  if (typeof n === "number" && (Number.isNaN(n) || !Number.isFinite(n))) continue;
  out.pluralRules.select[String(n) + "|cardinal"] = attempt(() =>
    new Intl.PluralRules("en-US").select(n),
  );
  out.pluralRules.select[String(n) + "|ordinal"] = attempt(() =>
    new Intl.PluralRules("en-US", { type: "ordinal" }).select(n),
  );
}
out.pluralRules.resolved = attempt(() => new Intl.PluralRules("en-US").resolvedOptions());
out.pluralRules.resolvedEnGb = attempt(() => new Intl.PluralRules("en-GB").resolvedOptions());
out.pluralRules.proto = attempt(() =>
  Object.getOwnPropertyNames(Intl.PluralRules.prototype).sort().join(","),
);
out.pluralRules.noNew = attempt(() => Intl.PluralRules("en"));
out.pluralRules.badType = attempt(() => new Intl.PluralRules("en", { type: "bogus" }));
out.pluralRules.nan = attempt(() => new Intl.PluralRules("en").select(NaN));
out.pluralRules.selectRange = attempt(() => new Intl.PluralRules("en").selectRange(1, 2));

out.numberFormat.formats = {};
for (let i = 0; i < NUMBER_OPTIONS.length; i++) {
  const options = NUMBER_OPTIONS[i];
  const key = options === undefined ? "default" : JSON.stringify(options);
  // A unit the host has no CLDR constructor for is named in `NUMBER_OPTIONS`,
  // and Node formats it where this host raises a named error. Recording that
  // as one entry rather than letting it escape keeps the probe's own failure
  // and the host's difference from being the same event.
  let rejected = null;
  let formatter;
  try {
    formatter = new Intl.NumberFormat("en-US", options);
  } catch (e) {
    rejected = e.name + ": " + e.message;
  }
  out.numberFormat.formats[key] =
    rejected !== null
      ? { error: rejected }
      : NUMBERS.map((n) => {
          const entry = {};
          try { entry.text = formatter.format(n); }
          catch (e) { entry.text = "threw:" + e.name + ": " + e.message; }
          try { entry.parts = formatter.formatToParts(n).map((p) => p.type + ":" + p.value).join("|"); }
          catch (e) { entry.parts = "threw:" + e.name; }
          return entry;
        });
}
out.numberFormat.resolved = {};
for (let i = 0; i < NUMBER_OPTIONS.length; i++) {
  const options = NUMBER_OPTIONS[i];
  const key = options === undefined ? "default" : JSON.stringify(options);
  out.numberFormat.resolved[key] = attempt(() =>
    new Intl.NumberFormat("en-US", options).resolvedOptions(),
  );
}
out.numberFormat.proto = attempt(() =>
  Object.getOwnPropertyNames(Intl.NumberFormat.prototype).sort().join(","),
);
out.numberFormat.noNew = attempt(() => Intl.NumberFormat("en-US"));
out.numberFormat.currencyNoCode = attempt(() => new Intl.NumberFormat("en-US", { style: "currency" }).format(1));
out.numberFormat.compact = attempt(() => new Intl.NumberFormat("en-US", { notation: "compact" }).format(1234));
out.numberFormat.scientific = attempt(() => new Intl.NumberFormat("en-US", { notation: "scientific" }).format(1234));
out.numberFormat.unit = attempt(() => new Intl.NumberFormat("en-US", { style: "unit", unit: "meter" }).format(5));
out.numberFormat.formatRange = attempt(() => new Intl.NumberFormat("en-US").formatRange(3, 5));
out.numberFormat.formatToPartsCurrency = attempt(() =>
  new Intl.NumberFormat("en-US", { style: "currency", currency: "USD" })
    .formatToParts(-1234.5)
    .map((p) => p.type + ":" + p.value)
    .join("|"),
);
out.numberFormat.formatRangeToParts = attempt(() =>
  new Intl.NumberFormat("en-US").formatRangeToParts(1, 2),
);

// Every option ECMA-402 validates, because the *rejection* is as observable
// as the value: a host that accepts a bad option answers something, and the
// caller cannot tell that from an answer.
out.numberFormat.rejected = {};
for (const [name, options] of Object.entries({
  badStyle: { style: "bogus" },
  badNotation: { notation: "bogus" },
  badSignDisplay: { signDisplay: "bogus" },
  badUseGrouping: { useGrouping: "bogus" },
  badRoundingMode: { roundingMode: "bogus" },
  badRoundingPriority: { roundingPriority: "bogus" },
  badTrailingZeroDisplay: { trailingZeroDisplay: "bogus" },
  badCompactDisplay: { notation: "compact", compactDisplay: "bogus" },
  badCurrencyDisplay: { style: "currency", currency: "USD", currencyDisplay: "bogus" },
  badCurrencySign: { style: "currency", currency: "USD", currencySign: "bogus" },
  badUnit: { style: "unit", unit: "not-a-unit" },
  noUnit: { style: "unit" },
  badCurrency: { style: "currency", currency: "TOOLONG" },
  badMinFraction: { minimumFractionDigits: 101 },
  badMaxFraction: { maximumFractionDigits: -1 },
  badMinInteger: { minimumIntegerDigits: 0 },
  badMinSignificant: { minimumSignificantDigits: 0 },
  badMaxSignificant: { maximumSignificantDigits: 101 },
  roundingIncrementWithoutMinimum: { roundingIncrement: 5, maximumFractionDigits: 5 },
  badRoundingIncrement: { roundingIncrement: 3 },
  trailingZeroDisplay: { trailingZeroDisplay: "trimIfInteger" },
  minAboveMaxSignificant: { minimumSignificantDigits: 5, maximumSignificantDigits: 2 },
  primitiveOptions: 5,
})) {
  out.numberFormat.rejected[name] = attempt(
    () => new Intl.NumberFormat("en-US", options).resolvedOptions(),
  );
}

out.numberFormat.extended = {};
for (const locale of ["en-US", "fr", "de-DE", "ja", "ar-EG", "hi", "zh-hans-cn", "sr-latn-rs"]) {
  for (const [key, options] of Object.entries({
    currency: { style: "currency", currency: "USD" },
    currencyName: { style: "currency", currency: "USD", currencyDisplay: "name" },
    compact: { notation: "compact" },
    compactLong: { notation: "compact", compactDisplay: "long" },
    unit: { style: "unit", unit: "meter" },
    percent: { style: "percent" },
  })) {
    out.numberFormat.extended[locale + "|" + key] = attempt(() => {
      const fmt = new Intl.NumberFormat(locale, options);
      return [1234.5, -1234.5, 0, -0, 1234567, 1e21, NaN, Infinity, -Infinity].map((n) =>
        fmt.format(n) + " " + fmt.formatToParts(n).map((p) => p.type + ":" + p.value).join("|"),
      );
    });
  }
}

for (const locale of LOCALES) {
  const key = String(locale);
  out.locales["segmenter|" + key] = attempt(() =>
    new Intl.Segmenter(locale).resolvedOptions().locale,
  );
  out.locales["plural|" + key] = attempt(() =>
    new Intl.PluralRules(locale).resolvedOptions().locale,
  );
  out.locales["number|" + key] = attempt(() =>
    new Intl.NumberFormat(locale).format(1234.5),
  );
  out.locales["number-currency|" + key] = attempt(() =>
    new Intl.NumberFormat(locale, { style: "currency", currency: "EUR" }).format(-1234.5),
  );
  out.locales["number-compact|" + key] = attempt(() =>
    new Intl.NumberFormat(locale, { notation: "compact" }).format(1234),
  );
  out.locales["number-unit|" + key] = attempt(() =>
    new Intl.NumberFormat(locale, { style: "unit", unit: "meter" }).format(1234.5),
  );
  out.locales["number-parts|" + key] = attempt(() =>
    new Intl.NumberFormat(locale)
      .formatToParts(1234.5)
      .map((p) => p.type + ":" + p.value)
      .join("|"),
  );
}
// The numbering system a locale reports and the digits it writes are two
// answers to one question, and both have a case where they disagree with the
// obvious reading: a `-u-nu-` ICU4X has no data for is *not* echoed back, and
// a base locale it has no data for falls back to `latn` whatever the
// extension says. Both are measured here because a host that answered the
// other way would still format correctly — it would only report a system it
// does not format in.
for (const tag of [
  "en-US",
  "ar-EG",
  "en-US-u-nu-arab",
  "en-US-u-nu-thai",
  "en-US-u-nu-bogus",
  "xx-YY",
  "xx-YY-u-nu-arab",
]) {
  const key = String(tag);
  out.locales["numberingSystem|" + key] = attempt(
    () => new Intl.NumberFormat(tag).resolvedOptions().numberingSystem,
  );
  out.locales["numberingDigits|" + key] = attempt(() =>
    new Intl.NumberFormat(tag).format(1234.5),
  );
}

// `getCanonicalLocales` is the one place a tag is *rewritten* rather than
// accepted or rejected, and it rewrites it three ways at once: subtag case,
// subtag order, and the Unicode extension's internal order. A host that
// canonicalizes correctly but drops the extension still formats correctly —
// it just answers a different question — so the tags are measured directly.
// The corpus is chosen to hit each rule once: case, script, region, a
// variant, the legacy `posix` spelling, attributes ahead of keywords,
// keywords out of order, a repeated key, private use, a transform, and the
// two shapes Node rejects.
out.canonical = {};
for (const tag of [
  "en-us",
  "zh-hans-cn",
  "EN-US-U-NU-ARAB",
  "en-US-u-nu-arab-ca-gregory",
  "en-US-u-ca-gregory-nu-arab",
  "en-US-u-nu-arab-ca-buddhist-nu-thai",
  "en-US-u-co-phonebk",
  "en-US-x-private",
  "en-US-t-es-u-co-phonebk",
  "und-u-nu-thai",
  "en-US-u-foo",
  "en-US-u-a-abc-def-nu-arab",
  "en-US-u-attr-a-nu-arab",
  "en-US-u-1234-nu-arab",
  "en-Latn-US-u-nu-arab",
  "en-US-u-nu-arab-t-de",
  "en-US-t-de-u-nu-arab",
  "en-US-x-a-b-t-de-u-nu-arab",
  "en-US-u-ca-gregory",
  "sr-Latn-RS-u-nu-latn",
  "en-US-posix",
  "en-US-u-nu-arab-posix",
  "en-US-POSIX-U-NU-ARAB",
  "ja-JP-u-ca-japanese",
  "en-US-t-a-de",
  "en-US-u-a-nu-arab",
  "en-US-x-a-u-nu-arab",
  // The boundary between Node's two locale errors, which is where the
  // extension run starts: a bad extension quotes the tag back, a bad
  // language or region does not.
  "en-US-u-@@@",
  "en-US-t-@@@",
  "en-US-x-@@@@@",
  "en-US-u-a-@@@-nu",
  "en-US-@@@",
  "en-US-t-d",
  "en-US-u-nu",
  "en-US-x-a",
  "en-US-",
  "en-US-u",
  "en-US-x-",
]) {
  out.canonical[tag] = attempt(() => Intl.getCanonicalLocales(tag)[0]);
}

out.locales.array = attempt(() => Intl.getCanonicalLocales(["en-us", "zh-hans-cn"]));
out.locales.emptyArray = attempt(() => Intl.getCanonicalLocales([]));
out.locales.supportedSegmenter = attempt(() => Intl.Segmenter.supportedLocalesOf(["en", "fr"]).join(","));
out.locales.supportedPlural = attempt(() => Intl.PluralRules.supportedLocalesOf(["en", "fr"]).join(","));

// `Intl.Locale` getters, maximize and minimize. A host that canonicalizes
// correctly but reads the keywords wrong still *formats* correctly, so the
// tags are measured getter by getter rather than through a formatter.
// The list is the same canonicalization corpus plus the keywords Node's
// prototype exposes: script, region, `ca`/`co`/`hc`/`nu`/`kf`/`fw` and the
// valueless `kn`, with `-u-kn`, `-u-kf-upper` and `-u-va-posix` each
// getting a row of their own.
out.localeGetters = {};
for (const tag of [
  "en-US",
  "en",
  "zh-hans-cn",
  "de-DE-u-co-phonebk",
  "en-US-u-ca-buddhist-nu-thai",
  "en-US-u-kn",
  "en-US-u-kf-upper-kn",
  "en-US-u-hc-h23",
  "en-US-u-fw-mon",
  "en-US-posix",
  "sl-rozaj-biske",
  "und",
  "und-Cyrl",
  "und-Hant",
  "und-Arab",
  "und-Latn",
  "und-US",
  "en-US-u-kn-nu-thai-fw-mon",
]) {
  out.localeGetters[tag] = attempt(() => {
    const locale = new Intl.Locale(tag);
    return [
      locale.toString(),
      locale.baseName,
      locale.language,
      locale.script,
      locale.region,
      locale.calendar,
      locale.caseFirst,
      locale.collation,
      locale.firstDayOfWeek,
      locale.hourCycle,
      locale.numeric,
      locale.numberingSystem,
      locale.maximize().toString(),
      locale.minimize().toString(),
    ];
  });
}

// The *shape* of an `Intl.Locale`, which is where a shim is most likely to
// differ: the getters have to be accessors on the prototype (an own
// enumerable field per instance changes `Object.keys` and `JSON.stringify`),
// `maximize`/`minimize` have to return a real new instance, and the
// constructor has to be `new`-only.
out.shapes.locale = {};
out.shapes.locale.protoNames = attempt(() =>
  Object.getOwnPropertyNames(Intl.Locale.prototype).join(","),
);
out.shapes.locale.ctorNames = attempt(() =>
  Object.getOwnPropertyNames(Intl.Locale).join(","),
);
out.shapes.locale.ctorName = attempt(() => Intl.Locale.name);
out.shapes.locale.ctorLength = attempt(() => Intl.Locale.length);
out.shapes.locale.ownProps = attempt(() =>
  Object.getOwnPropertyNames(new Intl.Locale("en-US")).join(","),
);
out.shapes.locale.keys = attempt(() => Object.keys(new Intl.Locale("en-US")).join(","));
out.shapes.locale.json = attempt(() => JSON.stringify(new Intl.Locale("en-US")));
out.shapes.locale.toStringTag = attempt(() =>
  Object.prototype.toString.call(new Intl.Locale("en-US")),
);
out.shapes.locale.instanceof = attempt(() => new Intl.Locale("en-US") instanceof Intl.Locale);
out.shapes.locale.maximizeIsNew = attempt(() => {
  const locale = new Intl.Locale("en");
  const maximized = locale.maximize();
  return [maximized !== locale, maximized instanceof Intl.Locale, maximized.toString()];
});
out.shapes.locale.noNew = attempt(() => Intl.Locale("en-US"));
out.shapes.locale.noTag = attempt(() => new Intl.Locale());
out.shapes.locale.numberTag = attempt(() => new Intl.Locale(5));
out.shapes.locale.emptyTag = attempt(() => new Intl.Locale(""));
out.shapes.locale.arrayTag = attempt(() => new Intl.Locale(["en-US", "fr"]).toString());
out.shapes.locale.objectTag = attempt(() => new Intl.Locale({ toString: () => "en-US" }).toString());
out.shapes.locale.getterDescriptor = attempt(() => {
  const d = Object.getOwnPropertyDescriptor(Intl.Locale.prototype, "language");
  return [typeof d.get, d.set, d.enumerable, d.configurable].join(",");
});
out.shapes.locale.supportedLocalesOf = attempt(() => typeof Intl.Locale.supportedLocalesOf);

// `Intl.ListFormat`: the three `type`s, the three `style`s and the languages
// whose literals differ from the English comma pattern. `formatToParts` is
// measured on the same inputs because it is *not* derivable from `format` —
// it carries the CLDR literals as their own entries, and a host that splits
// the formatted string on `", "` gets the split points and the literal kind
// wrong for every language whose separators differ.
out.listFormat = {};
for (const locale of ["en", "en-US", "ja", "de", "fr", "zh", "hu", "es", "und"]) {
  for (const type of ["conjunction", "disjunction", "unit"]) {
    const key = locale + "|" + type;
    out.listFormat[key] = attempt(() => {
      const formatter = new Intl.ListFormat(locale, { type });
      return [
        formatter.format(["a", "b", "c"]),
        JSON.stringify(formatter.resolvedOptions()),
      ];
    });
    out.listFormat[key + "|parts"] = attempt(() =>
      new Intl.ListFormat(locale, { type })
        .formatToParts(["a", "b", "c"])
        .map((p) => p.type + ":" + p.value)
        .join("|"),
    );
  }
}
// Arity matters for every constructor, and the two ECMA-402 rules that are
// *not* obvious from the signature: an empty element is dropped from the
// parts and merges its neighbours' literals, and `format` takes any iterable
// of strings rather than an array.
out.listFormat.styles = attempt(() => {
  const styles = ["long", "short", "narrow"].map(
    (style) => new Intl.ListFormat("en", { style, type: "unit" }).format(["1", "2", "3"]),
  );
  return styles.join(" | ");
});
out.listFormat.shapes = {};
out.listFormat.shapes.ctorNames = attempt(() =>
  Object.getOwnPropertyNames(Intl.ListFormat).join(","),
);
out.listFormat.shapes.ctorName = attempt(() => Intl.ListFormat.name);
out.listFormat.shapes.ctorLength = attempt(() => Intl.ListFormat.length);
out.listFormat.shapes.ownProps = attempt(() =>
  Object.getOwnPropertyNames(new Intl.ListFormat("en")).join(","),
);
out.listFormat.shapes.toStringTag = attempt(() =>
  Object.prototype.toString.call(new Intl.ListFormat("en")),
);
out.listFormat.shapes.noNew = attempt(() => Intl.ListFormat("en"));
out.listFormat.shapes.resolvedKeys = attempt(() =>
  Object.keys(new Intl.ListFormat("en").resolvedOptions()).join(","),
);
out.listFormat.shapes.resolvedPrototype = attempt(() =>
  Object.getPrototypeOf(new Intl.ListFormat("en").resolvedOptions()) === Object.prototype,
);
out.listFormat.shapes.empty = attempt(() => new Intl.ListFormat("en").format([]));
out.listFormat.shapes.one = attempt(() => new Intl.ListFormat("en").format(["a"]));
out.listFormat.shapes.two = attempt(() => new Intl.ListFormat("en").format(["a", "b"]));
out.listFormat.shapes.setLike = attempt(() => new Intl.ListFormat("en").format(new Set(["a", "b"])));
out.listFormat.shapes.stringIterable = attempt(() => new Intl.ListFormat("en").format("abc"));
out.listFormat.shapes.missing = attempt(() => new Intl.ListFormat("en").format());
out.listFormat.shapes.nonString = attempt(() => new Intl.ListFormat("en").format([1, 2]));
out.listFormat.shapes.mixedNonString = attempt(() => new Intl.ListFormat("en").format(["a", 2]));
out.listFormat.shapes.emptyElementParts = attempt(() =>
  new Intl.ListFormat("en")
    .formatToParts(["a", "", "c"])
    .map((p) => p.type + ":" + p.value)
    .join("|"),
);
out.listFormat.shapes.onlyEmptyElementParts = attempt(() =>
  new Intl.ListFormat("en")
    .formatToParts([""])
    .map((p) => p.type + ":" + p.value)
    .join("|"),
);
out.listFormat.shapes.defaultOptions = attempt(() =>
  JSON.stringify(new Intl.ListFormat("en").resolvedOptions()),
);
out.listFormat.shapes.allOptions = attempt(() =>
  JSON.stringify(
    new Intl.ListFormat("en", { type: "unit", style: "short" }).resolvedOptions(),
  ),
);
out.listFormat.shapes.badType = attempt(() => new Intl.ListFormat("en", { type: "nope" }));
out.listFormat.shapes.badStyle = attempt(() => new Intl.ListFormat("en", { style: "nope" }));
out.listFormat.shapes.badTypeAndStyle = attempt(() =>
  new Intl.ListFormat("en", { type: "nope", style: "nope" }),
);
out.listFormat.shapes.badLocale = attempt(() => new Intl.ListFormat("!!"));
out.listFormat.shapes.localesList = attempt(() =>
  new Intl.ListFormat(["fr", "en"]).resolvedOptions().locale,
);
out.listFormat.shapes.localesDefault = attempt(() =>
  new Intl.ListFormat().resolvedOptions().locale,
);
out.listFormat.shapes.supportedLocalesOf = attempt(() =>
  Intl.ListFormat.supportedLocalesOf(["en", "fr"]).join(","),
);

// Recorded separately from `locales` because these are the two places this
// shim knowingly answers "not implemented" where Node answers with data.
// Keeping them in their own bucket means a future ICU adoption deletes one
// object and every assertion about it goes with it.
out.shapes.absent = [
  attempt(() => typeof Intl.DateTimeFormat),
  attempt(() => typeof Intl.Collator),
  attempt(() => typeof Intl.RelativeTimeFormat),
  attempt(() => typeof Intl.ListFormat),
  attempt(() => typeof Intl.DisplayNames),
  attempt(() => typeof Intl.Locale),
  attempt(() => typeof Intl.DurationFormat),
  attempt(() => typeof Intl.supportedValuesOf),
].map((r) => (r.ok === undefined ? r.err : String(r.ok)));

  return out;
}
