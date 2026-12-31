// ---------------------------------------------------------------------------
// `Blob` and `File`
//
// The bytes are Rust's. `src/web_binary.rs` owns the store, the byte
// concatenation, the media-type normalisation, the slice copy and the
// UTF-8 decode; what is here is the part that has to be a live JS value —
// the two classes, their prototypes, and the handle each object carries in
// a private slot. The division is the same one the `performance` buffer and
// the Web event objects draw, and for the same reason: an entry's identity
// is observable. `formData.get("f")` has to hand back the very `File` that
// was appended, so the object cannot be a value the host hands back fresh
// each time.
//
// What is *not* here, deliberately:
//
//   * `stream()`. It returns a `ReadableStream`, and streams are W7 — not
//     built yet. A method that returned a wrong-shaped stream would be
//     worse than one that is absent, because `typeof blob.stream ===
//     "function"` is a feature test some code writes and a broken stream
//     fails later and further away. `tests/web_binary.rs` records the
//     absence as an accepted divergence so that W7 has to come and remove
//     it.
//   * The `BlobPart` coercion. `String(part)` and the base64 hop for
//     binary parts have to happen here, because that is where the values
//     are. What Rust receives is already one of three shapes.
//   * The `slice()` index coercion. `undefined`, `NaN`, `"2"` and `1.7`
//     are JS values with JS rules — and `NaN` cannot cross a JSON
//     envelope at all, so an explicit `NaN` would arrive as "absent" and
//     quietly become the default. Rust keeps the ordering and the copy.
//
// Reclamation: `FinalizationRegistry` is the engine's, and the callback
// frees the Rust side. Until it fires the handle is still live, which is
// the window the spec's own lifetime rules describe.
// ---------------------------------------------------------------------------

/**
 * The private slot holding a `Blob`'s host handle and the facts it
 * computed. Module scope rather than a local of `installBinaryGlobals`,
 * because `WebSocket.send` has to read a `Blob`'s bytes synchronously and
 * the only handle to them is this key.
 */
const __pi_binary_slot = Symbol("pi.binary");

/**
 * The bridge `installCloneSupport` uses to read a `Blob`'s slot and to build
 * a fresh `Blob` / `File` from bytes. Assigned by `installBinaryGlobals` and
 * `null` until then; the two closures are the only things that touch the
 * private slot.
 */
let __pi_binary_support = null;

(function installBinaryGlobals() {
  if (typeof globalThis.host_node_call !== "function") return;

  /** The private slot holding the host's handle and the facts it computed. */
  const SLOT = __pi_binary_slot;

  /**
   * Free the host side when an object is collected.
   *
   * A store that never shrank would leak one `Vec<u8>` per `Blob` for the
   * life of the runtime, and this is the only hook the engine offers.
   * Registered with the handle rather than the object because the handle is
   * all the callback needs and holding a reference to the object would
   * keep it alive — which is the mistake that makes this pattern leak
   * instead of collect.
   */
  const finalizer =
    typeof FinalizationRegistry === "function"
      ? new FinalizationRegistry((handle) => {
          __pi_node_call("webBinary.release", { handle });
        })
      : null;

  /** `node:buffer`'s `Buffer`, resolved at call time rather than at install. */
  function bufferCtor() {
    return globalThis.__pi_virtual_modules["node:buffer"].Buffer;
  }

  /** Bytes as base64 — the wire shape every codec op in this host uses. */
  function toBase64(bytes) {
    return bufferCtor().from(bytes).toString("base64");
  }

  /** Base64 back to an `ArrayBuffer`, for `blob.arrayBuffer()`. */
  function fromBase64(text) {
    const view = new Uint8Array(bufferCtor().from(text, "base64"));
    // A copy, because `Buffer` may be a view onto a larger allocation and
    // `arrayBuffer()` has to hand back exactly the blob's bytes.
    return view.slice().buffer;
  }

  /**
   * Reduce one `BlobPart` to a shape the host can hold.
   *
   * Order matters: a `Blob` is checked before `ArrayBuffer`, a `Blob` is
   * neither, and every remaining value goes through `String()`. Measured
   * on node v24.16.0, `new Blob([1]).size` is 1 and `new Blob([{}]).size`
   * is 15 — a number is *not* a `TypeError` here, which is the opposite of
   * what the WebIDL `sequence<BlobPart>` conversion suggests.
   */
  function describePart(value) {
    if (isBlob(value)) return { kind: "nested", handle: value[SLOT].handle };
    if (value instanceof ArrayBuffer) {
      return { kind: "bytes", base64: toBase64(new Uint8Array(value)) };
    }
    if (ArrayBuffer.isView(value)) {
      // The view's own window, not the whole buffer: `subarray(1)` is 2
      // bytes on node, and reading `value.buffer` would answer 3.
      return {
        kind: "bytes",
        base64: toBase64(
          new Uint8Array(value.buffer, value.byteOffset, value.byteLength),
        ),
      };
    }
    if (typeof value === "symbol") {
      // `String(symbol)` succeeds, so this has to be refused explicitly or
      // it would quietly become "Symbol()".
      throw new TypeError(
        "The argument 'value' is invalid. Received Symbol()",
      );
    }
    return { kind: "utf8", text: String(value) };
  }

  /** Whether `value` is one of ours, by slot rather than by `instanceof`. */
  function isBlob(value) {
    return (
      value !== null &&
      typeof value === "object" &&
      SLOT in value &&
      typeof value[SLOT].handle === "number"
    );
  }

  /**
   * The slot of `value`, or the `TypeError` node raises for a receiver that
   * is not a blob.
   *
   * The message is node's, measured: reading `size` off a plain object is
   * what an extension does to feature-test, and the text is the only thing
   * it can match on.
   */
  function slotOf(value, accessor) {
    if (isBlob(value)) return value[SLOT];
    // node's message, measured: it names the *type* and not the accessor,
    // and it is the same text for a getter and for a method. `accessor` is
    // kept as a parameter so the call sites read as what they are; the
    // message does not use it, and pretending otherwise would diverge on
    // the first extension that matched on the string.
    void accessor;
    throw new TypeError('Value of "this" must be of type Blob');
  }

  /**
   * A WebIDL `DOMString` conversion.
   *
   * Not `String(value)`: that succeeds on a `Symbol` and answers
   * `"Symbol()"`, where WebIDL throws. Measured on node, both for a
   * `BlobPart` (`The argument 'value' is invalid. Received Symbol()`) and
   * for a dictionary member (`Cannot convert a Symbol value to a string`).
   */
  function webidlString(value) {
    if (typeof value === "symbol") {
      throw new TypeError("Cannot convert a Symbol value to a string");
    }
    return String(value);
  }

  /**
   * The `options` argument as a dictionary, or the empty object node
   * substitutes for `null` / `undefined`.
   *
   * The refusal names the argument and the received type, and it fires for
   * any non-object — `new Blob([], 5)` and `new File([], "a", 5)` are the
   * same message on node.
   */
  function optionsDictionary(options) {
    if (options === undefined || options === null) return {};
    if (typeof options !== "object") {
      throw new TypeError(
        'The "options" argument must be a dictionary. Received type ' +
          typeof options +
          " (" +
          String(options) +
          ")",
      );
    }
    return options;
  }

  /**
   * The raw media type, or `null` for "absent".
   *
   * `null` is not the same as absent and the difference is observable:
   * `new Blob([], { type: null }).type` is `"null"` on node, because
   * WebIDL stringifies `null`. Only an absent member becomes `""`, so the
   * two are told apart here and the normalisation stays on the Rust side.
   */
  function rawMime(options) {
    return options.type === undefined ? null : webidlString(options.type);
  }

  /**
   * `slice()`'s two bounds, coerced and clamped the way node does.
   *
   * Every rule here was measured rather than read off the spec, and two of
   * them are the opposite of what the spec says. `undefined` becomes `0`
   * for the start and the length for the end — the two ends default
   * differently. `NaN` becomes `0`, so `slice(NaN, NaN)` is empty rather
   * than the whole blob. Fractions truncate toward zero, strings coerce,
   * negatives count back from the end, and both directions clamp. A start
   * past the end is not a throw: it yields the empty blob and leaves the
   * original alone.
   */
  function sliceBound(value, length, isEnd) {
    let resolved = value === undefined ? (isEnd ? length : 0) : Number(value);
    if (Number.isNaN(resolved)) resolved = 0;
    resolved = Math.trunc(resolved);
    if (resolved < 0) resolved = Math.max(length + resolved, 0);
    else resolved = Math.min(resolved, length);
    return resolved;
  }

  class Blob {
    // The default on the first parameter is node's: `new Blob()` is an
    // empty blob, not a refusal. It is also what makes `Blob.length` 0,
    // which is what node reports and an extension can read.
    constructor(blobParts = [], options) {
      // WebIDL's sequence conversion, in node's words. An array-*like* is
      // not enough — the argument has to be iterable — which is why this
      // checks the iterator rather than the length.
      if (blobParts === null || typeof blobParts[Symbol.iterator] !== "function") {
        throw new TypeError("Value can not be converted to sequence.");
      }
      const parts = [];
      for (const part of blobParts) parts.push(describePart(part));
      const created = __pi_node_call("webBinary.create", {
        parts,
        mime: rawMime(optionsDictionary(options)),
        name: null,
        lastModified: null,
      });
      this[SLOT] = {
        handle: created.handle,
        // The host computed these; they are cached rather than asked for
        // on every read because the record is immutable, so a second read
        // could not disagree. The bytes are the part that had to stay on
        // the far side.
        size: created.size,
        type: created.type,
        name: null,
        lastModified: null,
      };
      if (finalizer !== null) finalizer.register(this, created.handle);
    }

    get type() {
      return slotOf(this, "Blob.prototype.type").type;
    }

    get size() {
      return slotOf(this, "Blob.prototype.size").size;
    }

    // The default on the first parameter is not there for `start` — the
    // bound function below handles `undefined` anyway. It is there to make
    // `Blob.prototype.slice.length` 0, which is what node reports, and an
    // arity an extension can read.
    slice(start = 0, end, contentType) {
      const slot = slotOf(this, "Blob.prototype.slice");
      const length = slot.size;
      const from = sliceBound(start, length, false);
      const to = sliceBound(end, length, true);
      const sliced = __pi_node_call("webBinary.slice", {
        handle: slot.handle,
        // Not reordered. `slice(4, 2)` is the *empty* blob on node, not
        // the two bytes between 2 and 4 — a reversed range is a range,
        // and swapping the ends would quietly answer a different question
        // than the one that was asked.
        start: from,
        end: to,
        mime: contentType === undefined ? null : contentType,
      });
      const blob = Object.create(Blob.prototype);
      blob[SLOT] = {
        handle: sliced.handle,
        size: sliced.size,
        type: sliced.type,
        name: null,
        lastModified: null,
      };
      if (finalizer !== null) finalizer.register(blob, sliced.handle);
      return blob;
    }

    async arrayBuffer() {
      const slot = slotOf(this, "Blob.prototype.arrayBuffer");
      return fromBase64(__pi_node_call("webBinary.readBase64", { handle: slot.handle }).base64);
    }

    async text() {
      const slot = slotOf(this, "Blob.prototype.text");
      return __pi_node_call("webBinary.readText", { handle: slot.handle }).text;
    }

    async bytes() {
      const slot = slotOf(this, "Blob.prototype.bytes");
      const read = __pi_node_call("webBinary.readBase64", { handle: slot.handle });
      return new Uint8Array(fromBase64(read.base64));
    }

    /**
     * The blob's bytes as a `ReadableStream` — the W5 tail row, which was
     * refused for as long as streams did not exist.
     *
     * One chunk, then done, and the chunk is a `Uint8Array` over a *copy*
     * of the bytes. The copy is not optional: the bytes live in this
     * host's store behind a handle, so handing the extension a view onto
     * the live `Vec<u8>` would let a write through it change a `Blob`'s
     * contents — the same reason `webBinary` owns the bytes at all.
     *
     * The strategy is `undefined` rather than a `CountQueuingStrategy`:
     * node's default high water mark is 1, and constructing the strategy
     * class would demand an `init` dictionary this call has none of.
     */
    stream() {
      const slot = slotOf(this, "Blob.prototype.stream");
      const read = __pi_node_call("webBinary.readBase64", { handle: slot.handle });
      const bytes = fromBase64(read.base64);
      if (__pi_readable_stream_class === null) {
        throw new TypeError("ReadableStream is not available in this host");
      }
      return new __pi_readable_stream_class({
        start(controller) {
          // A zero-length blob still enqueues, then closes: node hands
          // back an empty `Uint8Array` and not an immediately-done
          // stream, and a consumer that awaits one read sees the
          // difference.
          controller.enqueue(new Uint8Array(bytes));
          controller.close();
        },
      });
    }
  }

  Object.defineProperty(Blob.prototype, Symbol.toStringTag, {
    configurable: true,
    value: "Blob",
  });

  // Not `class File extends Blob`, and that is a measured constraint
  // rather than a style choice.
  //
  // A derived class cannot touch `this` before `super()`, and the obvious
  // way to avoid a wasted round trip — build the bytes in one host call
  // that already carries the name and the timestamp, then assign the slot
  // — needs `this` first. Calling `super()` properly would build the
  // bytes twice and leave the first blob to be collected. So `File` is a
  // standalone class and the two prototype links `extends` would have made
  // are made by hand. The observable result is identical: `File`'s own
  // keys are `length, name, prototype`, its prototype's own keys are
  // `constructor, name, lastModified`, and a `File` is a `Blob`.
  class File {
    // The default on the third parameter is only there to make
    // `File.length` 2, which is what node reports: `fileBits` and
    // `fileName` are the two required arguments, and `optionsDictionary`
    // turns an absent or null one into `{}` either way.
    constructor(fileBits, fileName, options = {}) {
      // Node's refusal names both arguments, and only fires when either is
      // missing — `new File([], 5)` is a file called "5".
      if (fileBits === undefined || fileName === undefined) {
        throw new TypeError(
          'The "fileBits" and "fileName" arguments must be specified',
        );
      }
      const settings = optionsDictionary(options);
      const parts = [];
      for (const part of fileBits) parts.push(describePart(part));
      const created = __pi_node_call("webBinary.create", {
        parts,
        mime: rawMime(settings),
        name: webidlString(fileName),
        // `lastModified` is a `double` on node, so a string is accepted
        // and `Date.now()` is the default — not `0`, which is what a
        // `long` would have given.
        lastModified:
          settings.lastModified === undefined
            ? Date.now()
            : Number(settings.lastModified),
      });
      this[SLOT] = {
        handle: created.handle,
        size: created.size,
        type: created.type,
        name: created.name,
        lastModified: created.lastModified,
      };
      if (finalizer !== null) finalizer.register(this, created.handle);
    }

    get name() {
      return slotOf(this, "File.prototype.name").name;
    }

    get lastModified() {
      return slotOf(this, "File.prototype.lastModified").lastModified;
    }
  }

  Object.setPrototypeOf(File.prototype, Blob.prototype);
  Object.setPrototypeOf(File, Blob);
  Object.defineProperty(File.prototype, Symbol.toStringTag, {
    configurable: true,
    value: "File",
  });

  // ---------------------------------------------------------------------
  // `FormData`
  //
  // The multimap is a live JS value and stays here; only the bytes inside
  // a wrapped `File` go to `webBinary.*`. That is the split §5.26.3 drew:
  // `formData.get("f")` has to hand back the very object that was
  // appended, and a list of live JS values cannot cross the JSON envelope
  // without losing exactly the identity the call is asserting.
  //
  // Every rule below was measured on node v24.16.0 rather than read off
  // the WebIDL text, and six of them are the opposite of what the spec
  // suggests:
  //
  //   * the method table is *enumerable*, so the prototype is retagged
  //     after the class body — `class` method syntax alone reports
  //     `enumerable: false` for all ten;
  //   * an instance has no own keys and no own symbols (node keeps the
  //     list in a private `#state`), so the state lives in a module-scope
  //     `WeakMap` rather than in a symbol slot;
  //   * `File` identity survives `append`, but a `Blob` is wrapped in a
  //     fresh `File` per call — appending the same blob twice yields two
  //     distinct files;
  //   * three-argument `append`/`set` insists the value is a `Blob`,
  //     while a two-argument non-blob value is `USVString`-converted;
  //   * a `Symbol` name or value throws before any table work;
  //   * the iterators are live views, and their prototype is a *plain
  //     object* carrying `next` and `Symbol.toStringTag`, chained onto the
  //     engine's `Iterator.prototype` — not a class with a `constructor`.
  // ---------------------------------------------------------------------

  /** The entry list, keyed by object: `#state` without a visible slot. */
  const FORM_DATA_STATE = new WeakMap();

  /** Iterator bookkeeping, for the same reason. */
  const FORM_DATA_ITERATOR = new WeakMap();

  /**
   * A `USVString` conversion: `String(value)` then `toWellFormed()`.
   *
   * Not `String(value)` alone — a lone surrogate is replaced with U+FFFD,
   * which is 3 bytes rather than 1, and `fd.append("k", "\uD800")` then
   * reads back as a one-code-unit string rather than the surrogate.
   */
  function usvString(value) {
    if (typeof value === "symbol") {
      throw new TypeError("Cannot convert a Symbol value to a string");
    }
    const text = String(value);
    return typeof text.toWellFormed === "function" ? text.toWellFormed() : text;
  }

  /** `ERR_INVALID_THIS` as a `TypeError`, which is what node raises here. */
  function illegalInvocation() {
    const error = new TypeError("Illegal invocation");
    error.code = "ERR_INVALID_THIS";
    return error;
  }

  /**
   * WebIDL's arity precheck, with node's exact wording and pluralisation.
   *
   * The count clause is not uniform and that is measured, not an
   * oversight: a *complete* absence reads `but 0 found.`, while a short
   * call reads `but only 1 found.` — node's `argumentLengthCheck` picks
   * the phrasing by whether anything was passed at all.
   */
  function argumentLengthCheck(args, name, expected) {
    if (args.length < expected) {
      throw new TypeError(
        name +
          ": " +
          expected +
          " argument" +
          (expected === 1 ? "" : "s") +
          " required, but " +
          (args.length === 0 ? "" : "only ") +
          args.length +
          " found.",
      );
    }
  }

  /**
   * How node renders a value inside a conversion failure.
   *
   * `"a"` keeps its quotes, `null` is bare, and an object goes through
   * `util.inspect` — which is where `{ size: 1 }` and `[ 1, 2 ]` come
   * from. `node:util` is resolved at call time because the virtual-module
   * registry is installed after this prelude runs.
   */
  function stringifyArgument(value) {
    // A string is quoted but *not* escaped — measured: the message for
    // `append("k", "a\nb", "n")` contains a real newline, not `\n`. That
    // is what a template literal around the value produces, and it is why
    // this is not `JSON.stringify`.
    if (typeof value === "string") return '"' + value + '"';
    if (typeof value === "symbol") return "Symbol(" + value.description + ")";
    const util = globalThis.__pi_virtual_modules && globalThis.__pi_virtual_modules["node:util"];
    if (util && typeof util.inspect === "function") {
      try {
        return util.inspect(value, { depth: 0 });
      } catch {
        // fall through to `String`
      }
    }
    return String(value);
  }

  /**
   * The `Blob` conversion `append` / `set` apply to their value argument.
   *
   * The render is wrapped in one explicit quote pair *and* `Stringify`
   * quotes strings itself, which is where node's doubled quotes come from:
   * a string reads `(""a"")`, a `null` reads `("null")`.
   */
  function toBlobArgument(value, prefix) {
    if (value instanceof Blob) return value;
    throw new TypeError(
      prefix + ': Expected value ("' + stringifyArgument(value) + '") to be an instance of Blob.',
    );
  }

  /**
   * The entry a value becomes.
   *
   * A `File` without a filename is returned as-is, so identity holds. A
   * `File` *with* a filename is rebuilt and keeps its `lastModified`. A
   * plain `Blob` becomes a `File` named `"blob"` with `Date.now()` as its
   * timestamp — measured, and the reason two appends of one blob are two
   * objects.
   */
  function formDataEntry(value, filename) {
    if (filename === undefined) {
      if (value instanceof File) return value;
      return new File([value], "blob", { type: value.type });
    }
    const name = usvString(filename);
    if (value instanceof File) {
      return new File([value], name, { type: value.type, lastModified: value.lastModified });
    }
    return new File([value], name, { type: value.type });
  }

  /** The entry list of a receiver, or node's brand failure. */
  function formDataState(receiver) {
    const state = FORM_DATA_STATE.get(receiver);
    if (state === undefined) throw illegalInvocation();
    return state;
  }

  /** One `append`/`set` value conversion, shared so the two cannot drift. */
  function convertFormDataValue(args, value, prefix) {
    if (args.length === 3 || value instanceof Blob) {
      const filename = args.length === 3 ? args[2] : undefined;
      return formDataEntry(toBlobArgument(value, prefix), filename);
    }
    return usvString(value);
  }

  class FormData {
    // A rest parameter keeps `FormData.length` at 0, which is what node
    // reports for a constructor whose only argument is optional.
    constructor(...args) {
      const form = args[0];
      if (args.length > 0 && form !== undefined) {
        throw new TypeError(
          "FormData constructor: Argument 1 could not be converted to: undefined.",
        );
      }
      FORM_DATA_STATE.set(this, []);
    }

    append(...args) {
      argumentLengthCheck(args, "FormData.append", 2);
      const state = formDataState(this);
      const name = usvString(args[0]);
      state.push({ name, value: convertFormDataValue(args, args[1], "FormData.append") });
    }

    delete(...args) {
      argumentLengthCheck(args, "FormData.delete", 1);
      const state = formDataState(this);
      const name = usvString(args[0]);
      for (let i = state.length - 1; i >= 0; i--) {
        if (state[i].name === name) state.splice(i, 1);
      }
    }

    get(...args) {
      argumentLengthCheck(args, "FormData.get", 1);
      const state = formDataState(this);
      const name = usvString(args[0]);
      for (const entry of state) if (entry.name === name) return entry.value;
      return null;
    }

    getAll(...args) {
      argumentLengthCheck(args, "FormData.getAll", 1);
      const state = formDataState(this);
      const name = usvString(args[0]);
      const found = [];
      for (const entry of state) if (entry.name === name) found.push(entry.value);
      return found;
    }

    has(...args) {
      argumentLengthCheck(args, "FormData.has", 1);
      const state = formDataState(this);
      const name = usvString(args[0]);
      for (const entry of state) if (entry.name === name) return true;
      return false;
    }

    set(...args) {
      argumentLengthCheck(args, "FormData.set", 2);
      const state = formDataState(this);
      const name = usvString(args[0]);
      const value = convertFormDataValue(args, args[1], "FormData.set");
      // The *first* entry with this name keeps its position and takes the
      // new value; every later one is dropped. Forward order matters: a
      // backwards walk would replace the last occurrence instead.
      const first = state.findIndex((entry) => entry.name === name);
      if (first === -1) {
        state.push({ name, value });
      } else {
        state[first].value = value;
        for (let i = state.length - 1; i > first; i--) {
          if (state[i].name === name) state.splice(i, 1);
        }
      }
    }

    keys() {
      return makeFormDataIterator(formDataState(this), "key");
    }

    values() {
      return makeFormDataIterator(formDataState(this), "value");
    }

    entries() {
      return makeFormDataIterator(formDataState(this), "key+value");
    }

    forEach(callback, thisArg = globalThis) {
      argumentLengthCheck(arguments, "FormData.forEach", 1);
      if (typeof callback !== "function") {
        throw new TypeError(
          "Failed to execute 'forEach' on 'FormData': parameter 1 is not of type 'Function'.",
        );
      }
      const state = formDataState(this);
      for (let i = 0; i < state.length; i++) {
        callback.call(thisArg, state[i].value, state[i].name, this);
      }
    }
  }

  // The ten methods are enumerable on node's prototype, and a class body
  // alone reports every one of them as non-enumerable. Re-describing them
  // in node's own order keeps `Reflect.ownKeys` identical.
  const FORM_DATA_ARITY = {
    append: 2,
    delete: 1,
    get: 1,
    getAll: 1,
    has: 1,
    set: 2,
    keys: 0,
    values: 0,
    entries: 0,
    forEach: 1,
  };
  for (const name of Object.keys(FORM_DATA_ARITY)) {
    Object.defineProperty(FormData.prototype, name, {
      value: FormData.prototype[name],
      writable: true,
      enumerable: true,
      configurable: true,
    });
    // A rest-parameter method has length 0, which is not what node
    // reports; only `keys` / `values` / `entries` really are 0.
    Object.defineProperty(FormData.prototype[name], "length", {
      value: FORM_DATA_ARITY[name],
      writable: false,
      enumerable: false,
      configurable: true,
    });
  }

  /**
   * The iterator prototype: a plain object with `next`, chained onto the
   * engine's `Iterator.prototype`.
   *
   * `Object.getPrototypeOf(new FormData().entries())` on node owns exactly
   * `next` and `Symbol.toStringTag` — no `constructor` — and *its*
   * prototype is `Iterator.prototype`, which is where `Symbol.iterator`
   * comes from. The state is in a `WeakMap` so the instance stays empty.
   */
  const FORM_DATA_ITERATOR_PROTOTYPE = {
    next() {
      const cursor = FORM_DATA_ITERATOR.get(this);
      // Not `illegalInvocation`: undici's `brandCheck` for the iterator has
      // its own wording, measured — the list methods say "Illegal
      // invocation" while `next` names the interface.
      if (cursor === undefined) {
        throw new TypeError(
          "'next' called on an object that does not implement interface FormData Iterator.",
        );
      }
      const state = cursor.state;
      if (cursor.index >= state.length) return { value: undefined, done: true };
      const entry = state[cursor.index++];
      if (cursor.kind === "key") return { value: entry.name, done: false };
      if (cursor.kind === "value") return { value: entry.value, done: false };
      return { value: [entry.name, entry.value], done: false };
    },
  };

  Object.defineProperty(FORM_DATA_ITERATOR_PROTOTYPE, Symbol.toStringTag, {
    value: "FormData Iterator",
    writable: false,
    enumerable: false,
    configurable: true,
  });

  const engineIteratorPrototype = (() => {
    const arrayIterator = [][Symbol.iterator]();
    const prototype = Object.getPrototypeOf(arrayIterator);
    return prototype === null ? null : Object.getPrototypeOf(prototype);
  })();
  if (engineIteratorPrototype !== null) {
    Object.setPrototypeOf(FORM_DATA_ITERATOR_PROTOTYPE, engineIteratorPrototype);
  }

  function makeFormDataIterator(state, kind) {
    const iterator = Object.create(FORM_DATA_ITERATOR_PROTOTYPE);
    FORM_DATA_ITERATOR.set(iterator, { state, index: 0, kind });
    return iterator;
  }

  // `util.inspect(new FormData())` is `"FormData {}"` on node, and the
  // prefix is the only part this can take from a plain object inspection.
  // The symbol is installed so the descriptor is present and a feature
  // test sees it; the body delegates to the host's own `inspect`. It is
  // defined before `Symbol.iterator` because node's own key order has it
  // there, and `Reflect.ownKeys` is compared key for key.
  Object.defineProperty(FormData.prototype, Symbol.for("nodejs.util.inspect.custom"), {
    // Two parameters, so `FormData.prototype[kInspect].length` is 2, which
    // is what node reports. The third argument node passes (`inspect`
    // itself) is resolved here instead, so the arity stays honest.
    value: function (depth, options) {
      const util = globalThis.__pi_virtual_modules && globalThis.__pi_virtual_modules["node:util"];
      const render =
        util && typeof util.inspect === "function" ? util.inspect : (value) => String(value);
      const seen = {};
      for (const entry of FORM_DATA_STATE.get(this) || []) {
        seen[entry.name] = entry.value;
      }
      const rendered = render(seen, { ...(options || {}), depth: (depth ?? 2) + 1 });
      return "FormData " + rendered;
    },
    writable: true,
    enumerable: false,
    configurable: true,
  });

  Object.defineProperty(FormData.prototype, Symbol.iterator, {
    value: FormData.prototype.entries,
    writable: true,
    enumerable: false,
    configurable: true,
  });

  Object.defineProperty(FormData.prototype, Symbol.toStringTag, {
    value: "FormData",
    writable: false,
    enumerable: false,
    configurable: true,
  });

  // Same guard as `Blob` / `File`: fill the gap, never replace a working
  // implementation the engine already ships.
  if (typeof globalThis.FormData === "undefined") globalThis.FormData = FormData;

  // Same guard as `Event` above: an engine that already has these keeps
  // its own, so this host never *replaces* a working implementation. It
  // only fills a gap, which is the whole of the compatibility contract.
  if (typeof globalThis.Blob === "undefined") globalThis.Blob = Blob;
  if (typeof globalThis.File === "undefined") globalThis.File = File;

  // The structured clone algorithm copies a `Blob`'s bytes through the same
  // host store, so it needs to read a slot and to build an object carrying
  // one. Both live here, and both are handed out as two closures rather
  // than as the slot itself.
  __pi_binary_support = {
    read(value) {
      const slot = slotOf(value, "structuredClone");
      const read = __pi_node_call("webBinary.readBase64", { handle: slot.handle });
      return {
        bytes: new Uint8Array(fromBase64(read.base64)),
        type: slot.type,
        name: slot.name,
        lastModified: slot.lastModified,
      };
    },
    write(kind, bytes, mime, name, lastModified) {
      const created = __pi_node_call("webBinary.create", {
        parts: [{ kind: "bytes", base64: toBase64(bytes) }],
        mime,
        name: kind === "file" ? name : null,
        lastModified: kind === "file" ? lastModified : null,
      });
      const target = Object.create(
        kind === "file" ? File.prototype : Blob.prototype,
      );
      target[SLOT] = {
        handle: created.handle,
        size: created.size,
        type: created.type,
        name: created.name,
        lastModified: created.lastModified,
      };
      if (finalizer !== null) finalizer.register(target, created.handle);
      return target;
    },
  };
})();
