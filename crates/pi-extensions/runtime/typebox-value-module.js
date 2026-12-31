// `typebox/value` — the runtime half of TypeBox.
//
// # Why this exists at all
//
// `typebox` (the schema builder) is a virtual module here; `typebox/value` is
// the *validator* half of the same package, and an extension that declares a
// tool with `Type.Object(...)` almost always imports it to check data against
// that schema at run time. Until this landed, `typebox/value` fell through to
// the missing-package stub: the imports linked (the stub answers every name),
// and the first `Check(...)` call threw "not implemented". Five of the
// twenty-two installed packages in the local corpus — `pi-mcp-adapter`,
// `pi-typesafe`, `@juinsharp/rpiv-todo` and friends — were in exactly that
// state: loaded, then dead on first use.
//
// # What it is backed by
//
// One host op (`schema.validate`) over the `jsonschema` crate. That crate was
// already a workspace dependency — declared and, until now, unused — so the
// dialect is a library's rather than a subset invented here, and TypeBox's
// output is well within it: `Type.Object` / `Type.String` / `Type.Enum` /
// `Type.Union` all emit plain JSON Schema.
//
// # Divergences
//
//   * `Value.Convert` is implemented for the schema kinds the corpus builds
//     (`Object` / `Array` / `String` / `Number` / `Integer` / `Boolean` /
//     `Null` / `Literal` / `Union` / `Date`), because the call site uses its
//     result (`pi-dynamic-workflows/dist/agent.js:64` feeds the converted
//     value onward). A schema kind outside that list is returned unchanged
//     rather than guessed at.
//   * `Value.Default` / `Value.Clean` / `Value.Decode` are implemented for
//     the same schema kinds `Convert` covers — inserting declared defaults,
//     dropping what the schema does not describe, and composing the two with
//     the conversion in the order TypeBox documents. A schema kind outside
//     that list is returned unchanged rather than guessed at.
//   * `Errors` answers an **array** of `{instancePath, message}` objects. The
//     TypeBox shape carries more (`schema`, `path`, `value`, `type`), and the
//     two members here are the two the callers in the corpus read. An array
//     is iterable and indexable, so `for (const error of Errors(...))` works
//     the way it does upstream.
//
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// A real ES module, not a virtual-module installer: the loader answers this
// body *only* when no `typebox` package on disk provides the subpath (the same
// place the thrower stub would have gone). A package that ships its own
// `typebox/value` therefore keeps it — which is the precedence an installed
// dependency deserves, and what `tests/package_imports.rs` asserts.
// ---------------------------------------------------------------------------

/**
 * One host op, unwrapped.
 *
 * `host_node_call` answers a `{ok, value}` / `{ok: false, code, message}`
 * envelope as a string; the prelude's `__pi_node_call` already does this
 * unwrapping, and it is preferred when present because a second
 * implementation of the same convention is a second place for it to drift.
 * The fallback exists because the install order of "the prelude" and "the
 * virtual modules" is the host's business, not this file's.
 */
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
 * The validator's answer for one schema/value pair.
 *
 * `schema` crosses as a live JavaScript object and is compiled host-side on
 * every call. That is the honest cost of not caching: this side cannot
 * invalidate a host-side entry when the caller mutates the schema it passed
 * (TypeBox schemas are plain mutable objects). `typebox/compile` is where
 * that cost is amortised — its `Compile(schema)` closes over the schema and
 * pays once.
 */
function validate(schema, value) {
  return call("schema.validate", { schema: schema, value: value });
}

/** `Value.Check(schema, value)` — the boolean every caller branches on. */
function Check(schema, value) {
  return validate(schema, value).valid === true;
}

/** `Value.Errors(schema, value)` — the failures, as an iterable array. */
function Errors(schema, value) {
  const answer = validate(schema, value);
  return Array.isArray(answer.errors) ? answer.errors.slice() : [];
}

// -- Convert ---------------------------------------------------------------
//
// TypeBox's `Value.Convert(T, value)` moves a value *toward* the schema
// without validating it: `"1"` becomes `1` under `Type.Number()`, `1`
// becomes `"1"` under `Type.String()`, a lone element becomes a one-element
// array under `Type.Array(...)`. That is the whole algorithm, and it is
// pure JavaScript over the schema object — no host round trip, because
// nothing here needs a validator.
//
// Only the kinds named in the module docs are handled. Anything else — a
// `$ref`, a `Type.TemplateLiteral`, a schema this host has never seen —
// comes back untouched, which is the honest answer for a shape whose
// conversion rules are not implemented: `Check` still reports the truth
// about the result.

/** The `type` a schema names, following `anyOf` to its first branch. */
function schemaType(schema) {
  if (schema === null || typeof schema !== "object") return undefined;
  if (typeof schema.type === "string") return schema.type;
  if (Array.isArray(schema.type) && schema.type.length === 1) return schema.type[0];
  if (Array.isArray(schema.anyOf) && schema.anyOf.length > 0) {
    return schemaType(schema.anyOf[0]);
  }
  if (schema.const !== undefined) return "literal";
  if (Array.isArray(schema.enum) && schema.enum.length > 0) return "literal";
  return undefined;
}

function convertToType(schema, value) {
  const type = schemaType(schema);
  switch (type) {
    case "object": {
      if (value === null || typeof value !== "object" || Array.isArray(value)) return value;
      const properties =
        schema.properties !== null && typeof schema.properties === "object"
          ? schema.properties
          : {};
      const out = {};
      for (const key of Object.keys(value)) {
        out[key] =
          properties[key] === undefined ? value[key] : convertToType(properties[key], value[key]);
      }
      return out;
    }
    case "array": {
      const items = schema.items;
      const list = Array.isArray(value) ? value : [value];
      return items === undefined
        ? list
        : list.map((entry) => convertToType(items, entry));
    }
    case "string": {
      if (typeof value === "string") return value;
      if (typeof value === "number" || typeof value === "boolean") return String(value);
      if (value instanceof Date) return value.toISOString();
      return value;
    }
    case "number":
    case "integer": {
      if (typeof value === "number") return value;
      if (typeof value === "boolean") return value ? 1 : 0;
      if (typeof value === "string") {
        // `Number("")` is 0 and `Number("  ")` is 0, and a blank string is
        // not a number in any caller's intent — TypeBox leaves those alone
        // and so does this.
        if (value.trim() === "") return value;
        const parsed = Number(value);
        return Number.isFinite(parsed) ? parsed : value;
      }
      return value;
    }
    case "boolean": {
      if (typeof value === "boolean") return value;
      if (value === "true" || value === 1) return true;
      if (value === "false" || value === 0) return false;
      return value;
    }
    case "null": {
      return value === null || value === undefined || value === "" ? null : value;
    }
    case "date": {
      if (value instanceof Date) return value;
      if (typeof value === "string" || typeof value === "number") {
        const date = new Date(value);
        return Number.isNaN(date.getTime()) ? value : date;
      }
      return value;
    }
    case "literal": {
      // A literal schema admits exactly one value; a value that already
      // matches it is left alone, and one that does not is stringified
      // only when the literal is a string.
      const literals = schema.const !== undefined ? [schema.const] : schema.enum;
      if (literals === undefined || literals === null) return value;
      for (const literal of literals) {
        if (literal === value) return value;
      }
      if (typeof literals[0] === "string") return String(value);
      return value;
    }
    default: {
      return value;
    }
  }
}

/** `Value.Convert(schema, value)` — the converted value, never a copy of the schema. */
function Convert(schema, value) {
  return convertToType(schema, value);
}

const Value = Object.freeze({
  Check: Check,
  Errors: Errors,
  Convert: Convert,
  Default: Default,
  Clean: Clean,
  Decode: Decode,
});

// -- Default / Clean / Decode ----------------------------------------------
//
// The three transforms that make `Decode` the whole pipeline. Each is a rule
// over the schema object rather than a judgement call, which is why there is
// a right answer to give instead of a stub that returns the input.

/**
 * `Value.Default(schema, value)` — insert each missing member's default.
 *
 * A property is filled when the schema carries `default` and the value either
 * lacks the key or holds `undefined`; a *present* `null` is left alone, which
 * is the distinction an extension reading a config blob depends on. Objects
 * recurse into their declared properties and arrays into their items; a union
 * is left to whichever branch the value already satisfies, because defaulting
 * into a union means choosing a branch and choosing wrong is worse than not
 * choosing.
 */
function Default(schema, value) {
  if (schema === null || typeof schema !== "object") return value;
  const type = schemaType(schema);
  if (type === "object") {
    if (value === null || typeof value !== "object" || Array.isArray(value)) return value;
    const properties =
      schema.properties !== null && typeof schema.properties === "object" ? schema.properties : {};
    const out = {};
    for (const key of Object.keys(value)) out[key] = value[key];
    for (const key of Object.keys(properties)) {
      const property = properties[key];
      const absent = !Object.prototype.hasOwnProperty.call(out, key) || out[key] === undefined;
      if (
        absent &&
        property !== null &&
        typeof property === "object" &&
        property.default !== undefined
      ) {
        out[key] = property.default;
        continue;
      }
      if (!absent) out[key] = Default(property, out[key]);
    }
    return out;
  }
  if (type === "array") {
    if (!Array.isArray(value)) return value;
    const items = schema.items;
    if (items === undefined) return value;
    return value.map((entry) => Default(items, entry));
  }
  return value;
}

/**
 * `Value.Clean(schema, value)` — drop what the schema does not describe.
 *
 * A property the schema does not name is removed *unless* the schema admits
 * additional ones (`additionalProperties` not `false`). That exception is the
 * whole subtlety: a schema that allows extra keys is a schema whose extras
 * are meaningful, and cleaning them would lose data the caller meant to keep.
 */
function Clean(schema, value) {
  if (schema === null || typeof schema !== "object") return value;
  const type = schemaType(schema);
  if (type === "object") {
    if (value === null || typeof value !== "object" || Array.isArray(value)) return value;
    const properties =
      schema.properties !== null && typeof schema.properties === "object" ? schema.properties : {};
    // TypeBox's rule, and it is the opposite of the JSON Schema default: a
    // schema that says nothing about `additionalProperties` does **not**
    // admit extras as far as `Clean` is concerned — only an explicit `true`
    // (or an explicit schema) does.
    const allowsExtra =
      schema.additionalProperties !== undefined && schema.additionalProperties !== false;
    const out = {};
    for (const key of Object.keys(value)) {
      if (Object.prototype.hasOwnProperty.call(properties, key)) {
        out[key] = Clean(properties[key], value[key]);
      } else if (allowsExtra) {
        out[key] = value[key];
      }
    }
    return out;
  }
  if (type === "array") {
    if (!Array.isArray(value)) return value;
    const items = schema.items;
    const limit =
      typeof schema.maxItems === "number" ? Math.min(value.length, schema.maxItems) : value.length;
    const trimmed = value.slice(0, limit);
    if (items === undefined) return trimmed;
    // A tuple schema (`items` is an array) cleans positionally; a single item
    // schema cleans every element.
    if (Array.isArray(items)) {
      return trimmed.map((entry, index) =>
        index < items.length ? Clean(items[index], entry) : entry,
      );
    }
    return trimmed.map((entry) => Clean(items, entry));
  }
  return value;
}

/**
 * `Value.Decode(schema, value)` — the whole pipeline, in TypeBox's order:
 * defaults, then conversion, then cleaning.
 *
 * The order carries the meaning. Conversions run on filled-in values, so a
 * default that is a string for a numeric property still converts; cleaning
 * runs last so it cannot drop a property before its default was inserted.
 * Validation is deliberately *not* part of it — TypeBox's `Decode` does not
 * promise the result is valid, and `Check` is what answers that question.
 */
function Decode(schema, value) {
  return Clean(schema, Convert(schema, Default(schema, value)));
}

export { Check, Errors, Convert, Default, Clean, Decode, Value };

