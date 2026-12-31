// `typebox/compile` — the pre-compiled validator TypeBox hands out.
//
// # What it is
//
// `Compile(schema)` returns a validator that has already digested the schema,
// so the repeated `Check` calls a hot path makes do not re-read it. Upstream
// builds a JavaScript closure over the schema; here the compilation happens in
// the `jsonschema` crate, and what this module can amortise is the *crossing*:
// the schema is carried once, in the closure, and every `Check` sends only the
// value.
//
// That is why this module is not merely `typebox/value` with a different name.
// `typebox/value`'s `Check(schema, value)` re-serialises the schema on every
// call because it has nowhere to keep it; a compiled validator keeps it on
// this side, which is the expensive half.
//
// # Divergences
//
//   * The compiled object carries `Check` and `Errors` only. Upstream's also
//     carries `Decode` / `Convert` / `Default` / `Clean` / `Code`, which this
//     host does not implement anywhere (see `typebox/value`'s row in
//     docs/NODE_BUILTINS.md) — absent rather than wrong.
//   * Compilation errors surface on the first `Check`, not at `Compile`:
//     `Compile` cannot report one synchronously without a host round trip, and
//     a validator whose schema is invalid fails every check the same way. The
//     error the caller sees is the host's, naming the schema problem.
//
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// A real ES module, like `typebox/value` and for the same reason: it is
// answered from the *stub* position, so a `typebox` package on disk that ships
// its own `compile` subpath keeps it.
// ---------------------------------------------------------------------------

/** One host op, unwrapped — same convention as `typebox/value`. */
function call(op, args) {
  if (typeof globalThis.__pi_node_call === "function") {
    return globalThis.__pi_node_call(op, args);
  }
  const raw = globalThis.host_node_call(op, JSON.stringify(args || {}));
  const envelope = typeof raw === "string" ? JSON.parse(raw) : raw;
  if (envelope && envelope.ok === true) return envelope.value;
  const error = new Error(
    envelope && envelope.message ? envelope.message : "the pi extension host refused " + op,
  );
  if (envelope && envelope.code) error.code = envelope.code;
  throw error;
}

/**
 * `Compile(schema)` — a validator bound to one schema.
 *
 * The schema is captured here and travels with every call, which is the
 * whole difference from `typebox/value`: the caller stops repeating it, and
 * the value is the only thing on the wire.
 */
function Compile(schema) {
  const bound = schema;
  const validator = {
    Check: function Check(value) {
      return call("schema.validate", { schema: bound, value: value }).valid === true;
    },
    Errors: function Errors(value) {
      const answer = call("schema.validate", { schema: bound, value: value });
      return Array.isArray(answer.errors) ? answer.errors.slice() : [];
    },
  };
  return Object.freeze(validator);
}

export { Compile };
