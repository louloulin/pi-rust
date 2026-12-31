const __pi_util_module = (() => {

  // Everything the Rust side owns: the `styleText` palette, the
  // `util.types` tag rules and the errno table. One call at boot, so the
  // tables and the behaviour cannot drift and no call site pays for a
  // round trip to learn a constant.
  const __pi_util_params = __pi_node_call("util.params", {});
  const BufferCtor = __pi_buffer_ctor;
  const inspectCustom = Symbol.for("nodejs.util.inspect.custom");
  const promisifyCustom = Symbol.for("nodejs.util.promisify.custom");
  const callbackifyCustom = Symbol.for("nodejs.util.callbackify.custom");
  const objectToString = Object.prototype.toString;
  const hasOwn = (target, key) => Object.prototype.hasOwnProperty.call(target, key);

  function typeTag(value) {
    return objectToString.call(value);
  }

  const DEFAULT_INSPECT_OPTIONS = {
    showHidden: false,
    depth: 2,
    colors: false,
    customInspect: true,
    maxArrayLength: 100,
    maxStringLength: 10000,
    breakLength: 80,
    compact: 3,
    sorted: false,
    getters: false,
  };

  const IDENTIFIER = /^[A-Za-z_$][A-Za-z0-9_$]*$/;

  // v22 palette; only the entries `inspect(..., { colors: true })` reaches.
  const ANSI_CODES = {
    bold: [1, 22],
    gray: [90, 39],
    // `stylize(..., 'undefined')` paints `<N empty items>` and
    // `stylize(..., 'special')` paints `[Getter]` / `[External: …]`. Both are
    // unreachable with `colors: false`, which is why the recorded baselines
    // never saw them, but Node has them and a coloured diff of an error does.
    undefined: [90, 39],
    special: [36, 39],
    green: [32, 39],
    yellow: [33, 39],
    magenta: [35, 39],
    cyan: [36, 39],
    red: [31, 39],
  };

  function colorize(text, name, options) {
    if (!options.colors) return text;
    const pair = ANSI_CODES[name];
    if (!pair) return text;
    return "\u001b[" + pair[0] + "m" + text + "\u001b[" + pair[1] + "m";
  }

  // Node's `determineSpecificType`: the `Received …` half of every
  // `ERR_INVALID_ARG_TYPE` message. It is not `typeof`, and the difference is
  // the whole reason this function exists — the recording pins four shapes
  // the prelude got wrong:
  //
  //   `typeof null`            -> "object"      Node: "null"
  //   `typeof undefined`       -> "undefined"   Node: "undefined"
  //   `typeof {a:1}`           -> "object"      Node: "an instance of Object"
  //   `typeof "x"`             -> "string"      Node: "type string ('x')"
  //
  // The last two are why this cannot be Rust: `"x"` and `42` are the same two
  // JSON bytes by the time an op sees the argument, and the four renderings
  // above are exactly the distinctions JSON has already thrown away.
  function describeReceived(value) {
    if (value === null) return "null";
    if (value === undefined) return "undefined";
    switch (typeof value) {
      case "bigint":
        return "type bigint (" + String(value) + "n)";
      case "number":
        // The three special numbers are spelled out because `String(-0)` is
        // "0" and `String(NaN)` is "NaN" — a message that named `-0` as `0`
        // would be a message about a different argument.
        if (value === 0) return 1 / value === -Infinity ? "type number (-0)" : "type number (0)";
        if (value !== value) return "type number (NaN)";
        if (value === Infinity) return "type number (Infinity)";
        if (value === -Infinity) return "type number (-Infinity)";
        return "type number (" + String(value) + ")";
      case "boolean":
        return value ? "type boolean (true)" : "type boolean (false)";
      case "symbol":
        return "type symbol (" + String(value) + ")";
      case "function":
        return "function " + value.name;
      case "object":
        if (value.constructor && "name" in value.constructor) {
          return "an instance of " + value.constructor.name;
        }
        return inspect(value, { depth: -1 });
      case "string":
        // Node truncates at 28 characters with a `...`, and switches to JSON
        // quoting once the string contains a `'`. Both are visible in a
        // message, so both are here rather than left to `inspect`.
        let text = value;
        if (text.length > 28) text = text.slice(0, 25) + "...";
        if (text.indexOf("'") === -1) return "type string ('" + text + "')";
        return "type string (" + JSON.stringify(text) + ")";
      default:
        return inspect(value);
    }
  }

  function invalidArgValue(name, value, reason) {
    const err = new TypeError(
      'The "' + name + '" argument must be ' + (reason || "a valid value") + ". Received " + describeReceived(value),
    );
    err.code = "ERR_INVALID_ARG_VALUE";
    return err;
  }

  // `ERR_INVALID_ARG_TYPE`'s message grammar, transcribed from Node's
  // `internal/errors` rather than approximated. It is longer than it looks
  // because Node does not have one template — it *classifies* the expected
  // type and assembles a different sentence per class:
  //
  //   ERR_INVALID_ARG_TYPE("str", "string", x)
  //     -> The "str" argument must be of type string. Received …
  //   ERR_INVALID_ARG_TYPE("ctor", "Function", x)
  //     -> The "ctor" argument must be of type function. Received …   <- lowercased
  //   ERR_INVALID_ARG_TYPE("superCtor.prototype", "Object", x)
  //     -> The "superCtor.prototype" property must be of type object. Received …
  //   ERR_INVALID_ARG_TYPE("signal", "AbortSignal", x)
  //     -> The "signal" argument must be an instance of AbortSignal. Received …
  //   ERR_INVALID_ARG_TYPE("list", "ArrayBuffer or ArrayBufferView", x)
  //     -> The "list" argument must be one of ArrayBuffer or ArrayBufferView. Received …
  //
  // The four differ in ways a caller can observe: a **lower-case** type name
  // after `of type`, an **upper-case** one that is not a known type becoming
  // `an instance of` (`/^[A-Z][a-zA-Z0-9]*$/`), `one of type` for more than
  // one type, and `argument` vs `property` decided by whether the name
  // contains a dot. An earlier version here always said `of type <expected>`
  // and always said `argument`, which got `superCtor.prototype` and every
  // `AbortSignal` caller wrong.
  //
  // `KTYPES` is Node's own list — note that it contains both `"object"` and
  // `"Object"`, and that a type name reaching the "not a type" branch is
  // lower-cased on the way in. `CLASS_NAME` is the `classRegExp` that decides
  // "this names a class, so say *an instance of* it".
  const KTYPES = [
    "string", "function", "number", "object", "Function", "Object",
    "boolean", "bigint", "symbol",
  ];
  const CLASS_NAME = /^[A-Z][a-zA-Z0-9]*$/;

  // Node's `formatList`: Oxford-less, `a or b`, `a, b or c`, and for four or
  // more every element but the last joined with `", "`.
  function formatList(items, conjunction) {
    switch (items.length) {
      case 0: return "";
      case 1: return items[0];
      case 2: return items[0] + " " + conjunction + " " + items[1];
      case 3: return items[0] + ", " + items[1] + ", " + conjunction + " " + items[2];
      default:
        return items.slice(0, -1).join(", ") + ", " + conjunction + " " + items[items.length - 1];
    }
  }

  function invalidArgType(name, expected, value) {
    const wanted = Array.isArray(expected) ? expected : [expected];
    let message = "The ";
    // A name that already ends in " argument" is a phrase, not a key:
    // `ERR_INVALID_ARG_TYPE("first argument", …)` renders `The first argument
    // must be …` with no quotes and no second noun.
    if (name.length > 9 && name.slice(-9) === " argument") message += name + " ";
    else message += '"' + name + '" ' + (name.indexOf(".") === -1 ? "argument" : "property") + " ";
    message += "must be ";

    const types = [];
    const instances = [];
    const other = [];
    for (let i = 0; i < wanted.length; i++) {
      if (KTYPES.indexOf(wanted[i]) !== -1) types.push(wanted[i].toLowerCase());
      else if (CLASS_NAME.test(wanted[i])) instances.push(wanted[i]);
      else other.push(wanted[i]);
    }

    // `object` is the one type that is ambiguous: "an instance of Object"
    // excludes a null-prototype object, "of type object" does not. When a
    // caller asks for both, Node answers with the stricter one.
    if (instances.length > 0) {
      const at = types.indexOf("object");
      if (at !== -1) {
        types.splice(at, 1);
        instances.push("Object");
      }
    }

    if (types.length > 0) {
      message += (types.length > 1 ? "one of type " : "of type ") + formatList(types, "or");
      if (instances.length > 0 || other.length > 0) message += " or ";
    }
    if (instances.length > 0) {
      message += "an instance of " + formatList(instances, "or");
      if (other.length > 0) message += " or ";
    }
    if (other.length > 0) {
      if (other.length > 1) message += "one of " + formatList(other, "or");
      else {
        // A capitalised word in the "other" branch is a noun phrase, so it
        // needs an article: `must be an Array`. A lower-case one is already
        // a complete predicate and gets none.
        if (other[0].toLowerCase() !== other[0]) message += "an ";
        message += other[0];
      }
    }
    message += ". Received " + describeReceived(value);

    const err = new TypeError(message);
    err.code = "ERR_INVALID_ARG_TYPE";
    return err;
  }

  // -------------------------------------------------------------------------
  // inspect
  // -------------------------------------------------------------------------

  // Node escapes five control characters by name and every other one below
  // 0x20 — plus 0x7f and the C1 block 0x80-0x9f — as `\xNN` with uppercase
  // hex. A NUL written raw is invisible in a log line and terminates a C
  // string in anything downstream, so the previous version (which escaped
  // only `\n`, `\r`, `\t` and the quote) printed bytes the caller never
  // asked to see.
  const CONTROL_NAMES = { 8: "b", 9: "t", 10: "n", 12: "f", 13: "r" };
  function escapeForQuote(value) {
    let out = "";
    for (let i = 0; i < value.length; i++) {
      const code = value.charCodeAt(i);
      const character = value[i];
      if (character === "\\") {
        out += "\\\\";
      } else if (code < 0x20 || (code >= 0x7f && code <= 0x9f)) {
        const named = CONTROL_NAMES[code];
        out += named ? "\\" + named : "\\x" + (code < 0x10 ? "0" : "") + code.toString(16).toUpperCase();
      } else {
        out += character;
      }
    }
    return out;
  }

  function quoteString(value) {
    // Node picks whichever of the three delimiters the string does not
    // already contain, preferring `'`: `inspect("a'b")` is `"a'b"`,
    // `inspect('a"b')` is `'a"b'`, and a string with both comes back in
    // backticks. Only a string holding all three falls back to escaping.
    // Every `ERR_INVALID_ARG_TYPE` message in `node:*` embeds an
    // `inspect`ed string, so getting this wrong changes error text, not
    // just console output.
    let quote = "'";
    if (value.indexOf("'") !== -1) {
      quote = value.indexOf('"') === -1 ? '"' : value.indexOf("`") === -1 ? "`" : "'";
    }
    const body = escapeForQuote(value)
      .split(quote)
      .join("\\" + quote);
    return quote + body + quote;
  }

  function formatPrimitive(value, options) {
    if (typeof value === "string") return colorize(quoteString(value), "green", options);
    if (typeof value === "number") {
      return colorize(Object.is(value, -0) ? "-0" : String(value), "yellow", options);
    }
    if (typeof value === "bigint") return colorize(String(value) + "n", "yellow", options);
    if (typeof value === "boolean") return colorize(String(value), "yellow", options);
    if (typeof value === "undefined") return colorize("undefined", "gray", options);
    if (value === null) return colorize("null", "bold", options);
    if (typeof value === "symbol") return colorize(value.toString(), "green", options);
    return String(value);
  }

  function functionLabel(fn) {
    const tag = typeTag(fn);
    const name = fn.name;
    if (tag === "[object AsyncFunction]") {
      return name ? "[AsyncFunction: " + name + "]" : "[AsyncFunction (anonymous)]";
    }
    if (tag === "[object GeneratorFunction]") {
      return name ? "[GeneratorFunction: " + name + "]" : "[GeneratorFunction (anonymous)]";
    }
    if (tag === "[object AsyncGeneratorFunction]") {
      return name ? "[AsyncGeneratorFunction: " + name + "]" : "[AsyncGeneratorFunction (anonymous)]";
    }
    let source = "";
    try {
      source = Function.prototype.toString.call(fn);
    } catch (_e) {
      source = "";
    }
    if (source.indexOf("class") === 0) {
      return "[class " + (name || "(anonymous)") + "]";
    }
    return name ? "[Function: " + name + "]" : "[Function (anonymous)]";
  }

  function ownKeys(value, options) {
    let keys;
    if (options.showHidden) {
      keys = Reflect.ownKeys(value);
    } else {
      // Node's `getKeys` is `Object.keys` *plus* the enumerable own symbols.
      // `Object.keys` alone drops `{ [Symbol(k)]: 1 }` to `{}` — which is
      // what this did, and what the differential missed until a symbol case
      // was added. Libraries that stash state under a symbol (memoised
      // results, framework markers) were rendering as empty objects.
      keys = Object.keys(value);
      const symbols = Object.getOwnPropertySymbols(value);
      for (let i = 0; i < symbols.length; i++) {
        if (Object.prototype.propertyIsEnumerable.call(value, symbols[i])) {
          keys.push(symbols[i]);
        }
      }
    }
    return keys;
  }

  function formatKey(key, value, options) {
    let name = typeof key === "symbol" ? key.toString() : key;
    if (typeof name !== "string") name = String(name);
    // Under `showHidden`, a key that is not enumerable is bracketed so the
    // rendering says which ones they are: `{ [hiddenStr]: 8 }`.
    if (
      options.showHidden &&
      !Object.prototype.propertyIsEnumerable.call(value, key)
    ) {
      return "[" + name + "]";
    }
    if (typeof key === "symbol") return name;
    if (IDENTIFIER.test(name)) return name;
    return quoteString(name);
  }

  // Node never *reads* an accessor property to render it: `get` alone is
  // `[Getter]`, `set` alone is `[Setter]`, both are `[Getter/Setter]`. Two
  // reasons, and the second is the one that bites. Reading would run the
  // extension's own code in the middle of a log call, and a getter that
  // throws — a lazily opened handle, a half-built object, a field computed
  // from state that is not there yet — would make `inspect` the thing that
  // throws, inside a `catch` block written to report something else. A read
  // that throws anyway, which only a Proxy can arrange, drops the entry,
  // which is what Node does with it.
  //
  // `null` is the "drop it" signal: `inspectValue` always returns a string,
  // so nothing legitimate can collide with it.
  function readProperty(value, key, depth, options, ctx) {
    const descriptor = Object.getOwnPropertyDescriptor(value, key);
    if (descriptor && (descriptor.get || descriptor.set)) {
      if (descriptor.get && descriptor.set) return "[Getter/Setter]";
      return descriptor.get ? "[Getter]" : "[Setter]";
    }
    let raw;
    try {
      raw = value[key];
    } catch (_error) {
      return null;
    }
    return inspectValue(raw, depth + 1, options, ctx);
  }

  // An array's own keys minus the indices and `length`: what Node appends
  // after the elements (`[ 1, 2, Symbol(Symbol.iterator): … ]`).
  function extraKeys(value, options) {
    const keys = ownKeys(value, options);
    const out = [];
    for (let i = 0; i < keys.length; i++) {
      const key = keys[i];
      if (typeof key === "string") {
        // `length` is not skipped: under `showHidden` Node prints it, as
        // `[length]: 1`, and the default path never sees it because
        // `Object.keys` does not return it.
        const index = Number(key);
        if (String(index) === key && Number.isInteger(index) && index >= 0 && index < value.length) {
          continue;
        }
      }
      out.push(key);
    }
    return out;
  }

  function constructorPrefix(value) {
    const proto = Object.getPrototypeOf(value);
    if (proto === null) return "[Object: null prototype] ";
    const ctor = proto.constructor;
    if (typeof ctor === "function" && typeof ctor.name === "string" && ctor.name !== "Object") {
      return ctor.name + " ";
    }
    return "";
  }

  function inspectString(value, options) {
    const max = options.maxStringLength;
    let text;
    if (max !== null && max !== undefined && max >= 0 && value.length > max) {
      text =
        quoteString(value.slice(0, max)) +
        "... " +
        (value.length - max) +
        " more character" +
        (value.length - max === 1 ? "" : "s");
    } else {
      text = quoteString(value);
    }
    return colorize(text, "green", options);
  }

  // Node's circular-reference rule, in one pass, with no pre-scan.
  //
  // `seen` is the stack of values currently being rendered. Reaching a value
  // that is already on the stack is a back edge: that is the *only* thing
  // that earns a reference number, and it is what `circular` records. A value
  // that has a number prints as `<ref *N>` wherever it is rendered, and as
  // `[Circular *N]` where it closes a cycle.
  //
  // So `{ first: shared, second: shared }` — two properties pointing at one
  // object — prints both in full: no back edge, no number, no tag. Marking
  // every repeated identity instead, which is what this used to do, makes
  // ordinary data look like a memory bug.
  //
  // A pre-scan is also *wrong* rather than merely redundant: it walks past
  // what `maxArrayLength` and `depth` actually render, and would number a
  // reference the output never shows.
  function circularIndex(ctx, value) {
    if (ctx.circular === undefined) ctx.circular = new Map();
    let index = ctx.circular.get(value);
    if (index === undefined) {
      index = ctx.circular.size + 1;
      ctx.circular.set(value, index);
    }
    return index;
  }

  const ARRAY_EXTRAS = 1;
  const OBJECT_EXTRAS = 2;
  const ANSI_FOR_LENGTH = /\u001b\[[0-9;]*m/g;

  // Node's `isBelowBreakLength`, including the quirk that the entry count is
  // added twice: `output.length` is both the start of the total and the
  // separator budget, and the `+ 10` in `start` is a fudge factor Node
  // documents as "all other factors that may reduce breakLength". Changing
  // either moves the single-line/multi-line boundary, and the boundary is
  // observable in every error message that embeds an inspected object.
  function isBelowBreakLength(ctx, output, start, base) {
    let total = output.length + start;
    if (total + output.length > ctx.breakLength) return false;
    for (let i = 0; i < output.length; i++) {
      const entry = ctx.colors ? output[i].replace(ANSI_FOR_LENGTH, "") : output[i];
      total += entry.length;
      if (total > ctx.breakLength) return false;
    }
    return base === "" || base.indexOf("\n") === -1;
  }

  // Node's `groupArrayElements`: pack short array elements into columns so a
  // hundred numbers take four lines instead of one enormous one. The column
  // count is a square-root estimate biased towards short entries, then capped
  // by the break length, by `compact * 4` and by fifteen.
  function groupArrayElements(ctx, output, value) {
    let totalLength = 0;
    let maxLength = 0;
    let outputLength = output.length;
    if (ctx.maxArrayLength < output.length) outputLength--;
    const separatorSpace = 2;
    const dataLen = new Array(outputLength);
    for (let i = 0; i < outputLength; i++) {
      const text = ctx.colors ? output[i].replace(ANSI_FOR_LENGTH, "") : output[i];
      const len = text.length;
      dataLen[i] = len;
      totalLength += len + separatorSpace;
      if (maxLength < len) maxLength = len;
    }
    const actualMax = maxLength + separatorSpace;
    if (actualMax * 3 + ctx.indentationLvl >= ctx.breakLength) return output;
    if (!(totalLength / actualMax > 5 || maxLength <= 6)) return output;
    const approxCharHeights = 2.5;
    const averageBias = Math.sqrt(actualMax - totalLength / output.length);
    const biasedMax = Math.max(actualMax - 3 - averageBias, 1);
    const columns = Math.min(
      Math.round(Math.sqrt(approxCharHeights * biasedMax * outputLength) / biasedMax),
      Math.floor((ctx.breakLength - ctx.indentationLvl) / actualMax),
      ctx.compact * 4,
      15
    );
    if (columns <= 1) return output;
    const maxLineLength = [];
    for (let i = 0; i < columns; i++) {
      let lineMaxLength = 0;
      for (let j = i; j < output.length; j += columns) {
        if (dataLen[j] > lineMaxLength) lineMaxLength = dataLen[j];
      }
      maxLineLength[i] = lineMaxLength + separatorSpace;
    }
    // Numbers are right-aligned into their columns and everything else is
    // left-aligned; mixed arrays go left, which is what Node does.
    let padStart = true;
    if (value !== undefined) {
      for (let i = 0; i < output.length; i++) {
        const element = value[i];
        if (typeof element !== "number" && typeof element !== "bigint") {
          padStart = false;
          break;
        }
      }
    }
    const grouped = [];
    for (let i = 0; i < outputLength; i += columns) {
      const max = Math.min(i + columns, outputLength);
      let line = "";
      let j = i;
      for (; j < max - 1; j++) {
        const width = maxLineLength[j - i] + output[j].length - dataLen[j];
        line += (padStart ? output[j].padStart(width) : output[j].padEnd(width)) + ", ";
      }
      if (padStart) {
        const width = maxLineLength[j - i] + output[j].length - dataLen[j] - separatorSpace;
        line += output[j].padStart(width);
      } else {
        line += output[j];
      }
      grouped.push(line);
    }
    if (ctx.maxArrayLength < output.length) grouped.push(output[outputLength]);
    return grouped;
  }

  // Node's `reduceToSingleString`. The three shapes are: everything on one
  // line, one entry per line, and — for `compact: true` — the array-flavoured
  // layout where the entries stay packed but the braces go on their own lines.
  function reduceToSingleString(ctx, output, base, braces, extrasType, recurseTimes, value) {
    if (output.length === 0) return (base ? base + " " : "") + braces[0] + braces[1];
    if (ctx.compact !== true) {
      if (typeof ctx.compact === "number" && ctx.compact >= 1) {
        const entries = output.length;
        if (extrasType === ARRAY_EXTRAS && entries > 6) {
          output = groupArrayElements(ctx, output, value);
        }
        // `currentDepth` is the deepest level reached inside the value being
        // rendered, so a container whose children are themselves containers
        // stops being flattened at `compact` levels of nesting.
        if (ctx.currentDepth - recurseTimes < ctx.compact && entries === output.length) {
          const start = output.length + ctx.indentationLvl + braces[0].length + base.length + 10;
          if (isBelowBreakLength(ctx, output, start, base)) {
            const joined = output.join(", ");
            if (joined.indexOf("\n") === -1) {
              return (base ? base + " " : "") + braces[0] + " " + joined + " " + braces[1];
            }
          }
        }
      }
      const indentation = "\n" + " ".repeat(ctx.indentationLvl);
      return (
        (base ? base + " " : "") +
        braces[0] +
        indentation +
        "  " +
        output.join("," + indentation + "  ") +
        indentation +
        braces[1]
      );
    }
    if (isBelowBreakLength(ctx, output, 0, base)) {
      return braces[0] + (base ? " " + base : "") + " " + output.join(", ") + " " + braces[1];
    }
    const indentation = " ".repeat(ctx.indentationLvl);
    const lead =
      base === "" && braces[0].length === 1 ? " " : (base ? " " + base : "") + "\n" + indentation + "  ";
    return braces[0] + lead + output.join(",\n" + indentation + "  ") + " " + braces[1];
  }

  const remainingText = (remaining) =>
    "... " + remaining + " more item" + (remaining > 1 ? "s" : "");

  // Node's `formatSpecialArray`: the tail of an array that has at least one
  // hole. It walks own *keys* rather than indices, so consecutive holes
  // collapse into one `<N empty items>` entry, trailing holes collapse into
  // one run, and a non-index own key ends the walk. A per-index loop prints
  // `new Array(3)` as three `<1 empty item>` entries, which is a different
  // value to a reader (`[1,,,4]` would print three runs instead of one).
  function formatSpecialArray(value, depth, options, ctx, maxLength, output, start) {
    const keys = Object.keys(value);
    let index = start;
    let i = start;
    for (; i < keys.length && output.length < maxLength; i++) {
      const key = keys[i];
      const tmp = +key;
      // Arrays can only hold up to 2^32 - 1 entries; anything above that is a
      // plain string key, not an index.
      if (tmp > 2 ** 32 - 2) break;
      if (String(index) !== key) {
        if (!/^(0|[1-9][0-9]*)$/.test(key)) break;
        const emptyItems = tmp - index;
        const ending = emptyItems > 1 ? "s" : "";
        output.push(colorize("<" + emptyItems + " empty item" + ending + ">", "undefined", options));
        index = tmp;
        if (output.length === maxLength) break;
      }
      const rendered = readProperty(value, key, depth, options, ctx);
      output.push(rendered === null ? "<1 empty item>" : rendered);
      index++;
    }
    const remaining = value.length - index;
    if (output.length !== maxLength) {
      if (remaining > 0) {
        const ending = remaining > 1 ? "s" : "";
        output.push(colorize("<" + remaining + " empty item" + ending + ">", "undefined", options));
      }
    } else if (remaining > 0) {
      output.push(remainingText(remaining));
    }
    return output;
  }

  // Node's `formatArray`: render indices until the first missing one, then
  // hand off to `formatSpecialArray`. The handoff is what makes a sparse
  // array one entry per *hole*, not one entry per index.
  function inspectArray(value, depth, options, ctx) {
    const length = value.length;
    const max = options.maxArrayLength;
    const capped = max === null || max === undefined || max === Infinity ? length : Math.max(0, max);
    const limit = Math.min(capped, length);
    const remaining = length - limit;
    const parts = [];
    ctx.indentationLvl += 2;
    let i = 0;
    for (; i < limit; i++) {
      if (Object.getOwnPropertyDescriptor(value, i) === undefined) break;
      const rendered = readProperty(value, i, depth, options, ctx);
      parts.push(rendered === null ? "<1 empty item>" : rendered);
    }
    if (i < limit) {
      formatSpecialArray(value, depth, options, ctx, limit, parts, i);
    } else if (remaining > 0) {
      parts.push(remainingText(remaining));
    }
    const extra = extraKeys(value, options);
    for (let i = 0; i < extra.length; i++) {
      const key = extra[i];
      const rendered = readProperty(value, key, depth, options, ctx);
      if (rendered === null) continue;
      parts.push(formatKey(key, value, options) + ": " + rendered);
    }
    ctx.indentationLvl -= 2;
    if (options.sorted && extra.length > 1) {
      // Node sorts only the *extra* keys of an array, never its elements.
      const tail = parts.splice(parts.length - extra.length, extra.length);
      sortEntries(ctx, tail, options.sorted);
      for (let i = 0; i < tail.length; i++) parts.push(tail[i]);
    }
    return reduceToSingleString(ctx, parts, "", ["[", "]"], ARRAY_EXTRAS, depth + 1, value);
  }

  // `sorted` is applied to the rendered entries, not to the keys, and a
  // function is used as the comparator as-is. That is observable: Node hands
  // the comparator strings like `"a: 2"`, so a caller can sort by value.
  function sortEntries(ctx, entries, sorted) {
    if (typeof sorted === "function") entries.sort(sorted);
    else entries.sort();
  }

  // Node's `getBoxedBase`, minus the parts that need engine hooks. `-0` is
  // spelled `-0` because `String(-0)` is `"0"`, and a boxed `Symbol` has no
  // `valueOf` that yields a primitive through the normal path.
  const BOXED_PRIMITIVE_TAGS = {
    "[object Boolean]": "Boolean",
    "[object Number]": "Number",
    "[object String]": "String",
    "[object Symbol]": "Symbol",
    "[object BigInt]": "BigInt",
  };
  function boxedBase(value, tag, options) {
    const name = BOXED_PRIMITIVE_TAGS[tag];
    if (name === undefined) return null;
    let primitive;
    try {
      primitive = value.valueOf();
    } catch (_error) {
      return null;
    }
    if (typeof primitive === "number" && Object.is(primitive, -0)) {
      return "[Number: -0]";
    }
    if (typeof primitive === "symbol") return "[Symbol: " + String(primitive) + "]";
    return "[" + name + ": " + inspectValue(primitive, 0, options, childContext(options)) + "]";
  }

  // `childContext` is the context a nested top-level render needs: the same
  // options, no shared `seen`, so a boxed primitive's payload is rendered as
  // if it were inspected on its own.
  function childContext(options) {
    return {
      seen: new Set(),
      circular: undefined,
      indentationLvl: 0,
      currentDepth: 0,
      breakLength: options.breakLength,
      compact: options.compact,
      colors: options.colors === true,
      maxArrayLength: options.maxArrayLength,
    };
  }

  // A function with no own properties is `[Function: name]`; one that has
  // them keeps them, because a function with a `tag` or a static field is
  // ordinary data and `[Function: f]` alone throws that away. Under
  // `showHidden` the engine's own `length` / `name` / `prototype` are listed
  // too, which is also where a self-referential `prototype.constructor` shows
  // up as a `[Circular]`.
  function functionWithProperties(value, options, ctx) {
    const label = functionLabel(value);
    const keys = ownKeys(value, options);
    if (keys.length === 0) return label;
    const entries = [];
    ctx.indentationLvl += 2;
    for (let i = 0; i < keys.length; i++) {
      const key = keys[i];
      const rendered = readProperty(value, key, 0, options, ctx);
      if (rendered === null) continue;
      entries.push(formatKey(key, value, options) + ": " + rendered);
    }
    ctx.indentationLvl -= 2;
    if (options.sorted) sortEntries(ctx, entries, options.sorted);
    return reduceToSingleString(ctx, entries, label, ["{", "}"], OBJECT_EXTRAS, 1);
  }

  function inspectObject(value, depth, options, ctx) {
    const tag = typeTag(value);

    // A boxed primitive is `[Name: value]`, not an object with indexed
    // properties: `String { '0': 's' }` for `new String("s")` is what a
    // generic property walk produces, and it is wrong in a way that reads as
    // a different value entirely.
    const boxed = boxedBase(value, tag, options);
    if (boxed !== null) return boxed;

    if (tag === "[object Date]") {
      const text = isNaN(value.getTime()) ? "Invalid Date" : value.toISOString();
      const stamped = colorize(text, "magenta", options);
      // A `Date` with own properties keeps them: `1970-01-01T00:00:00.000Z
      // { extra: 1 }`.
      const extra = ownKeys(value, options);
      if (extra.length === 0) return stamped;
      const entries = [];
      ctx.indentationLvl += 2;
      for (let i = 0; i < extra.length; i++) {
        const renderedExtra = readProperty(value, extra[i], depth, options, ctx);
        if (renderedExtra === null) continue;
        entries.push(formatKey(extra[i], value, options) + ": " + renderedExtra);
      }
      ctx.indentationLvl -= 2;
      if (options.sorted) sortEntries(ctx, entries, options.sorted);
      return reduceToSingleString(ctx, entries, stamped, ["{", "}"], OBJECT_EXTRAS, depth + 1);
    }
    if (tag === "[object RegExp]") return colorize(String(value), "red", options);
    // `instanceof` as well as the tag: `AssertionError` copies two compared
    // errors onto plain objects whose prototype is `Error.prototype`, and
    // `Object.prototype.toString` calls those `[object Object]`. Node's
    // `isError` accepts them, and so must this branch, or a deep-equality
    // failure against another error prints `Error {}` with no message.
    if (tag === "[object Error]" || value instanceof Error) {
      const name = typeof value.name === "string" ? value.name : "Error";
      const message = typeof value.message === "string" ? value.message : "";
      const head = name + (message ? ": " + message : "");
      const stack = typeof value.stack === "string" ? value.stack : "";
      // Node's `err.stack` opens with `name: message`; QuickJS's starts at the
      // first frame. Emitting the raw stack here drops the message, so
      // `console.error(new Error("boom"))` reports two frames and never says
      // what failed. Prepend the head whenever the engine did not.
      //
      // An error with no frame line is bracketed instead: `[Error: x]`. That
      // is the shape of a copy without a stack, and of an error built with
      // `Error.stackTraceLimit = 0`.
      let text;
      // The frame test has to accept a frame on the *first* line: V8's stack
      // opens with `Error: x` and only then the frames, but QuickJS's opens
      // with the first frame itself, so a literal `\n    at` never matches.
      if (!/(^|\n)\s+at /.test(stack)) {
        text = "[" + (stack.startsWith(head) ? stack : head) + "]";
      } else {
        text = stack.startsWith(head) ? stack : head + "\n" + stack;
      }
      text = colorize(text, "red", options);
      // Node hides the three own keys that are already part of the rendered
      // head, then appends whatever is left as a `{ … }` suffix.
      const extras = ownKeys(value, options);
      if (!options.showHidden && extras.length !== 0) {
        const stackIndex = extras.indexOf("stack");
        if (stackIndex !== -1) extras.splice(stackIndex, 1);
        const messageIndex = extras.indexOf("message");
        if (messageIndex !== -1 && (typeof value.message !== "string" || stack.indexOf(message) !== -1)) {
          extras.splice(messageIndex, 1);
        }
        const nameIndex = extras.indexOf("name");
        if (nameIndex !== -1 && (typeof value.name !== "string" || stack.indexOf(name) !== -1)) {
          extras.splice(nameIndex, 1);
        }
      }
      if (extras.length === 0) return text;
      const entries = [];
      ctx.indentationLvl += 2;
      for (let i = 0; i < extras.length; i++) {
        const renderedExtra = readProperty(value, extras[i], depth, options, ctx);
        if (renderedExtra === null) continue;
        entries.push(formatKey(extras[i], value, options) + ": " + renderedExtra);
      }
      ctx.indentationLvl -= 2;
      if (options.sorted) sortEntries(ctx, entries, options.sorted);
      return reduceToSingleString(ctx, entries, text, ["{", "}"], OBJECT_EXTRAS, depth + 1);
    }
    if (tag === "[object Promise]") return "Promise { <pending> }";
    if (tag === "[object Map]") {
      const entries = [];
      ctx.indentationLvl += 2;
      value.forEach((entryValue, entryKey) => {
        entries.push(
          inspectValue(entryKey, depth + 1, options, ctx) +
            " => " +
            inspectValue(entryValue, depth + 1, options, ctx),
        );
      });
      ctx.indentationLvl -= 2;
      return reduceToSingleString(
        ctx,
        entries,
        "Map(" + value.size + ")",
        ["{", "}"],
        OBJECT_EXTRAS,
        depth + 1,
      );
    }
    if (tag === "[object Set]") {
      const entries = [];
      ctx.indentationLvl += 2;
      value.forEach((entryValue) => {
        entries.push(inspectValue(entryValue, depth + 1, options, ctx));
      });
      ctx.indentationLvl -= 2;
      return reduceToSingleString(
        ctx,
        entries,
        "Set(" + value.size + ")",
        ["{", "}"],
        OBJECT_EXTRAS,
        depth + 1,
      );
    }
    if (tag === "[object ArrayBuffer]" || tag === "[object SharedArrayBuffer]") {
      // Node dumps the bytes, not the length alone: `ArrayBuffer {
      // [Uint8Contents]: <00 ff>, [byteLength]: 2 }`. A hex dump of a wrong
      // length is a bug report in itself, and the two bracketed keys are what
      // say they are not ordinary properties.
      const base = tag === "[object ArrayBuffer]" ? "ArrayBuffer" : "SharedArrayBuffer";
      const bytes = new Uint8Array(value);
      const hex = [];
      for (let i = 0; i < bytes.length; i++) {
        const pair = bytes[i].toString(16);
        hex.push(pair.length === 1 ? "0" + pair : pair);
      }
      const contents = bytes.length === 0 ? "<>" : "<" + hex.join(" ") + ">";
      const rendered = colorize(contents, "string", options);
      return reduceToSingleString(
        ctx,
        ["[Uint8Contents]: " + rendered, "[byteLength]: " + bytes.length],
        base,
        ["{", "}"],
        OBJECT_EXTRAS,
        depth + 1,
      );
    }
    if (tag === "[object DataView]") {
      // A `DataView` has no own properties at all — `byteLength` and
      // `byteOffset` are prototype getters — so reading it as a plain object
      // produced `byteStride: undefined` and lost the bytes entirely.
      const entries = [
        "[byteLength]: " + value.byteLength,
        "[byteOffset]: " + value.byteOffset,
        "[buffer]: " + inspectValue(value.buffer, depth + 1, options, ctx),
      ];
      return reduceToSingleString(ctx, entries, "DataView", ["{", "}"], OBJECT_EXTRAS, depth + 1);
    }
    if (BufferCtor.isBuffer && BufferCtor.isBuffer(value)) {
      const bytes = [];
      for (let i = 0; i < value.length; i++) {
        const hex = value[i].toString(16);
        bytes.push(hex.length === 1 ? "0" + hex : hex);
      }
      return "<Buffer " + bytes.join(" ") + ">";
    }
    if (ArrayBuffer.isView(value)) {
      const ctor = value.constructor;
      const name = ctor && ctor.name ? ctor.name : "TypedArray";
      const parts = [];
      ctx.indentationLvl += 2;
      for (let i = 0; i < value.length; i++) {
        parts.push(inspectValue(value[i], depth + 1, options, ctx));
      }
      ctx.indentationLvl -= 2;
      return reduceToSingleString(ctx, parts, name + "(" + value.length + ")", ["[", "]"], ARRAY_EXTRAS, depth + 1);
    }
    if (Array.isArray(value)) return inspectArray(value, depth, options, ctx);

    const keys = ownKeys(value, options);
    const prefix = constructorPrefix(value);
    if (keys.length === 0) return prefix + "{}";
    // `prefix` carries its own trailing space for the no-keys case above;
    // `reduceToSingleString` adds one of its own.
    const entries = [];
    ctx.indentationLvl += 2;
    for (let i = 0; i < keys.length; i++) {
      const key = keys[i];
      const rendered = readProperty(value, key, depth, options, ctx);
      if (rendered === null) continue;
      entries.push(formatKey(key, value, options) + ": " + rendered);
    }
    ctx.indentationLvl -= 2;
    if (options.sorted) sortEntries(ctx, entries, options.sorted);
    return reduceToSingleString(
      ctx,
      entries,
      prefix.replace(/ $/, ""),
      ["{", "}"],
      OBJECT_EXTRAS,
      depth + 1
    );
  }

  function inspectValue(value, depth, options, ctx) {
    if (
      options.customInspect !== false &&
      value !== null &&
      (typeof value === "object" || typeof value === "function")
    ) {
      const custom = value[inspectCustom];
      if (typeof custom === "function") {
        const rendered = custom.call(value, depth, options, inspect);
        if (typeof rendered === "string") return rendered;
        return inspectValue(rendered, depth, options, ctx);
      }
    }

    const kind = typeof value;
    if (kind === "function") {
      if (ctx.seen.has(value)) return "[Circular *" + circularIndex(ctx, value) + "]";
      ctx.seen.add(value);
      let renderedFunction;
      try {
        renderedFunction = functionWithProperties(value, options, ctx);
      } finally {
        ctx.seen.delete(value);
      }
      if (ctx.circular !== undefined && ctx.circular.has(value)) {
        return "<ref *" + ctx.circular.get(value) + "> " + renderedFunction;
      }
      return renderedFunction;
    }
    if (kind !== "object" || value === null) {
      if (kind === "string") return inspectString(value, options);
      return formatPrimitive(value, options);
    }

    if (ctx.seen.has(value)) return "[Circular *" + circularIndex(ctx, value) + "]";
    if (depth > options.depth) return Array.isArray(value) ? "[Array]" : "[Object]";

    ctx.currentDepth = depth + 1;
    ctx.seen.add(value);
    let body;
    try {
      body = inspectObject(value, depth, options, ctx);
    } finally {
      ctx.seen.delete(value);
    }
    // The prefix is decided *after* the body: numbering a value happens when
    // something below it closes a cycle, so the answer is not known until
    // the subtree has been rendered.
    if (ctx.circular !== undefined && ctx.circular.has(value)) {
      return "<ref *" + ctx.circular.get(value) + "> " + body;
    }
    return body;
  }

  function normalizeInspectOptions(options) {
    if (options === undefined || options === null) return DEFAULT_INSPECT_OPTIONS;
    if (typeof options === "boolean") {
      return Object.assign({}, DEFAULT_INSPECT_OPTIONS, { showHidden: options });
    }
    if (typeof options === "object") {
      return Object.assign({}, DEFAULT_INSPECT_OPTIONS, options);
    }
    return DEFAULT_INSPECT_OPTIONS;
  }

  function inspect(value, options) {
    const resolved = normalizeInspectOptions(options);
    return inspectValue(value, 0, resolved, {
      seen: new Set(),
      circular: undefined,
      indentationLvl: 0,
      currentDepth: 0,
      breakLength: resolved.breakLength,
      compact: resolved.compact,
      colors: resolved.colors === true,
      maxArrayLength: resolved.maxArrayLength,
    });
  }
  inspect.custom = inspectCustom;
  inspect.defaultOptions = Object.assign({}, DEFAULT_INSPECT_OPTIONS, {
    showProxy: false,
    numericSeparator: false,
  });

  // -------------------------------------------------------------------------
  // format / formatWithOptions
  // -------------------------------------------------------------------------

  function formatWithOptions(inspectOptions, ...args) {
    const options = normalizeInspectOptions(inspectOptions);
    if (args.length === 0) return "";
    const first = args[0];
    if (typeof first !== "string") {
      const rendered = [];
      for (let i = 0; i < args.length; i++) {
        const arg = args[i];
        rendered.push(typeof arg === "string" ? arg : inspect(arg, options));
      }
      return rendered.join(" ");
    }

    let output = "";
    let cursor = 0;
    let next = 1;
    const pattern = /%([sdifjoOc%])/g;
    let match;
    while ((match = pattern.exec(first)) !== null) {
      output += first.slice(cursor, match.index);
      cursor = match.index + match[0].length;
      const specifier = match[1];
      if (specifier === "%") {
        output += "%";
        continue;
      }
      if (next >= args.length) {
        output += match[0];
        continue;
      }
      const arg = args[next++];
      if (specifier === "s") {
        if (typeof arg === "string") output += arg;
        // A bigint keeps its `n` on every specifier, including `%s`: it is
        // `String(value) + "n"`, the *inspect* rendering rather than the
        // numeric one, and `String(10n)` is `"10"` — the suffix is what tells
        // a reader the value is not a number.
        else if (typeof arg === "bigint") output += String(arg) + "n";
        else if (arg !== null && typeof arg === "object") {
          output += inspect(arg, Object.assign({}, options, { depth: 0 }));
        } else output += String(arg);
      } else if (specifier === "d") {
        // Node's three-way: a bigint keeps its `n`, a symbol becomes `NaN`
        // (`Number(sym)` would throw), and everything else goes through
        // `Number` so `"42"` and `42` answer alike.
        if (typeof arg === "bigint") output += String(arg) + "n";
        else if (typeof arg === "symbol") output += "NaN";
        else output += String(Number(arg));
      } else if (specifier === "i") {
        if (typeof arg === "bigint") output += String(arg) + "n";
        else if (typeof arg === "symbol") output += "NaN";
        else output += String(parseInt(arg, 10));
      } else if (specifier === "f") {
        output += String(parseFloat(arg));
      } else if (specifier === "j") {
        try {
          output += JSON.stringify(arg);
        } catch (_e) {
          output += "[Circular]";
        }
      } else if (specifier === "o") {
        output += inspect(arg, Object.assign({}, options, { showHidden: true, depth: 4 }));
      } else if (specifier === "O") {
        output += inspect(arg, options);
      }
      // `%c` consumes its argument and renders nothing.
    }
    output += first.slice(cursor);
    for (; next < args.length; next++) {
      const arg = args[next];
      output += " " + (typeof arg === "string" ? arg : inspect(arg, options));
    }
    return output;
  }

  function format(...args) {
    return formatWithOptions({}, ...args);
  }

  // -------------------------------------------------------------------------
  // promisify / callbackify
  // -------------------------------------------------------------------------

  function promisify(original) {
    if (typeof original !== "function") {
      throw invalidArgType("original", "function", original);
    }
    if (original[promisifyCustom] !== undefined) return original[promisifyCustom];

    function fn(...args) {
      const self = this;
      return new Promise((resolve, reject) => {
        original.call(self, ...args, (err, value) => {
          if (err) reject(err);
          else resolve(value);
        });
      });
    }
    Object.setPrototypeOf(fn, Object.getPrototypeOf(original));
    Object.defineProperty(fn, "name", { value: original.name, configurable: true });
    return fn;
  }
  promisify.custom = promisifyCustom;

  function callbackify(original) {
    if (typeof original !== "function") {
      throw invalidArgType("original", "function", original);
    }
    if (original[callbackifyCustom] !== undefined) return original[callbackifyCustom];

    function callbackified(...args) {
      const callback = args.pop();
      if (typeof callback !== "function") {
        throw invalidArgType("callback", "function", callback);
      }
      const self = this;
      original.apply(self, args).then(
        (value) => {
          __pi_schedule(() => callback(null, value));
        },
        (err) => {
          __pi_schedule(() => {
            const reason =
              err === null || err === undefined
                ? new Error("Promise rejected with no or falsy value")
                : err;
            callback(reason);
          });
        },
      );
    }
    Object.setPrototypeOf(callbackified, Object.getPrototypeOf(original));
    Object.defineProperty(callbackified, "name", { value: original.name, configurable: true });
    return callbackified;
  }
  callbackify.custom = callbackifyCustom;

  // -------------------------------------------------------------------------
  // inherits / deprecate
  // -------------------------------------------------------------------------

  // Node's `inherits`, check for check. The two that look wrong are
  // Node's, and reproducing them is the point:
  //
  // * `ctor` is checked against `undefined` / `null` and **not** against
  //   `function`. `inherits(1, Object)` therefore reaches
  //   `Object.defineProperty(1, "super_", …)` and the *engine* reports
  //   `Object.defineProperty called on non-object` — an error with no `code`,
  //   thrown from QuickJS rather than from Node's validators. Adding a
  //   `typeof` check would have produced a different error for the same call.
  // * `superCtor` is checked the same way, so `inherits(Object, 1)` gets past
  //   both guards and is caught by the *third* one, which names the property
  //   it could not read: `The "superCtor.prototype" property must be of type
  //   object. Received undefined`.
  function inherits(ctor, superCtor) {
    if (ctor === undefined || ctor === null) throw invalidArgType("ctor", "Function", ctor);
    if (superCtor === undefined || superCtor === null) {
      throw invalidArgType("superCtor", "Function", superCtor);
    }
    if (superCtor.prototype === undefined) {
      throw invalidArgType("superCtor.prototype", "Object", superCtor.prototype);
    }
    // Node's three writes, in its order, and the order is load-bearing for
    // the error a bad `ctor` produces: `Object.defineProperty` is the *first*
    // of them, so `inherits(1, Object)` fails there and the message is the
    // engine's rejection of that one call. A plain assignment would have
    // failed silently instead, and the extension would have seen a
    // different error several lines later.
    Object.defineProperty(ctor, "super_", {
      value: superCtor,
      writable: true,
      configurable: true,
    });
    ctor.prototype = Object.create(superCtor.prototype, {
      constructor: { value: ctor, enumerable: false, writable: true, configurable: true },
    });
    Object.setPrototypeOf(ctor, superCtor);
  }

  // `deprecate`'s first argument is not type-checked against `function`.
  // Node hands it to V8, which sets the wrapper's `[[Prototype]]` from
  // `fn.prototype` and refuses a primitive — so the error a caller sees is
  // V8's, not Node's:
  //
  //   deprecate(1, "m")      TypeError: Object prototype may only be an Object or null: 1
  //   deprecate("x", "m")    TypeError: Object prototype may only be an Object or null: x
  //   deprecate(true, "m")   TypeError: Object prototype may only be an Object or null: true
  //   deprecate(sym, "m")    TypeError: Object prototype may only be an Object or null: Symbol(s)
  //   deprecate({}, "m")     **succeeds** — a plain object is a legal prototype
  //   deprecate(null, "m")   TypeError: Cannot read properties of null (reading 'prototype')
  //
  // The last two are the reason this is not `if (typeof fn !== "function")`:
  // that guard would reject `{}` (which Node accepts) and would report
  // `null` as a bad type (which Node reports as a failed property read). The
  // value is rendered with `String`, which is why a string reads `x` and not
  // `'x'` — this message is not an `inspect`.
  function deprecate(fn, msg, code) {
    if (fn === null) {
      // The natural failure of `fn.prototype` on `null`, kept as a literal so
      // the *name* in the message matches this engine's and Node's.
      throw new TypeError("Cannot read properties of null (reading 'prototype')");
    }
    if (fn === undefined || (typeof fn !== "object" && typeof fn !== "function")) {
      throw new TypeError("Object prototype may only be an Object or null: " + String(fn));
    }
    let warned = false;
    function deprecated(...args) {
      if (!warned) {
        warned = true;
        const text =
          (typeof code === "string" && code ? "[" + code + "] " : "") +
          "DeprecationWarning: " +
          String(msg);
        if (typeof globalThis.host_log === "function") globalThis.host_log("warn", text);
        else if (typeof console !== "undefined" && typeof console.warn === "function") console.warn(text);
      }
      return fn.apply(this, args);
    }
    Object.setPrototypeOf(deprecated, fn);
    Object.defineProperty(deprecated, "name", { value: fn.name || "deprecated", configurable: true });
    return deprecated;
  }

  // -------------------------------------------------------------------------
  // The escape grammar is Rust's (`util.stripVT`), a `regex` compiled from
  // Node's own pattern; the caller's type is checked here because the Rust
  // side of the bridge only ever sees JSON.

  function stripVTControlCharacters(str) {
    if (typeof str !== "string") {
      const err = new TypeError(
        'The "str" argument must be of type string. Received ' + describeReceived(str),
      );
      err.code = "ERR_INVALID_ARG_TYPE";
      throw err;
    }
    return __pi_node_call("util.stripVT", { text: str });
  }

  // -------------------------------------------------------------------------
  // styleText
  // -------------------------------------------------------------------------

  // The palette is Rust's (`util.params.styleCodes`): 56 names with the
  // `[open, close]` SGR codes Node emits. The lookup is case-*sensitive* and
  // the spellings are irregular (`gray` and `grey` but not `bgGray`; the
  // keys are carried verbatim, not normalised).

  const STYLE_CODES = new Map();
  // `styleCodes` rows are `[name, open, close]`; the map holds the
  // `[open, close]` pair, because `styleText` needs both ends and the *close*
  // end is the one that is per-style rather than shared — `bold` closes on 22
  // and `dim` also closes on 22, but `doubleunderline` opens on 21 and closes
  // on 24, which is exactly the row the prelude got wrong.
  for (const entry of __pi_util_params.styleCodes) {
    STYLE_CODES.set(entry[0], [entry[1], entry[2]]);
  }
  const STYLE_LIST = __pi_util_params.styleCodes
    .map((entry) => "'" + entry[0] + "'")
    .join(", ");

  function styleText(format, text, options) {
    if (typeof text !== "string") {
      const err = new TypeError(
        'The "text" argument must be of type string. Received ' + describeReceived(text),
      );
      err.code = "ERR_INVALID_ARG_TYPE";
      throw err;
    }
    const formats = Array.isArray(format) ? format : [format];
    if (formats.length === 0) return text;

    const opens = [];
    const closes = [];
    for (let i = 0; i < formats.length; i++) {
      const name = formats[i];
      const pair = typeof name === "string" ? STYLE_CODES.get(name) : undefined;
      if (!pair) {
        const err = new TypeError(
          "The argument 'format' must be one of: " + STYLE_LIST + ". Received " + inspect(name),
        );
        err.code = "ERR_INVALID_ARG_VALUE";
        throw err;
      }
      opens.push("\u001b[" + pair[0] + "m");
    }
    for (let i = formats.length - 1; i >= 0; i--) {
      closes.push("\u001b[" + STYLE_CODES.get(formats[i])[1] + "m");
    }
    // Node emits one sequence per style, closes in reverse order. The
    // `validateStream` check is about whether colour is on; the host's own
    // sink decides that, and a caller asking for `styleText` is asking for
    // the codes.
    void options;
    return opens.join("") + text + closes.join("");
  }

  // -------------------------------------------------------------------------
  // debuglog
  // -------------------------------------------------------------------------

  // Resolved lazily: `NODE_DEBUG` is a diagnostic preference, and reading it
  // eagerly would put a `process.env` call in the shim's own init path, where
  // no extension is attributed to the call and a policy denying `env` could
  // not construct its host. A denial is not an error here — it means the
  // policy declines to say, and declining to say leaves `debuglog` inert.
  let debugSectionsCache = null;
  function debugSections() {
    if (debugSectionsCache === null) {
      let raw = "";
      try {
        raw = String((__pi_process_module.env && __pi_process_module.env.NODE_DEBUG) || "");
      } catch {
        raw = "";
      }
      debugSectionsCache = raw.split(/[\s,]+/).filter(Boolean);
    }
    return debugSectionsCache;
  }

  function debuglog(section) {
    const name = String(section);
    const sections = debugSections();
    if (sections.indexOf(name) === -1 && sections.indexOf("*") === -1) {
      return function () {};
    }
    return function (...args) {
      const text = name.toUpperCase() + " " + format(...args);
      if (typeof globalThis.host_log === "function") globalThis.host_log("debug", text);
    };
  }

  // -------------------------------------------------------------------------
  // types
  // -------------------------------------------------------------------------

  function isTypedArray(value) {
    return ArrayBuffer.isView(value) && !(value instanceof DataView);
  }

  const BOXED_TAGS = [
    "[object Boolean]",
    "[object Number]",
    "[object String]",
    "[object Symbol]",
    "[object BigInt]",
  ];

  // The predicate table is Rust's (`util.params.typesRules`): each entry is a
  // predicate and the `Object.prototype.toString` tags it answers `true` for.
  // Generating the bodies from one table is the same move `node:constants`
  // makes with its numbers — 43 hand-written closures are 43 places for a tag
  // to be misspelled, and a misspelling is indistinguishable from an engine
  // that does not produce that tag unless the recorded `tags` group says so.
  // `instanceof` against the wrapper constructors, which is the half of a
  // boxed-primitive predicate a tag cannot express: `Object.prototype.toString`
  // gives `true` and `Object(true)` the same tag, and only `instanceof`
  // separates them. `Boolean(1)` would also answer, which is why the test is
  // `instanceof` and not `typeof value === "object"`.
  const BOXED_WRAPPERS = [Boolean, Number, String, Symbol, BigInt];
  function isBoxedPrimitive(value) {
    for (let i = 0; i < BOXED_WRAPPERS.length; i++) {
      if (value instanceof BOXED_WRAPPERS[i]) return true;
    }
    return false;
  }

  const types = {};
  for (const rule of __pi_util_params.typesRules) {
    const accepted = rule[1];
    const guard = rule[2];
    types[rule[0]] = guard === "box"
      ? (value) => isBoxedPrimitive(value) && accepted.indexOf(typeTag(value)) !== -1
      : (value) => accepted.indexOf(typeTag(value)) !== -1;
  }

  // -------------------------------------------------------------------------
  // `isArray`
  //
  // The only legacy assertion Node 24 still publishes. It used to be one of
  // sixteen — `isBoolean`, `isBuffer`, `isDate`, `isError`, `isFunction`,
  // `isNull`, `isNullOrUndefined`, `isNumber`, `isObject`, `isPrimitive`,
  // `isRegExp`, `isString`, `isSymbol`, `isUndefined`, `isArray` — and Node
  // removed the other fifteen in v4. Keeping them here would have been
  // *compatible with nothing*: an extension written against Node 24 that
  // reads `util.isString` gets `undefined` from Node and would have to
  // feature-detect, and one written against Node 0.10 has been broken for
  // twenty years. `util.types.isX` is the supported spelling and all
  // thirteen of those have a `types` predicate.
  //
  // The body is `Array.isArray` because that is all Node's ever was, and the
  // export is a plain function rather than a throwing stub: `util.isArray`
  // is used as a *predicate*, and a stub that throws would break the call
  // rather than answer it.
  // -------------------------------------------------------------------------

  // -------------------------------------------------------------------------
  // isDeepStrictEqual
  // -------------------------------------------------------------------------

  function enumerableOwnKeys(value) {
    const keys = Reflect.ownKeys(value);
    const result = [];
    for (let i = 0; i < keys.length; i++) {
      const descriptor = Object.getOwnPropertyDescriptor(value, keys[i]);
      if (descriptor && descriptor.enumerable) result.push(keys[i]);
    }
    return result;
  }

  function prototypeCtor(value) {
    const proto = Object.getPrototypeOf(value);
    return proto === null ? null : proto.constructor;
  }

  function deepEqual(a, b, seen) {
    if (Object.is(a, b)) return true;
    if (typeof a !== "object" || typeof b !== "object" || a === null || b === null) return false;

    const tag = typeTag(a);
    if (tag !== typeTag(b)) return false;

    const memo = seen.get(a);
    if (memo !== undefined) return memo === b;
    seen.set(a, b);

    if (tag === "[object Date]") return Object.is(a.getTime(), b.getTime());
    if (tag === "[object RegExp]") return a.source === b.source && a.flags === b.flags;
    if (tag === "[object Number]" || tag === "[object String]" || tag === "[object Boolean]") {
      return Object.is(a.valueOf(), b.valueOf());
    }
    if (tag === "[object Symbol]" || tag === "[object BigInt]") {
      return Object.is(a.valueOf(), b.valueOf());
    }
    if (tag === "[object Error]") {
      if (a.name !== b.name || a.message !== b.message) return false;
    }
    if (tag === "[object Map]") {
      if (a.size !== b.size) return false;
      const entries = [];
      b.forEach((entryValue, entryKey) => entries.push([entryKey, entryValue]));
      const used = [];
      for (let i = 0; i < entries.length; i++) used.push(false);
      let matchedAll = true;
      a.forEach((entryValue, entryKey) => {
        if (!matchedAll) return;
        let matched = false;
        for (let i = 0; i < entries.length; i++) {
          if (used[i]) continue;
          if (
            deepEqual(entryKey, entries[i][0], seen) &&
            deepEqual(entryValue, entries[i][1], seen)
          ) {
            used[i] = true;
            matched = true;
            break;
          }
        }
        if (!matched) matchedAll = false;
      });
      return matchedAll;
    }
    if (tag === "[object Set]") {
      if (a.size !== b.size) return false;
      const values = [];
      b.forEach((entryValue) => values.push(entryValue));
      const used = [];
      for (let i = 0; i < values.length; i++) used.push(false);
      let matchedAll = true;
      a.forEach((entryValue) => {
        if (!matchedAll) return;
        let matched = false;
        for (let i = 0; i < values.length; i++) {
          if (used[i]) continue;
          if (deepEqual(entryValue, values[i], seen)) {
            used[i] = true;
            matched = true;
            break;
          }
        }
        if (!matched) matchedAll = false;
      });
      return matchedAll;
    }
    if (tag === "[object ArrayBuffer]" || tag === "[object SharedArrayBuffer]") {
      if (a.byteLength !== b.byteLength) return false;
      const left = new Uint8Array(a);
      const right = new Uint8Array(b);
      for (let i = 0; i < left.length; i++) {
        if (left[i] !== right[i]) return false;
      }
      return true;
    }
    if (tag === "[object DataView]") {
      if (a.byteLength !== b.byteLength) return false;
      const left = new Uint8Array(a.buffer, a.byteOffset, a.byteLength);
      const right = new Uint8Array(b.buffer, b.byteOffset, b.byteLength);
      for (let i = 0; i < left.length; i++) {
        if (left[i] !== right[i]) return false;
      }
      return true;
    }
    if (isTypedArray(a)) {
      if (a.length !== b.length) return false;
      for (let i = 0; i < a.length; i++) {
        if (!Object.is(a[i], b[i])) return false;
      }
      return true;
    }
    if (Array.isArray(a) && a.length !== b.length) return false;
    if (tag === "[object Object]" && prototypeCtor(a) !== prototypeCtor(b)) return false;

    const keysA = enumerableOwnKeys(a);
    const keysB = enumerableOwnKeys(b);
    if (keysA.length !== keysB.length) return false;
    for (let i = 0; i < keysA.length; i++) {
      const key = keysA[i];
      if (!hasOwn(b, key)) return false;
      if (!deepEqual(a[key], b[key], seen)) return false;
    }
    return true;
  }

  function isDeepStrictEqual(value1, value2) {
    return deepEqual(value1, value2, new Map());
  }

  // -------------------------------------------------------------------------
  // toUSVString
  // -------------------------------------------------------------------------

  function toUSVString(value) {
    const input = String(value);
    let output = "";
    for (let i = 0; i < input.length; i++) {
      const code = input.charCodeAt(i);
      if (code >= 0xd800 && code <= 0xdbff) {
        const next = i + 1 < input.length ? input.charCodeAt(i + 1) : 0;
        if (next >= 0xdc00 && next <= 0xdfff) {
          output += input[i] + input[i + 1];
          i += 1;
        } else {
          output += "\ufffd";
        }
      } else if (code >= 0xdc00 && code <= 0xdfff) {
        output += "\ufffd";
      } else {
        output += input[i];
      }
    }
    return output;
  }

  // -------------------------------------------------------------------------
  // TextEncoder / TextDecoder
  // -------------------------------------------------------------------------

  class TextEncoder {
    get encoding() {
      return "utf-8";
    }

    encode(input) {
      return new Uint8Array(BufferCtor.from(input === undefined ? "" : String(input), "utf8"));
    }

    encodeInto(source, destination) {
      // The WebIDL name is `dest`, and it reads `must be an instance of`,
      // not `must be of type` — the two forms come from different renderers
      // and an extension matching on the message would notice.
      if (!(destination instanceof Uint8Array)) {
        const err = new TypeError(
          'The "dest" argument must be an instance of Uint8Array. Received ' +
            describeReceived(destination),
        );
        err.code = "ERR_INVALID_ARG_TYPE";
        throw err;
      }
      const input = source === undefined ? "" : String(source);
      let read = 0;
      let written = 0;
      while (read < input.length) {
        const code = input.charCodeAt(read);
        const charCode = code >= 0xd800 && code <= 0xdbff && read + 1 < input.length ? 2 : 1;
        const bytes = BufferCtor.from(input.substr(read, charCode), "utf8");
        if (written + bytes.length > destination.length) break;
        destination.set(bytes, written);
        written += bytes.length;
        read += charCode;
      }
      return { read: read, written: written };
    }
  }

  const DECODER_ENCODINGS = {
    "utf-8": "utf-8",
    "utf8": "utf-8",
    "unicode-1-1-utf-8": "utf-8",
    "utf-16le": "utf-16le",
    "utf-16": "utf-16le",
    "ucs-2": "utf-16le",
    "unicode": "utf-16le",
    "unicodefeff": "utf-16le",
    "iso-10646-ucs-2": "utf-16le",
    "csunicode": "utf-16le",
    "latin1": "windows-1252",
    "ascii": "windows-1252",
    "windows-1252": "windows-1252",
    "iso-8859-1": "windows-1252",
    "iso8859-1": "windows-1252",
    "iso88591": "windows-1252",
    "cp1252": "windows-1252",
    "cp819": "windows-1252",
    "ibm819": "windows-1252",
    "l1": "windows-1252",
    "us-ascii": "windows-1252",
    "ansi_x3.4-1968": "windows-1252",
    "csisolatin1": "windows-1252",
    "iso-ir-100": "windows-1252",
    "iso_8859-1": "windows-1252",
    "iso_8859-1:1987": "windows-1252",
    "x-cp1252": "windows-1252",
  };

  const CP1252_HIGH =
    "\u20ac\u0081\u201a\u0192\u201e\u2026\u2020\u2021\u02c6\u2030\u0160\u2039\u0152\u008d\u017d\u008f" +
    "\u0090\u2018\u2019\u201c\u201d\u2022\u2013\u2014\u02dc\u2122\u0161\u203a\u0153\u009d\u017e\u0178";

  function decodeWindows1252(bytes) {
    const parts = [];
    for (let i = 0; i < bytes.length; i++) {
      const byte = bytes[i];
      parts.push(
        byte >= 0x80 && byte <= 0x9f ? CP1252_HIGH.charAt(byte - 0x80) : String.fromCharCode(byte),
      );
    }
    return parts.join("");
  }

  class TextDecoder {
    constructor(label, options) {
      const requested = label === undefined || label === null ? "utf-8" : String(label).toLowerCase();
      const encoding = hasOwn(DECODER_ENCODINGS, requested) ? DECODER_ENCODINGS[requested] : null;
      if (!encoding) {
        // Node's wording, verbatim: the message names the *label*, not the
        // argument, and it is a `RangeError` with `ERR_ENCODING_NOT_SUPPORTED`
        // rather than the `ERR_UNKNOWN_ENCODING` a `TypeError` would carry.
        // The distinction is observable — a caller branches on `err.code` —
        // and the label is echoed with `String()`, so `new TextDecoder(42)`
        // says `"42"` and not `42`.
        const err = new RangeError('The "' + String(label) + '" encoding is not supported');
        err.code = "ERR_ENCODING_NOT_SUPPORTED";
        throw err;
      }
      Object.defineProperty(this, "encoding", { value: encoding, enumerable: true });
      Object.defineProperty(this, "fatal", { value: !!(options && options.fatal), enumerable: true });
      Object.defineProperty(this, "ignoreBOM", {
        value: !!(options && options.ignoreBOM),
        enumerable: true,
      });
      // The two pieces of state a *streaming* decode needs, kept off the
      // enumerable surface for the same reason `encoding` above is an own
      // non-enumerable-adjacent property: node's `Object.keys(decoder)` is
      // exactly `["encoding", "fatal", "ignoreBOM"]`.
      //
      // `__partial` is the tail of an incomplete character, held for the
      // next call — the same rule `string_decoder` implements, which is
      // what makes `decode(a, {stream: true}); decode(b)` equal
      // `decode(concat(a, b))` for every possible split.
      Object.defineProperty(this, "__partial", { value: new (globalThis.Uint8Array)(0), writable: true });
      // A BOM is stripped once per stream, not once per call: a decoder
      // fed a BOM in its first chunk and more text in the second must not
      // eat a U+FEFF that happens to start the second.
      Object.defineProperty(this, "__bomChecked", { value: false, writable: true });
    }

    decode(input, options) {
      const stream = !!(options && options.stream);
      if (input === undefined && !stream) {
        // A final call with nothing to add still has to flush whatever the
        // last streaming call held back.
        if (this.__partial.length === 0) return "";
        input = this.__partial;
        this.__partial = new (globalThis.Uint8Array)(0);
        return this.__decodeComplete(input);
      }
      let bytes;
      if (input === undefined) bytes = new (globalThis.Uint8Array)(0);
      else if (input instanceof Uint8Array) bytes = input;
      else if (input instanceof ArrayBuffer) bytes = new Uint8Array(input);
      else if (ArrayBuffer.isView(input)) {
        bytes = new Uint8Array(input.buffer, input.byteOffset, input.byteLength);
      } else {
        // **A string is not accepted.** `decode("x")` is a `TypeError` in
        // Node, and it is the argument name that differs: the WebIDL
        // conversion calls the parameter `list` and rejects *any* argument
        // that is not an `ArrayBuffer`, a `SharedArrayBuffer` or a view —
        // a string included. The message has no `Received …` clause, which
        // is itself the tell: this is a fixed sentence, not a rendered one.
        const err = new TypeError(
          "The \"list\" argument must be an instance of SharedArrayBuffer, ArrayBuffer or ArrayBufferView.",
        );
        err.code = "ERR_INVALID_ARG_TYPE";
        throw err;
      }

      if (stream) {
        const merged = concatBytes(this.__partial, bytes);
        const tail = partialTailLength(this.encoding, merged);
        this.__partial = tail === 0 ? new (globalThis.Uint8Array)(0) : merged.slice(merged.length - tail);
        bytes = tail === 0 ? merged : merged.slice(0, merged.length - tail);
      } else if (this.__partial.length !== 0) {
        bytes = concatBytes(this.__partial, bytes);
        this.__partial = new (globalThis.Uint8Array)(0);
      }
      return this.__decodeComplete(bytes);
    }

    /**
     * One whole-buffer decode, with the BOM rule and `fatal` applied.
     *
     * Split out from `decode` so both the streaming tail-flush path and the
     * ordinary path run the same code: the alternative is two places that
     * have to agree about `fatal` and about when a BOM is consumed, which
     * is exactly how the two drift apart.
     */
    __decodeComplete(bytes) {
      if (bytes.length === 0) return "";
      let text;
      if (this.encoding === "utf-8") text = BufferCtor.from(bytes).toString("utf8");
      else if (this.encoding === "utf-16le") text = BufferCtor.from(bytes).toString("utf16le");
      else text = decodeWindows1252(bytes);
      // `fatal` is node's gate on *malformed* input, and the tell is in the
      // decoded text: an encoding error is the one thing that produces
      // U+FFFD, which no valid sequence does. Checked after the BOM strip
      // because a leading U+FEFF is not an error.
      const stripBom = !this.ignoreBOM && !this.__bomChecked && text.charCodeAt(0) === 0xfeff;
      if (stripBom) text = text.slice(1);
      this.__bomChecked = true;
      if (this.fatal && text.indexOf("\ufffd") !== -1) {
        const err = new TypeError(
          "The encoded data was not valid for encoding " + this.encoding,
        );
        err.code = "ERR_ENCODING_INVALID_ENCODED_DATA";
        throw err;
      }
      return text;
    }
  }

  /** `a` followed by `b`, as one `Uint8Array`. */
  function concatBytes(a, b) {
    if (a.length === 0) return b;
    if (b.length === 0) return a;
    const out = new (globalThis.Uint8Array)(a.length + b.length);
    out.set(a, 0);
    out.set(b, a.length);
    return out;
  }

  /**
   * How many trailing bytes of `bytes` are an *incomplete* character.
   *
   * The rule `string_decoder` states in Rust: a `utf-8` lead byte declares
   * how long its sequence is, so a tail shorter than that is held for the
   * next call rather than decoded into U+FFFD. `utf-16le` holds an odd
   * byte, and every single-byte encoding holds nothing.
   *
   * A tail that is not a valid lead byte at all returns `0`: those bytes
   * are not "waiting for more", they are malformed, and node reports them
   * on the call that received them.
   */
  function partialTailLength(encoding, bytes) {
    if (encoding === "utf-8") {
      // The scan runs *backwards* from the end: the byte that matters is the
      // last lead byte in the buffer, not the first one. Walking forward
      // would stop on the buffer's opening character and report "complete"
      // for a tail that is still waiting for the rest of its sequence.
      // Four bytes is the longest sequence, so the walk stops there.
      const stop = Math.max(0, bytes.length - 4);
      for (let i = bytes.length - 1; i >= stop; i--) {
        const byte = bytes[i];
        if ((byte & 0xc0) === 0x80) continue; // a continuation: keep walking back
        let need = 0;
        if ((byte & 0x80) === 0x00) need = 1;
        else if ((byte & 0xe0) === 0xc0) need = 2;
        else if ((byte & 0xf0) === 0xe0) need = 3;
        else if ((byte & 0xf8) === 0xf0) need = 4;
        else return 0; // not a lead byte: malformed, not partial
        const have = bytes.length - i;
        return have < need ? have : 0;
      }
      return 0;
    }
    if (encoding === "utf-16le") return bytes.length % 2;
    return 0;
  }

  // -------------------------------------------------------------------------


  // -------------------------------------------------------------------------
  // parseArgs / parseEnv / getSystemError* / diff
  //
  // These four are the *algorithms* the plan moves into Rust's ownership. Two
  // of them cannot cross the bridge at all, and that is why their bodies are
  // here rather than in `host.rs`:
  //
  // * `parseArgs` echoes the caller's option specs back inside `values`, and
  //   a spec may hold a function, a symbol or a class instance — none of
  //   which JSON carries. `parseEnv` is exact and 30 lines over a string, but
  //   it shares the file.
  // * `diff` reports *lone surrogates*: one UTF-16 code unit per entry, so
  //   `diff("\u{1F600}", "\u{1F610}")` yields `"\ud83d"`. The bridge maps a
  //   lone surrogate to U+FFFD (measured: `JS_ToCStringLen` + `from_utf8`, see
  //   `runtime/mod.rs`), so a Rust `diff` would return the wrong value for
  //   every astral-plane change.
  //
  // What Rust owns is what it can: those three tables. `getSystemErrorMap`
  // reads `util.params.errno`, the platform table Rust holds.
  // -------------------------------------------------------------------------

  const ERRNO = new Map();
  for (const entry of __pi_util_params.errno) ERRNO.set(entry[0], entry[1]);

  function getSystemErrorMap() {
    return new Map(ERRNO);
  }

  function systemErrorArgument(err) {
    if (typeof err !== "number") {
      const error = new TypeError(
        'The "err" argument must be of type number. Received ' + describeReceived(err),
      );
      error.code = "ERR_INVALID_ARG_TYPE";
      throw error;
    }
    if (!Number.isInteger(err) || err >= 0) {
      const error = new RangeError(
        'The value of "err" is out of range. It must be a negative integer. Received ' + err,
      );
      error.code = "ERR_OUT_OF_RANGE";
      throw error;
    }
  }

  function getSystemErrorName(err) {
    systemErrorArgument(err);
    const entry = ERRNO.get(err);
    if (entry) return entry[0];
    const unknown = ERRNO.get(err);
    return unknown ? unknown[0] : "Unknown system error " + err;
  }

  function getSystemErrorMessage(err) {
    systemErrorArgument(err);
    const entry = ERRNO.get(err);
    return entry ? entry[1] : "Unknown system error " + err;
  }

  // -------------------------------------------------------------------------
  // parseArgs — a port of Node's `lib/internal/util/parse_args/parse_args.js`,
  // pinned by the `parseArgs` group of the differential fixture: the result
  // shape, the four error codes, and the two spellings an option's name takes
  // in a message (`--long`, or `-s, --long` when it has a short form).
  // -------------------------------------------------------------------------

  const PARSE_ARGS_OPTION_TYPES = ["string", "boolean"];

  function parseArgsTypeError(message, code) {
    const error = new TypeError(message);
    error.code = code;
    return error;
  }

  // Node's `shortAndLong`, verbatim: the **declared** short or nothing.
  //
  // The distinction is load-bearing and it is the one the recording caught.
  // `{ f: { type: "string" } }` gets a *derived* short of `"f"` for lookup
  // purposes, but `optionsGetOwn(config.options, tokenName, 'short')` reads an
  // **own** property, and the derived short is not written onto the spec — so
  // Node prints `Option '--f <value>' argument missing` where a lookup that
  // conflated the two prints `Option '-f, --f <value>' argument missing`.
  function parseArgsOptionSpelling(name, declaredShort) {
    return declaredShort === undefined || declaredShort === null
      ? "--" + name
      : "-" + declaredShort + ", --" + name;
  }

  function parseArgs(config) {
    const source = config && typeof config === "object" ? config : {};
    const args = source.args === undefined ? [] : source.args;
    if (!Array.isArray(args)) {
      throw parseArgsTypeError(
        'The "args" argument must be an instance of Array. Received ' + describeReceived(args),
        "ERR_INVALID_ARG_TYPE",
      );
    }
    const rawOptions = source.options === undefined ? {} : source.options;
    if (typeof rawOptions !== "object" || rawOptions === null) {
      throw parseArgsTypeError(
        'The "options" argument must be of type object. Received ' +
          describeReceived(rawOptions),
        "ERR_INVALID_ARG_TYPE",
      );
    }
    const strict = source.strict !== false;
    const allowPositionals =
      source.allowPositionals === undefined ? !strict : !!source.allowPositionals;
    const wantTokens = !!source.tokens;

    // One pass over the caller's options, in declaration order: the short
    // table, the long table and the declared defaults. Node validates every
    // spec here, before it looks at a single argument.
    const byLong = new Map();
    const byShort = new Map();
    const declaredSpecs = [];
    for (const name of Object.keys(rawOptions)) {
      const spec = rawOptions[name];
      const type = spec && spec.type;
      if (PARSE_ARGS_OPTION_TYPES.indexOf(type) === -1) {
        throw parseArgsTypeError(
          'The "options.' + name + '.type" property must be (\'string|boolean\'). Received ' +
            (type === undefined
              ? "undefined"
              : "type " + typeof type + " ('" + String(type) + "')"),
          "ERR_INVALID_ARG_TYPE",
        );
      }
      // `declared` is the caller's own `short`, `lookup` is the one the
      // parser matches `-f` against. They differ when the name is a single
      // letter, and every message must use `declared`.
      const declared = spec.short;
      let lookup = declared;
      if (lookup === undefined && /^[a-zA-Z]$/.test(name)) lookup = name;
      if (lookup !== undefined) {
        if (typeof lookup !== "string" || lookup.length !== 1) {
          throw parseArgsTypeError(
            "The property 'options." + name + ".short' must be a single character. Received '" +
              String(lookup) + "'",
            "ERR_INVALID_ARG_VALUE",
          );
        }
        byShort.set(lookup, { name: name, spec: spec, short: declared });
      }
      byLong.set(name, { name: name, spec: spec, short: declared });
      declaredSpecs.push({ name: name, spec: spec, short: declared });
    }

    const values = {};
    const positionals = [];
    const tokens = [];
    let index = 0;
    let terminated = false;

    const store = (entry, value) => {
      if (entry.spec.multiple) {
        if (!hasOwn(values, entry.name)) values[name_of(entry)] = [];
        values[entry.name].push(value);
      } else {
        values[entry.name] = value;
      }
    };
    function name_of(entry) {
      return entry.name;
    }

    const unknownOption = (raw, lookalike) => {
      // Node points a numeric-looking short option at `--`, because that is
      // how the caller almost certainly meant it.
      const hint = /^-\d/.test(lookalike);
      return parseArgsTypeError(
        hint
          ? "Unknown option '" + raw + "'. To specify a positional argument starting with a " +
            "'-', place it at the end of the command after '--', as in '-- \"" + raw + "\""
          : "Unknown option '" + raw + "'",
        "ERR_PARSE_ARGS_UNKNOWN_OPTION",
      );
    };

    while (index < args.length) {
      const arg = String(args[index]);
      if (terminated) {
        positionals.push(arg);
        if (wantTokens) tokens.push({ kind: "positional", index: index, value: arg });
        index += 1;
        continue;
      }
      if (arg === "--") {
        terminated = true;
        if (wantTokens) tokens.push({ kind: "option-terminator", index: index });
        index += 1;
        continue;
      }
      if (arg === "-" || arg.charAt(0) !== "-") {
        positionals.push(arg);
        if (wantTokens) tokens.push({ kind: "positional", index: index, value: arg });
        index += 1;
        continue;
      }

      if (arg.charAt(1) === "-") {
        const body = arg.slice(2);
        const equals = body.indexOf("=");
        const name = equals === -1 ? body : body.slice(0, equals);
        const inline = equals === -1 ? null : body.slice(equals + 1);
        const entry = byLong.get(name) || byShort.get(name);
        if (!entry) {
          if (strict) throw unknownOption(arg, arg);
          values[name] = true;
          if (wantTokens) tokens.push({ kind: "option", name: name, rawName: arg, index: index });
          index += 1;
          continue;
        }
        if (entry.spec.type === "boolean") {
          if (inline !== null) {
            throw parseArgsTypeError(
              "Option '--" + name + "' does not take an argument",
              "ERR_PARSE_ARGS_INVALID_OPTION_VALUE",
            );
          }
          store(entry, true);
          if (wantTokens) {
            tokens.push({ kind: "option", name: entry.name, rawName: arg, index: index });
          }
          index += 1;
          continue;
        }
        if (inline !== null) {
          store(entry, inline);
          if (wantTokens) {
            tokens.push({
              kind: "option", name: entry.name, rawName: arg, index: index,
              value: inline, inlineValue: true,
            });
          }
          index += 1;
          continue;
        }
        if (index + 1 >= args.length) {
          throw parseArgsTypeError(
            "Option '" + parseArgsOptionSpelling(entry.name, entry.short) +
              " <value>' argument missing",
            "ERR_PARSE_ARGS_INVALID_OPTION_VALUE",
          );
        }
        const value = String(args[index + 1]);
        store(entry, value);
        if (wantTokens) {
          // `inlineValue: false`, not omitted: Node sets it explicitly on the
          // "value is the next argument" path, and the token is the *token*
          // surface an extension reads to tell `--f v` from `--f=v`.
          tokens.push({
            kind: "option", name: entry.name, rawName: arg, index: index,
            value: value, inlineValue: false,
          });
        }
        index += 2;
        continue;
      }

      // A short cluster. `-abc` is three flags when all three are booleans;
      // the first value-taking option ends the walk, and the rest of the
      // cluster is its value (`-f1` is `f: "1"`), or the next argument is.
      const cluster = arg.slice(1);
      let consumedNext = false;
      for (let offset = 0; offset < cluster.length; offset++) {
        const letter = cluster.charAt(offset);
        const entry = byShort.get(letter);
        if (!entry) {
          if (strict) throw unknownOption("-" + letter, "-" + letter);
          values[letter] = true;
          if (wantTokens) {
            tokens.push({ kind: "option", name: letter, rawName: "-" + letter, index: index });
          }
          continue;
        }
        if (entry.spec.type === "boolean") {
          store(entry, true);
          if (wantTokens) {
            tokens.push({ kind: "option", name: entry.name, rawName: "-" + letter, index: index });
          }
          continue;
        }
        if (offset + 1 < cluster.length) {
          const value = cluster.slice(offset + 1);
          store(entry, value);
          if (wantTokens) {
            tokens.push({
              kind: "option", name: entry.name, rawName: "-" + letter, index: index,
              value: value, inlineValue: true,
            });
          }
          break;
        }
        if (index + 1 >= args.length) {
          throw parseArgsTypeError(
            "Option '" + parseArgsOptionSpelling(entry.name, entry.short) +
              " <value>' argument missing",
            "ERR_PARSE_ARGS_INVALID_OPTION_VALUE",
          );
        }
        const value = String(args[index + 1]);
        store(entry, value);
        if (wantTokens) {
          tokens.push({
            kind: "option", name: entry.name, rawName: "-" + letter, index: index,
            value: value, inlineValue: false,
          });
        }
        consumedNext = true;
        break;
      }
      index += consumedNext ? 2 : 1;
    }

    // Defaults land last, in declaration order, and never overwrite an
    // argument the caller supplied.
    for (let i = 0; i < declaredSpecs.length; i++) {
      const entry = declaredSpecs[i];
      const fallback = entry.spec.default;
      if (fallback === undefined || hasOwn(values, entry.name)) continue;
      if (typeof fallback !== "string") {
        throw parseArgsTypeError(
          'The "options.' + entry.name + '.default" property must be of type string. Received ' +
            describeReceived(fallback),
          "ERR_INVALID_ARG_TYPE",
        );
      }
      values[entry.name] = entry.spec.multiple ? [fallback] : fallback;
    }

    if (!allowPositionals && positionals.length > 0) {
      throw parseArgsTypeError(
        "Unexpected argument '" + positionals[0] +
          "'. This command does not take positional arguments",
        "ERR_PARSE_ARGS_UNEXPECTED_POSITIONAL",
      );
    }

    const result = { values: values, positionals: positionals };
    if (wantTokens) result.tokens = tokens;
    return result;
  }

  // -------------------------------------------------------------------------
  // parseEnv — a port of Node's `lib/internal/util/parse_env.js`: trimmed
  // lines, `#` comments, an optional `export `, a `key=value` split on the
  // first `=`, and quoting that only a double-quoted value gets escapes for.
  // -------------------------------------------------------------------------

  function parseEnv(content) {
    if (typeof content !== "string") {
      throw parseArgsTypeError(
        'The "content" argument must be of type string. Received ' + describeReceived(content),
        "ERR_INVALID_ARG_TYPE",
      );
    }
    const result = {};
    const lines = content.split(/\r?\n/);
    for (let i = 0; i < lines.length; i++) {
      let line = lines[i].trim();
      if (line.length === 0 || line.charAt(0) === "#") continue;
      if (line.slice(0, 7) === "export ") line = line.slice(7).trim();
      const equals = line.indexOf("=");
      if (equals <= 0) continue;
      const key = line.slice(0, equals).trim();
      if (key.length === 0) continue;
      let value = line.slice(equals + 1).trim();
      const quote = value.charAt(0);
      if (quote === '"' || quote === "'" || quote === "`") {
        const close = value.indexOf(quote, 1);
        if (close !== -1) {
          value = value.slice(1, close);
          if (quote === '"') {
            value = value.replace(/\\([\\$`"ntr])/g, function (_match, escape) {
              if (escape === "n") return "\n";
              if (escape === "t") return "\t";
              if (escape === "r") return "\r";
              return escape;
            });
          }
        }
      } else {
        const hash = value.indexOf("#");
        if (hash !== -1) value = value.slice(0, hash).trim();
        else value = value.trim();
      }
      result[key] = value;
    }
    return result;
  }

  // -------------------------------------------------------------------------
  // diff — Node's own algorithm (a dynamic-programming shortest edit script
  // over UTF-16 code units), kept in JavaScript because its result is a list
  // of *lone surrogates* that the bridge cannot carry. See the section header.
  // -------------------------------------------------------------------------

  // -------------------------------------------------------------------------
  // diff — Node's `myersDiff`, ported
  //
  // The recorded contract is not "some edit script", it is *this* edit script:
  // `diff("abc", "abd")` is `[[0,"a"],[0,"b"],[1,"c"],[-1,"d"]]`, and a longest
  // common subsequence answers `[[0,"a"],[0,"b"],[1,"c"],[-1,"d"]]` too — but
  // `diff("kitten", "sitting")` is where the two part company, because Myers
  // takes the *first* diagonal that reaches the end of the edit graph and an
  // LCS table is free to prefer any of several. The algorithm is here rather
  // than in Rust for the reason the section header above records: each entry
  // carries one UTF-16 code unit, `diff("\u{1F600}", "\u{1F610}")` is
  // `"\uD83D"`, and the bridge maps a lone surrogate to U+FFFD.
  //
  // `actual === expected` short-circuits to `[]` before any work, which is
  // why `diff("a", "a")` is empty rather than a run of no-ops: Node compares
  // the arguments *before* it diffs them.
  // -------------------------------------------------------------------------

  const DIFF_DELETE = -1;
  const DIFF_NOP = 0;
  const DIFF_INSERT = 1;

  function diffValidate(value, name) {
    if (Array.isArray(value)) {
      for (let i = 0; i < value.length; i++) {
        if (typeof value[i] !== "string") {
          throw invalidArgType(name + "[" + i + "]", "string", value[i]);
        }
      }
      return value;
    }
    if (typeof value !== "string") throw invalidArgType(name, "string", value);
    return value;
  }

  // Node's `areLinesEqual` with `checkCommaDisparity` off, which is how
  // `util.diff` calls it — the comma-relaxed variant belongs to `assert`'s
  // own diff, where `"1, 2"` and `"1, 2,"` are the same line.
  function diffLinesEqual(a, b) {
    return a === b;
  }

  function myersDiff(actual, expected) {
    const actualLength = actual.length;
    const expectedLength = expected.length;
    const max = actualLength + expectedLength;
    if (max > 2147483647) {
      throw outOfRange("The value of \"myersDiff input size\" is out of range. It must be < 2^31. Received " + max);
    }
    const v = new Int32Array(2 * max + 1);
    const trace = [];
    for (let level = 0; level <= max; level++) {
      trace.push(v.slice());
      for (let diagonal = -level; diagonal <= level; diagonal += 2) {
        const offset = diagonal + max;
        const previousOffset = v[offset - 1];
        const nextOffset = v[offset + 1];
        let x =
          diagonal === -level || (diagonal !== level && previousOffset < nextOffset)
            ? nextOffset
            : previousOffset + 1;
        let y = x - diagonal;
        while (x < actualLength && y < expectedLength && diffLinesEqual(actual[x], expected[y])) {
          x++;
          y++;
        }
        v[offset] = x;
        if (x >= actualLength && y >= expectedLength) {
          return diffBacktrack(trace, actual, expected);
        }
      }
    }
    // Unreachable: level `max` always reaches the end, because at that point
    // the whole of `actual` has been consumed. Node's copy falls off the end
    // of the loop and returns `undefined` for the same reason.
    return undefined;
  }

  function diffBacktrack(trace, actual, expected) {
    const actualLength = actual.length;
    const expectedLength = expected.length;
    const max = actualLength + expectedLength;
    let x = actualLength;
    let y = expectedLength;
    const result = [];
    for (let level = trace.length - 1; level >= 0; level--) {
      const v = trace[level];
      const diagonal = x - y;
      const offset = diagonal + max;
      const previousDiagonal =
        diagonal === -level || (diagonal !== level && v[offset - 1] < v[offset + 1])
          ? diagonal + 1
          : diagonal - 1;
      const previousX = v[previousDiagonal + max];
      const previousY = previousX - previousDiagonal;
      while (x > previousX && y > previousY) {
        result.push([DIFF_NOP, actual[x - 1]]);
        x--;
        y--;
      }
      if (level > 0) {
        if (x > previousX) result.push([DIFF_INSERT, actual[--x]]);
        else result.push([DIFF_DELETE, expected[--y]]);
      }
    }
    result.reverse();
    return result;
  }

  function diff(actual, expected) {
    if (actual === expected) return [];
    const left = diffValidate(actual, "actual");
    const right = diffValidate(expected, "expected");
    return myersDiff(left, right);
  }

  // -------------------------------------------------------------------------
  // `convertProcessSignalToExitCode`
  //
  // The table is Rust's (`util.params.signals`): 31 names with this platform's
  // number for each, in the order `Object.keys(os.constants.signals)` yields,
  // which is the order `validateOneOf` prints them in. The addition is POSIX:
  // a process killed by signal N reports 128 + N, so `SIGINT` is 130.
  //
  // The *check* is here and not in Rust because the error names the received
  // value: `Received 'SIGPOLL'` for a string, `Received 9` for a number,
  // `Received null`, `Received undefined`. Those are four different renderings
  // of four different types, and JSON has already collapsed them by the time
  // an op sees the argument — `9` and `"9"` are the same two bytes.
  // -------------------------------------------------------------------------

  const SIGNAL_NUMBERS = new Map();
  for (const entry of __pi_util_params.signals) SIGNAL_NUMBERS.set(entry[0], entry[1]);
  const SIGNAL_NAMES = __pi_util_params.signals
    .map((entry) => "'" + entry[0] + "'")
    .join(", ");

  function convertProcessSignalToExitCode(signalCode) {
    if (typeof signalCode === "string" && SIGNAL_NUMBERS.has(signalCode)) {
      return 128 + SIGNAL_NUMBERS.get(signalCode);
    }
    const error = new TypeError(
      "The argument 'signalCode' must be one of: " + SIGNAL_NAMES + ". Received " + inspect(signalCode),
    );
    error.code = "ERR_INVALID_ARG_VALUE";
    throw error;
  }

  // -------------------------------------------------------------------------
  // `_errnoException` / `_exceptionWithHostPort`
  //
  // Both are a lookup in the errno table plus a message template, and both
  // the `code` and the message are decided in Rust (`util.errnoException`,
  // `util.hostPortException`). What stays here is the `Error` itself: a
  // JSON argument cannot carry an `Error`, so the object is built here and
  // the *fields* come across the bridge.
  //
  // Two details the recording pins, both of which are why the message
  // template is Rust's rather than a `+` chain here:
  //
  // * An errno the table does not hold yields the code
  //   `Unknown system error -9999`, and that string is also the message's
  //   middle — so an unrecognised errno is still a readable error rather
  //   than `undefined`.
  // * `_exceptionWithHostPort` appends `:port` only when the port is
  //   **positive**. `port: 0` renders exactly like no port at all, which is
  //   why `listen EADDRINUSE ::` is Node's answer for a wildcard address.
  // -------------------------------------------------------------------------

  function errnoError(fields, hasPort, port) {
    const error = new Error(fields[3]);
    error.errno = fields[0];
    error.code = fields[1];
    error.syscall = fields[2];
    if (hasPort) error.port = port;
    return error;
  }

  function _errnoException(err, syscall, original) {
    if (typeof err !== "number") {
      const error = new TypeError(
        'The "err" argument must be of type number. Received ' + describeReceived(err),
      );
      error.code = "ERR_INVALID_ARG_TYPE";
      throw error;
    }
    if (!Number.isInteger(err) || err >= 0) {
      const error = new RangeError(
        'The value of "err" is out of range. It must be a negative integer. Received ' + err,
      );
      error.code = "ERR_OUT_OF_RANGE";
      throw error;
    }
    const fields = __pi_node_call("util.errnoException", {
      errno: err,
      syscall: syscall,
      original: original,
    });
    return errnoError(fields, false, 0);
  }

  function _exceptionWithHostPort(err, syscall, address, port) {
    if (typeof err !== "number") {
      const error = new TypeError(
        'The "err" argument must be of type number. Received ' + describeReceived(err),
      );
      error.code = "ERR_INVALID_ARG_TYPE";
      throw error;
    }
    if (!Number.isInteger(err) || err >= 0) {
      const error = new RangeError(
        'The value of "err" is out of range. It must be a negative integer. Received ' + err,
      );
      error.code = "ERR_OUT_OF_RANGE";
      throw error;
    }
    const fields = __pi_node_call("util.hostPortException", {
      errno: err,
      syscall: syscall,
      address: address,
      port: port,
    });
    // `port` is only set when Node's `if (port)` would have set it, which
    // is the same test the message's `:port` suffix used — so the field and
    // the rendering cannot disagree.
    return errnoError(fields, !!fields[4], fields[4]);
  }

  // -------------------------------------------------------------------------
  // `MIMEParams` / `MIMEType`
  //
  // The *grammar* is Rust's: `util.mimeParse` runs Node's
  // `parseTypeAndSubtype` and `MIMEParams`' `#parse` in one pass, and the two
  // character classes the scanner leans on are `regex`-compiled. The
  // `MIMEParams` object is a fragment because `params` is a live `Map` the
  // caller mutates and reads back — `m.params.set("a", "1")` then
  // `String(m)` has to see the new value, and a `Map` is not JSON. So the
  // split is: every decision about a *string* is made in Rust, and the
  // mutable container around it is this class.
  //
  // Node defers the parameter parse until the first read (`#processed`), so
  // `new MIMEType(<a very long string>)` does no work when nobody looks at
  // the parameters. The same laziness is here, one line later than Node's:
  // the parse op is not called until `#parse()` runs.
  // -------------------------------------------------------------------------

  const MIME_SYNTAX = (production, source, index) => {
    const error = new TypeError(
      'The MIME syntax for a ' + production + ' in "' + source + '" is invalid' +
        (index !== -1 ? " at " + index : ""),
    );
    error.code = "ERR_INVALID_MIME_SYNTAX";
    return error;
  };

  class MIMEParams {
    constructor() {
      this.__data = new Map();
      // The unparsed remainder of a `MIMEType`'s string. `null` for a
      // standalone `MIMEParams`, which is already its final state.
      this.__pending = null;
    }

    // The one place the parse is triggered. Node calls it at the top of
    // every accessor; so does this, and it is idempotent because the op is
    // only reached while `__pending` is non-null.
    __parse() {
      if (this.__pending === null) return;
      const source = this.__pending;
      this.__pending = null;
      // The op cannot fail: Node's `#parse` *sanitises* the parameter list
      // rather than validating it, so a malformed name or value is dropped
      // instead of thrown. That asymmetry is why `new MIMEType("a/b;;")`
      // constructs while `params.set("", "1")` throws.
      for (const entry of __pi_node_call("util.mimeParams", { text: source })) {
        if (!this.__data.has(entry[0])) this.__data.set(entry[0], entry[1]);
      }
    }

    delete(name) {
      this.__parse();
      return this.__data.delete(name);
    }

    get(name) {
      this.__parse();
      return this.__data.has(name) ? this.__data.get(name) : null;
    }

    has(name) {
      this.__parse();
      return this.__data.has(name);
    }

    set(name, value) {
      this.__parse();
      // `name = \`${name}\`` first: Node stringifies both arguments, so
      // `set(null, 1)` stores under the key `"null"`, and it does that
      // *before* validating — a Symbol throws on stringification, which is
      // the one value the recording cannot express and so does not test.
      name = String(name);
      value = String(value);
      const invalidName = __pi_node_call("util.mimeToken", { text: name });
      if (name.length === 0 || invalidName !== null) {
        throw MIME_SYNTAX("parameter name", name, invalidName === null ? 0 : invalidName);
      }
      const invalidValue = __pi_node_call("util.mimeQuoted", { text: value });
      if (invalidValue !== null) {
        throw MIME_SYNTAX("parameter value", value, invalidValue);
      }
      this.__data.set(name, value);
    }

    *entries() {
      this.__parse();
      yield* this.__data.entries();
    }

    *keys() {
      this.__parse();
      yield* this.__data.keys();
    }

    *values() {
      this.__parse();
      yield* this.__data.values();
    }

    get size() {
      this.__parse();
      return this.__data.size;
    }

    toString() {
      this.__parse();
      const parts = [];
      for (const [name, value] of this.__data) {
        parts.push(name + "=" + __pi_node_call("util.mimeEncode", { value: value }));
      }
      return parts.join(";");
    }

    toJSON() {
      return this.toString();
    }
  }

  // `Symbol.iterator` is `entries`, exactly as Node's
  // `ObjectDefineProperty(MIMEParams.prototype, SymbolIterator, …)` sets it:
  // a `MIMEParams` is destructurable as `const [[k, v]] = params` and
  // `Object.fromEntries(params)` accepts it.
  MIMEParams.prototype[Symbol.iterator] = MIMEParams.prototype.entries;

  class MIMEType {
    constructor(string) {
      string = String(string);
      const parsed = __pi_node_call("util.mimeParse", { text: string });
      if (!parsed.ok) {
        throw MIME_SYNTAX(parsed.reason[0], parsed.reason[1], parsed.reason[2]);
      }
      this.__type = parsed.value[0];
      this.__subtype = parsed.value[1];
      // The parameters parse lazily, exactly as Node defers it: the
      // remainder is carried unparsed and `MIMEParams` reads it on first use.
      this.__parameters = new MIMEParams();
      this.__parameters.__pending = parsed.value[2];
    }

    get type() {
      return this.__type;
    }

    set type(value) {
      value = String(value);
      const invalid = __pi_node_call("util.mimeToken", { text: value });
      if (value.length === 0 || invalid !== null) {
        throw MIME_SYNTAX("type", value, invalid === null ? 0 : invalid);
      }
      this.__type = __pi_node_call("util.asciiLower", { text: value });
    }

    get subtype() {
      return this.__subtype;
    }

    set subtype(value) {
      value = String(value);
      const invalid = __pi_node_call("util.mimeToken", { text: value });
      if (value.length === 0 || invalid !== null) {
        throw MIME_SYNTAX("subtype", value, invalid === null ? 0 : invalid);
      }
      this.__subtype = __pi_node_call("util.asciiLower", { text: value });
    }

    get essence() {
      return this.__type + "/" + this.__subtype;
    }

    get params() {
      return this.__parameters;
    }

    toString() {
      const params = this.__parameters.toString();
      return this.essence + (params.length ? ";" + params : "");
    }

    toJSON() {
      return this.toString();
    }
  }

  // `toJSON` is `toString` on both classes, so `JSON.stringify(new
  // MIMEType("a/b;c=d"))` is `"a/b;c=d"` rather than an object dump of the
  // private fields. Node sets it with a descriptor that shadows nothing and
  // is enumerable-by-omission; a plain assignment is the same observable
  // result and is not a `toJSON` extension point any code here overrides.
  MIMEType.prototype.toJSON = MIMEType.prototype.toString;

  // -------------------------------------------------------------------------
  // `getCallSites`
  //
  // The one export here with no Rust at all, and the reason is the engine.
  // Node's returns V8 `CallSite` objects, which are live handles onto a
  // frame: `site.getFunction()` resolves the function, `site.isToplevel()`
  // walks the scope chain. QuickJS's `Error.prepareStackTrace` hands the
  // fragment plain values, so this is a transcription of the *shape* —
  // `{ functionName, scriptId, scriptName, lineNumber, columnNumber, column }`
  // — over the frames QuickJS reports, and not the objects themselves.
  //
  // What that costs is stated rather than hidden: `scriptId` is a
  // monotonically-assigned id rather than V8's, because QuickJS does not
  // expose one; `scriptName` is the file the frame names, and a frame with
  // no file gets `""` where Node writes `<anonymous>`. Extensions reach for
  // `getCallSites` to attribute a crash to a function, which both answers.
  //
  // The argument contract is Node's exactly, including the swap where
  // `getCallSites({…})` treats a leading object as the *options* and
  // restores the default depth of 10 — the form `process.setSourceMapsEnabled`
  // passes, so getting it wrong is a silent behaviour change.
  // -------------------------------------------------------------------------

  let nextScriptId = 0;
  const scriptIds = new Map();

  function scriptIdFor(name) {
    let id = scriptIds.get(name);
    if (id === undefined) {
      id = nextScriptId;
      nextScriptId += 1;
      scriptIds.set(name, id);
    }
    return id;
  }

  const STACK_FRAME = /^\s*at (?:(.*?) \()?(.+?):(\d+):(\d+)\)?\s*$/;

  function getCallSites(frameCount, options) {
    let count = frameCount;
    let opts = options;
    if (opts === undefined) {
      if (typeof count === "object" && count !== null) {
        opts = count;
        count = 10;
      } else {
        opts = {};
      }
    } else if (typeof opts !== "object" || opts === null) {
      const error = new TypeError(
        'The "options" argument must be of type object. Received ' + describeReceived(opts),
      );
      error.code = "ERR_INVALID_ARG_TYPE";
      throw error;
    }
    if (count === undefined) count = 10;
    if (typeof count !== "number" || !Number.isInteger(count) || count < 1 || count > 200) {
      const error = new TypeError(
        'The "frameCount" argument must be an integer between 1 and 200. Received ' +
          inspect(count),
      );
      error.code = "ERR_INVALID_ARG_TYPE";
      throw error;
    }
    void opts;

    const error = new Error();
    const text = typeof error.stack === "string" ? error.stack : "";
    const sites = [];
    // The first line is `"Error"`; the frames start on the second.
    for (const line of text.split("\n").slice(1)) {
      const matched = STACK_FRAME.exec(line);
      if (!matched) continue;
      const [, functionName, scriptName, lineNumber, columnNumber] = matched;
      sites.push({
        functionName: functionName || "",
        scriptId: String(scriptIdFor(scriptName)),
        scriptName: scriptName,
        lineNumber: Number(lineNumber),
        columnNumber: Number(columnNumber),
        column: Number(columnNumber),
      });
      if (sites.length === count) break;
    }
    return sites;
  }

  // -------------------------------------------------------------------------
  // `setTraceSigInt`
  //
  // A no-op here, and deliberately so rather than absent. Node's installs a
  // handler that lets a `SIGINT` be traced instead of killing the process, so
  // an extension that calls it does not want the default. The extension host
  // *is* the process: the TUI owns the terminal, and a `SIGINT` in a PTY is
  // the TUI's exit path, not a debugger's. There is nothing to trace and no
  // handler to steal, so the call answers `undefined` and the extension's own
  // state machine continues — which is the observable contract.
  // -------------------------------------------------------------------------

  function setTraceSigInt() {
    return undefined;
  }

  // -------------------------------------------------------------------------
  // `aborted` / `transferableAbortController` / `transferableAbortSignal`
  //
  // These three are the `AbortSignal` plumbing, and the signal is a live
  // object with an event target: `aborted(signal)` must resolve when the
  // *caller's* signal fires, and only the signal's own listeners know that.
  // So these stay in the fragment, over the `AbortController` the host
  // installs globally.
  //
  // `aborted` is the one with a contract worth stating: it is `async`, so both
  // of its argument errors arrive as a **rejected promise**, not a throw. An
  // extension that writes `util.aborted(bad)` and catches synchronously has a
  // bug, and matching Node means the bug reproduces.
  // -------------------------------------------------------------------------

  function aborted(signal, resource) {
    if (!(signal instanceof AbortSignal) || typeof resource !== "object" || resource === null) {
      return Promise.reject(abortedArgumentError(signal, resource));
    }
    if (signal.aborted) return Promise.resolve();
    return new Promise((resolve) => {
      signal.addEventListener("abort", resolve, { once: true });
    });
  }

  function abortedArgumentError(signal, resource) {
    const bad = !(signal instanceof AbortSignal) ? signal : resource;
    const name = bad === signal ? "signal" : "resource";
    const expected = bad === signal ? "AbortSignal" : "Object";
    const error = new TypeError(
      'The "' + name + '" argument must be an instance of ' + expected + ". Received " +
        describeReceived(bad),
    );
    error.code = "ERR_INVALID_ARG_TYPE";
    return error;
  }

  function transferableAbortSignal(signal) {
    if (!(signal instanceof AbortSignal)) {
      const error = new TypeError(
        'The "signal" argument must be an instance of AbortSignal. Received ' +
          describeReceived(signal),
      );
      error.code = "ERR_INVALID_ARG_TYPE";
      throw error;
    }
    return signal;
  }

  function transferableAbortController() {
    return new AbortController();
  }

  // Node's export list verbatim, in Node's own `Object.keys` order, which is
  // the order `util.js` assembles the object in. `Rust`'s
  // `runtime::builtins::util::EXPORTS` asserts the same 34 names against
  // `tests/fixtures/util_node_exports.json`, so the two cannot drift and a
  // name that is declared but not defined is a boot error rather than a
  // runtime `undefined`.
  //
  // Two of these look like typos and are not: `MIMEParams` is Node's name for
  // the parameter list (it is not `MIMEPars`), and the leading underscores on
  // `_errnoException`, `_exceptionWithHostPort` and `_extend` are Node's own
  // spelling of its internal-but-exported API.
  const mod = {
    MIMEParams: MIMEParams,
    MIMEType: MIMEType,
    TextDecoder: TextDecoder,
    TextEncoder: TextEncoder,
    _errnoException: _errnoException,
    _exceptionWithHostPort: _exceptionWithHostPort,
    _extend: (origin, add) => Object.assign(origin, add || {}),
    aborted: aborted,
    callbackify: callbackify,
    convertProcessSignalToExitCode: convertProcessSignalToExitCode,
    debug: debuglog,
    debuglog: debuglog,
    deprecate: deprecate,
    diff: diff,
    format: format,
    formatWithOptions: formatWithOptions,
    getCallSites: getCallSites,
    getSystemErrorMap: getSystemErrorMap,
    getSystemErrorMessage: getSystemErrorMessage,
    getSystemErrorName: getSystemErrorName,
    inherits: inherits,
    inspect: inspect,
    isArray: Array.isArray,
    isDeepStrictEqual: isDeepStrictEqual,
    parseArgs: parseArgs,
    parseEnv: parseEnv,
    promisify: promisify,
    setTraceSigInt: setTraceSigInt,
    stripVTControlCharacters: stripVTControlCharacters,
    styleText: styleText,
    toUSVString: toUSVString,
    transferableAbortController: transferableAbortController,
    transferableAbortSignal: transferableAbortSignal,
    types: types,
  };
  mod.default = mod;
  // Deliberately not frozen — see the note above `globalThis.__pi_virtual_modules`.
  return mod;
})();

// `TextEncoder` / `TextDecoder` are globals on Node; install them from this
// module when the engine has no native implementation (QuickJS does not).
if (typeof globalThis.TextEncoder === "undefined") globalThis.TextEncoder = __pi_util_module.TextEncoder;
if (typeof globalThis.TextDecoder === "undefined") globalThis.TextDecoder = __pi_util_module.TextDecoder;

// `console` is a global in every JavaScript runtime, and upstream loads
// extensions through jiti in Node, so an extension may call it without
// importing anything. Without it, `console.error(e)` inside a `catch` throws
// `ReferenceError: console is not defined`, so the handler destroys the
// diagnostic it was written to report.
//
// Output goes to `host_log`, the same sink `util.debuglog` uses,
// so extension output lands in the host's `pi_extension` tracing stream rather
// than on the process stdout the TUI owns.
//
// Deliberately absent: `table`, `count`, `time` / `timeEnd` / `timeLog` /
// `timeStamp`, `profile` / `profileEnd`, `context`. Measured across both
// corpora, every such call site is in a vendored library's tests or
// benchmarks. Calling one throws `TypeError`, which is the standing
// "宁可响，不可静默" failure mode, rather than a no-op that would read like a
// working feature.
if (typeof globalThis.console === "undefined") {
  // `console.log` applies the same `%s` / `%d` substitution as
  // `util.format`, and `assert` renders its detail the same way. The two
  // were separate lookups here and only one of them existed, so every
  // `console.log("%s", x)` in an extension threw `ReferenceError:
  // __pi_console_format is not defined` instead of printing.
  const __pi_console_inspect = __pi_util_module.inspect;
  const __pi_console_format = __pi_util_module.format;
  let __pi_console_indent = "";

  function __pi_console_emit(level, args) {
    // No host means no sink (a bare `load_pure` in a test harness); the call
    // is still accepted, because a missing log target is not the extension's
    // error to raise.
    if (typeof globalThis.host_log !== "function") return;
    globalThis.host_log(level, __pi_console_indent + __pi_console_format(...args));
  }

  function __pi_console_group(args) {
    __pi_console_emit("info", args);
    __pi_console_indent += "  ";
  }

  function __pi_console_group_end() {
    if (__pi_console_indent.length >= 2) __pi_console_indent = __pi_console_indent.slice(2);
  }

  class Console {
    log(...args) { __pi_console_emit("info", args); }
    info(...args) { __pi_console_emit("info", args); }
    debug(...args) { __pi_console_emit("debug", args); }
    warn(...args) { __pi_console_emit("warn", args); }
    error(...args) { __pi_console_emit("error", args); }
    // Node's `trace` writes the stack it was called from. The call site is
    // not recoverable from inside this function, so the error argument is
    // rendered the same way `log` would; the level is the part a reader
    // actually branches on.
    trace(...args) { __pi_console_emit("trace", args); }
    // `dir` inspects; `log` stringifies. On a plain object the two agree, and
    // they diverge on exactly the values that matter when reading a dump.
    dir(value, options) {
      if (typeof globalThis.host_log !== "function") return;
      globalThis.host_log("info", __pi_console_indent + __pi_console_inspect(value, options));
    }
    assert(condition, ...args) {
      if (condition) return;
      const detail = args.length > 0 ? " " + __pi_console_format(...args) : "";
      __pi_console_emit("error", ["Assertion failed:" + detail]);
    }
    // `groupCollapsed` only collapses on a TTY; with the host owning stdout
    // there is no TTY to collapse on, so it is `group`.
    group(...args) { __pi_console_group(args); }
    groupCollapsed(...args) { __pi_console_group(args); }
    groupEnd() { __pi_console_group_end(); }
  }

  globalThis.console = new Console();
  globalThis.console.Console = Console;
}

// ===========================================================================
// Web platform globals — `btoa` / `atob`.
//
// Nothing to do. quickjs-ng installs both on the global object
// (`js_base64_funcs` in its `quickjs.c`, wired by `JS_AddIntrinsicAToB`),
// and this file used to shadow them with a hand-written pair because — at
// the time, against rquickjs 0.12 — the engine's were lenient where Node is
// not. That is no longer true, and the shadowing was worse than the problem
// it solved: it rejected `atob("aGVsbG8")` and `atob("YQ")`, which Node
// v24.16.0 answers with `"hello"` and `"a"`, because a length that is not a
// multiple of four is *not* an error in the forgiving-base64 decode both
// sides are specified against.
//
// What the engine actually does, verified against its `quickjs.c` and then
// against Node:
//
//   * `btoa` rejects a code point above 0xFF with a DOMException named
//     `InvalidCharacterError` — Node's class, Node's error name.
//   * `atob` runs `b64_decode`, which skips ASCII whitespace (tab, LF,
//     FF, CR and space), stops at the
//     first character outside `[A-Za-z0-9+/]`, accepts an unpadded
//     tail of two or three characters, and rejects a *mismatched* pad
//     (`"YQ="` is an error, `"YQ=="` and `"YQ"` are not).
//
// The remaining difference is the message text, which is OpenSSL-era prose
// on our side and `"Invalid character"` in Node; `tests/web_globals.rs`
// asserts the error *name*, which is the thing callers branch on.

globalThis.__pi_virtual_modules["node:util"] = __pi_util_module;
globalThis.__pi_virtual_modules["util"] = __pi_util_module;
