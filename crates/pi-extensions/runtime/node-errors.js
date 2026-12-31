  // -- Node's error renderers -------------------------------------------------
  //
  // `include_str!`d into every Rust-owned install script that validates a
  // caller's argument, so each one reports a bad value the way Node's
  // validators do. The prose is not decoration: extensions match on
  // `err.code` and on the message, and an error that names a different
  // argument or renders the received value differently is a behaviour
  // change. Written against v24.16.0 and checked by the differential
  // probes, which record the same rows from Node.
  //
  // The fragment is spliced *inside* each script's IIFE, so it defines no
  // globals: two install scripts may both carry it without colliding.

  /// `util.inspect`'s rendering of a primitive, which is what
  /// `ERR_INVALID_ARG_VALUE` and `ERR_OUT_OF_RANGE` print.
  function inspectValue(value) {
    if (typeof value === "string") {
      let quote = "'";
      if (value.indexOf("'") !== -1) {
        quote = value.indexOf('"') === -1 ? '"' : value.indexOf("`") === -1 ? "`" : "'";
      }
      const body = value
        .replace(/\\/g, "\\\\")
        .replace(/\n/g, "\\n")
        .replace(/\r/g, "\\r")
        .replace(/\t/g, "\\t")
        .split(quote)
        .join("\\" + quote);
      return quote + body + quote;
    }
    if (typeof value === "symbol") return value.toString();
    if (typeof value === "bigint") return String(value) + "n";
    return String(value);
  }

  /// `determineSpecificType`'s rendering, the `Received …` half of
  /// `ERR_INVALID_ARG_TYPE`: `type string ('5')`, `undefined`, `null`, or
  /// the class name for an object.
  function describe(value) {
    if (value === null) return "null";
    const type = typeof value;
    if (type === "undefined") return "undefined";
    if (type === "function") return value.name ? "function " + value.name : "function ";
    if (type === "object") {
      const name = value.constructor && value.constructor.name;
      return name ? "an instance of " + name : "an instance of Object";
    }
    return "type " + type + " (" + inspectValue(value) + ")";
  }

  /// A number as `ERR_OUT_OF_RANGE` prints it: digit separators once the
  /// value is an integer above 2^32, exactly where Node's
  /// `addNumericalSeparator` starts grouping. Below that, and for every
  /// non-integer, `String(value)` is what Node prints.
  function numberText(value) {
    if (!Number.isInteger(value) || Math.abs(value) <= 4294967296) return String(value);
    const negative = value < 0;
    const digits = String(Math.abs(value));
    return (negative ? "-" : "") + digits.replace(/\B(?=(\d{3})+(?!\d))/g, "_");
  }

  function errorWith(ctor, message, code) {
    const error = new ctor(message);
    if (code !== undefined) error.code = code;
    return error;
  }

  function invalidArgType(message) {
    return errorWith(TypeError, message, "ERR_INVALID_ARG_TYPE");
  }

  function invalidArgValue(name, value, reason) {
    const kind = name.indexOf(".") === -1 ? "argument" : "property";
    return errorWith(
      TypeError,
      "The " + kind + " '" + name + "' " + reason + ". Received " + inspectValue(value),
      "ERR_INVALID_ARG_VALUE",
    );
  }

  function outOfRange(message) {
    return errorWith(RangeError, message, "ERR_OUT_OF_RANGE");
  }

  function unknownEncoding(encoding) {
    return errorWith(TypeError, "Unknown encoding: " + encoding, "ERR_UNKNOWN_ENCODING");
  }
