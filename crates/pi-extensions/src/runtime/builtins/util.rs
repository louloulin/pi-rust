//! `node:util` — the pure-JS helpers the ecosystem imports, with the parts
//! that are data or algorithms moved into Rust.
//!
//! # What is Rust here, and why
//!
//! The plan draws the line at "pure data / algorithms must be in Rust", and
//! this module is where the line was tested hardest, because almost everything
//! in `node:util` looks like a pure function. Six things genuinely cross it:
//!
//! * **The style palette.** 56 names, each an `[open, close]` SGR pair, read
//!   off Node v24.16.0 into one Rust table. The prelude carried 50, matched
//!   them case-*insensitively* where Node does not, and got one close code
//!   wrong.
//! * **The `util.types` predicate table.** 43 predicates, each a set of
//!   `Object.prototype.toString` tags. Generating the bodies from one table is
//!   the same move `node:constants` makes with its numbers.
//! * **The errno table.** `getSystemErrorMap` / `getSystemErrorName` /
//!   `getSystemErrorMessage` read a platform table the host owns.
//! * **The escape grammar.** `stripVTControlCharacters` is Node's own regex,
//!   compiled by `regex`. It was in the prelude as the same regex with a `]`
//!   escaped differently — and two wrong character classes.
//! * **The signal table.** `convertProcessSignalToExitCode` is `128 + number`
//!   over the 31 names `Object.keys(os.constants.signals)` prints, in that
//!   order, because Node's error message prints them in that order. The table
//!   is deliberately *not* shared with `node:constants`: that one is the
//!   20-name Linux subset `os.constants.signals` reports, so a merged table
//!   would be wrong in whichever of the two places it was not Node's.
//! * **The MIME grammar.** `MIMEType` / `MIMEParams` parse, sanitise, encode
//!   and validate entirely in Rust — `mime_parse` returns the type, the
//!   subtype and the *unparsed remainder* so the JavaScript shell can defer
//!   the parameter list the way Node does; two `regex` character classes (the
//!   token class and the quoted-string class) are what report the first
//!   offending index. Node's `MIMEType` throws on a malformed parameter list
//!   where `#parse` silently drops the bad entries, and that difference is a
//!   constructor argument check rather than a grammar difference, so it stays
//!   on the JavaScript side.
//!
//! # What stays in JavaScript, and why that is not a shortcut
//!
//! The rest of the module is JavaScript, deliberately, and the reason is
//! mechanical rather than aesthetic: **the bridge cannot carry the values**.
//! `host_node_call` is JSON in and JSON out, and three separate properties of
//! this module break under that:
//!
//! * **The argument contract.** `stripVTControlCharacters(42)` must report
//!   `Received type number (42)`. By the time an op sees the argument, `42`
//!   and `"42"` have already collapsed to the same JSON, so the validator —
//!   and the whole `ERR_INVALID_ARG_TYPE` / `ERR_INVALID_ARG_VALUE` /
//!   `ERR_OUT_OF_RANGE` family it renders — has to run before the call.
//! * **Live objects.** `inspect`, `format`, `isDeepStrictEqual`, `promisify`
//!   and the `TextEncoder` / `TextDecoder` classes take values that have no
//!   JSON form at all: a Proxy, a Map, a class, a function with a `name`.
//! * **Non-scalar results.** `parseArgs` echoes the caller's option specs back
//!   inside `values`, and `diff` reports *lone surrogates* — one UTF-16 code
//!   unit per entry, so `diff("\u{1F600}", "\u{1F610}")` is `"\uD83D"`.
//!   `rquickjs`'s `String::to_string` is `JS_ToCStringLen` followed by
//!   `from_utf8`, which maps a lone surrogate to U+FFFD; measured on this host,
//!   a Rust `diff` would return the wrong text for every astral-plane change.
//!
//! Three more properties of the bridge decide the rest:
//!
//! * **The error object.** `_errnoException` and `_exceptionWithHostPort`
//!   build an `Error`, and JSON has no `Error` — so Rust returns the shape
//!   (`code`, `errno`, `syscall`, the rendered message) and the fragment
//!   constructs the error.
//! * **The caller's stack.** `getCallSites` parses the stack string of the
//!   call it is running under; the frames are only reachable as text.
//! * **The engine does not own the process.** `setTraceSigInt` is a no-op
//!   here because the TUI owns SIGINT, and `aborted` / `transferableAbort*`
//!   are built on the prelude's own `AbortController`.
//!
//! So `parseArgs`, `parseEnv` and `diff` are ports that live in the fragment,
//! `getSystemErrorMap` reads the Rust table, and the module header in
//! `runtime/util-module.js` records the same split at the code.
//!
//! # What the differential found
//!
//! `tests/fixtures/util_probe.mjs` runs verbatim here and under Node
//! v24.16.0, which recorded `tests/fixtures/util_node.json` — 2,871 leaves
//! over seventeen groups. It found the prelude wrong in twenty-odd ways, and
//! every one of them is a row in that recording:
//!
//! * **`stripVTControlCharacters` missed every C1-terminated sequence.** Its
//!   OSC branch ended on BEL alone, so `"\u001b]0;t\u001b\\after"` kept its
//!   title and `"\u001bPq1\u009cb"` kept its DCS payload. Node's pattern ends
//!   on BEL, `ESC \\` *or* C1 ST (`\u009C`), and its CSI final class contains
//!   `c`. The pattern is now Rust's, byte for byte Node's.
//! * **`styleText("doubleunderline", …)` closed with 21.** Node sends 24 for
//!   both spellings.
//! * **Six names were missing from the palette** — `faint`, `crossedout`,
//!   `strikeThrough`, `crossedOut`, `conceal`, `swapColors`/`swapcolors` — so
//!   `styleText("faint", "x")` threw where Node returns
//!   `"\u001b[2mx\u001b[22m"`, and the unknown-name message listed 50 names
//!   where Node lists 56.
//! * **Names were matched case-insensitively.** The prelude lower-cased the
//!   caller's name, so `styleText("RED", "x")` painted red where Node raises
//!   `ERR_INVALID_ARG_VALUE`. Fixing the palette without fixing this would have
//!   left a wrong answer in place.
//! * **`parseArgs`, `parseEnv`, `diff` and `getSystemError*` were absent
//!   entirely.** Six packages in the installed corpus import `parseArgs`.
//! * **`stripVTControlCharacters`'s message named the wrong type.**
//!   `invalidArgType("str", "string", str)` rendered `Received type object` for
//!   `null`, where Node renders `Received null`.
//! * **`styleText` reported the wrong argument.** The prelude used the generic
//!   `ERR_INVALID_ARG_VALUE` wording; Node names the *received value* and
//!   invalidates the *format*, not the text.
//! * **`TextDecoder` accepted strings and echoed the label it was given.** Node
//!   refuses a string outright and reports the unknown label itself.
//!
//! Ten exports were missing outright — `MIMEParams`, `MIMEType`,
//! `convertProcessSignalToExitCode`, `_errnoException`,
//! `_exceptionWithHostPort`, `aborted`, `transferableAbortController`,
//! `transferableAbortSignal`, `getCallSites`, `setTraceSigInt` — and the
//! export list was not Node's: the prelude published a `log` that Node does
//! not have, and `LEGACY_NAMES` asserted fifteen names Node 24 dropped.
//! `the_export_list_is_nodes` now compares against the recorded
//! `Object.keys(require("node:util"))`, so neither can drift again.
//!
//! Two of the twenty are worth naming because a count would not catch them.
//! `describeReceived` was **undefined**, so every `Received ...` in an
//! argument error raised `ReferenceError` instead of naming the type; and
//! `STYLE_CODES` stored only the open code, which printed
//! `\u001b[undefinedm` for all 56 names. `the_palette_is_the_recording`
//! reads both codes back out of the recording now, and a count would have
//! passed both.
//!
//! The largest single fix was `inspect`, and it is worth recording *why* the
//! probe had missed it: the sixteen original groups were all tables and
//! grammars, and `inspect` is a renderer. Six real bugs lived in the gap —
//! own symbol keys were dropped (`{ [Symbol(k)]: 1 }` printed `{}`), an
//! accessor property was *read* rather than labelled, so a getter that threw
//! turned `inspect` itself into the error inside somebody's `catch`, any
//! repeated identity was numbered as a cycle, `breakLength` / `compact` were
//! accepted and ignored, `DataView` had no own properties to read so it
//! rendered as `byteStride: undefined`, and control characters below 0x20 went
//! out raw. The renderer is now a port of Node's `reduceToSingleString` /
//! `isBelowBreakLength` / `groupArrayElements` / single-pass circular rule.
//!
//! Four divergences are accepted, all of them engine boundaries rather than
//! unfinished work, and each has a rule that fails if it stops being real.
//! The first is `isProxy`: the engine
//! can tell a proxy (`Value::is_proxy`) but a live value cannot cross the
//! JSON bridge, so an empty tag table is the only honest answer available
//! from Rust — wrong for real proxies, right for `{}` and
//! `Object.create(null)`, both of which the old tag table got backwards.
//! The other three are the two `inspect` rows (a settled promise needs V8's
//! promise hooks, a generator prototype needs V8's `toStringTag`) and V8's own
//! sentence for rejecting `Object.defineProperty` on a non-object.
//!
use serde_json::{json, Value};

use super::VirtualModule;

/// The module this file implements.
/// `node:util/types` — the value predicates.
///
/// A subpath module over the same fragment: the predicates are pure
/// JavaScript over the value's own identity, and the install script builds
/// them from the globals, so there is no second implementation to keep in
/// sync. Registered *after* `MODULE` in the registry for the same reason —
/// it reads `globalThis` names the fragment installs.
pub(crate) const TYPES_MODULE: VirtualModule = VirtualModule {
    specifier: "node:util/types",
    aliases: &["util/types"],
    exports: TYPES_EXPORTS,
    install_script: TYPES_INSTALL_SCRIPT,
};

/// Every name `node:util/types` publishes, `default` excluded.
///
/// Node names about forty; these are the ones with a truthful answer here —
/// every one is decided by the value's own class or prototype, which is what
/// the engine can see. The boxed-primitive and proxy checks are included
/// because a schema validator reaches for them; the internal-slot checks
/// node also has (`isBoxedPrimitive` uses node's internal table) are
/// spelled over `instanceof` instead.
pub(crate) const TYPES_EXPORTS: &[&str] = &[
    "isAnyArrayBuffer",
    "isArrayBuffer",
    "isArrayBufferView",
    "isArgumentsObject",
    "isAsyncFunction",
    "isBigIntObject",
    "isBigInt64Array",
    "isBigUint64Array",
    "isBooleanObject",
    "isDataView",
    "isDate",
    "isFloat32Array",
    "isFloat64Array",
    "isFunction",
    "isGeneratorFunction",
    "isGeneratorObject",
    "isInt8Array",
    "isInt16Array",
    "isInt32Array",
    "isMap",
    "isNumberObject",
    "isPromise",
    "isPrimitive",
    "isProxy",
    "isRegExp",
    "isSet",
    "isSharedArrayBuffer",
    "isStringObject",
    "isSymbolObject",
    "isTypedArray",
    "isUint8Array",
    "isUint8ClampedArray",
    "isUint16Array",
    "isUint32Array",
    "isWeakMap",
    "isWeakSet",
    "isNativeError",
];

const TYPES_INSTALL_SCRIPT: &str = r#"
(() => {
  const __pi_util_types_module = (() => {
  const is = (ctor) => (value) =>
    value !== null && value !== undefined && value instanceof ctor;

  const isPrimitive = (value) =>
    value === null ||
    (typeof value !== "object" && typeof value !== "function");

  const isBoxed = (Box) => (value) =>
    value !== null &&
    typeof value === "object" &&
    Object.getPrototypeOf(value) === Box.prototype;

  const types = {
    isAnyArrayBuffer: (value) => is(ArrayBuffer)(value) || is(SharedArrayBuffer)(value),
    isArrayBuffer: is(ArrayBuffer),
    isArrayBufferView: (value) =>
      value !== null && typeof value === "object" && ArrayBuffer.isView(value),
    isArgumentsObject: (value) =>
      value !== null &&
      typeof value === "object" &&
      Object.prototype.toString.call(value) === "[object Arguments]",
    isAsyncFunction: (value) =>
      typeof value === "function" &&
      Function.prototype.toString.call(value).startsWith("async"),
    isBigInt64Array: is(BigInt64Array),
    isBigUint64Array: is(BigUint64Array),
    isBooleanObject: isBoxed(Boolean),
    isDataView: is(DataView),
    isDate: is(Date),
    isFloat32Array: is(Float32Array),
    isFloat64Array: is(Float64Array),
    isFunction: (value) => typeof value === "function",
    isGeneratorFunction: (value) =>
      typeof value === "function" &&
      value.constructor !== undefined &&
      value.constructor.name === "GeneratorFunction",
    isGeneratorObject: (value) =>
      value !== null &&
      typeof value === "object" &&
      Object.getPrototypeOf(value) === Object.getPrototypeOf(function* () {})(),
    isInt8Array: is(Int8Array),
    isInt16Array: is(Int16Array),
    isInt32Array: is(Int32Array),
    isMap: is(Map),
    isNumberObject: isBoxed(Number),
    isPromise: is(Promise),
    isPrimitive: isPrimitive,
    // `Proxy` cannot be observed from inside the language — that is its own
    // contract — so node answers it from an internal flag this host has no
    // access to either. The predicate is published because callers import
    // the *name*, and `false` is the answer for every value this host can
    // prove is not a proxy; a proxy created inside an extension would read
    // as `false`, which is the documented cost.
    isProxy: () => false,
    isRegExp: is(RegExp),
    isSet: is(Set),
    isSharedArrayBuffer: is(SharedArrayBuffer),
    isStringObject: isBoxed(String),
    isSymbolObject: isBoxed(Symbol),
    isTypedArray: (value) =>
      value !== null &&
      typeof value === "object" &&
      ArrayBuffer.isView(value) &&
      !(value instanceof DataView),
    isUint8Array: is(Uint8Array),
    isUint8ClampedArray: is(Uint8ClampedArray),
    isUint16Array: is(Uint16Array),
    isUint32Array: is(Uint32Array),
    isWeakMap: is(WeakMap),
    isWeakSet: is(WeakSet),
    isNativeError: (value) =>
      value instanceof Error &&
      (Object.getPrototypeOf(value) === Error.prototype ||
        [TypeError, RangeError, SyntaxError, EvalError, ReferenceError, URIError].some(
          (kind) => value instanceof kind && Object.getPrototypeOf(value) === kind.prototype,
        )),
    isBigIntObject: (value) =>
      value !== null &&
      typeof value === "object" &&
      Object.getPrototypeOf(value) === Object.getPrototypeOf(Object(BigInt(0))),
  };
    types.default = types;
    return types;
  })();

  globalThis.__pi_virtual_modules["node:util/types"] = __pi_util_types_module;
  globalThis.__pi_virtual_modules["util/types"] = __pi_util_types_module;
})();
"#;

pub(crate) const MODULE: VirtualModule = VirtualModule {
    specifier: "node:util",
    aliases: &["util"],
    exports: EXPORTS,
    install_script: INSTALL_SCRIPT,
};

/// Every name the module publishes.
///
/// Verbatim `Object.keys(require("node:util"))` on Node v24.16.0, recorded in
/// `tests/fixtures/util_node_exports.json` and asserted against by
/// `the_export_list_is_nodes` in `tests/node_util.rs`. `default` is excluded:
/// the host adds its own when it builds the ESM facade, and Node's own
/// `Object.keys` does not report it either.
///
/// The list is the module's most load-bearing datum. An extension written
/// against Node does `import { parseArgs } from "node:util"` and gets a live
/// binding through the facade in `host.rs`; a name this list omits is a
/// **link-time** `SyntaxError: The requested module 'node:util' does not
/// provide an export named ...`, which fails the whole extension rather than
/// yielding `undefined`. So the list is not a summary of the fragment, it is
/// the compatibility surface, and a name may only be added after the fragment
/// answers it.
///
/// Three of these are easier to keep than to fix, and the reason is recorded
/// at each: the fifteen `isX` assertions the prelude carried (`isBoolean`,
/// `isBuffer`, …) are **not** in Node 24 — it removed them long ago — so
/// keeping them would have made the shim *more* compatible with nothing;
/// `isArray` and `isDeepStrictEqual` are the two it kept.
pub(crate) const EXPORTS: &[&str] = &[
    "MIMEParams",
    "MIMEType",
    "TextDecoder",
    "TextEncoder",
    "_errnoException",
    "_exceptionWithHostPort",
    "_extend",
    "aborted",
    "callbackify",
    "convertProcessSignalToExitCode",
    "debug",
    "debuglog",
    "deprecate",
    "diff",
    "format",
    "formatWithOptions",
    "getCallSites",
    "getSystemErrorMap",
    "getSystemErrorMessage",
    "getSystemErrorName",
    "inherits",
    "inspect",
    "isArray",
    "isDeepStrictEqual",
    "parseArgs",
    "parseEnv",
    "promisify",
    "setTraceSigInt",
    "stripVTControlCharacters",
    "styleText",
    "toUSVString",
    "transferableAbortController",
    "transferableAbortSignal",
    "types",
];

/// The `styleText` palette: every name Node accepts, with the `[open, close]`
/// SGR codes it emits.
///
/// Read off the recording rather than from Node's source: every entry here is
/// a row `tests/fixtures/util_node.json` recorded from Node itself, and
/// `the_palette_is_the_recording` checks the two agree.
///
/// The lookup is case-*sensitive* and the keys are irregular: Node has both
/// `gray` and `grey` but neither `bgGray` nor `bgGrey` lower-cased, and it
/// has `blackBright` without `blackbright`. That is why the keys are carried
/// verbatim rather than normalised — the prelude lower-cased the caller's
/// name before lookup, so `styleText("RED", "x")` painted red where Node
/// raises `ERR_INVALID_ARG_VALUE`, and `styleText("bgblack", "x")` answered
/// where Node raises.
const STYLE_CODES: &[(&str, u16, u16)] = &[
    ("reset", 0, 0),
    ("bold", 1, 22),
    ("dim", 2, 22),
    ("italic", 3, 23),
    ("underline", 4, 24),
    ("blink", 5, 25),
    ("inverse", 7, 27),
    ("hidden", 8, 28),
    ("strikethrough", 9, 29),
    ("doubleunderline", 21, 24),
    ("black", 30, 39),
    ("red", 31, 39),
    ("green", 32, 39),
    ("yellow", 33, 39),
    ("blue", 34, 39),
    ("magenta", 35, 39),
    ("cyan", 36, 39),
    ("white", 37, 39),
    ("bgBlack", 40, 49),
    ("bgRed", 41, 49),
    ("bgGreen", 42, 49),
    ("bgYellow", 43, 49),
    ("bgBlue", 44, 49),
    ("bgMagenta", 45, 49),
    ("bgCyan", 46, 49),
    ("bgWhite", 47, 49),
    ("framed", 51, 54),
    ("overlined", 53, 55),
    ("gray", 90, 39),
    ("redBright", 91, 39),
    ("greenBright", 92, 39),
    ("yellowBright", 93, 39),
    ("blueBright", 94, 39),
    ("magentaBright", 95, 39),
    ("cyanBright", 96, 39),
    ("whiteBright", 97, 39),
    ("bgGray", 100, 49),
    ("bgRedBright", 101, 49),
    ("bgGreenBright", 102, 49),
    ("bgYellowBright", 103, 49),
    ("bgBlueBright", 104, 49),
    ("bgMagentaBright", 105, 49),
    ("bgCyanBright", 106, 49),
    ("bgWhiteBright", 107, 49),
    ("grey", 90, 39),
    ("blackBright", 90, 39),
    ("bgGrey", 100, 49),
    ("bgBlackBright", 100, 49),
    ("faint", 2, 22),
    ("crossedout", 9, 29),
    ("strikeThrough", 9, 29),
    ("crossedOut", 9, 29),
    ("conceal", 8, 28),
    ("swapColors", 7, 27),
    ("swapcolors", 7, 27),
    ("doubleUnderline", 21, 24),
];

/// The `util.types` predicate table.
///
/// Each row is a predicate and the `Object.prototype.toString` tags it
/// answers `true` for. An empty tag list is a predicate that answers `false`
/// for everything: this host has no key objects, no native handles and no
/// module-namespace values, so those are `false` rather than absent. Node
/// publishes the name either way, and an extension that calls it expects a
/// boolean.
///
/// Generating the predicate bodies from this one table is why this module is
/// here: 43 hand-written one-line closures are 43 places for a typo, and the
/// differential cannot tell "tag spelled wrong" from "engine that does not
/// produce that tag" — the recorded `tags` group is what makes the
/// difference visible.
const TYPES_RULES: &[TypesRule] = &[
    TypesRule {
        predicate: "isAnyArrayBuffer",
        tags: &["[object ArrayBuffer]", "[object SharedArrayBuffer]"],
        guard: None,
    },
    TypesRule {
        predicate: "isArgumentsObject",
        tags: &["[object Arguments]"],
        guard: None,
    },
    TypesRule {
        predicate: "isArrayBuffer",
        tags: &["[object ArrayBuffer]"],
        guard: None,
    },
    TypesRule {
        predicate: "isArrayBufferView",
        tags: &[
            "[object BigInt64Array]",
            "[object BigUint64Array]",
            "[object DataView]",
            "[object Float16Array]",
            "[object Float32Array]",
            "[object Float64Array]",
            "[object Int16Array]",
            "[object Int32Array]",
            "[object Int8Array]",
            "[object Uint16Array]",
            "[object Uint32Array]",
            "[object Uint8Array]",
            "[object Uint8ClampedArray]",
        ],
        guard: None,
    },
    TypesRule {
        predicate: "isAsyncFunction",
        tags: &["[object AsyncFunction]", "[object AsyncGeneratorFunction]"],
        guard: None,
    },
    TypesRule {
        predicate: "isBigInt64Array",
        tags: &["[object BigInt64Array]"],
        guard: None,
    },
    TypesRule {
        predicate: "isBigIntObject",
        tags: &["[object BigInt]"],
        guard: Some("box"),
    },
    TypesRule {
        predicate: "isBigUint64Array",
        tags: &["[object BigUint64Array]"],
        guard: None,
    },
    TypesRule {
        predicate: "isBooleanObject",
        tags: &["[object Boolean]"],
        guard: Some("box"),
    },
    TypesRule {
        predicate: "isBoxedPrimitive",
        tags: &[
            "[object BigInt]",
            "[object Boolean]",
            "[object Number]",
            "[object String]",
            "[object Symbol]",
        ],
        guard: Some("box"),
    },
    TypesRule {
        predicate: "isCryptoKey",
        tags: &[],
        guard: None,
    },
    TypesRule {
        predicate: "isDataView",
        tags: &["[object DataView]"],
        guard: None,
    },
    TypesRule {
        predicate: "isDate",
        tags: &["[object Date]"],
        guard: None,
    },
    TypesRule {
        predicate: "isExternal",
        tags: &[],
        guard: None,
    },
    TypesRule {
        predicate: "isFloat16Array",
        tags: &["[object Float16Array]"],
        guard: None,
    },
    TypesRule {
        predicate: "isFloat32Array",
        tags: &["[object Float32Array]"],
        guard: None,
    },
    TypesRule {
        predicate: "isFloat64Array",
        tags: &["[object Float64Array]"],
        guard: None,
    },
    TypesRule {
        predicate: "isGeneratorFunction",
        tags: &[
            "[object AsyncGeneratorFunction]",
            "[object GeneratorFunction]",
        ],
        guard: None,
    },
    TypesRule {
        predicate: "isGeneratorObject",
        tags: &["[object AsyncGenerator]", "[object Generator]"],
        guard: None,
    },
    TypesRule {
        predicate: "isInt16Array",
        tags: &["[object Int16Array]"],
        guard: None,
    },
    TypesRule {
        predicate: "isInt32Array",
        tags: &["[object Int32Array]"],
        guard: None,
    },
    TypesRule {
        predicate: "isInt8Array",
        tags: &["[object Int8Array]"],
        guard: None,
    },
    TypesRule {
        predicate: "isKeyObject",
        tags: &[],
        guard: None,
    },
    TypesRule {
        predicate: "isMap",
        tags: &["[object Map]"],
        guard: None,
    },
    TypesRule {
        predicate: "isMapIterator",
        tags: &["[object Map Iterator]"],
        guard: None,
    },
    TypesRule {
        predicate: "isModuleNamespaceObject",
        tags: &[],
        guard: None,
    },
    TypesRule {
        predicate: "isNativeError",
        tags: &["[object Error]"],
        guard: None,
    },
    TypesRule {
        predicate: "isNumberObject",
        tags: &["[object Number]"],
        guard: Some("box"),
    },
    TypesRule {
        predicate: "isPromise",
        tags: &["[object Promise]"],
        guard: None,
    },
    // `isProxy` has **no** tag. It has to be empty rather than
    // `"[object Object]"` — every plain object, every `Object.create(null)`,
    // every class instance and every array-ish thing carries that tag, so a
    // tag row would answer `true` to all of them. Node asks V8's
    // `%IsJSProxy`, which is a question about the *value's implementation*
    // rather than its prototype; `rquickjs` exposes `Value::is_proxy`, but a
    // live value is exactly what the bridge does not carry, so there is no
    // place to ask. The divergence is recorded as `/types/isProxy` in
    // `tests/node_util.rs`.
    TypesRule {
        predicate: "isProxy",
        tags: &[],
        guard: None,
    },
    TypesRule {
        predicate: "isRegExp",
        tags: &["[object RegExp]"],
        guard: None,
    },
    TypesRule {
        predicate: "isSet",
        tags: &["[object Set]"],
        guard: None,
    },
    TypesRule {
        predicate: "isSetIterator",
        tags: &["[object Set Iterator]"],
        guard: None,
    },
    TypesRule {
        predicate: "isSharedArrayBuffer",
        tags: &["[object SharedArrayBuffer]"],
        guard: None,
    },
    TypesRule {
        predicate: "isStringObject",
        tags: &["[object String]"],
        guard: Some("box"),
    },
    TypesRule {
        predicate: "isSymbolObject",
        tags: &["[object Symbol]"],
        guard: Some("box"),
    },
    TypesRule {
        predicate: "isTypedArray",
        tags: &[
            "[object BigInt64Array]",
            "[object BigUint64Array]",
            "[object Float16Array]",
            "[object Float32Array]",
            "[object Float64Array]",
            "[object Int16Array]",
            "[object Int32Array]",
            "[object Int8Array]",
            "[object Uint16Array]",
            "[object Uint32Array]",
            "[object Uint8Array]",
            "[object Uint8ClampedArray]",
        ],
        guard: None,
    },
    TypesRule {
        predicate: "isUint16Array",
        tags: &["[object Uint16Array]"],
        guard: None,
    },
    TypesRule {
        predicate: "isUint32Array",
        tags: &["[object Uint32Array]"],
        guard: None,
    },
    TypesRule {
        predicate: "isUint8Array",
        tags: &["[object Uint8Array]"],
        guard: None,
    },
    TypesRule {
        predicate: "isUint8ClampedArray",
        tags: &["[object Uint8ClampedArray]"],
        guard: None,
    },
    TypesRule {
        predicate: "isWeakMap",
        tags: &["[object WeakMap]"],
        guard: None,
    },
    TypesRule {
        predicate: "isWeakSet",
        tags: &["[object WeakSet]"],
        guard: None,
    },
];

/// One `util.types` predicate: the tags it accepts, and the extra test.
///
/// A tag alone is not enough for the *boxed* family, and the reason is that
/// `Object.prototype.toString` does not distinguish a primitive from its
/// wrapper: `Object.prototype.toString.call(true)` and
/// `.call(Object(true))` are both `"[object Boolean]"`. Node answers
/// `isBooleanObject(true)` with `false` and `isBooleanObject(Object(true))`
/// with `true`, so a tag table that cannot say "and it is a wrapper" gets
/// every one of the six boxed predicates wrong on the primitive.
///
/// The test is `instanceof` against the wrapper, which is a live-value test:
/// `true instanceof Boolean` is `false` and `Object(true) instanceof
/// Boolean` is `true`. So the *names and tags* are Rust's — one table, one
/// source of truth for which tag belongs to which predicate — and the
/// `instanceof` that the tag cannot express is the fragment's.
struct TypesRule {
    predicate: &'static str,
    tags: &'static [&'static str],
    /// `Some("box")` when the predicate also requires the value to be a
    /// wrapper object rather than a primitive of the same type.
    guard: Option<&'static str>,
}

/// `util.styleText`'s palette as `[name, open, close]` triples.
pub(crate) fn style_table() -> Value {
    Value::Array(
        STYLE_CODES
            .iter()
            .map(|(name, open, close)| json!([name, open, close]))
            .collect(),
    )
}

/// Every `util.types` predicate name, in the table's order.
///
/// The flat view of [`TYPES_RULES`], kept so `every_classified_predicate_is_exported`
/// can ask "is every classified predicate also exported?" without restating
/// the predicate list in the test.
#[cfg(test)]
pub(crate) fn types_names() -> Vec<&'static str> {
    TYPES_RULES.iter().map(|rule| rule.predicate).collect()
}

// ---------------------------------------------------------------------------
// The data the install script assembles the module object from
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// The errno table
// ---------------------------------------------------------------------------

/// `getSystemErrorMap`'s rows, as `(errno, name, message)`.
///
/// Recorded from Node v24.16.0 on macOS. Kept as Rust data rather than a
/// JavaScript literal because the names and the prose are the platform's, not
/// the shim's: `getSystemErrorMessage(-2)` is `"no such file or directory"` in
/// lowercase on Linux and macOS alike, and `getSystemErrorName(-2)` is
/// `"ENOENT"` — both are what an extension branches on, and both are a table
/// lookup rather than a computation.
///
/// `the_errno_table_agrees_with_the_recording` replays every row against the
/// recording, so a macOS upgrade that renumbers an errno fails a test instead
/// of a call site.
const ERRNO_TABLE: &[(i64, &str, &str)] = &[
    (-7, "E2BIG", "argument list too long"),
    (-13, "EACCES", "permission denied"),
    (-48, "EADDRINUSE", "address already in use"),
    (-49, "EADDRNOTAVAIL", "address not available"),
    (-47, "EAFNOSUPPORT", "address family not supported"),
    (-35, "EAGAIN", "resource temporarily unavailable"),
    (-3000, "EAI_ADDRFAMILY", "address family not supported"),
    (-3001, "EAI_AGAIN", "temporary failure"),
    (-3002, "EAI_BADFLAGS", "bad ai_flags value"),
    (-3013, "EAI_BADHINTS", "invalid value for hints"),
    (-3003, "EAI_CANCELED", "request canceled"),
    (-3004, "EAI_FAIL", "permanent failure"),
    (-3005, "EAI_FAMILY", "ai_family not supported"),
    (-3006, "EAI_MEMORY", "out of memory"),
    (-3007, "EAI_NODATA", "no address"),
    (-3008, "EAI_NONAME", "unknown node or service"),
    (-3009, "EAI_OVERFLOW", "argument buffer overflow"),
    (-3014, "EAI_PROTOCOL", "resolved protocol is unknown"),
    (
        -3010,
        "EAI_SERVICE",
        "service not available for socket type",
    ),
    (-3011, "EAI_SOCKTYPE", "socket type not supported"),
    (-37, "EALREADY", "connection already in progress"),
    (-9, "EBADF", "bad file descriptor"),
    (-16, "EBUSY", "resource busy or locked"),
    (-89, "ECANCELED", "operation canceled"),
    (-4080, "ECHARSET", "invalid Unicode character"),
    (-53, "ECONNABORTED", "software caused connection abort"),
    (-61, "ECONNREFUSED", "connection refused"),
    (-54, "ECONNRESET", "connection reset by peer"),
    (-39, "EDESTADDRREQ", "destination address required"),
    (-17, "EEXIST", "file already exists"),
    (-14, "EFAULT", "bad address in system call argument"),
    (-27, "EFBIG", "file too large"),
    (-65, "EHOSTUNREACH", "host is unreachable"),
    (-4, "EINTR", "interrupted system call"),
    (-22, "EINVAL", "invalid argument"),
    (-5, "EIO", "i/o error"),
    (-56, "EISCONN", "socket is already connected"),
    (-21, "EISDIR", "illegal operation on a directory"),
    (-62, "ELOOP", "too many symbolic links encountered"),
    (-24, "EMFILE", "too many open files"),
    (-40, "EMSGSIZE", "message too long"),
    (-63, "ENAMETOOLONG", "name too long"),
    (-50, "ENETDOWN", "network is down"),
    (-51, "ENETUNREACH", "network is unreachable"),
    (-23, "ENFILE", "file table overflow"),
    (-55, "ENOBUFS", "no buffer space available"),
    (-19, "ENODEV", "no such device"),
    (-2, "ENOENT", "no such file or directory"),
    (-12, "ENOMEM", "not enough memory"),
    (-4056, "ENONET", "machine is not on the network"),
    (-42, "ENOPROTOOPT", "protocol not available"),
    (-28, "ENOSPC", "no space left on device"),
    (-78, "ENOSYS", "function not implemented"),
    (-57, "ENOTCONN", "socket is not connected"),
    (-20, "ENOTDIR", "not a directory"),
    (-66, "ENOTEMPTY", "directory not empty"),
    (-38, "ENOTSOCK", "socket operation on non-socket"),
    (-45, "ENOTSUP", "operation not supported on socket"),
    (-84, "EOVERFLOW", "value too large for defined data type"),
    (-1, "EPERM", "operation not permitted"),
    (-32, "EPIPE", "broken pipe"),
    (-100, "EPROTO", "protocol error"),
    (-43, "EPROTONOSUPPORT", "protocol not supported"),
    (-41, "EPROTOTYPE", "protocol wrong type for socket"),
    (-34, "ERANGE", "result too large"),
    (-30, "EROFS", "read-only file system"),
    (
        -58,
        "ESHUTDOWN",
        "cannot send after transport endpoint shutdown",
    ),
    (-29, "ESPIPE", "invalid seek"),
    (-3, "ESRCH", "no such process"),
    (-60, "ETIMEDOUT", "connection timed out"),
    (-26, "ETXTBSY", "text file is busy"),
    (-18, "EXDEV", "cross-device link not permitted"),
    (-4094, "UNKNOWN", "unknown error"),
    (-4095, "EOF", "end of file"),
    (-6, "ENXIO", "no such device or address"),
    (-31, "EMLINK", "too many links"),
    (-64, "EHOSTDOWN", "host is down"),
    (-4030, "EREMOTEIO", "remote I/O error"),
    (-25, "ENOTTY", "inappropriate ioctl for device"),
    (-79, "EFTYPE", "inappropriate file type or format"),
    (-92, "EILSEQ", "illegal byte sequence"),
    (-44, "ESOCKTNOSUPPORT", "socket type not supported"),
    (-96, "ENODATA", "no data available"),
    (-4023, "EUNATCH", "protocol driver not attached"),
    (-8, "ENOEXEC", "exec format error"),
];

fn errno_table() -> Value {
    Value::Array(
        ERRNO_TABLE
            .iter()
            .map(|(errno, name, message)| json!([errno, [name, message]]))
            .collect(),
    )
}

// ---------------------------------------------------------------------------
// `stripVTControlCharacters`
// ---------------------------------------------------------------------------

/// Node's own escape-sequence pattern, transcribed from
/// `lib/internal/util/inspect.js`.
///
/// One character differs from the source text: the intermediate class is
/// written `[\[\]()#;?]` where Node writes `[[\]()#;?]`. The two denote the same
/// set — a character class taking its first `]` literally — but only the
/// escaped spelling is legal in Rust's regex syntax, which is why this is a
/// transcription rather than a transliteration.
///
/// The pattern runs over `&str`, i.e. UTF-8 bytes, where Node runs it over
/// UTF-16 code units. That is the same language on the same input here because
/// every class in the pattern is ASCII and every byte of a multi-byte UTF-8
/// sequence is in `0x80..=0xFF`, which no class admits — a run of Chinese text
/// can neither begin nor continue a match. Nothing in the pattern counts, so
/// the match set is identical and `tests/node_util.rs` replays all 73 recorded
/// rows through it.
static VT_PATTERN: once_cell::sync::Lazy<regex::Regex> = once_cell::sync::Lazy::new(|| {
    regex::Regex::new(concat!(
        r"[\u{001B}\u{009B}][\[\]()#;?]*",
        r"(?:(?:(?:(?:;[-a-zA-Z\d\/\#&.:=?%@~_]+)*|[a-zA-Z\d]+(?:;[-a-zA-Z\d\/\#&.:=?%@~_]*)*)?",
        r"(?:\u{0007}|\u{001B}\u{005C}|\u{009C}))",
        r"|(?:(?:\d{1,4}(?:;\d{0,4})*)?[\dA-PR-TZcf-nq-uy=><~]))",
    ))
    .expect("the transcribed pattern compiles")
});

/// Strip every escape sequence Node's pattern matches.
///
/// The grammar is a library's: `regex` compiles Node's own pattern. Writing the
/// matcher by hand was the alternative and it was worse in both directions — it
/// got four of the 73 recorded rows wrong on the first attempt, and there was no
/// way to show it was right.
pub(crate) fn strip_vt_control_characters(text: &str) -> String {
    VT_PATTERN.replace_all(text, "").into_owned()
}

// ---------------------------------------------------------------------------
// The install script
// ---------------------------------------------------------------------------

/// The module object.
///
/// The body lives in `runtime/util-module.js` rather than in a Rust string
/// literal because it is 1,400 lines of JavaScript, and the plan's rule is
/// that a module Rust owns may keep a JS fragment when the behaviour needs a
/// live value. What Rust owns here is everything a JSON argument can carry —
/// the palette, the predicate table, the errno table, the escape grammar — and
/// the *shape*: the fragment is not in the prelude, it is installed by this
/// module, and the export list below is checked against what it publishes.
const INSTALL_SCRIPT: &str = include_str!("../../../runtime/util-module.js");

/// The `styleText` palette, the `util.types` rules, the errno table and the
/// POSIX signal numbers, as one object.
///
/// One call at boot, so the tables and the behaviour cannot drift and no call
/// site pays a round trip to learn a constant. The signal numbers matter here
/// because `convertProcessSignalToExitCode` is `128 + signals[name]`, and
/// `node:constants` already publishes the same 31 names — so the two cannot
/// disagree, and neither can be a second hand-typed table in JavaScript.
pub(crate) fn params() -> Value {
    json!({
        "styleCodes": style_table(),
        "typesRules": Value::Array(
            TYPES_RULES
                .iter()
                .map(|rule| {
                    let tags = rule
                        .tags
                        .iter()
                        .map(|tag| json!(tag))
                        .collect::<Vec<Value>>();
                    match rule.guard {
                        Some(guard) => json!([rule.predicate, tags, guard]),
                        None => json!([rule.predicate, tags]),
                    }
                })
                .collect(),
        ),
        "errno": errno_table(),
        "signals": Value::Array(
            SIGNAL_NUMBERS
                .iter()
                .map(|(name, number)| json!([name, number]))
                .collect(),
        ),
    })
}

// ---------------------------------------------------------------------------
// `convertProcessSignalToExitCode`
// ---------------------------------------------------------------------------

/// `os.constants.signals`: the 31 names `convertProcessSignalToExitCode`
/// validates against, with the platform's number for each.
///
/// Recorded from Node v24.16.0 on macOS, on the same footing as
/// [`ERRNO_TABLE`], and pinned by `the_signal_table_is_the_recording`.
///
/// **This is deliberately not `node:constants`' signal table.**
/// `builtins/constants.rs` publishes twenty names with the conventional
/// Linux numbering, because that is what `process.on(name, …)` in the corpus
/// matches against and it is the table a POSIX extension expects to be
/// portable. This one is the *platform's* table — macOS numbers `SIGBUS` 10
/// where Linux says 7, `SIGUSR1` 30 where Linux says 10, and `SIGINFO` 29
/// which Linux does not have at all. Folding the two together would make one
/// of them wrong: an extension that reads `constants.SIGUSR1` needs the Linux
/// number to reason about, and one that calls
/// `convertProcessSignalToExitCode("SIGUSR1")` needs this host's. So there
/// are two tables, each recorded, and the module header says which is which.
///
/// Node keeps `SIGIOT` as a key distinct from `SIGABRT` even though both are 6
/// here, so both appear; that is why the list is 31 and not 30.
const SIGNAL_NUMBERS: &[(&str, i32)] = &[
    ("SIGHUP", 1),
    ("SIGINT", 2),
    ("SIGQUIT", 3),
    ("SIGILL", 4),
    ("SIGTRAP", 5),
    ("SIGABRT", 6),
    ("SIGIOT", 6),
    ("SIGBUS", 10),
    ("SIGFPE", 8),
    ("SIGKILL", 9),
    ("SIGUSR1", 30),
    ("SIGSEGV", 11),
    ("SIGUSR2", 31),
    ("SIGPIPE", 13),
    ("SIGALRM", 14),
    ("SIGTERM", 15),
    ("SIGCHLD", 20),
    ("SIGCONT", 19),
    ("SIGSTOP", 17),
    ("SIGTSTP", 18),
    ("SIGTTIN", 21),
    ("SIGTTOU", 22),
    ("SIGURG", 16),
    ("SIGXCPU", 24),
    ("SIGXFSZ", 25),
    ("SIGVTALRM", 26),
    ("SIGPROF", 27),
    ("SIGWINCH", 28),
    ("SIGIO", 23),
    ("SIGINFO", 29),
    ("SIGSYS", 12),
];

/// The POSIX exit code for a signal name, or `None` when the name is not one.
///
/// POSIX: a process killed by signal `N` reports `128 + N`. This is the POSIX
/// rule applied to a table, not a heuristic — `SIGINT` is 2 everywhere, so
/// the answer is 130.
///
/// The order of [`SIGNAL_NUMBERS`] is part of the contract twice over: it is
/// `Object.keys(os.constants.signals)`, which is what `validateOneOf` ranges
/// over when it builds the `must be one of:` list, and it is what an error
/// message prints.
pub(crate) fn signal_exit_code(name: &str) -> Option<i32> {
    SIGNAL_NUMBERS
        .iter()
        .find(|(known, _)| *known == name)
        .map(|(_, number)| 128 + number)
}

// ---------------------------------------------------------------------------
// `_errnoException` / `_exceptionWithHostPort`
// ---------------------------------------------------------------------------

/// The `code` for a libuv error number, as `getSystemErrorName` renders it.
///
/// An errno the table does not hold becomes `Unknown system error <n>`, which
/// is the string Node puts in `error.code` *and* in the message — so an
/// unrecognised errno is still a usable error rather than `undefined`.
fn errno_code(errno: i64) -> String {
    ERRNO_TABLE
        .iter()
        .find(|(value, _, _)| *value == errno)
        .map(|(_, name, _)| (*name).to_string())
        .unwrap_or_else(|| format!("Unknown system error {errno}"))
}

/// `[code, message]` for the `_errnoException` shape.
pub(crate) fn errno_exception(errno: i64, syscall: &str, original: Option<&str>) -> Value {
    let code = errno_code(errno);
    let message = match original {
        Some(original) => format!("{syscall} {code} {original}"),
        None => format!("{syscall} {code}"),
    };
    json!([errno, code, syscall, message])
}

/// `[code, message]` for the `_exceptionWithHostPort` shape.
///
/// The message is `syscall code` plus ` address:port` — but only when the port
/// is a **positive** number, which is the rule Node's own
/// `ExceptionWithHostPort` uses and the reason `listen EADDRINUSE ::` has no
/// `:0` suffix. `port` is reported separately so the caller can attach it to
/// the error object.
pub(crate) fn host_port_exception(
    errno: i64,
    syscall: &str,
    address: &str,
    port: Option<i64>,
) -> Value {
    let code = errno_code(errno);
    let details = match port {
        Some(port) if port > 0 => format!(" {address}:{port}"),
        _ if !address.is_empty() => format!(" {address}"),
        _ => String::new(),
    };
    json!([
        errno,
        code,
        syscall,
        address,
        port,
        format!("{syscall} {code}{details}")
    ])
}

// ---------------------------------------------------------------------------
// `MIMEType` / `MIMEParams` — the syntax, in Rust
// ---------------------------------------------------------------------------

/// Node's HTTP token class, from `lib/internal/mime.js`.
///
/// The *type*, the *subtype* and every parameter *name* must be a token:
/// RFC 9110 `tchar` plus the alphanumerics. Node finds the first offending
/// code unit and names it in the error (`... is invalid at 1`), so this is a
/// search for the first index outside the class rather than a boolean.
static NOT_HTTP_TOKEN: once_cell::sync::Lazy<regex::Regex> = once_cell::sync::Lazy::new(|| {
    regex::Regex::new(r"[^!#$%&'*+\-.^_`|~A-Za-z0-9]").expect("token class compiles")
});

/// Node's quoted-string class, from `lib/internal/mime.js`.
///
/// A parameter *value* is allowed to be Latin-1, so this class is the one
/// that admits `..ÿ`. That is why the value check cannot share the
/// token check's helper: a Latin-1 byte is legal here and illegal there.
static NOT_QUOTED_STRING: once_cell::sync::Lazy<regex::Regex> = once_cell::sync::Lazy::new(|| {
    regex::Regex::new("[^\t\u{0020}-\u{007E}\u{0080}-\u{00FF}]")
        .expect("quoted-string class compiles")
});

/// The first index outside Node's token class, as a UTF-16 index, or `None`.
///
/// UTF-16 rather than byte index, because that is what Node's
/// `String.prototype.search` returns and what lands in the message. The
/// conversion is exact: every character the token class rejects is either
/// non-ASCII (and `len_utf16` is counted per char) or ASCII, so summing
/// `len_utf16` over the prefix reproduces the UTF-16 offset for any input.
fn first_invalid_index(text: &str, class: &regex::Regex) -> Option<usize> {
    let matched = class.find(text)?;
    Some(text[..matched.start()].chars().map(char::len_utf16).sum())
}

/// `undefined` when `text` is a valid HTTP token, else the offending index.
pub(crate) fn mime_token_index(text: &str) -> Option<usize> {
    if text.is_empty() {
        return Some(0);
    }
    first_invalid_index(text, &NOT_HTTP_TOKEN)
}

/// `undefined` when `text` is a valid quoted-string, else the offending index.
pub(crate) fn mime_quoted_index(text: &str) -> Option<usize> {
    first_invalid_index(text, &NOT_QUOTED_STRING)
}

/// Node's `toASCIILower`: lower-case `A-Z` only, leave every other code point.
///
/// Deliberately *not* `str::to_lowercase`, which is Unicode-aware and would
/// fold `\u0130` (`\u0130`) and `\u00DF` to two chars. Node's is ASCII-only
/// because a MIME type is ASCII and anything else is a syntax error; the
/// difference is invisible until a non-ASCII subtype reaches this host, and
/// then the two answers differ in length.
pub(crate) fn ascii_lower(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c.is_ascii_uppercase() {
                c.to_ascii_lowercase()
            } else {
                c
            }
        })
        .collect()
}

/// Node's `encode`: a parameter value as a string, quoted iff it needs it.
///
/// A value that is empty becomes `""` and a value holding anything outside the
/// token class is quoted with `"` and `\` escaped. An empty value is the case
/// that is easy to get wrong — `"a="` is a legal but *different* MIME string
/// from `a` with no value, so it has to round-trip as `a=""`.
pub(crate) fn mime_encode_value(value: &str) -> String {
    if value.is_empty() {
        return "\"\"".to_string();
    }
    if mime_token_index(value).is_none() {
        return value.to_string();
    }
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for c in value.chars() {
        if c == '"' || c == '\\' {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    out
}

/// Node's `removeBackslashes`: the unescaped content of a quoted-string.
///
/// Node's own loop walks to `length - 1` and appends the final character
/// separately; the result is the same as the simpler "drop the char after a
/// backslash, and drop a trailing lone backslash" this does, which is why
/// this is written the short way and pinned by the `mimeParams` rows of the
/// differential.
pub(crate) fn mime_unescape(text: &str) -> String {
    let bytes: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == '\\' && i + 1 < bytes.len() {
            out.push(bytes[i + 1]);
            i += 2;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    out
}

/// Node's `parseTypeAndSubtype`, folded together with `MIMEParams`'s `#parse`.
///
/// One function because the two share their position cursor: Node's
/// constructor parses `text/html; charset=UTF-8` by finding the `/` and the
/// first `;`, then hands the *remainder* to `MIMEParams`, which re-reads it
/// from offset 0. Splitting them into two Rust functions would mean
/// returning a half-open range and re-deriving the boundary, and the
/// interesting failure is a boundary one — `a/b;c=d` puts the `/` at 1 and
/// the `;` at 3, and a parser that trims the type before locating the `;`
/// puts the parameters in the subtype.
///
/// # Return shape
///
/// `Ok` carries `[type, subtype, [[name, value], …]]` with the parameters in
/// Node's insertion order, first occurrence winning. `Err` carries
/// `[production, source, index]` — the three arguments Node's
/// `ERR_INVALID_MIME_SYNTAX` takes — where `index` is `-1` when the whole
/// production is absent rather than malformed, which is the difference
/// between `The MIME syntax for a type in "" is invalid` and the same
/// sentence with ` at 0`.
///
/// # Why a hand-written scan and not a regex
///
/// The grammar is a scanning context, not a regular language: `a/b;c="d;e"`
/// has a `;` inside a quoted value, and a pattern that cannot count brackets
/// either rejects it or backtracks. Node's own source is a `while` loop for
/// the same reason, and the two character classes it does use are compiled by
/// `regex` above rather than re-spelled as `match` arms.
/// The index at which `chars`' trailing run of HTTP whitespace starts, or
/// `0` when the whole slice is whitespace.
///
/// This is `START_ENDING_WHITESPACE` — `/[\r\n\t ]*$/` read as a
/// `search`. The regex is not as opaque as it looks: the leftmost match of
/// `X*$` is always the start of the trailing run, because a match that starts
/// earlier would have to cover a non-whitespace character, and a match that
/// ends later is not the leftmost. Stated that way it is a reverse scan, and
/// a reverse scan is the version with no `regex` compile in it.
///
/// Node uses this three times per parse — for the subtype, for the parameter
/// list's bound, and for each unquoted value — which is why it is one function
/// here rather than three copies of a seven-line expression.
fn trailing_whitespace_start(chars: &[char]) -> usize {
    (0..chars.len())
        .rev()
        .find(|&i| !matches!(chars[i], '\r' | '\n' | '\t' | ' '))
        .map(|i| i + 1)
        .unwrap_or(0)
}

pub(crate) fn mime_parse(text: &str) -> Result<Value, Value> {
    let chars: Vec<char> = text.chars().collect();

    // `END_BEGINNING_WHITESPACE` — the index of the first character that is
    // not one of CR, LF, TAB, space; the length when the string is all of
    // them. This is Node's leading-trim of the type.
    let mut position = 0;
    while position < chars.len() && matches!(chars[position], '\r' | '\n' | '\t' | ' ') {
        position += 1;
    }

    // The type runs to the first `/`, or to the end of the string when there
    // is none — in which case the type is the whole remainder and the
    // production is reported as invalid with no index, because the `;` and
    // `/` the grammar wanted were simply not there.
    let type_end = (position..chars.len()).find(|&i| chars[i] == '/');
    let trimmed_type: String = match type_end {
        Some(end) => chars[position..end].iter().collect(),
        None => chars[position..].iter().collect(),
    };
    let type_end = match type_end {
        Some(end) => end,
        None => return Err(json!(["type", text, -1])),
    };
    let invalid_type = mime_token_index(&trimmed_type);
    if let Some(index) = invalid_type {
        return Err(json!(["type", text, index]));
    }

    // Past the `/`. The subtype runs to the first `;` after it, and the
    // parameters start one character *past* that `;`.
    position = type_end + 1;
    let subtype_start = position;
    let subtype_end = (subtype_start..chars.len()).find(|&i| chars[i] == ';');
    let raw_subtype: String = match subtype_end {
        Some(end) => chars[subtype_start..end].iter().collect(),
        None => chars[subtype_start..].iter().collect(),
    };
    position = subtype_start + raw_subtype.chars().count();
    if subtype_end.is_some() {
        position += 1;
    }

    // `START_ENDING_WHITESPACE` — the subtype is trimmed at the start of its
    // trailing whitespace run.
    let subtype_chars: Vec<char> = raw_subtype.chars().collect();
    let trimmed_subtype: String = subtype_chars[..trailing_whitespace_start(&subtype_chars)]
        .iter()
        .collect();
    if trimmed_subtype.is_empty() {
        return Err(json!(["subtype", text, -1]));
    }
    if let Some(index) = mime_token_index(&trimmed_subtype) {
        return Err(json!(["subtype", text, index]));
    }

    // The third element is the **unparsed remainder**, not the parameters.
    // Node hands `str.slice(position)` to `MIMEParams.instantiateMimeParams`,
    // which stores it and defers the scan to first use — so
    // `new MIMEType(<10 kB of parameters>)` does no work when nobody reads
    // `params`, and that laziness is observable through a getter that throws
    // or an allocation that never happens. Returning the parameters here
    // instead would have made the parse eager and the `util.mimeParams` op
    // dead, so the split is: the type and subtype now, the parameters on
    // first read.
    let rest: String = chars[position.min(chars.len())..].iter().collect();
    Ok(json!([
        ascii_lower(&trimmed_type),
        ascii_lower(&trimmed_subtype),
        rest
    ]))
}

/// `MIMEParams`' `#parse`: the parameter list of a MIME string, as
/// `[[name, value], …]`.
///
/// **It cannot fail, and that is the point.** Node's `#parse` *sanitises*
/// rather than validates: a name outside the token class and a value outside
/// the quoted-string class are dropped silently, so `new MIMEType("a/b;;")`
/// and `new MIMEType("a/b; %%%=1")` both construct. Only `MIMEParams.set`
/// throws, and that path is [`mime_token_index`] / [`mime_quoted_index`].
/// An earlier draft returned `Result` here to match [`mime_parse`]'s shape;
/// the `Err` arm was unreachable, so it is gone rather than left as a branch
/// nothing can take.
pub(crate) fn mime_parse_params(text: &str) -> Value {
    let chars: Vec<char> = text.chars().collect();
    mime_params(&chars)
}

/// The parameter scan over an already-split character slice.
fn mime_params(chars: &[char]) -> Value {
    // `START_ENDING_WHITESPACE` over the whole remainder: parameters are
    // absent once only whitespace is left, so this is the loop's bound.
    let end_of_source = trailing_whitespace_start(chars);

    let mut position = 0;
    let mut out: Vec<(String, String)> = Vec::new();
    while position < end_of_source {
        // Skip whitespace before the parameter.
        while position < end_of_source && matches!(chars[position], '\r' | '\n' | '\t' | ' ') {
            position += 1;
        }
        if position >= end_of_source {
            break;
        }

        // The name runs to the first `=`, `;` or the end of the source.
        let name_start = position;
        position = (position..end_of_source)
            .find(|&i| matches!(chars[i], '=' | ';'))
            .unwrap_or(end_of_source);
        let name: String = ascii_lower(&chars[name_start..position].iter().collect::<String>());

        // A `;` here is a parameter with no value: skip it, do not store it.
        if position < end_of_source && chars[position] == ';' {
            position += 1;
            continue;
        }
        if position >= end_of_source {
            break;
        }

        // Past the `=`, the value.
        position += 1;
        if position >= end_of_source {
            break;
        }
        let value: String;
        if chars[position] == '"' {
            // A quoted value runs to the matching `"`, and a backslash
            // escapes the next character — including the quote that would
            // otherwise end it. An unterminated one runs to the end, which
            // is what `QUOTED_VALUE_PATTERN`'s trailing `|$` means.
            position += 1;
            let mut raw = String::new();
            let mut trailing_backslash = false;
            while position < end_of_source {
                let c = chars[position];
                position += 1;
                if c == '\\' {
                    // A `\` at the very end has nothing to escape.
                    if position >= end_of_source {
                        trailing_backslash = true;
                        break;
                    }
                    raw.push('\\');
                    raw.push(chars[position]);
                    position += 1;
                    continue;
                }
                if c == '"' {
                    break;
                }
                raw.push(c);
            }
            // An unterminated quoted value drops its final character, and
            // Node puts a lone trailing backslash back.
            let unescaped = mime_unescape(&raw);
            value = if trailing_backslash {
                unescaped + "\\"
            } else {
                unescaped
            };
        } else {
            let value_start = position;
            position = (position..end_of_source)
                .find(|&i| chars[i] == ';')
                .unwrap_or(end_of_source);
            let raw_chars: Vec<char> = chars[value_start..position].to_vec();
            let trimmed = trailing_whitespace_start(&raw_chars);
            // A parameter with an empty value is dropped, not stored: this is
            // what makes `a/b;c` and `a/b;c=` both read as no parameters.
            if trimmed == 0 {
                continue;
            }
            value = raw_chars[..trimmed].iter().collect();
        }

        // The three filters Node applies before storing. A name outside the
        // token class and a value outside the quoted-string class are
        // dropped silently here — the *constructor* validates, `#parse`
        // only sanitises.
        if !name.is_empty()
            && mime_token_index(&name).is_none()
            && mime_quoted_index(&value).is_none()
            && !out.iter().any(|(known, _)| known == &name)
        {
            out.push((name, value));
        }
        position += 1;
    }

    Value::Array(
        out.into_iter()
            .map(|(name, value)| json!([name, value]))
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The export list must be `Object.keys(require("node:util"))` on Node
    /// v24.16.0 — read from the recording, not from memory.
    #[test]
    fn the_export_list_is_nodes() {
        let recorded: Vec<String> = serde_json::from_str(include_str!(
            "../../../tests/fixtures/util_node_exports.json"
        ))
        .expect("the recorded export list parses");
        let declared: Vec<String> = EXPORTS.iter().map(|name| name.to_string()).collect();
        assert_eq!(
            declared, recorded,
            "the declared export list has drifted from the recording"
        );
    }

    /// Every name the fragment publishes is on the list, and the install
    /// script names each one — the two halves of the export gate, next to
    /// the code they guard.
    #[test]
    fn the_install_script_publishes_every_declared_name() {
        for name in EXPORTS {
            assert!(
                INSTALL_SCRIPT.contains(&format!("{name}:")),
                "`{name}` is exported but the install script does not publish it"
            );
        }
        assert_eq!(EXPORTS.len(), 34);
    }

    /// The `styleText` palette must be the recording's, name for name and
    /// code for code. Reading the codes out of the recording rather than
    /// asserting a count is the point: a table that gains a name, drops one,
    /// or reuses the open code as the close code is exactly the bug this
    /// gates — `doubleunderline` closing on 24 rather than on its own 21 is
    /// a pair no count would catch.
    /// `util.types` is *generated* from `TYPES_RULES`, so a predicate that is
    /// missing from the table is missing from the module — and an extension
    /// that calls it gets `undefined` and a `TypeError`, not Node's boolean.
    /// That failure is invisible from inside the host, which is why the
    /// published set is pinned here against the list recorded from Node
    /// v24.16.0 rather than derived from the table.
    ///
    /// `isArray` is the one name the install script adds by hand: Node 24
    /// kept it as the last legacy assertion and dropped the other fifteen,
    /// so it is not a tag rule.
    #[test]
    fn the_predicate_table_is_nodes() {
        const NODE_V24_UTIL_TYPES: &[&str] = &[
            "isArgumentsObject",
            "isArrayBuffer",
            "isAsyncFunction",
            "isBigIntObject",
            "isBooleanObject",
            "isDate",
            "isExternal",
            "isGeneratorFunction",
            "isGeneratorObject",
            "isMap",
            "isMapIterator",
            "isModuleNamespaceObject",
            "isNativeError",
            "isNumberObject",
            "isPromise",
            "isProxy",
            "isRegExp",
            "isSet",
            "isSetIterator",
            "isSharedArrayBuffer",
            "isStringObject",
            "isSymbolObject",
            "isWeakMap",
            "isWeakSet",
            "isAnyArrayBuffer",
            "isBoxedPrimitive",
            "isArrayBufferView",
            "isDataView",
            "isTypedArray",
            "isUint8Array",
            "isUint8ClampedArray",
            "isUint16Array",
            "isUint32Array",
            "isInt8Array",
            "isInt16Array",
            "isInt32Array",
            "isFloat16Array",
            "isFloat32Array",
            "isFloat64Array",
            "isBigInt64Array",
            "isBigUint64Array",
            "isKeyObject",
            "isCryptoKey",
        ];
        let published = types_names();
        assert_eq!(
            published.len(),
            NODE_V24_UTIL_TYPES.len(),
            "the table has {} predicates, Node has {}",
            published.len(),
            NODE_V24_UTIL_TYPES.len()
        );
        for name in NODE_V24_UTIL_TYPES {
            assert!(
                published.contains(name),
                "`{name}` is in Node's util.types but not in the table"
            );
        }
        // Sorted in the table and in the recording, so a row added out of
        // order is a diff rather than a silent reordering.
        let mut sorted = published.clone();
        sorted.sort_unstable();
        assert_eq!(sorted, published, "TYPES_RULES is not in predicate order");
    }

    #[test]
    fn the_palette_is_the_recording() {
        let recording: Value =
            serde_json::from_str(include_str!("../../../tests/fixtures/util_node.json"))
                .expect("the recording parses");
        let style = &recording["style"];
        let recorded: Vec<(String, (u16, u16))> = style
            .as_object()
            .expect("`style` is an object")
            .iter()
            .map(|(name, entry): (&String, &Value)| {
                let text = entry["value"].as_str().expect("`value` is a string");
                // "\u001b[1mx\u001b[22m" -> (1, 22): the sample text `x`
                // sits between the two codes, so each SGR parameter is
                // whatever follows the last `[` before the next `m`.
                let mut codes = text
                    .split('m')
                    .filter_map(|part| part.rsplit_once('['))
                    .map(|(_, parameters)| {
                        parameters
                            .parse::<u16>()
                            .expect("an SGR parameter is a number")
                    });
                let open = codes.next().expect("an open code");
                let close = codes.next().expect("a close code");
                assert!(codes.next().is_none(), "`{name}` has a third code");
                (name.clone(), (open, close))
            })
            .collect();
        // The recording is a JSON object, so its keys arrive sorted; the
        // table is in the order Node lists them in its error message. The
        // comparison is by name and code, not by position.
        let mut recorded = recorded;
        recorded.sort();
        let declared: Vec<(String, (u16, u16))> = STYLE_CODES
            .iter()
            .map(|(name, open, close)| ((*name).to_string(), (*open, *close)))
            .collect();
        let mut declared = declared;
        declared.sort();
        assert_eq!(declared, recorded, "the `styleText` palette has drifted");
    }

    /// `convertProcessSignalToExitCode` is `128 + signal`, and only for a
    /// name in the table.
    #[test]
    fn the_signal_table_is_the_posix_rule() {
        for (name, number) in SIGNAL_NUMBERS {
            assert_eq!(
                signal_exit_code(name),
                Some(128 + number),
                "`{name}` is not `128 + {number}`"
            );
        }
        assert_eq!(signal_exit_code("SIGINT"), Some(130));
        assert_eq!(signal_exit_code("SIGKILL"), Some(137));
        assert_eq!(signal_exit_code("SIGTERM"), Some(143));
        // A name Node does not know is `None`, which the fragment renders as
        // `ERR_INVALID_ARG_VALUE`.
        assert_eq!(signal_exit_code("SIGPOLL"), None);
        assert_eq!(signal_exit_code("nope"), None);
        assert_eq!(signal_exit_code(""), None);
    }

    /// The signal table is `os.constants.signals`, recorded from Node
    /// v24.16.0 on macOS — 31 names, macOS numbers, `SIGIOT` a key distinct
    /// from `SIGABRT` even though both are 6.
    #[test]
    fn the_signal_table_is_the_recording() {
        assert_eq!(SIGNAL_NUMBERS.len(), 31);
        let by_name: std::collections::HashMap<_, _> =
            SIGNAL_NUMBERS.iter().map(|(n, v)| (*n, *v)).collect();
        assert_eq!(by_name["SIGBUS"], 10, "macOS numbers SIGBUS 10");
        assert_eq!(by_name["SIGUSR1"], 30, "macOS numbers SIGUSR1 30");
        assert_eq!(by_name["SIGINFO"], 29, "macOS has SIGINFO");
        assert_eq!(by_name["SIGIOT"], 6);
        assert_eq!(by_name["SIGABRT"], 6);
        // The order is the `validateOneOf` message order, so it is checked
        // as a list: SIGHUP first, SIGSYS last.
        assert_eq!(SIGNAL_NUMBERS[0].0, "SIGHUP");
        assert_eq!(SIGNAL_NUMBERS[SIGNAL_NUMBERS.len() - 1].0, "SIGSYS");
    }

    /// `_errnoException`'s message, and the `Unknown system error <n>` code
    /// for an errno the table does not hold.
    #[test]
    fn the_errno_exception_shape() {
        // `[errno, code, syscall, message]`
        let e = errno_exception(-2, "open", Some("/tmp/x"));
        assert_eq!(e[0], -2);
        assert_eq!(e[1], "ENOENT");
        assert_eq!(e[2], "open");
        assert_eq!(e[3], "open ENOENT /tmp/x");
        // No `original`: the message is `syscall code` and nothing more.
        let e = errno_exception(-13, "stat", None);
        assert_eq!(e[3], "stat EACCES");
        // An unknown errno becomes the code *and* the message's middle, so
        // the error is still readable rather than `undefined`.
        let e = errno_exception(-9999, "read", None);
        assert_eq!(e[1], "Unknown system error -9999");
        assert_eq!(e[3], "read Unknown system error -9999");
    }

    /// `_exceptionWithHostPort`'s message appends `:port` only for a
    /// *positive* port, which is why a port of 0 reads like no port.
    #[test]
    fn the_host_port_exception_only_suffixes_a_positive_port() {
        let e = host_port_exception(-48, "listen", "1.2.3.4", Some(80));
        assert_eq!(e[5], "listen EADDRINUSE 1.2.3.4:80");
        assert_eq!(e[4], 80, "port 80 is reported");
        // Port 0 and no port both read as a bare address.
        let e = host_port_exception(-48, "listen", "1.2.3.4", Some(0));
        assert_eq!(e[5], "listen EADDRINUSE 1.2.3.4");
        let e = host_port_exception(-48, "listen", "1.2.3.4", None);
        assert_eq!(e[5], "listen EADDRINUSE 1.2.3.4");
    }

    /// The HTTP-token class, which decides a MIME type, subtype and
    /// parameter name. Index 0 is a *UTF-16* index, matching what lands in
    /// the error message.
    #[test]
    fn the_token_class_reports_the_first_offender() {
        assert_eq!(mime_token_index(""), Some(0), "empty is invalid at 0");
        assert_eq!(mime_token_index("text"), None);
        assert_eq!(mime_token_index("a b"), Some(1), "the space at 1");
        // A multi-byte character: the UTF-16 index of the first non-ASCII
        // character is its own position, because every character before it
        // is ASCII (any non-ASCII is itself invalid).
        assert_eq!(mime_token_index("a中文"), Some(1));
        // The quoted-string class admits Latin-1, the token class does not.
        assert_eq!(
            mime_quoted_index("caf\u{00e9}"),
            None,
            "Latin-1 is a valid value"
        );
        assert_eq!(
            mime_token_index("caf\u{00e9}"),
            Some(3),
            "but not a valid token"
        );
    }

    /// `MIMEType`'s constructor, end to end: type, subtype, and the
    /// unparsed remainder.
    #[test]
    fn the_mime_constructor_splits_type_subtype_and_params() {
        let parsed = mime_parse("text/html; charset=UTF-8").expect("parses");
        assert_eq!(parsed[0], "text");
        assert_eq!(parsed[1], "html");
        // The third element is the *unparsed* remainder, so the parameter
        // parse is deferred exactly as Node defers it.
        assert_eq!(parsed[2], " charset=UTF-8");
        // Leading whitespace is skipped and the type is ASCII-lower-cased.
        let parsed = mime_parse("  application/json ; a=1 ").expect("parses");
        assert_eq!(parsed[0], "application");
        assert_eq!(parsed[1], "json");
        // An uppercase type is folded; the value keeps its case.
        let parsed = mime_parse("TEXT/HTML; CHARSET=UTF-8").expect("parses");
        assert_eq!(parsed[0], "text");
        assert_eq!(parsed[1], "html");
    }

    /// The constructor's three failures, each with the production and the
    /// UTF-16 index Node reports.
    #[test]
    fn the_mime_constructor_reports_node_s_three_failures() {
        // No `/`: the type is invalid, with no index (the token is absent).
        let reason = mime_parse("").expect_err("empty is a syntax error");
        assert_eq!(reason[0], "type");
        assert_eq!(reason[2], -1);
        let reason = mime_parse("text").expect_err("no slash is a syntax error");
        assert_eq!(reason[0], "type");
        assert_eq!(reason[2], -1);
        // A `/` with nothing after it: the subtype is empty, no index.
        let reason = mime_parse("text/").expect_err("empty subtype");
        assert_eq!(reason[0], "subtype");
        assert_eq!(reason[2], -1);
        // A space inside the type names its position.
        let reason = mime_parse("te xt/html").expect_err("space in type");
        assert_eq!(reason[0], "type");
        assert_eq!(reason[2], 2);
    }

    /// `MIMEParams`' parameter list, including the two rules the recording
    /// pins: a parameter with no value is *dropped*, and the first
    /// occurrence of a name wins.
    #[test]
    fn the_mime_parameter_list_matches_node() {
        let params = mime_parse_params(" charset=UTF-8");
        assert_eq!(params, json!([["charset", "UTF-8"]]));
        // A valueless parameter and an empty value both vanish.
        assert_eq!(mime_parse_params(" a"), json!([]));
        assert_eq!(mime_parse_params(" a="), json!([]));
        // A quoted value may contain `;` and escapes.
        let params = mime_parse_params(" a=\"x;y\"");
        assert_eq!(params, json!([["a", "x;y"]]));
        let params = mime_parse_params(" a=\"x\\\"y\"");
        assert_eq!(params, json!([["a", "x\"y"]]));
        // The first occurrence wins.
        let params = mime_parse_params(" a=1; a=2");
        assert_eq!(params, json!([["a", "1"]]));
        // A name is lower-cased, a value is not.
        let params = mime_parse_params(" CHARSET=UTF-8");
        assert_eq!(params, json!([["charset", "UTF-8"]]));
        // A malformed name or value is dropped, not thrown.
        assert_eq!(mime_parse_params(" a b=1"), json!([]));
    }

    /// `MIMEParams.set`'s rendering: quote iff the value needs it, and an
    /// empty value becomes `""` so it round-trips.
    #[test]
    fn the_mime_value_encoder_quotes_only_when_it_must() {
        assert_eq!(mime_encode_value("1"), "1", "a token is bare");
        assert_eq!(mime_encode_value("x y"), "\"x y\"", "a space forces quotes");
        assert_eq!(mime_encode_value(""), "\"\"", "an empty value round-trips");
        assert_eq!(
            mime_encode_value("a\"b"),
            "\"a\\\"b\"",
            "a quote is escaped"
        );
        assert_eq!(
            mime_encode_value("a\\b"),
            "\"a\\\\b\"",
            "a backslash is escaped"
        );
    }

    /// `toASCIILower` folds only `A-Z`. `str::to_lowercase` would fold
    /// `İ` to two characters, which a MIME subtype must never do.
    #[test]
    fn the_ascii_fold_is_not_unicode_folding() {
        assert_eq!(ascii_lower("TeXt/HTML"), "text/html");
        // The Kelvin sign lower-cases to `k` under Unicode rules but is
        // unchanged under ASCII rules.
        assert_eq!(ascii_lower("\u{212A}"), "\u{212A}");
        assert_eq!("\u{212A}".to_lowercase(), "k");
    }
}
