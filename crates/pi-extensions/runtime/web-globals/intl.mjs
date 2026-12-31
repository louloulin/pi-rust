// ---------------------------------------------------------------------------
// `Intl` — the three constructors the extension corpus is measured to need
//
// QuickJS has no `Intl` intrinsic at all (upstream compiles it only with
// ICU), so this is a shim-level global. It is split the only way the work
// actually splits:
//
//   * `Intl.Segmenter` computes UAX #29 boundaries in **Rust**
//     (`intl.segment`, `src/intl.rs`). UAX #29 is a large derivation with
//     its own property tables and is not something to reimplement in JS;
//     the shim only validates the arguments and transports the records.
//   * `Intl.PluralRules` selects a CLDR category in **Rust**
//     (`intl.plural`, `src/intl.rs`, backed by `icu_plurals`). CLDR's
//     cardinal/ordinal rules are a per-language derivation — `ru` has a
//     `many` category `en` does not, `fr` treats `0` as `one` and `en` as
//     `other`, `lt` counts fractions — so a table here would be a table
//     that is silently wrong for every language but the one it was written
//     for. The shim validates the arguments and transports the answer.
//   * `Intl.NumberFormat` is pure formatting over a number the extension
//     already has, and still lives here.
//
// # What "supported" means, and what it deliberately does not
//
// `Intl.NumberFormat` is **English-only**: `en-US` / `en-GB` separators,
// grouping, fraction digits, percent and currency are implemented; any
// other language throws instead of being formatted with English rules. A
// wrong separator is a plausible-looking string that reaches a user's
// terminal and that no consumer can tell is wrong — which is the failure
// mode this shim is written to avoid. Node's own behaviour for `fr-FR`
// (`1 234,5`) is the thing being protected, not matched. `Intl.PluralRules`
// is **not** in this group: it was English-only until the CLDR data moved
// into the host, and what it does now is the real rule set for the
// resolved language.
//
// `Intl.Segmenter` is the exception and is locale-independent by nature:
// UAX #29 defines boundaries, not language-specific words, so any
// well-formed locale is accepted and the boundaries do not vary with it.
//
// The rest of ECMA-402 (`DateTimeFormat`, `Collator`, `RelativeTimeFormat`,
// `ListFormat`, `DisplayNames`, `Locale`, `DurationFormat`,
// `getCanonicalLocales`, `supportedValuesOf`) is **absent**, not stubbed:
// a missing constructor fails loudly at the call site, whereas a present
// one with approximate data would fail quietly in the output.
//
// # Rounding is on the shortest decimal representation, not the binary one
//
// This is the one place a naive JS port silently diverges, so it is
// spelled out. `0.15` is really `0.1499999999999999944…`, and
// `Number.prototype.toFixed` rounds that to `0.1`. ICU rounds the
// shortest representation that prints back as `0.15`, so Node answers
// `0.2`. Measured against Node 24, all of:
//
//   | input | Node (`maximumFractionDigits: 1`) | `toFixed(1)` |
//   |---|---|---|
//   | `0.15` | `0.2` | `0.1` |
//   | `1.005` | `1.01` (2 digits) | `1.00` (2 digits) |
//   | `2.675` | `2.68` (2 digits) | `2.67` (2 digits) |
//   | `8.835` | `8.84` (2 digits) | `8.84` (2 digits) |
//
// The host rounds the same way for the same reason: `Intl.NumberFormat`
// reaches `fixed_decimal` through `FloatPrecision::RoundTrip`, which is
// `String(x)`'s shortest decimal and not the exact binary value.
// ---------------------------------------------------------------------------
(function () {
  if (typeof globalThis.Intl !== "undefined") return;

  /**
   * A feature this shim knows Node has and deliberately does not have.
   *
   * Named rather than left to a `TypeError` from a missing method: the
   * distinction the reader needs is "this host does not implement it",
   * not "the extension called a function that does not exist", and the
   * two lead to completely different debugging.
   *
   * @param {string} what
   * @returns {Error}
   */
  function intlUnsupported(what) {
    return new Error(
      "Intl: " +
        what +
        " is not implemented by the pi extension host. " +
        "Intl.PluralRules, Intl.NumberFormat, Intl.Segmenter, " +
        "Intl.Locale and Intl.ListFormat are available; the other " +
        "Intl constructors are not.",
    );
  }

  // -------------------------------------------------------------------------
  // Locales
  // -------------------------------------------------------------------------

  /**
   * `Intl.getCanonicalLocales`, over ICU in the host.
   *
   * What is left here is the argument coercion and the per-element shape, both
   * observable and neither something the host can answer: what counts as a
   * list (measured on Node v24.16.0),
   *
   * | argument | Node |
   * |---|---|
   * | `undefined` | `[]` |
   * | a string | the one tag, as a one-element list |
   * | an array | each element, `String()`-ed |
   * | `5`, `0`, `true`, `{}` | `[]` — not iterable, so no tags |
   * | `null` | `TypeError: Cannot convert undefined or null to object` |
   * | `[5]` | `TypeError: Language ID should be string or object.` |
   *
   * The "not iterable → empty" rows are the ones a hand-written host call gets
   * wrong in the tempting direction: a bare `String(locales)` would answer
   * `["5"]` where Node answers `[]`.
   *
   * @param {string | string[] | undefined} locales
   * @returns {string[]}
   */
  function __pi_canonical_locales(locales) {
    if (locales === undefined) return [];
    if (typeof locales === "string") return [__pi_canonical_locale(locales)];
    if (locales === null) {
      throw new TypeError("Cannot convert undefined or null to object");
    }
    // A non-iterable has no elements to canonicalize. Node does not reject
    // it: `CanonicalizeLocaleList` iterates, and a number or a plain object
    // iterates zero times.
    if (typeof locales[Symbol.iterator] !== "function") return [];
    const out = [];
    for (const entry of locales) {
      if (typeof entry !== "string" && typeof entry !== "object") {
        throw new TypeError("Language ID should be string or object.");
      }
      out.push(__pi_canonical_locale(entry));
    }
    return out;
  }

  function __pi_default_locale() {
    return "en-US";
  }

  /**
   * The locale a formatting constructor *resolves to* from its `locales`
   * argument: the first canonical tag, or the default when the caller gave no
   * usable one.
   *
   * The unknown language `und` is the one tag that is canonical and still not
   * usable: Node reads it as "no language preference" and resolves to the
   * runtime default, for every formatter. Measured on v24.16.0, `Intl.Segmenter`,
   * `Intl.PluralRules`, `Intl.NumberFormat` and `Intl.ListFormat` all answer
   * `en-US` for `und`, `und-Cyrl`, `und-Hant`, `und-Latn`, `und-US` and
   * `und-u-nu-thai` alike — so the substitution is one rule, not a per-formatter
   * special case. Pinning it here keeps `Intl.Locale`, which *does* keep `und`,
   * a separate surface: this is the formatters' resolution, not the tag's
   * identity.
   *
   * @param {string | string[] | undefined} locales
   * @returns {string}
   */
  function __pi_primary_locale(locales) {
    const canonical = __pi_canonical_locales(locales)[0] ?? __pi_default_locale();
    return __pi_language_of(canonical) === "und" ? __pi_default_locale() : canonical;
  }

  /**
   * A BCP 47 singleton: any single alphanumeric, `x` and `t` included.
   *
   * Kept because three helpers that strip or slice a *canonical* tag still
   * need to find where an extension run begins. The canonicalizer itself no
   * longer uses this — it lives in the host, on ICU.
   */
  function __pi_is_extension_singleton(subtag) {
    return /^[0-9A-Za-z]$/.test(subtag);
  }

  /**
   * Canonicalize one tag through the host, with Node's own refusals.
   *
   * This used to be a ~300-line hand-written BCP #47 parser here
   * (`__pi_canonical_locale`, `__pi_canonical_unicode_extension`). It is gone
   * because it was wrong: measured against Node v24.16.0 it did not sort
   * variants (`sl-rozaj-biske` came back unsorted), accepted `root` as a
   * language, and raised a `TypeError` for `getCanonicalLocales(5)` where Node
   * answers `[]`. The host now runs ICU's `LocaleCanonicalizer` — the same
   * UTS #35 implementation Node's `Intl` is built from — and this is the
   * round trip. The two `RangeError`s are the host's to choose, because which
   * of the two an extension sees is observable: it is the difference between
   * a tag whose extensions are malformed and one whose language identifier
   * is.
   *
   * @param {string} tag
   * @returns {string}
   */
  function __pi_canonical_locale(tag) {
    const answer = __pi_node_call("intl.locale", { op: "canonical", tag: String(tag) });
    if (answer && answer.__pi_range_error) {
      throw new RangeError(String(answer.__pi_range_error));
    }
    return String(answer);
  }

  /**
   * `Intl.Locale`'s whole getter bag, from the host, with Node's refusals.
   *
   * One round trip for all twelve getters because they are all views of the
   * same parse: an extension that reads `locale.region` and then `locale.script`
   * must not be charged two canonicalizations to learn two fields of one tag.
   *
   * @param {string} tag
   * @param {"info" | "maximize" | "minimize"} op
   * @returns {Record<string, unknown>}
   */
  function __pi_locale_info(tag, op) {
    const answer = __pi_node_call("intl.locale", { op, tag: String(tag) });
    if (answer && answer.__pi_range_error) {
      throw new RangeError(String(answer.__pi_range_error));
    }
    return answer;
  }

  /**
   * A canonical tag with every extension removed.
   *
   * `Intl.Segmenter` reports one: UAX #29 segmentation is
   * language-independent, so `new Intl.Segmenter("en-US-u-nu-arab")` resolves
   * to `en-US` and not to the tag it was handed.
   */
  function __pi_locale_base(canonical) {
    const at = canonical.split("-").findIndex(__pi_is_extension_singleton);
    return at < 0 ? canonical : canonical.split("-").slice(0, at).join("-");
  }

  /**
   * A canonical tag carrying only its `nu` keyword.
   *
   * This is the one extension `Intl.NumberFormat` reports, and the reason the
   * filter exists rather than a blanket strip: Node answers `en-US` for
   * `en-US-u-co-phonebk` and `en-US-u-nu-arab` for `en-US-u-ca-gregory-nu-arab`.
   * A host that echoed the whole extension run back would claim to apply a
   * collation and a calendar it never looked at.
   */
  function __pi_locale_with_numbering_system(canonical) {
    const parts = canonical.split("-");
    const at = parts.findIndex(__pi_is_extension_singleton);
    if (at < 0 || parts[at].toLowerCase() !== "u") return canonical;
    const kept = [];
    let index = at + 1;
    while (index < parts.length && !__pi_is_extension_singleton(parts[index])) {
      if (parts[index].length === 2 && kept.length === 0) {
        kept.push(parts[index].toLowerCase());
        index++;
        while (index < parts.length && parts[index].length > 2) {
          kept.push(parts[index].toLowerCase());
          index++;
        }
        continue;
      }
      index++;
    }
    return kept.length === 0
      ? parts.slice(0, at).join("-")
      : parts.slice(0, at).concat("u", kept).join("-");
  }

  /** The primary language subtag of a canonical tag. */
  function __pi_language_of(canonical) {
    return canonical.split("-")[0].toLowerCase();
  }

  // -------------------------------------------------------------------------
  // `Intl.Segmenter`
  // -------------------------------------------------------------------------

  /**
   * Internal state for the three `Intl` objects, held beside them rather
   * than on them.
   *
   * Node's `Segmenter`, `PluralRules` and `NumberFormat` instances have **no
   * own properties at all** — the state lives in internal slots, which
   * `Object.keys`, `Object.getOwnPropertyNames` and `JSON.stringify` all fail
   * to see, so `JSON.stringify(new Intl.NumberFormat("en-US"))` is `"{}"`. A
   * `this.__locale = …` field is enumerable, which puts eight `__`-prefixed
   * keys into every serialised formatter: an extension that caches one,
   * diffs one or logs one would see them, and the `__` prefix is a naming
   * convention rather than a privacy boundary. A `WeakMap` is what an
   * internal slot looks like from JavaScript, and it costs one lookup.
   */
  const INTL_STATE = new WeakMap();

  /** Granularities UAX #29 defines, and the host serves all three. */
  const INTL_SEGMENTER_GRANULARITIES = ["grapheme", "word", "sentence"];

  class IntlSegmenter {
    constructor(locales, options) {
      // UAX #29 is language-independent, so any well-formed locale is
      // accepted here — including one this shim has no formatting data for.
      const state = {
        locale: __pi_locale_base(__pi_primary_locale(locales)),
        granularity: "grapheme",
      };
      INTL_STATE.set(this, state);
      const granularity =
        options && options.granularity !== undefined ? String(options.granularity) : "grapheme";
      if (!INTL_SEGMENTER_GRANULARITIES.includes(granularity)) {
        throw new RangeError(
          "Value " + granularity + " out of range for Intl.Segmenter options property granularity",
        );
      }
      // `sentence` used to be refused here for lack of an engine: the
      // boundaries came from `unicode-segmentation`, which has no sentence
      // tailor. `src/intl.rs` now segments with ICU4X, so all three
      // granularities are computed in Rust and this shim only validates.
      state.granularity = granularity;
    }

    resolvedOptions() {
      return { locale: INTL_STATE.get(this).locale, granularity: INTL_STATE.get(this).granularity };
    }

    segment(input) {
      const text = String(input);
      const raw = __pi_node_call("intl.segment", {
        text,
        granularity: INTL_STATE.get(this).granularity,
      });
      // Rebuild each record as a fresh object literal so its own-property
      // order is `segment, index, input[, isWordLike]`, which is what Node
      // gives. This is done here rather than relied on from Rust because the
      // host op returns `serde_json::Value`, whose object is a `BTreeMap` and
      // therefore arrives alphabetised as `index, input, segment`. The set is
      // the host's contract; the order is a JavaScript object's shape, and a
      // JavaScript object is built here. `isWordLike` is copied only when
      // present, because at `grapheme` granularity Node has the property
      // **absent** rather than set to `false`.
      //
      // `input` is attached here from the one copy the host sent, not read
      // per record: the host sends it once per call because a record is
      // created per segment, so carrying it per record costs O(segments x
      // input) — 45 KB of ordinary text would arrive as ~2 GB. Assigning the
      // same string to every record is a reference copy, so the observable
      // `record.input === original` is unchanged and costs one pointer.
      const records = raw.records.map((r) => {
        const record = { segment: r.segment, index: r.index, input: raw.input };
        if ("isWordLike" in r) record.isWordLike = r.isWordLike;
        return record;
      });
      let cursor = 0;
      // `containing` and `[Symbol.iterator]` go on a prototype object, not
      // on the returned object: Node's `Segments` has **no own properties**
      // (`Object.getOwnPropertyNames` is `[]`) and its prototype is not
      // `Intl.Segmenter.prototype` either — that one owns exactly
      // `constructor, resolvedOptions, segment`. Putting them on the object
      // literal would make the own-property list read
      // `["containing"]`, which is precisely the kind of shape difference a
      // caller can observe through `Object.keys`-adjacent code.
      const segmentsProto = {};
      segmentsProto[Symbol.iterator] = function () {
        let i = 0;
        return {
          next() {
            if (i >= records.length) return { done: true, value: undefined };
            return { done: false, value: records[i++] };
          },
        };
      };
      segmentsProto.containing = function (index) {
        // Node: `containing(1.5)` finds the segment at 1, and any index
        // outside `[0, length)` — including a negative one — is
        // `undefined`, not a throw.
        const at = Math.trunc(Number(index));
        if (!(at >= 0) || at >= text.length) return undefined;
        // Records are ordered and contiguous, so the containing segment is
        // the last one starting at or before `at`. The cursor is only a
        // cache across calls, never a source of truth: it is re-seated in
        // both directions so a caller that walks backwards is not answered
        // from a stale position.
        while (cursor + 1 < records.length && records[cursor + 1].index <= at) {
          cursor++;
        }
        while (cursor > 0 && records[cursor].index > at) cursor--;
        return records[cursor];
      };
      return Object.create(segmentsProto);
    }
  }
  Object.defineProperty(IntlSegmenter.prototype, Symbol.toStringTag, {
    value: "Intl.Segmenter",
    configurable: true,
  });

  // -------------------------------------------------------------------------
  // `Intl.PluralRules`
  // -------------------------------------------------------------------------

  /**
   * The category list for a resolved locale and rule type, from the host.
   *
   * `kind` is sent on every call — the host cannot tell a `resolvedOptions`
   * from a `select` by its arguments, and guessing wrong would report the
   * cardinal set for an ordinal object, which reads as a valid answer.
   *
   * @param {string} locale
   * @param {string} kind
   * @returns {string[]}
   */
  function __pi_plural_categories(locale, kind) {
    const value = __pi_node_call("intl.plural", { locale: String(locale), kind: String(kind) });
    return Array.isArray(value) ? value.map((name) => String(name)) : [];
  }

  /**
   * Encode a double for the JSON bridge.
   *
   * `JSON.stringify({ value: NaN })` produces `{"value":null}`, so a
   * non-finite number would arrive at the host indistinguishable from
   * `null` — and `select(NaN)` answers `"other"` in Node rather than
   * throwing, so the difference is observable. The three non-finite values
   * are therefore sent as their own spellings, and so is negative zero,
   * which `JSON.stringify` writes as `0`.
   *
   * @param {number} value
   * @returns {number | string}
   */
  function __pi_json_number(value) {
    if (Object.is(value, -0)) return "-0";
    if (Number.isNaN(value)) return "NaN";
    if (value === Infinity) return "Infinity";
    if (value === -Infinity) return "-Infinity";
    return value;
  }

  class IntlPluralRules {
    constructor(locales, options) {
      // Every well-formed tag is accepted: CLDR plural data is in the host
      // (`intl.plural`, `src/intl.rs`), so there is no language list here to
      // be short of. The malformed-tag check is `__pi_canonical_locales`'
      // own, which throws Node's `RangeError`.
      const canonical = __pi_primary_locale(locales);
      // Plural rules resolve to the language only, but **not** when the
      // caller passed nothing: Node answers `en` for
      // `new Intl.PluralRules("en-US")` and `en-US` for
      // `new Intl.PluralRules()`. The difference is that an explicit tag
      // goes through plural-data resolution (keyed by language) while the
      // default locale is adopted whole. Reproduced rather than smoothed
      // over, because a caller that round-trips the resolved locale
      // through a second constructor would otherwise get a different tag.
      const state = {
        locale: locales === undefined ? canonical : __pi_language_of(canonical),
        type: "cardinal",
      };
      INTL_STATE.set(this, state);
      const type = options && options.type !== undefined ? String(options.type) : "cardinal";
      if (type !== "cardinal" && type !== "ordinal") {
        throw new RangeError(
          "Value " + type + " out of range for Intl.PluralRules options property type",
        );
      }
      state.type = type;
    }

    resolvedOptions() {
      return {
        locale: INTL_STATE.get(this).locale,
        type: INTL_STATE.get(this).type,
        minimumIntegerDigits: 1,
        minimumFractionDigits: 0,
        maximumFractionDigits: 3,
        // The set is the resolved language's own, in CLDR declaration
        // order — `en` ordinal is `one, two, few, other` but `ru` cardinal
        // is `one, few, many, other`, so this cannot be a constant.
        pluralCategories: __pi_plural_categories(
          INTL_STATE.get(this).locale,
          INTL_STATE.get(this).type,
        ),
        roundingIncrement: 1,
        roundingMode: "halfExpand",
        roundingPriority: "auto",
        trailingZeroDisplay: "auto",
      };
    }

    select(value) {
      const number = __pi_to_number(value, "Intl.PluralRules.prototype.select");
      return __pi_node_call("intl.plural", {
        locale: INTL_STATE.get(this).locale,
        kind: INTL_STATE.get(this).type,
        value: __pi_json_number(number),
      });
    }

    selectRange() {
      // Present because Node has it, and it throws: the operand pair needs
      // CLDR plural ranges (`one…other` spanning), which is the same data
      // dependency the categories themselves come from and is not
      // approximated here.
      throw intlUnsupported("Intl.PluralRules.prototype.selectRange");
    }
  }
  Object.defineProperty(IntlPluralRules.prototype, Symbol.toStringTag, {
    value: "Intl.PluralRules",
    configurable: true,
  });

  // -------------------------------------------------------------------------
  // `Intl.NumberFormat`
  // -------------------------------------------------------------------------

  /**
   * Symbols for the currencies a corpus extension is likely to name.
   *
   * Placement is the `en` pattern (symbol before the number) for every
   * entry, so a code absent from this table is formatted as
   * `"XYZ 1.00"` — which is also Node's own answer for an unrecognised
   * code, measured — rather than being guessed at.
   */
  /**
   * `ToNumber` as the `Intl` methods spell it: a `BigInt` is a `TypeError`,
   * `undefined` is `NaN`, and an object goes through `valueOf`.
   *
   * @param {unknown} value
   * @param {string} where
   * @returns {number}
   */
  function __pi_to_number(value, where) {
    if (typeof value === "bigint") {
      throw new TypeError("Cannot convert a BigInt value to a number in " + where);
    }
    if (value === undefined) return NaN;
    if (typeof value === "object" && value !== null) {
      if (typeof value.valueOf === "function") return __pi_to_number(value.valueOf(), where);
      return NaN;
    }
    return Number(value);
  }

  /**
   * Node's own rejection text for an option value outside its set.
   *
   * @param {unknown} value
   * @param {string} name
   * @returns {RangeError}
   */
  function __pi_number_bad_option(value, name) {
    return new RangeError(
      "Value " + value + " out of range for Intl.NumberFormat options property " + name,
    );
  }

  /**
   * One of a fixed set of option values, or Node's `RangeError`.
   *
   * @param {Record<string, unknown>} options
   * @param {string} name
   * @param {string[]} allowed
   * @param {string} fallback
   * @returns {string}
   */
  function __pi_number_choice(options, name, allowed, fallback) {
    if (options[name] === undefined) return fallback;
    const value = String(options[name]);
    if (!allowed.includes(value)) throw __pi_number_bad_option(value, name);
    return value;
  }

  /**
   * An integer option, or Node's `RangeError`; `undefined` when absent.
   *
   * The truncating conversion is Node's: `{minimumFractionDigits: 2.5}`
   * resolves to `2`, not to a `RangeError`, so this is `ToIntegerOrInfinity`
   * followed by the range check and not an integrality test.
   *
   * @param {Record<string, unknown>} options
   * @param {string} name
   * @param {number} min
   * @param {number} max
   * @returns {number | undefined}
   */
  function __pi_number_count(options, name, min, max) {
    if (options[name] === undefined) return undefined;
    const value = Math.trunc(Number(options[name]));
    if (!(value >= min && value <= max)) {
      throw new RangeError(name + " value is out of range.");
    }
    return value;
  }

  /**
   * Raise whatever the host said the constructor cannot accept.
   *
   * Two shapes come back: `__pi_intl_error` is an answer the host owns (is
   * this unit identifier real?) and is raised verbatim, `__pi_unsupported` is
   * a capability the host does not have and becomes the same named error
   * every other unimplemented `Intl` surface raises.
   *
   * @param {unknown} answer
   */
  function __pi_number_reject(answer) {
    if (answer === null || typeof answer !== "object") return;
    if (answer.__pi_intl_error) {
      const error = new Error(String(answer.__pi_intl_error.message));
      error.name = String(answer.__pi_intl_error.name);
      throw error;
    }
    if (answer.__pi_unsupported) throw intlUnsupported(String(answer.__pi_unsupported));
  }

  /** The parts of one formatted number, from the host. */
  function __pi_number_parts(fmt, number) {
    const state = INTL_STATE.get(fmt);
    const answer = __pi_node_call("intl.number", {
      locale: state.wireLocale,
      style: state.style,
      notation: state.notation,
      signDisplay: state.signDisplay,
      // `false` is a value of its own in `resolvedOptions` and an absence of
      // grouping on the wire; the host only knows the four CLDR strategies.
      useGrouping: state.useGrouping === false ? "never" : state.useGrouping,
      minFractionDigits: state.minimumFractionDigits,
      maxFractionDigits: state.maximumFractionDigits,
      minIntegerDigits: state.minimumIntegerDigits,
      minSignificantDigits: state.minimumSignificantDigits,
      maxSignificantDigits: state.maximumSignificantDigits,
      roundingMode: state.roundingMode,
      roundingIncrement: state.roundingIncrement,
      roundingPriority: state.roundingPriority,
      trimTrailingZeros: false,
      currency: state.currency,
      // `currencySign` only changes how a negative amount is bracketed, and
      // the host has no CLDR pattern to choose between, so it travels as the
      // option itself rather than as a second display value.
      currencySign: state.currencySign,
      unit: state.unit,
      display: state.display,
      value: __pi_json_number(number),
    });
    __pi_number_reject(answer);
    if (!Array.isArray(answer)) throw intlUnsupported("Intl.NumberFormat");
    return answer.map((part) => ({ type: String(part.type), value: String(part.value) }));
  }

  class IntlNumberFormat {
    constructor(locales, options) {
      // Every well-formed tag is accepted: the separators, the symbols, the
      // currency exponents and the compact patterns are CLDR data in the host
      // (`intl.number`, `src/intl/number.rs`), so there is no language list
      // here to be short of. The canonical-tag check is the only rejection,
      // and it is `__pi_canonical_locales`' own.
      const opts =
        options === null || (typeof options !== "object" && typeof options !== "function")
          ? {}
          : options || {};
      const style = __pi_number_choice(
        opts,
        "style",
        ["decimal", "percent", "currency", "unit"],
        "decimal",
      );
      const canonical = __pi_primary_locale(locales);
      const state = {
        locale: __pi_locale_with_numbering_system(canonical),
        // The locale as the host sees it, whole: `numberingSystem` is a
        // Unicode extension in CLDR, so it travels as one and the host
        // resolves it, answering `"latn"` for an identifier it has no digits
        // for. That is the only extension the host needs, and dropping the
        // rest here would cost the answer without changing it.
        wireLocale: canonical,
        style,
        currency: undefined,
        currencyDisplay: undefined,
        currencySign: undefined,
        unit: undefined,
        unitDisplay: undefined,
        compactDisplay: undefined,
        notation: "standard",
        signDisplay: "auto",
        useGrouping: "auto",
        numberingSystem: "latn",
        minimumIntegerDigits: 1,
        minimumFractionDigits: 0,
        maximumFractionDigits: 3,
        minimumSignificantDigits: undefined,
        maximumSignificantDigits: undefined,
        roundingIncrement: 1,
        roundingMode: "halfExpand",
        roundingPriority: "auto",
        trailingZeroDisplay: "auto",
        display: "short",
      };
      INTL_STATE.set(this, state);

      const displayOf = () =>
        state.style === "currency"
          ? state.currencyDisplay
          : state.style === "unit"
            ? state.unitDisplay
            : state.notation === "compact"
              ? state.compactDisplay
              : "short";

      if (style === "currency") {
        if (opts.currency === undefined) {
          throw new TypeError("Currency code is required with currency style.");
        }
        const currency = String(opts.currency);
        if (!/^[A-Za-z]{3}$/.test(currency)) {
          throw new RangeError("Invalid currency code : " + currency);
        }
        state.currency = currency.toUpperCase();
        state.currencyDisplay = __pi_number_choice(
          opts,
          "currencyDisplay",
          ["symbol", "narrowSymbol", "code", "name"],
          "symbol",
        );
        state.currencySign = __pi_number_choice(opts, "currencySign", ["standard", "accounting"], "standard");
      } else if (style === "unit") {
        state.unit = opts.unit === undefined ? "" : String(opts.unit);
        state.unitDisplay = __pi_number_choice(opts, "unitDisplay", ["short", "long", "narrow"], "short");
      }

      state.notation = __pi_number_choice(
        opts,
        "notation",
        ["standard", "scientific", "compact"],
        "standard",
      );
      if (state.notation === "compact") {
        state.compactDisplay = __pi_number_choice(
          opts,
          "compactDisplay",
          ["short", "long", "narrow"],
          "short",
        );
      }
      state.signDisplay = __pi_number_choice(
        opts,
        "signDisplay",
        ["auto", "always", "never", "exceptZero", "negative"],
        "auto",
      );
      state.roundingMode = __pi_number_choice(
        opts,
        "roundingMode",
        [
          "ceil",
          "floor",
          "expand",
          "trunc",
          "halfCeil",
          "halfFloor",
          "halfExpand",
          "halfTrunc",
          "halfEven",
        ],
        "halfExpand",
      );
      state.roundingPriority = __pi_number_choice(
        opts,
        "roundingPriority",
        ["auto", "morePrecision", "lessPrecision"],
        "auto",
      );
      // `trailingZeroDisplay` exists in the specification and in the host's
      // options, but Node rejects every value but `auto`, so accepting
      // `trimIfInteger` here would be an answer Node does not give.
      state.trailingZeroDisplay = __pi_number_choice(
        opts,
        "trailingZeroDisplay",
        ["auto"],
        "auto",
      );

      // `useGrouping` is the one option whose *type* varies: a boolean, or one
      // of four strings, where `"true"` and `"false"` are the spellings the
      // older editions used and both resolve to `"auto"`.
      const grouping = opts.useGrouping;
      if (grouping === undefined) {
        state.useGrouping = state.notation === "compact" ? "min2" : "auto";
      } else if (grouping === true) {
        state.useGrouping = "always";
      } else if (grouping === false) {
        state.useGrouping = false;
      } else {
        const value = String(grouping);
        state.useGrouping = value === "true" || value === "false" || value === "auto" ? "auto" : value;
        if (!["auto", "always", "min2"].includes(state.useGrouping)) {
          throw __pi_number_bad_option(value, "useGrouping");
        }
      }

      state.minimumIntegerDigits = __pi_number_count(opts, "minimumIntegerDigits", 1, 21) ?? 1;
      const roundingIncrement = __pi_number_count(opts, "roundingIncrement", 1, 5000) ?? 1;
      if (![1, 2, 5, 25, 50, 100, 250, 500, 1000, 2500, 5000].includes(roundingIncrement)) {
        throw new RangeError("roundingIncrement value is out of range.");
      }
      state.roundingIncrement = roundingIncrement;

      // The digit options, in the order the specification reads them. Which of
      // the two *sets* is resolved is the part that is easy to get wrong:
      // explicit `roundingPriority` asks for both, and otherwise the presence
      // of a significant-digit option decides that fraction digits are not
      // wanted at all. Both are measured, not restated — `resolvedOptions`
      // shows which keys exist, so getting this wrong is visible.
      const givenMinFraction = __pi_number_count(opts, "minimumFractionDigits", 0, 100);
      const givenMaxFraction = __pi_number_count(opts, "maximumFractionDigits", 0, 100);
      const givenMinSignificant = __pi_number_count(opts, "minimumSignificantDigits", 1, 21);
      const givenMaxSignificant = __pi_number_count(opts, "maximumSignificantDigits", 1, 21);
      const hasFraction = givenMinFraction !== undefined || givenMaxFraction !== undefined;
      const hasSignificant = givenMinSignificant !== undefined || givenMaxSignificant !== undefined;
      if (roundingIncrement !== 1) {
        if (!hasFraction) {
          throw new RangeError("maximumFractionDigits value is out of range.");
        }
        if (givenMinFraction !== givenMaxFraction) {
          throw new RangeError("maximumFractionDigits value is out of range.");
        }
      }
      const explicitPriority = state.roundingPriority !== "auto";
      // Compact with no digit option at all is the one case where the whole
      // compact block applies at once: fraction digits `0/0`, significant
      // digits `1/2`, and `morePrecision`. Naming any digit option drops the
      // block, which is why `{notation:"compact", minimumFractionDigits:1}`
      // resolves to `1/3` and not to the `1/0` the block would give.
      //
      // The block is resolved, not faked. Pre-rounding to zero fraction
      // digits would make `1.5` a `2`, and pre-rounding to two significant
      // digits would make `123456` a `120K`; `morePrecision` is what picks
      // `1.5` and `123K`, and the host implements that comparison.
      const compactDefaults = state.notation === "compact" && !hasFraction && !hasSignificant;
      const needSignificant = explicitPriority || hasSignificant || compactDefaults;
      const needFraction = explicitPriority || compactDefaults || !hasSignificant;
      if (needSignificant) {
        state.minimumSignificantDigits = givenMinSignificant ?? 1;
        state.maximumSignificantDigits = givenMaxSignificant ?? (compactDefaults ? 2 : 21);
        if (state.minimumSignificantDigits > state.maximumSignificantDigits) {
          throw new RangeError("maximumSignificantDigits value is out of range.");
        }
      }
      if (needFraction) {
        const byStyle = compactDefaults
          ? 0
          : state.style === "currency"
            ? 2
            : state.style === "percent"
              ? 0
              : 3;
        state.minimumFractionDigits = givenMinFraction ?? 0;
        state.maximumFractionDigits =
          givenMaxFraction ?? Math.max(byStyle, state.minimumFractionDigits);
        if (state.minimumFractionDigits > state.maximumFractionDigits) {
          throw new RangeError("maximumFractionDigits value is out of range.");
        }
      }
      if (compactDefaults) state.roundingPriority = "morePrecision";
      if (!needFraction) {
        // The pair that was not resolved is *absent*, not defaulted: Node's
        // `resolvedOptions()` for `{maximumSignificantDigits: 3}` has no
        // `minimumFractionDigits` key at all, and reporting a default it never
        // chose is the difference between "this host resolved the option" and
        // "this host has an opinion about an option nobody passed".
        state.minimumFractionDigits = undefined;
        state.maximumFractionDigits = undefined;
      }

      // Two answers only the host has: the locale's numbering system, which
      // is not always `latn`, and the ISO 4217 exponent, which is `0` for
      // `JPY` and `4` for `UYW` — so the defaults above are the style's
      // until the host says otherwise.
      const numberingSystem =
        opts.numberingSystem === undefined ? "" : String(opts.numberingSystem);
      if (numberingSystem !== "") {
        state.wireLocale += "-u-nu-" + numberingSystem;
      }
      // `display` is whichever of the three display options applies to the
      // style, and it is a value of its own on the wire: the host picks a
      // different ICU4X constructor for `code` than for `symbol`, so leaving
      // it unset would silently answer every currency as a symbol.
      state.display = displayOf();
      const resolved = __pi_node_call("intl.number.resolve", {
        locale: state.wireLocale,
        style,
        notation: state.notation,
        currency: state.currency,
        unit: state.unit,
        display: state.display,
      });
      __pi_number_reject(resolved);
      if (resolved && typeof resolved === "object") {
        state.numberingSystem = String(resolved.numberingSystem || "latn");
        if (resolved.currencyFractionDigits !== null && resolved.currencyFractionDigits !== undefined) {
          const digits = Number(resolved.currencyFractionDigits);
          if (!hasFraction && !state.compactDefaults && state.style === "currency") {
            state.minimumFractionDigits = digits;
            state.maximumFractionDigits = digits;
          }
        }
      }
    }

    resolvedOptions() {
      const state = INTL_STATE.get(this);
      const resolved = {
        locale: state.locale,
        numberingSystem: state.numberingSystem,
        style: state.style,
      };
      // The style-only keys are absent (not `undefined`) for the other
      // styles, and `JSON.stringify` / `Object.keys` both drop an
      // explicitly-`undefined` value, so they are added conditionally.
      if (state.style === "currency") {
        resolved.currency = state.currency;
        resolved.currencyDisplay = state.currencyDisplay;
        resolved.currencySign = state.currencySign;
      } else if (state.style === "unit") {
        resolved.unit = state.unit;
        resolved.unitDisplay = state.unitDisplay;
      }
      resolved.minimumIntegerDigits = state.minimumIntegerDigits;
      // Significant digits and fraction digits are two halves of one choice:
      // a host that reported both for a caller who named only one would make
      // `resolvedOptions()` disagree with the value it formats.
      if (state.minimumSignificantDigits !== undefined) {
        resolved.minimumSignificantDigits = state.minimumSignificantDigits;
        resolved.maximumSignificantDigits = state.maximumSignificantDigits;
      }
      if (state.minimumFractionDigits !== undefined) {
        resolved.minimumFractionDigits = state.minimumFractionDigits;
        resolved.maximumFractionDigits = state.maximumFractionDigits;
      }
      resolved.useGrouping = state.useGrouping;
      resolved.notation = state.notation;
      if (state.notation === "compact") resolved.compactDisplay = state.compactDisplay;
      resolved.signDisplay = state.signDisplay;
      resolved.roundingIncrement = state.roundingIncrement;
      resolved.roundingMode = state.roundingMode;
      resolved.roundingPriority = state.roundingPriority;
      resolved.trailingZeroDisplay = state.trailingZeroDisplay;
      return resolved;
    }

    formatToParts(value) {
      return __pi_number_parts(this, __pi_to_number(value, "Intl.NumberFormat.prototype.format"));
    }

    /** @param {unknown} value */
    format(value) {
      return __pi_number_parts(
        this,
        __pi_to_number(value, "Intl.NumberFormat.prototype.format"),
      )
        .map((part) => part.value)
        .join("");
    }

    formatRange(start, end) {
      // Node: `3–5`, `5–3`, `1–2.5`, `1–∞`. The finite case is served by
      // formatting each end; the non-finite one needs CLDR's range
      // patterns and throws rather than guessing a separator.
      if (start === undefined || end === undefined) {
        throw new TypeError("formatRange requires 2 arguments");
      }
      const a = __pi_to_number(start, "Intl.NumberFormat.prototype.formatRange");
      const b = __pi_to_number(end, "Intl.NumberFormat.prototype.formatRange");
      if (!Number.isFinite(a) || !Number.isFinite(b)) {
        throw intlUnsupported("Intl.NumberFormat.prototype.formatRange with a non-finite bound");
      }
      // The arguments are formatted, not the numbers, so a caller that
      // passed a string with more precision than the format keeps is
      // formatted the way Node formats it.
      return this.format(start) + "–" + this.format(end);
    }

    formatRangeToParts() {
      throw intlUnsupported("Intl.NumberFormat.prototype.formatRangeToParts");
    }
  }
  Object.defineProperty(IntlNumberFormat.prototype, Symbol.toStringTag, {
    value: "Intl.NumberFormat",
    configurable: true,
  });

  // -------------------------------------------------------------------------
  // `Intl.Locale`
  // -------------------------------------------------------------------------

  /**
   * The getter names `Intl.Locale.prototype` defines on Node v24.16.0, in the
   * order Node's `getOwnPropertyNames` reports them, together with the key
   * each reads out of the host's bag.
   *
   * These are accessors, not data properties, and they are non-enumerable —
   * both are observable: `Object.keys(locale)` is `[]` on Node and an
   * enumerable field would put twelve keys on every instance, and
   * `JSON.stringify(locale)` would leak them where Node emits `{}`. The bag
   * itself lives in `INTL_STATE`, so the instance has no own properties at all,
   * exactly as Node's has none.
   *
   * A getter that is absent from the bag returns `undefined`, which is Node's
   * answer for a tag that does not carry that keyword — so the absence is not
   * a special case here, it is the value. `firstDayOfWeek` is the one name
   * that does not match its host key: the bag field is `weekday` because that
   * is what the `fw` `u` keyword is called in UTS #35, and the property was
   * renamed in ECMA-402.
   */
  const INTL_LOCALE_GETTERS = [
    ["language", "language"],
    ["script", "script"],
    ["region", "region"],
    ["baseName", "baseName"],
    ["calendar", "calendar"],
    ["caseFirst", "caseFirst"],
    ["collation", "collation"],
    ["firstDayOfWeek", "weekday"],
    ["hourCycle", "hourCycle"],
    ["numeric", "numeric"],
    ["numberingSystem", "numberingSystem"],
  ];

  class IntlLocale {
    constructor(tag) {
      // The first argument is a locale *identifier*, not a locale *list*, so
      // there is nothing to fall back to the way there is for a formatting
      // constructor. Node draws the line in a way that is easy to get wrong
      // (all measured on v24.16.0):
      //
      //   * `undefined` / `null` / a number / a boolean  → `TypeError`
      //   * a string that is empty, or an object whose `ToString` is empty
      //     (an empty array, `{toString:()=>""}`)          → `RangeError`
      //
      // The *message* is the same for both, so an extension that branches on
      // `e.name` sees a difference this has to reproduce. A non-empty
      // non-string is then coerced with `ToString` — `{toString:()=>"en-US"}`
      // is a valid locale, and `["en-US", "fr"]` joins to `"en-US,fr"`, which
      // the host rejects as malformed rather than reading `tag[0]`.
      if (
        tag === undefined ||
        tag === null ||
        (typeof tag !== "string" && typeof tag !== "object")
      ) {
        throw new TypeError(
          "First argument to Intl.Locale constructor can't be empty or missing",
        );
      }
      const identifier = String(tag);
      if (identifier === "") {
        throw new RangeError(
          "First argument to Intl.Locale constructor can't be empty or missing",
        );
      }
      // `info` reports the whole getter bag, including the canonical `tag`
      // that `toString()` returns, so one round trip covers the instance.
      const state = __pi_locale_info(identifier, "info");
      INTL_STATE.set(this, state);
    }

    toString() {
      return INTL_STATE.get(this).tag;
    }

    maximize() {
      return __pi_locale_from(__pi_locale_info(this.toString(), "maximize"));
    }

    minimize() {
      return __pi_locale_from(__pi_locale_info(this.toString(), "minimize"));
    }
  }

  /**
   * The seven properties Node's `Intl.Locale.prototype` also defines, which
   * answer with the *set* of values a locale supports rather than a value the
   * tag already carries: `calendars`, `collations`, `hourCycles`,
   * `numberingSystems`, `textInfo`, `timeZones`, `weekInfo`.
   *
   * They are defined rather than omitted, and they throw rather than return
   * `undefined`, for one reason: on Node they return real answers
   * (`new Intl.Locale("en-US").calendars` is `["gregory"]`,
   * `.weekInfo` is `{firstDay: 7, weekend: [6, 7]}` — measured), so an
   * extension that feature-detects with `if (locale.calendars)` gets a
   * different branch here than it does on Node. Throwing says "this host
   * cannot answer" where returning `undefined` would say "this locale has
   * none" — the same reasoning as [`intlUnsupported`] itself.
   *
   * They are not implemented because each one is a CLDR *available-values*
   * query over data `icu4x`'s compiled-data build does not expose through the
   * locale formatter this host already uses. Adding them means adding
   * `icu_provider` available-value lookups per locale — real work, tracked
   * rather than faked with an empty array, which would read as "this locale
   * supports nothing" and silently break the extension.
   *
   * @type {readonly string[]}
   */
  const INTL_LOCALE_SET_PROPERTIES = [
    "calendars",
    "collations",
    "hourCycles",
    "numberingSystems",
    "textInfo",
    "timeZones",
    "weekInfo",
  ];

  for (const [name, key] of INTL_LOCALE_GETTERS) {
    Object.defineProperty(IntlLocale.prototype, name, {
      get() {
        // The host sends `null` for an absent value, because JSON has no
        // `undefined`; Node answers `undefined` for every getter whose tag
        // does not carry it (`new Intl.Locale("en").script` is `undefined`,
        // and so is `.language` for the unknown `und`). Mapping here rather
        // than at the host keeps one conversion point and makes the
        // distinction observable exactly where Node makes it.
        const value = INTL_STATE.get(this)[key];
        return value === null ? undefined : value;
      },
      // Node's descriptors are enumerable:false and configurable:true. A
      // getter-only accessor with `configurable: false` would make the
      // prototype unpatchable, which Node's is not.
      enumerable: false,
      configurable: true,
    });
  }

  for (const name of INTL_LOCALE_SET_PROPERTIES) {
    Object.defineProperty(IntlLocale.prototype, name, {
      get() {
        throw intlUnsupported("Intl.Locale.prototype." + name);
      },
      enumerable: false,
      configurable: true,
    });
  }

  // The seven `get*` methods come last, after the getters and the set
  // properties, because `Object.getOwnPropertyNames(Intl.Locale.prototype)`
  // is observable and Node's order is exactly: `constructor, toString,
  // maximize, minimize`, the eleven value getters, the seven set properties,
  // then these seven methods (measured on v24.16.0). Defining them in the
  // class body would put them *before* the getters, since the class's own
  // methods are installed first.
  const INTL_LOCALE_ACCESSOR_METHODS = {
    getCalendars() {
      throw intlUnsupported("Intl.Locale.prototype.getCalendars");
    },
    getCollations() {
      throw intlUnsupported("Intl.Locale.prototype.getCollations");
    },
    getHourCycles() {
      throw intlUnsupported("Intl.Locale.prototype.getHourCycles");
    },
    getNumberingSystems() {
      throw intlUnsupported("Intl.Locale.prototype.getNumberingSystems");
    },
    getTimeZones() {
      throw intlUnsupported("Intl.Locale.prototype.getTimeZones");
    },
    getTextInfo() {
      throw intlUnsupported("Intl.Locale.prototype.getTextInfo");
    },
    getWeekInfo() {
      throw intlUnsupported("Intl.Locale.prototype.getWeekInfo");
    },
  };

  for (const name of Object.keys(INTL_LOCALE_ACCESSOR_METHODS)) {
    Object.defineProperty(IntlLocale.prototype, name, {
      value: INTL_LOCALE_ACCESSOR_METHODS[name],
      writable: true,
      enumerable: false,
      configurable: true,
    });
  }

  Object.defineProperty(IntlLocale.prototype, Symbol.toStringTag, {
    value: "Intl.Locale",
    configurable: true,
  });

  // The class is declared `IntlLocale`, and both of these are observable:
  // `Intl.Locale.name` is `"Locale"` on Node and an extension that writes its
  // own class name into a user-agent string or an error message would differ.
  Object.defineProperty(IntlLocale, "name", { value: "Locale", configurable: true });

  /**
   * Build an `Intl.Locale` from a bag the host already produced.
   *
   * `maximize()` and `minimize()` return a *new* `Intl.Locale` on Node, not
   * the same instance with different fields — so they cannot be
   * `Object.create(this)` over a swapped bag, because the prototype has to be
   * the real one for `instanceof` to hold.
   *
   * @param {Record<string, unknown>} bag
   * @returns {IntlLocale}
   */
  function __pi_locale_from(bag) {
    const locale = Object.create(IntlLocale.prototype);
    INTL_STATE.set(locale, bag);
    return locale;
  }

  // -------------------------------------------------------------------------
  // `Intl.ListFormat`
  // -------------------------------------------------------------------------

  /** The three `type`s ECMA-402 defines, in the order the spec lists them. */
  const INTL_LIST_TYPES = ["conjunction", "disjunction", "unit"];
  /** The three `style`s. `long` is the default. */
  const INTL_LIST_STYLES = ["long", "short", "narrow"];

  class IntlListFormat {
    constructor(locales, options) {
      const type = options && options.type !== undefined ? String(options.type) : "conjunction";
      if (!INTL_LIST_TYPES.includes(type)) {
        throw new RangeError(
          "Value " + type + " out of range for Intl.ListFormat options property type",
        );
      }
      const style = options && options.style !== undefined ? String(options.style) : "long";
      if (!INTL_LIST_STYLES.includes(style)) {
        throw new RangeError(
          "Value " + style + " out of range for Intl.ListFormat options property style",
        );
      }
      // The host resolves the first locale that canonicalizes, which is where
      // a malformed tag raises Node's `Incorrect locale information provided`.
      const locale = __pi_primary_locale(locales);
      INTL_STATE.set(this, { locale, type, style });
    }

    resolvedOptions() {
      const state = INTL_STATE.get(this);
      return { locale: state.locale, type: state.type, style: state.style };
    }

    format(list) {
      const state = INTL_STATE.get(this);
      const items = __pi_list_items(list);
      const answer = __pi_node_call("intl.list", {
        locale: state.locale,
        type: state.type,
        style: state.style,
        items,
      });
      if (answer && answer.__pi_unsupported) {
        throw intlUnsupported(String(answer.__pi_unsupported));
      }
      return String(answer);
    }

    formatToParts(list) {
      const state = INTL_STATE.get(this);
      const items = __pi_list_items(list);
      const answer = __pi_node_call("intl.list", {
        locale: state.locale,
        type: state.type,
        style: state.style,
        items,
        // The presence of this key is the mode: the parts come out of the
        // same annotated write that produces the string, so asking for both
        // separately would be two identical round trips.
        parts: true,
      });
      if (answer && answer.__pi_unsupported) {
        throw intlUnsupported(String(answer.__pi_unsupported));
      }
      return answer.map((part) => ({ type: part.kind, value: part.value }));
    }
  }

  /**
   * The list `format` / `formatToParts` was given, as strings.
   *
   * The argument is an *iterable of strings*, not an array, and both halves
   * are observable on Node: `format("abc")` formats the three characters of
   * the string, and `format([1, 2])` is a `TypeError` — the elements are not
   * coerced, so a host that does `items.map(String)` answers `"1 and 2"`
   * where Node throws `Iterable yielded 1 which is not a string`.
   *
   * @param {unknown} list
   * @returns {string[]}
   */
  function __pi_list_items(list) {
    if (list === undefined || list === null) return [];
    const items = [];
    for (const entry of list) {
      if (typeof entry !== "string") {
        throw new TypeError("Iterable yielded " + String(entry) + " which is not a string");
      }
      items.push(entry);
    }
    return items;
  }

  Object.defineProperty(IntlListFormat.prototype, Symbol.toStringTag, {
    value: "Intl.ListFormat",
    configurable: true,
  });

  // Same reasoning as `IntlLocale.name`, plus the arity: a `class` body's
  // `.length` is its constructor's parameter count, so this one reports 2
  // where Node reports 0 (measured — `Intl.ListFormat` is declared with no
  // required parameters, and `Intl.NumberFormat` on Node is also 0).
  Object.defineProperty(IntlListFormat, "name", {
    value: "ListFormat",
    configurable: true,
  });
  Object.defineProperty(IntlListFormat, "length", { value: 0, configurable: true });

  // -------------------------------------------------------------------------
  // The namespace
  // -------------------------------------------------------------------------

  /**
   * Whether a plain call is legal, per constructor, measured on Node:
   * `Intl.Segmenter("en")` and `Intl.PluralRules("en")` both throw
   * `TypeError: Constructor Intl.X requires 'new'`, while
   * `Intl.NumberFormat("en-US")` is **callable** and returns a working
   * instance — ECMA-402 lists `NumberFormat` among the constructors that
   * take an optional `new`. The three are separate `class` bodies here and a
   * `class` body cannot read `new.target`, so the distinction is made from
   * outside: a `Proxy` `apply` trap fires only on a plain call and
   * `construct` falls through to the class untouched.
   *
   * Without it all three would report QuickJS's own "class constructors must
   * be invoked with 'new'", which is the wrong message for two of them and
   * outright wrong behaviour for the third.
   */
  function __pi_intl_constructor(NativeClass, label, callableWithoutNew) {
    if (callableWithoutNew) {
      return new Proxy(NativeClass, {
        apply(target, _thisArg, args) {
          return Reflect.construct(target, args);
        },
      });
    }
    return new Proxy(NativeClass, {
      apply() {
        throw new TypeError("Constructor " + label + " requires 'new'");
      },
    });
  }

  const IntlNamespace = {
    Segmenter: __pi_intl_constructor(IntlSegmenter, "Intl.Segmenter", false),
    PluralRules: __pi_intl_constructor(IntlPluralRules, "Intl.PluralRules", false),
    NumberFormat: __pi_intl_constructor(IntlNumberFormat, "Intl.NumberFormat", true),
    // `Locale` and `ListFormat` are both `new`-only, measured on Node v24.16.0.
    Locale: __pi_intl_constructor(IntlLocale, "Intl.Locale", false),
    ListFormat: __pi_intl_constructor(IntlListFormat, "Intl.ListFormat", false),
    getCanonicalLocales: function getCanonicalLocales(locales) {
      return __pi_canonical_locales(locales);
    },
  };

  /**
   * `Intl.Segmenter.supportedLocalesOf` is the one query worth answering
   * truthfully: segmentation is implemented for every language, so an `en`
   * request is supported. Node returns `["en"]` for `["en", "zz-ZZ"]`
   * because `zz` is not a language it knows; here the answer is "the ones
   * whose primary subtag is a language UAX #29 covers", which is every
   * well-formed tag — so a malformed one still throws, and `zz-ZZ` is
   * reported as supported. Divergence recorded, not hidden: no corpus
   * extension calls this, and the alternative (a hardcoded list of
   * language codes) would be a list that is wrong in a way that is
   * invisible.
   */
  IntlSegmenter.supportedLocalesOf = function supportedLocalesOf(locales) {
    return __pi_canonical_locales(locales);
  };
  // Plural data is CLDR's, not a list this shim keeps, so the answer is
  // every well-formed tag. The one case this gets wrong is a language ICU
  // has no rules for: Node reports it as unsupported and this reports it as
  // supported, because there is no way to ask the host "do you have data
  // for exactly this language" as opposed to "what do you answer for it",
  // and the answer for an unknown language is CLDR root's `other` — which
  // is also what a language with no distinct rules answers. No corpus
  // extension calls this; the divergence is named rather than hidden.
  IntlPluralRules.supportedLocalesOf = function supportedLocalesOf(locales) {
    return __pi_canonical_locales(locales);
  };
  // Number formatting data is CLDR's and covers every language, so the
  // answer is every well-formed tag — the same answer `PluralRules` gives.
  // The one case this gets wrong is a locale ICU4X has no numbers for: Node
  // reports it unsupported and this reports it supported, because the host
  // has no way to ask "do you have data for exactly this language" as
  // opposed to "what do you answer for it", and the answer for an unknown
  // locale is CLDR root's own.
  IntlNumberFormat.supportedLocalesOf = function supportedLocalesOf(locales) {
    return __pi_canonical_locales(locales);
  };
  // List patterns are CLDR's and cover every language, so this is every
  // well-formed tag — the same answer the other three give, for the same
  // reason (the host cannot be asked "do you have data for exactly this
  // language", only "what do you answer for it").
  IntlListFormat.supportedLocalesOf = function supportedLocalesOf(locales) {
    return __pi_canonical_locales(locales);
  };
  // `Intl.Locale` deliberately has **no** `supportedLocalesOf`: on Node
  // v24.16.0 its own properties are exactly `length`, `name` and
  // `prototype`. Adding one would make `Object.getOwnPropertyNames(Intl.Locale)`
  // differ, which is observable.

  globalThis.Intl = IntlNamespace;
})();
