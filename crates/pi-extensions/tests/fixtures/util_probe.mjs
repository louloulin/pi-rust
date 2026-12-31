// Differential probe for `node:util`. Runs verbatim here and under Node.
import {
  stripVTControlCharacters as stripVT,
  styleText,
  toUSVString,
  types,
  format,
  parseArgs,
  parseEnv,
  getSystemErrorName,
  getSystemErrorMessage,
  getSystemErrorMap,
  diff,
  MIMEType,
  promisify,
  callbackify,
  deprecate,
  inherits,
  inspect,
} from "node:util";

// Capture `{name, code, message}` rather than the error object, so the
// recording is JSON and the comparison does not depend on stack frames.
function cap(fn) {
  try {
    return { ok: true, value: fn() };
  } catch (error) {
    return {
      ok: false,
      name: error && error.name,
      code: error && error.code,
      message: error && error.message,
    };
  }
}

// -- stripVTControlCharacters ----------------------------------------------
// Every row is a literal. Node's pattern is recovered from these: the
// 7-bit introducer ESC and the 8-bit CSI, the OSC terminator set
// (BEL / ESC-backslash / C1 ST), and the CSI final-byte class.
const VT_ROWS = {
  sgr: "\u001b[31mred\u001b[39m plain",
  osc_bel: "\u001b]8;;https://x\u0007link\u001b]8;;\u0007",
  osc_st_esc: "\u001b]0;title\u001b\\after",
  osc_st_c1: "\u001b]0;title\u009cafter",
  csi_intermediate: "a\u001b[1;2Hb",
  charset: "a\u001b(Bb",
  lone_esc: "a\u001b",
  csi_incomplete: "a\u001b[3",
  dcs_esc: "a\u001bPq1\u001b\\b",
  dcs_c1: "a\u001bPq1\u009cb",
  c1_csi: "\u009b31mred",
  c1_osc_bel: "\u009d8;;x\u0007y",
  c1_osc_st: "\u009d0;t\u009cy",
  c1_90: "a\u0090b",
  c1_9c: "a\u009cb",
  c1_9d: "a\u009db",
  c1_9e: "a\u009eb",
  c1_9f: "a\u009fb",
  c1_9a: "a\u009ab",
  esc_other_Z: "a\u001bZb",
  esc_A: "a\u001bAb",
  esc_0: "a\u001b0b",
  esc_F: "a\u001bFb",
  esc_c: "a\u001bc",
  esc_n: "a\u001bnb",
  esc_M: "a\u001bMb",
  esc_7: "a\u001b7b",
  esc_hash: "a\u001b#8b",
  esc_eq: "a\u001b=b",
  esc_gt: "a\u001b>b",
  esc_pct: "a\u001b%Gb",
  esc_space: "a\u001b Fb",
  esc_backslash: "a\u001b\\b",
  esc_X: "a\u001bXb",
  esc_P: "a\u001bPb",
  esc_caret: "a\u001b^b",
  esc_underscore: "a\u001b_b",
  esc_bracket_b: "a\u001b[b",
  csi_priv_gt: "a\u001b[>1mb",
  csi_priv_eq: "a\u001b[=1mb",
  csi_dollar: "a\u001b[$1mb",
  csi_quote: "a\u001b['zb",
  csi_at: "a\u001b[1@b",
  csi_tilde: "a\u001b[1~b",
  csi_colon: "a\u001b[1:2mb",
  csi_inter_byte: "a\u001b[1 b",
  csi_gt_final: "a\u001b[1>b",
  csi_3x: "a\u001b[3xb",
  csi_semi_m: "\u001b[;m",
  multi: "\u001b[31m\u001b[1mred\u001b[22m\u001b[39m!",
  bare_31m: "31mred",
  lone_bracket: "a[31mb",
  esc_bracket_only: "\u001b[",
  esc_bracket_digit: "\u001b[3",
  esc_bracket_alpha: "\u001b[3x",
  esc_bracket_m: "\u001b[m",
  esc_bracket_semi: "\u001b[;m",
  esc_bracket_q: "\u001b[?1;2c",
  esc_bracket_tilde: "\u001b[1;2~",
  tab: "a\tb",
  newline: "a\nb",
  crlf: "a\r\nb",
  cr: "a\rb",
  backspace: "a\bb",
  bell: "a\u0007b",
  nul: "a\u0000b",
  vtab: "a\u000bb",
  ff: "a\u000cb",
  del: "a\u007fb",
  c1_80: "a\u0080b",
  empty: "",
  plain: "hello world",
  unicode: "h\u00e9llo \u001b[31m\u4e2d\u001b[39m",
};

// -- styleText -------------------------------------------------------------
const STYLE_NAMES = [
  "reset", "bold", "dim", "italic", "underline", "blink", "inverse", "hidden",
  "strikethrough", "doubleunderline", "black", "red", "green", "yellow", "blue",
  "magenta", "cyan", "white", "bgBlack", "bgRed", "bgGreen", "bgYellow", "bgBlue",
  "bgMagenta", "bgCyan", "bgWhite", "framed", "overlined", "gray", "redBright",
  "greenBright", "yellowBright", "blueBright", "magentaBright", "cyanBright",
  "whiteBright", "bgGray", "bgRedBright", "bgGreenBright", "bgYellowBright",
  "bgBlueBright", "bgMagentaBright", "bgCyanBright", "bgWhiteBright", "grey",
  "blackBright", "bgGrey", "bgBlackBright", "faint", "crossedout", "strikeThrough",
  "crossedOut", "conceal", "swapColors", "swapcolors", "doubleUnderline",
];

const out = {};

out.shape = {
  strip_type: typeof stripVT,
  style_type: typeof styleText,
  usv_type: typeof toUSVString,
  types_count: Object.keys(types).length,
  types_names: Object.keys(types).sort(),
  format_basic: format("%s|%d|%i|%f|%j|%%", "hi", "42", "3.9", "2.5", { a: 1 }),
  format_extra: format("plain", "arg", 7),
  format_pct: format("%s", "%s"),
  format_missing: format("%s %s", "only"),
  format_bigint: format("%d", 10n),
  format_nospec: format("a", "b", "c"),
  format_firstnum: format(1, 2, 3),
  format_obj: format("%o", { a: 1 }),
  format_c: format("%c", "x"),
};

out.vt = {};
for (const [name, value] of Object.entries(VT_ROWS)) {
  out.vt[name] = stripVT(value);
}

out.vtErrors = {
  number: cap(() => stripVT(42)),
  null: cap(() => stripVT(null)),
  undefined: cap(() => stripVT(undefined)),
  object: cap(() => stripVT({})),
};

out.style = {};
for (const name of STYLE_NAMES) {
  out.style[name] = cap(() => styleText(name, "x", { validateStream: false }));
}
out.styleExtra = {
  list: cap(() => styleText(["bold", "red"], "x", { validateStream: false })),
  nested: cap(() => styleText(["red", "underline"], "x", { validateStream: false })),
  emptyList: cap(() => styleText([], "x", { validateStream: false })),
  unknown: cap(() => styleText("nope", "x", { validateStream: false })),
  unknownInList: cap(() => styleText(["bold", "nope"], "x", { validateStream: false })),
  uppercase: cap(() => styleText("RED", "x", { validateStream: false })),
  nonStringFormat: cap(() => styleText(42, "x", { validateStream: false })),
  nonStringList: cap(() => styleText([42], "x", { validateStream: false })),
  // `validateStream` defaults to true and consults the stream, which is
  // `process.stdout` here and not comparable across the two runtimes.
  defaultValidateStream: typeof styleText("red", "x") === "string",
  emptyText: cap(() => styleText("red", "", { validateStream: false })),
  newlineText: cap(() => styleText("red", "a\nb", { validateStream: false })),
  multiChar: cap(() => styleText("bold", "ab", { validateStream: false })),
};

out.usv = {
  loneHigh: toUSVString("a\ud800b"),
  loneLow: toUSVString("a\udc00b"),
  pair: toUSVString("a\ud83d\ude00b"),
  number: toUSVString(123),
  undefined: toUSVString(undefined),
  null: toUSVString(null),
  bool: toUSVString(true),
  object: toUSVString({ toString: () => "x\ud800" }),
  highOnly: toUSVString("\ud800"),
  lowOnly: toUSVString("\udc00"),
  reversed: toUSVString("\udc00\ud800"),
  mixed: toUSVString("\ud800\ud800\udc00\udc00"),
  empty: toUSVString(""),
  plain: toUSVString("plain"),
  astral: toUSVString("\ud83d\ude00"),
};

// -- types -----------------------------------------------------------------
// Each predicate is applied to one value, so a row is `name -> boolean` and
// the table is a readable contract rather than 43 separate assertions.
const P = {
  undef: undefined,
  nul: null,
  bool: true,
  num: 1,
  big: 1n,
  str: "s",
  sym: Symbol("s"),
  fn: function () {},
  genFn: function* () {},
  asyncFn: async function () {},
  asyncGenFn: async function* () {},
  arr: [],
  obj: {},
  args: (function () { return arguments; })(),
  date: new Date(0),
  re: /a/,
  err: new Error("x"),
  map: new Map(),
  set: new Set(),
  weakMap: new WeakMap(),
  weakSet: new WeakSet(),
  mapIter: new Map().entries(),
  setIter: new Set().values(),
  arrIter: [][Symbol.iterator](),
  promise: Promise.resolve(),
  buf: Buffer.from("x"),
  ab: new ArrayBuffer(1),
  sab: new SharedArrayBuffer(1),
  dv: new DataView(new ArrayBuffer(1)),
  u8: new Uint8Array(1),
  u8c: new Uint8ClampedArray(1),
  i8: new Int8Array(1),
  u16: new Uint16Array(1),
  i16: new Int16Array(1),
  u32: new Uint32Array(1),
  i32: new Int32Array(1),
  f16: typeof Float16Array === "function" ? new Float16Array(1) : null,
  f32: new Float32Array(1),
  f64: new Float64Array(1),
  b64: new BigInt64Array(1),
  bu64: new BigUint64Array(1),
  boxBool: Object(true),
  boxNum: Object(1),
  boxStr: Object("s"),
  boxSym: Object(Symbol("s")),
  boxBig: Object(1n),
  nullProto: Object.create(null),
  proxy: new Proxy({}, {}),
  gen: (function* () {})(),
  asyncGen: (async function* () {})(),
};
const PROBE_NAMES = Object.keys(P);
out.typeValues = PROBE_NAMES;

// -- tags ------------------------------------------------------------------
// The exact `Object.prototype.toString` tag each probe value gets. This is
// the group that decides how `util.types` must be implemented here: Node
// reads the same tag, so a predicate that compares tags has to compare
// against whatever *this* engine prints. Recorded once so the Rust table
// and the engine cannot disagree silently.
out.tags = {};
for (const name of PROBE_NAMES) {
  out.tags[name] = Object.prototype.toString.call(P[name]);
}
out.ctorNames = {};
for (const name of PROBE_NAMES) {
  const v = P[name];
  try {
    out.ctorNames[name] = v && v.constructor ? v.constructor.name : null;
  } catch (_e) {
    out.ctorNames[name] = null;
  }
}

out.types = {};
for (const name of Object.keys(types).sort()) {
  out.types[name] = PROBE_NAMES.map((probe) => {
    try {
      return types[name](P[probe]) ? 1 : 0;
    } catch (_e) {
      return -1;
    }
  });
}

// -- parseArgs -------------------------------------------------------------
// Node's argument parser is a real algorithm, so the recording pins the
// result shape, the `default`/`multiple`/`short` handling, and the three
// error codes it can raise.
out.parseArgs = {
  basic: cap(() => parseArgs({ args: ["--foo", "bar", "-b", "x"],
    options: { foo: { type: "string" }, b: { type: "string", short: "b" } } })),
  bool: cap(() => parseArgs({ args: ["--x"], options: { x: { type: "boolean" } } })),
  boolValue: cap(() => parseArgs({ args: ["--x=true"], options: { x: { type: "boolean" } } })),
  boolFalse: cap(() => parseArgs({ args: ["--x=false"], options: { x: { type: "boolean" } } })),
  equal: cap(() => parseArgs({ args: ["--f=1"], options: { f: { type: "string" } } })),
  shortCluster: cap(() => parseArgs({ args: ["-ab"], options: {
    a: { type: "boolean", short: "a" }, b: { type: "boolean", short: "b" } } })),
  shortValue: cap(() => parseArgs({ args: ["-f", "v"], options: { f: { type: "string", short: "f" } } })),
  multi: cap(() => parseArgs({ args: ["--a", "1", "--a", "2"],
    options: { a: { type: "string", multiple: true } } })),
  default: cap(() => parseArgs({ args: [], options: { a: { type: "string", default: "d" } } })),
  positionals: cap(() => parseArgs({ args: ["p1", "--f", "v", "p2"],
    options: { f: { type: "string" } }, allowPositionals: true })),
  unexpectedPositional: cap(() => parseArgs({ args: ["pos"], options: {} })),
  unknownLong: cap(() => parseArgs({ args: ["--nope"], options: {} })),
  unknownShort: cap(() => parseArgs({ args: ["-n"], options: {} })),
  missingValue: cap(() => parseArgs({ args: ["--f"], options: { f: { type: "string" } } })),
  emptyValues: cap(() => parseArgs({ args: [], options: {} })),
  bareDash: cap(() => parseArgs({ args: ["-"], options: {}, allowPositionals: true })),
  doubleDash: cap(() => parseArgs({ args: ["--", "--f"], options: { f: { type: "string" } },
    allowPositionals: true })),
  tokens: cap(() => parseArgs({ args: ["--f", "v"], options: { f: { type: "string" } },
    tokens: true })),
  shortEquals: cap(() => parseArgs({ args: ["-f=1"], options: { f: { type: "string", short: "f" } } })),
};

// -- parseEnv --------------------------------------------------------------
// A separate, much smaller algorithm over a string.
out.parseEnv = {
  basic: cap(() => parseEnv("A=1\nB=2")),
  comment: cap(() => parseEnv("# c\nA=1")),
  quoted: cap(() => parseEnv('A="x y"')),
  singleQuoted: cap(() => parseEnv("A='x y'")),
  backtick: cap(() => parseEnv("A=`t`")),
  exportPrefix: cap(() => parseEnv("export A=1")),
  noEquals: cap(() => parseEnv("BAD")),
  blankLines: cap(() => parseEnv("A=1\n\nB=2")),
  equalsInValue: cap(() => parseEnv("A=a=b")),
  crlf: cap(() => parseEnv("A=1\r\nB=2")),
  empty: cap(() => parseEnv("")),
  notString: cap(() => parseEnv(42)),
};

// -- system errors ---------------------------------------------------------
// The errno table is the platform's; only the lookup contract is recorded.
out.sysErrors = {
  name2: cap(() => getSystemErrorName(2)),
  nameNeg2: cap(() => getSystemErrorName(-2)),
  nameNegAcces: cap(() => getSystemErrorName(-13)),
  nameZero: cap(() => getSystemErrorName(0)),
  nameUnknown: cap(() => getSystemErrorName(-99999)),
  namePositive: cap(() => getSystemErrorName(2)),
  nameNotNumber: cap(() => getSystemErrorName("x")),
  messageNeg2: cap(() => getSystemErrorMessage(-2)),
  messageNegAcces: cap(() => getSystemErrorMessage(-13)),
  messageUnknown: cap(() => getSystemErrorMessage(-99999)),
  mapSize: cap(() => getSystemErrorMap().size),
  mapHas2: cap(() => getSystemErrorMap().get(-2)),
  mapHasAcces: cap(() => getSystemErrorMap().get(-13)),
};

// -- diff ------------------------------------------------------------------
out.diff = {
  change: cap(() => String(diff("a\nb\nc", "a\nx\nc"))),
  equal: cap(() => String(diff("a", "a"))),
  empty: cap(() => String(diff("", ""))),
  add: cap(() => String(diff("a\n", "a\nb\n"))),
  remove: cap(() => String(diff("a\nb\n", "a\n"))),
};

// -- MIMEType --------------------------------------------------------------
out.mime = {
  html: cap(() => {
    const m = new MIMEType("text/html; charset=UTF-8");
    return { type: m.type, subtype: m.subtype, essence: m.essence,
             charset: m.params.get("charset"), text: String(m), keys: [...m.params.keys()] };
  }),
  empty: cap(() => new MIMEType("")),
  noSlash: cap(() => new MIMEType("text")),
  spaced: cap(() => {
    const m = new MIMEType("  application/json ; a=1 ");
    return { essence: m.essence, a: m.params.get("a"), text: String(m) };
  }),
  setParam: cap(() => {
    const m = new MIMEType("text/plain");
    m.params.set("x", "y");
    return String(m);
  }),
  toString: cap(() => Object.prototype.toString.call(new MIMEType("a/b"))),
};

// -- argument errors --------------------------------------------------------
// Every one of these was wrong in the shim in a way no other group could see:
// the *value* an error names, the wording, or the error's class. They are
// here because the module is being rewritten anyway, and an unrecorded
// divergence is one nobody will notice.
out.argErrors = {
  promisifyNumber: cap(() => promisify(1)),
  promisifyNull: cap(() => promisify(null)),
  callbackifyString: cap(() => callbackify("x")),
  deprecateNumber: cap(() => deprecate(1, "m")),
  inheritsCtorNumber: cap(() => inherits(1, Object)),
  inheritsSuperNumber: cap(() => inherits(Object, 1)),
  decodeNumber: cap(() => new TextDecoder().decode(1)),
  decodeNull: cap(() => new TextDecoder().decode(null)),
  decodeString: cap(() => new TextDecoder().decode("x")),
  badLabel: cap(() => new TextDecoder("nope")),
  badLabelNumber: cap(() => new TextDecoder(42)),
  encodeIntoNumber: cap(() => new TextEncoder().encodeInto("x", 1)),
  blobishLabel: cap(() => new TextDecoder("utf-8").encoding),
};

// -- inspect ----------------------------------------------------------------
// `inspect` is the most-called function in this module, and the probe used to
// skip it entirely — which is how `{ [Symbol(k)]: 1 }` rendered as `{}` for
// months without a single red row. Every group above is a table or a grammar;
// this one is a renderer, and a renderer is where the surprises are.
//
// `Error` is deliberately absent: Node's rendering leads with the stack, and
// the two engines' stacks are not comparable, so the row would be noise. The
// probe also avoids `Buffer`, whose inspection is the `node:buffer` module's
// contract and not this one's.
const SYM_A = Symbol("a");
const SYM_B = Symbol("b");
function symbolHolder() {
  const value = { b: 1, [SYM_A]: 2, a: 3, [SYM_B]: 4 };
  Object.defineProperty(value, "hiddenStr", { value: 8, enumerable: false });
  Object.defineProperty(value, Symbol("hiddenSym"), { value: 9, enumerable: false });
  return value;
}
function arrayWithExtras() {
  const value = [1, 2];
  value[Symbol.iterator] = function* () {};
  Object.defineProperty(value, "note", { value: 5, enumerable: false });
  return value;
}
class Widget {
  constructor() {
    this.id = 7;
  }
  method() {}
}
out.inspect = {
  primitives: [
    inspect(undefined),
    inspect(null),
    inspect(true),
    inspect(42),
    inspect(-0),
    inspect(10n),
    inspect(Symbol("s")),
    inspect(NaN),
    inspect(Infinity),
  ],
  strings: [
    inspect("plain"),
    inspect("with 'quote'"),
    inspect('with "quote"'),
    inspect("tab\tnew\nline"),
    inspect("nul\u0000byte"),
    inspect(""),
    inspect("caf\u00e9"),
  ],
  containers: [
    inspect([]),
    inspect([1, [2, [3]]]),
    inspect({}),
    inspect({ a: { b: { c: 1 } } }),
    inspect({ a: undefined, b: null }),
    inspect(new Map([["k", 1]])),
    inspect(new Set([1, 2])),
    inspect(new Date(0)),
    inspect(/ab+c/gi),
    inspect(new Widget()),
    inspect(Object.assign(Object.create(null), { x: 1 })),
  ],
  functions: [
    inspect(function named() {}),
    inspect(() => {}),
    inspect(class Named {}),
    inspect(class {}),
    inspect(async function* gen() {}),
    inspect(Math.max),
  ],
  typedArrays: [
    inspect(new Uint8Array([1, 2, 3])),
    inspect(new Float64Array([1.5])),
    inspect(new DataView(new ArrayBuffer(2))),
  ],
  options: {
    depth: inspect({ a: { b: { c: { d: 1 } } } }, { depth: 1 }),
    depthZero: inspect({ a: 1 }, { depth: 0 }),
    maxArrayLength: inspect([1, 2, 3, 4], { maxArrayLength: 2 }),
    maxStringLength: inspect("abcdefgh", { maxStringLength: 3 }),
    sorted: inspect({ b: 1, a: 2, c: 3 }, { sorted: true }),
    sortedDesc: inspect({ b: 1, a: 2, c: 3 }, { sorted: (a, b) => (a < b ? 1 : -1) }),
    showHidden: inspect(symbolHolder(), { showHidden: true }),
    breakLength: inspect({ alpha: 1, beta: 2, gamma: 3, delta: 4, epsilon: 5, zeta: 6 }, { breakLength: 20 }),
    numeric: inspect({ 2: "b", 1: "a" }),
  },
  keys: {
    symbolsDefault: inspect(symbolHolder()),
    symbolsFor: inspect({ [Symbol.for("registered")]: 1 }),
    symbolsSpaced: inspect({ [Symbol("with space")]: 1 }),
    arrayExtras: inspect(arrayWithExtras()),
    arrayExtrasHidden: inspect(arrayWithExtras(), { showHidden: true }),
    inherited: inspect(Object.create({ fromProto: 1 })),
  },
  values: {
    boxedBoolean: inspect(Object(true)),
    boxedNumber: inspect(new Number(7)),
    boxedString: inspect(new String("s")),
    promiseResolved: inspect(Promise.resolve(1)),
    promisePending: inspect(new Promise(() => {})),
    circular: (() => {
      const value = { name: "root" };
      value.self = value;
      return inspect(value);
    })(),
    shared: (() => {
      const shared = { id: 1 };
      return inspect({ first: shared, second: shared });
    })(),
    throwingGetter: inspect({
      get boom() {
        throw new Error("no");
      },
    }),
    proxy: inspect(new Proxy({ a: 1 }, {})),
    custom: (() => {
      const value = { tag: "custom" };
      value[inspect.custom] = () => "CUSTOM";
      return inspect(value);
    })(),
    nullProtoCustom: inspect(Object.create(null)),
  },
};

export async function __pi_util_differential() {
  return out;
}

__pi_util_differential().then(
  (recording) => console.log(JSON.stringify(recording, null, 1)),
  (error) => console.error(error),
);
