// Probe for the `FormData` differential gate.
//
// Every shape below was measured on node v24.16.0 rather than read off the
// WebIDL text, and six of the measurements contradict the text:
//
//   1. The ten prototype methods are *enumerable*. A `class` body alone
//      reports all ten as non-enumerable, so the host re-describes them.
//   2. An instance has no own keys and no own symbols — node keeps the
//      list in a private `#state` — so "are there own keys" is itself an
//      observable the host has to match with an empty list, not a slot.
//   3. `File` identity survives `append`; a plain `Blob` does not. Two
//      appends of the same blob produce two distinct files whose
//      `lastModified` is "now".
//   4. Three-argument `append`/`set` insists the value is a `Blob`, even
//      when the two-argument form would have accepted the same value as a
//      string. Only the two-argument form stringifies.
//   5. A `Symbol` name or value throws before any table work, and the
//      message is WebIDL's, not `String(symbol)`.
//   6. The iterator's prototype is a plain object owning `next` and
//      `Symbol.toStringTag`, chained onto the engine's `Iterator.prototype`
//      (which is where its `Symbol.iterator` comes from) — no `constructor`.
//
// The probe is a real ES module so the loader is exercised too. Anything
// whose text is a platform detail rather than a rule (the exact
// `util.inspect` rendering, `lastModified` as a number) is recorded as a
// category, never as a value that would drift between runs.

const typeOf = (name) => typeof globalThis[name];

/** Run `body` and report what it threw, or `null` if it did not throw. */
function refusal(body) {
  try {
    body();
    return null;
  } catch (error) {
    return { name: error.name, isTypeError: error instanceof TypeError, message: error.message };
  }
}

/** A descriptor, with functions reduced to their arity. */
function descriptor(object, key) {
  const found = Object.getOwnPropertyDescriptor(object, key);
  if (found === undefined) return null;
  return {
    enumerable: found.enumerable,
    configurable: found.configurable,
    writable: found.writable,
    arity: typeof found.value === "function" ? found.value.length : null,
  };
}

export async function probe() {
  const out = {};

  // -- the global itself ------------------------------------------------------

  out.types = { FormData: typeOf("FormData") };

  out.constructor = {
    length: FormData.length,
    name: FormData.name,
    ownKeys: Reflect.ownKeys(FormData).map(String),
  };

  out.prototypeKeys = Reflect.ownKeys(FormData.prototype).map(String);

  out.methods = {};
  for (const name of ["append", "delete", "get", "getAll", "has", "set", "keys", "values", "entries", "forEach"]) {
    out.methods[name] = descriptor(FormData.prototype, name);
  }
  out.symbols = {
    iterator: descriptor(FormData.prototype, Symbol.iterator),
    toStringTag: descriptor(FormData.prototype, Symbol.toStringTag),
    inspect: descriptor(FormData.prototype, Symbol.for("nodejs.util.inspect.custom")),
  };
  out.symbolIteratorIsEntries = FormData.prototype[Symbol.iterator] === FormData.prototype.entries;

  // -- an instance ------------------------------------------------------------

  const empty = new FormData();
  out.instance = {
    tag: Object.prototype.toString.call(empty),
    isInstance: empty instanceof FormData,
    ownKeys: Object.getOwnPropertyNames(empty),
    ownSymbols: Object.getOwnPropertySymbols(empty).length,
    hasSize: "size" in empty,
    emptyEntries: [...empty.entries()].length,
  };

  // -- the constructor's one argument ----------------------------------------

  out.constructorArgument = {
    none: refusal(() => new FormData()),
    undefined: refusal(() => new FormData(undefined)),
    null: refusal(() => new FormData(null)),
    number: refusal(() => new FormData(1)),
    string: refusal(() => new FormData("form")),
    object: refusal(() => new FormData({})),
  };

  // -- append / set conversion ------------------------------------------------

  const form = new FormData();
  form.append("k", null);
  form.append(5, "x");
  out.conversion = {
    missing: refusal(() => new FormData().append("k")),
    missingSet: refusal(() => new FormData().set("k")),
    symbolName: refusal(() => new FormData().append(Symbol(), "v")),
    symbolValue: refusal(() => new FormData().append("k", Symbol())),
    // A `Symbol` in the *name* of a lookup goes through the same converter.
    symbolLookup: refusal(() => new FormData().get(Symbol())),
    nullStored: form.get("k"),
    numericKey: [...form.keys()],
    objectValue: (() => {
      const one = new FormData();
      one.append("k", { a: 1 });
      return one.get("k");
    })(),
    undefinedValue: (() => {
      const one = new FormData();
      one.append("k", undefined);
      return one.get("k");
    })(),
    // Three arguments means "value is a Blob", and a string is not one.
    // Each of these also pins the *rendering* inside the refusal, which is
    // where `util.inspect` and `JSON.stringify` show up.
    threeArgumentsString: refusal(() => new FormData().append("k", "a", "n")),
    threeArgumentsEscapedString: refusal(() => new FormData().append("k", "a\nb", "n")),
    threeArgumentsNumber: refusal(() => new FormData().append("k", 5, "n")),
    threeArgumentsNull: refusal(() => new FormData().append("k", null, "n")),
    threeArgumentsObject: refusal(() => new FormData().append("k", { size: 1 }, "n")),
    threeArgumentsArray: refusal(() => new FormData().append("k", [1, 2], "n")),
    setThreeArguments: refusal(() => new FormData().set("k", "v", "n")),
    zeroArguments: refusal(() => new FormData().append()),
    // A lone surrogate is a `USVString` replacement, not a throw.
    loneSurrogateLength: (() => {
      const one = new FormData();
      one.append("k", "\uD800");
      return [...one.values()][0].length;
    })(),
  };

  // -- the table ----------------------------------------------------------------

  const table = new FormData();
  table.append("a", "1");
  table.append("a", "2");
  table.append("b", "3");
  out.table = {
    get: table.get("a"),
    getAll: table.getAll("a"),
    getAllMissing: table.getAll("zz"),
    getMissing: table.get("zz"),
    has: table.has("b"),
    hasMissing: table.has("zz"),
    entries: [...table.entries()],
  };

  const setExisting = new FormData();
  setExisting.append("a", "1");
  setExisting.append("a", "2");
  setExisting.append("b", "3");
  setExisting.set("a", "9");
  const setMissing = new FormData();
  setMissing.set("c", "1");
  setMissing.append("c", "2");
  const deleted = new FormData();
  deleted.append("a", "1");
  deleted.append("a", "2");
  out.mutation = {
    setExisting: [...setExisting],
    setMissing: [...setMissing],
    deleteReturns: deleted.delete("a"),
    deleted: [...deleted],
    appendReturns: new FormData().append("k", "v"),
    setReturns: new FormData().set("k", "v"),
    deleteMissingReturns: new FormData().delete("nope"),
  };

  // -- forEach ------------------------------------------------------------------

  out.forEach = {
    noArguments: refusal(() => new FormData().forEach()),
    notAFunction: refusal(() => new FormData().forEach(1)),
  };
  const iterated = new FormData();
  iterated.append("x", "1");
  const seen = [];
  iterated.forEach(function (value, key, self) {
    seen.push([value, key, self === iterated, this.tag]);
  }, { tag: 1 });
  out.forEach.seen = seen;

  // -- Blob / File identity -----------------------------------------------------

  const blob = new Blob(["abc"], { type: "text/plain" });
  const file = new File(["xyz"], "f.txt", { type: "text/plain" });
  const withBlob = new FormData();
  withBlob.append("b", blob);
  withBlob.append("b2", blob);
  withBlob.append("f", file);
  const wrapped = withBlob.get("b");
  out.identity = {
    filePreserved: withBlob.get("f") === file,
    blobWrapped: wrapped !== blob,
    blobAppendsAreDistinct: withBlob.get("b") !== withBlob.get("b2"),
    wrappedIsFile: wrapped instanceof File,
    wrappedName: wrapped.name,
    wrappedType: wrapped.type,
    wrappedSize: wrapped.size,
    // The timestamp is node's `Date.now()`; only "is it close" is stable.
    wrappedLastModifiedIsRecent: Math.abs(wrapped.lastModified - Date.now()) < 5000,
  };

  // A three-argument append of a Blob renames it without changing its bytes.
  const renamed = new FormData();
  renamed.append("k", blob, "custom.bin");
  const renamedValue = renamed.get("k");
  out.filename = {
    isFile: renamedValue instanceof File,
    name: renamedValue.name,
    type: renamedValue.type,
    size: renamedValue.size,
  };

  // A `File` renamed through the three-argument form keeps its timestamp and
  // changes identity.
  const reFile = new FormData();
  const stamped = new File(["x"], "orig.txt", { type: "text/plain", lastModified: 111 });
  reFile.append("k", stamped, "renamed.txt");
  out.renamedFile = {
    name: reFile.get("k").name,
    lastModified: reFile.get("k").lastModified,
    sameObject: reFile.get("k") === stamped,
  };

  // -- iterators ----------------------------------------------------------------

  const live = new FormData();
  live.append("a", "1");
  const iterator = live.entries();
  const first = iterator.next();
  live.append("b", "2");
  const second = iterator.next();
  const iteratorPrototype = Object.getPrototypeOf(iterator);
  out.iterator = {
    tag: Object.prototype.toString.call(iterator),
    prototypeKeys: Reflect.ownKeys(iteratorPrototype).map(String),
    nextDescriptor: descriptor(iteratorPrototype, "next"),
    tagDescriptor: descriptor(iteratorPrototype, Symbol.toStringTag),
    // The chain is `next`-holder -> engine Iterator.prototype, which is
    // shared with every other built-in iterator.
    sharesIteratorPrototype:
      Object.getPrototypeOf(iteratorPrototype) ===
      Object.getPrototypeOf(Object.getPrototypeOf([][Symbol.iterator]())),
    selfIterable: iterator[Symbol.iterator]() === iterator,
    liveFirst: first,
    liveSecond: second,
    liveDone: iterator.next().done,
    entriesPrototypeIsKeysPrototype:
      Object.getPrototypeOf(live.entries()) === Object.getPrototypeOf(live.keys()),
  };

  // -- the brand check -----------------------------------------------------------

  out.brand = {
    append: refusal(() => FormData.prototype.append.call({}, "k", "v")),
    get: refusal(() => FormData.prototype.get.call(null, "k")),
    keys: refusal(() => FormData.prototype.keys.call(0)),
    next: refusal(() => Object.getPrototypeOf(new FormData().entries()).next.call({})),
  };

  // -- what is still missing -----------------------------------------------------

  // The tail of W5 that is still open: a multipart *parser* for
  // `Response.formData()` and the request-body serializer, both of which
  // need `multer` (measured this round; `multipart 0.18` is abandoned and
  // was never cached) and neither of which the corpus uses yet. The key
  // `formDataBodyOnFetch` is `true` on node and `false` here until that
  // row lands, so the differential gate names it and closes when it does.
  out.uncovered = {
    formDataBodyOnFetch: typeOf("Request") === "function" && "formData" in Request.prototype,
  };

  return out;
}
