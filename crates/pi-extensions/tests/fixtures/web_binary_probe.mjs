// Probe for the `Blob` / `File` differential gate.
//
// Three assumptions this file records, each of which was wrong when written
// against the spec text and right only after being measured on node
// v24.16.0:
//
//   1. `measure`-style spec reading says a non-`BlobPart` element is a
//      `TypeError`. It is not: `new Blob([1]).size` is 1 and
//      `new Blob([{}]).size` is 15, because every non-binary part goes
//      through `String()`. Only a `Symbol` is refused.
//   2. The media type is ASCII-lowercased and otherwise left alone —
//      spaces survive — but a single character outside printable ASCII
//      voids the *whole* type rather than being dropped from it.
//   3. `slice()` coerces `undefined`, `NaN`, strings and fractions, and
//      `NaN` becomes `0` rather than "the whole blob". `NaN` also cannot
//      cross a JSON envelope, so this coercion has to happen before the
//      host sees the value at all.
//
// `Blob.prototype.stream` is *not* probed as present. Streams are W7 and
// this host has none, so `web_binary.rs` records the absence as an
// accepted divergence that W7 has to come and remove.

const typeOf = (name) => typeof globalThis[name];

/** A receiver that is deliberately not a blob, for the brand check. */
const NOT_A_BLOB = { size: 0, type: "" };

/** Run `body` and report what it threw, or `null` if it did not throw. */
function refusal(body) {
  try {
    body();
    return null;
  } catch (error) {
    return {
      name: error.name,
      isTypeError: error instanceof TypeError,
      message: error.message,
    };
  }
}

export async function probe() {
  const out = {};

  // -- the globals themselves ------------------------------------------------

  // `FormData` is deliberately absent: it is the other half of W5 and is
  // not built yet, so its absence is tracked once, under `uncovered`.
  out.types = {
    Blob: typeOf("Blob"),
    File: typeOf("File"),
  };

  out.shape = {
    blobTag: Object.prototype.toString.call(new Blob([])),
    fileTag: Object.prototype.toString.call(new File([], "a")),
    fileExtendsBlob: Object.getPrototypeOf(File) === Blob,
    fileInstanceIsBlob: new File([], "a") instanceof Blob,
    blobOwnKeys: Reflect.ownKeys(Blob).map(String),
    blobPrototypeKeys: Reflect.ownKeys(Blob.prototype)
      .map(String)
      .filter((key) => !key.startsWith("Symbol(")),
    filePrototypeKeys: Reflect.ownKeys(File.prototype)
      .map(String)
      .filter((key) => !key.startsWith("Symbol(")),
    // The two classes are on `globalThis` by identity, not by copy.
    globalBlobIsBlob: globalThis.Blob === Blob,
    globalFileIsFile: globalThis.File === File,
    // `size` / `type` are accessors, and node gives them setters. A plain
    // value property would be observable through
    // `Object.getOwnPropertyDescriptor`.
    sizeIsAccessor:
      typeof Object.getOwnPropertyDescriptor(Blob.prototype, "size")?.get ===
      "function",
    sizeHasSetter:
      typeof Object.getOwnPropertyDescriptor(Blob.prototype, "size")?.set ===
      "function",
    sizeIsConfigurable:
      Object.getOwnPropertyDescriptor(Blob.prototype, "size")?.configurable ===
      true,
    // Arity is readable, and node's accessors and methods are all
    // zero-arity — its `slice` takes defaulted parameters. A signature
    // that looks equivalent and reports 3 is still a divergence.
    blobArity: Blob.length,
    fileArity: File.length,
    sliceArity: Blob.prototype.slice.length,
    textArity: Blob.prototype.text.length,
    arrayBufferArity: Blob.prototype.arrayBuffer.length,
    bytesArity: Blob.prototype.bytes.length,
  };

  // -- construction and the media type --------------------------------------

  out.mime = {
    lowercased: new Blob([], { type: "TEXT/Plain" }).type,
    spacesSurvive: new Blob([], { type: " a b " }).type,
    nonStringIsStringified: new Blob([], { type: 5 }).type,
    voidByTab: new Blob([], { type: "a\tb" }).type,
    voidByHighCodePoint: new Blob([], { type: "tëxt/plain" }).type,
    emptyWhenAbsent: new Blob([]).type,
    // `null` is stringified rather than treated as absent — WebIDL has no
    // "absent" for an explicit `null` member.
    nullBecomesTheString: new Blob([], { type: null }).type,
    booleanBecomesItsText: new Blob([], { type: true }).type,
    // `String({})` is `"[object Object]"`, and the lowercasing is visible.
    objectBecomesItsToString: new Blob([], { type: {} }).type,
    symbolRefused: refusal(() => new Blob([], { type: Symbol() })),
    nonDictionaryOptions: refusal(() => new Blob([], 5)),
    nullOptions: new Blob([], null).type,
  };

  out.parts = {
    empty: new Blob().size,
    utf8IsTwoBytesForOneAccent: new Blob(["é"]).size,
    numberIsStringified: new Blob([1]).size,
    booleanIsStringified: new Blob([true]).size,
    nullIsStringified: new Blob([null]).size,
    undefinedIsStringified: new Blob([undefined]).size,
    objectIsStringified: new Blob([{}]).size,
    arrayIsStringified: new Blob([[1, 2]]).size,
    arrayBuffer: new Blob([new Uint8Array([1, 2, 3]).buffer]).size,
    // A view reads its own window, not the whole buffer behind it.
    typedArrayView: new Blob([new Uint8Array([1, 2, 3]).subarray(1)]).size,
    nestedBlob: new Blob([new Blob(["ab"])]).size,
    // The inner type is not inherited.
    nestedTypeNotInherited: new Blob([new Blob([], { type: "t/x" })]).type,
    symbolRefused: refusal(() => new Blob([Symbol()])),
    nonIterableRefused: refusal(() => new Blob(123)),
    nullRefused: refusal(() => new Blob(null)),
  };

  // -- reading the bytes back ------------------------------------------------

  const round = new Blob(["héllo"], { type: "text/plain" });
  out.reads = {
    text: await round.text(),
    arrayBufferBytes: [...new Uint8Array(await round.arrayBuffer())],
    bytesBytes: [...(await round.bytes())],
    bytesIsUint8Array: (await round.bytes()) instanceof Uint8Array,
    arrayBufferIsArrayBuffer: (await round.arrayBuffer()) instanceof ArrayBuffer,
    // Not text: the byte string must survive a round trip unchanged.
    textIsNotBytes: (await round.text()) !== "héllo",
    sizeOfBinary: new Blob([new Uint8Array([1, 2, 3])]).size,
  };

  // -- `slice` ---------------------------------------------------------------

  const six = new Blob(["abcdef"], { type: "text/plain" });
  out.slice = {
    defaultBounds: six.slice().size,
    explicit: six.slice(1, 3).size,
    nanIsZero: six.slice(NaN, NaN).size,
    floatsTruncate: six.slice(1.7, 3.2).size,
    stringsCoerce: six.slice("2", "4").size,
    negativesCountBack: six.slice(-3, -1).size,
    clampBelow: six.slice(-100, 100).size,
    startPastEndIsEmpty: six.slice(10, 20).size,
    reversedIsOrdered: six.slice(4, 2).size,
    typeIsKept: six.slice(1, 3, "TEXT/x").type,
    typeDefaultsToEmpty: six.slice(1, 3).type,
    // A slice is a new object and does not disturb the original.
    isNewObject: six.slice(1, 3) !== six,
    originalUnchanged: six.size,
    isBlob: six.slice(1, 3) instanceof Blob,
  };

  // -- `File` ----------------------------------------------------------------

  out.file = {
    name: new File(["x"], "a.TXT", { type: "text/plain" }).name,
    nameIsNotLowercased: new File(["x"], "a.TXT").name,
    numericName: new File([], 5).name,
    type: new File(["x"], "a.txt", { type: "text/plain" }).type,
    size: new File(["xy"], "a").size,
    lastModifiedIsNumber:
      typeof new File([], "a", { lastModified: 5 }).lastModified === "number",
    lastModifiedFromOptions: new File([], "a", { lastModified: 5 }).lastModified,
    // A slice drops the name and the timestamp, which is the observable
    // difference between a `File` and a `Blob` cut from one.
    sliceDropsName: new File(["ab"], "a").slice(0, 1).name,
    sliceDropsLastModified: new File(["ab"], "a").slice(0, 1).lastModified,
    sliceIsNotAFile: new File(["ab"], "a").slice(0, 1) instanceof File,
    missingArguments: refusal(() => new File(["x"])),
    badOptions: refusal(() => new File([], "a", 5)),
    nullOptions: new File([], "a", null).name,
    // `name` is not an `options` member on node — it is the second
    // argument — so an options member of that name is ignored.
    optionsNameIsIgnored: new File([], "a", { name: "b" }).name,
  };

  // -- the brand check -------------------------------------------------------

  out.brand = {
    sizeOnPlainObject: refusal(() => NOT_A_BLOB.size),
    nameOnPlainObject: refusal(() => NOT_A_BLOB.name),
    sliceOnPlainObject: refusal(() => Blob.prototype.slice.call(NOT_A_BLOB, 0, 1)),
    // Not a throw on either side: this host must not be stricter than node
    // about a receiver it cannot recognise, or it invents a failure node
    // does not have.
    sizeOnNull: refusal(() => Blob.prototype.size),
  };

  // -- the globals W5 does NOT cover -----------------------------------------
  //
  // Recorded as tracked gaps: the test asserts these are still absent, so
  // the plan row that owes one cannot be closed without the gate noticing.

  out.uncovered = {
    streamUndefined: typeof Blob.prototype.stream === "undefined",
    formDataUndefined: typeof globalThis.FormData === "undefined",
    structuredCloneUndefined: typeof globalThis.structuredClone === "undefined",
  };

  return out;
}

// `node tests/fixtures/web_binary_probe.mjs` prints the recording; the host
// run ignores this branch because `process` is absent there.
if (
  typeof process !== "undefined" &&
  process.argv &&
  process.argv[1] &&
  process.argv[1].endsWith("web_binary_probe.mjs")
) {
  probe().then((value) => process.stdout.write(JSON.stringify(value, null, 2) + "\n"));
}
