// `typebox` (and the historical `@sinclair/typebox`) — owned by Rust.
//
// Upstream extensions declare tool parameters with `Type.Object(...)` and the
// host ships the result to the model as JSON Schema. TypeBox is a *virtual*
// module upstream too (`packages/coding-agent/src/core/extensions/loader.ts`),
// so extensions import it by bare specifier; here the host resolves it.
//
// # What stays in JavaScript, and why it cannot move
//
// `Type.Optional` / `Type.Readonly` mark a schema with a **non-enumerable
// symbol** and hand the *same object* back:
//
//     const props = { a: Type.String(), b: Type.Optional(Type.Number()) }
//     Type.Object(props).required   // ["a"] -- and `props.b` is what says why
//
// The marker is a live value on a live object. `JSON.stringify` drops it (that
// is the point: the host's `registerTool` path must see only JSON Schema), and
// a `host_node_call` round trip cannot reconstruct object identity on the way
// back. So the markers, the `Type` namespace and the object literals stay here
// — the same judgement `node:net` and `node:assert` were split on.
//
// # What is in Rust
//
// The two derivations that are rules rather than literals, because they walk
// a schema the caller built:
//
//   * `Type.Enum` — a TypeScript numeric/string enum carries reverse mappings
//     (`{ 0: "A", A: 0 }`), and TypeBox keeps only the declared members.
//   * `Type.Record` — a literal key schema expands to `properties`, anything
//     else to `patternProperties`, and which one it is depends on a recursive
//     walk (`const` / `enum` / `anyOf`).
//
// Both live in `src/runtime/builtins/typebox.rs` with unit tests, so the rule
// is checked exhaustively without an engine. What crosses the bridge is the
// answer, not the schema: `Enum` passes the caller's own key order alongside
// the map, because insertion order is a property of the caller's object
// literal and `serde_json::Map` sorts.
//
// The remaining builders are object literals (`{ type: "string" }` plus
// options). Moving those into Rust would buy a JSON round trip per call and
// no rule at all, so they stay here and the boundary stays where the rules
// are.
// ---------------------------------------------------------------------------

const __pi_typebox_module = (() => {
  // Symbol.for, not a fresh symbol: an extension that constructs its own
  // marker by the same key has to be recognised, exactly as TypeBox's own
  // `OptionalKind` is a registered symbol.
  const OPTIONAL = Symbol.for("pi.typebox.optional");
  const READONLY = Symbol.for("pi.typebox.readonly");

  function mergeOptions(schema, options) {
    if (options && typeof options === "object") {
      for (const key of Object.keys(options)) {
        const value = options[key];
        if (value !== undefined) schema[key] = value;
      }
    }
    return schema;
  }

  function withMarker(schema, marker) {
    if (!schema || typeof schema !== "object") return schema;
    const copy = Array.isArray(schema) ? schema.slice() : Object.assign({}, schema);
    Object.defineProperty(copy, marker, { value: true, enumerable: false });
    return copy;
  }

  function isOptional(schema) {
    return !!schema && typeof schema === "object" && schema[OPTIONAL] === true;
  }

  function Any(options) {
    return mergeOptions({}, options);
  }

  function typed(name) {
    return function (options) {
      return mergeOptions({ type: name }, options);
    };
  }

  const NullType = typed("null");
  const BooleanType = typed("boolean");
  const StringType = typed("string");
  const NumberType = typed("number");
  const IntegerType = typed("integer");

  function Literal(value, options) {
    let name;
    switch (typeof value) {
      case "string":
        name = "string";
        break;
      case "number":
        name = "number";
        break;
      case "boolean":
        name = "boolean";
        break;
      case "bigint":
        name = "bigint";
        break;
      default:
        throw new TypeError(
          "Type.Literal: value must be a string, number, boolean, or bigint",
        );
    }
    return mergeOptions({ type: name, const: value }, options);
  }

  function Enum(values, options) {
    if (Array.isArray(values)) {
      return mergeOptions({ enum: values.slice() }, options);
    }
    if (!values || typeof values !== "object") {
      throw new TypeError("Type.Enum: expected an enum object or array");
    }
    // The keys go over the bridge in the caller's own `Object.keys` order.
    // Rust cannot recover it: `serde_json::Map` is sorted, and a sorted enum
    // is a different schema, not the same one written differently.
    const list = __pi_node_call("typebox.enum", {
      order: Object.keys(values),
      values: values,
    });
    return mergeOptions({ enum: list }, options);
  }

  function ArrayType(items, options) {
    return mergeOptions(
      { type: "array", items: items === undefined ? {} : items },
      options,
    );
  }

  function TupleType(items, options) {
    const list = Array.isArray(items) ? items.slice() : [];
    return mergeOptions(
      { type: "array", additionalItems: false, items: list, minItems: list.length },
      options,
    );
  }

  function UnionType(schemas, options) {
    return mergeOptions({ anyOf: Array.isArray(schemas) ? schemas.slice() : [] }, options);
  }

  function IntersectType(schemas, options) {
    return mergeOptions({ allOf: Array.isArray(schemas) ? schemas.slice() : [] }, options);
  }

  function ObjectType(properties, options) {
    const props = properties && typeof properties === "object" ? properties : {};
    const schema = { type: "object" };
    const required = Object.keys(props).filter((key) => !isOptional(props[key]));
    if (required.length > 0) schema.required = required;
    schema.properties = props;
    return mergeOptions(schema, options);
  }

  function RecordType(key, value, options) {
    const schema = { type: "object" };
    // `null` is the Rust answer for "this key schema is not a literal set",
    // which is the only thing that decides `patternProperties` over
    // `properties`.
    const keys = __pi_node_call("typebox.recordKeys", { schema: key === undefined ? {} : key });
    if (keys !== null) {
      const props = {};
      for (const literal of keys) props[literal] = value;
      schema.required = keys.slice();
      schema.properties = props;
    } else {
      schema.patternProperties = { "^.*$": value };
    }
    return mergeOptions(schema, options);
  }

  function Optional(schema) {
    return withMarker(schema, OPTIONAL);
  }

  function Readonly(schema) {
    return withMarker(schema, READONLY);
  }

  function Unsafe(schema) {
    return schema;
  }

  function Partial(schema) {
    if (!schema || typeof schema !== "object" || !schema.properties) return schema;
    const props = {};
    for (const key of Object.keys(schema.properties)) {
      props[key] = Optional(schema.properties[key]);
    }
    const copy = Object.assign({}, schema);
    copy.properties = props;
    delete copy.required;
    return copy;
  }

  const Type = {
    Any: Any,
    Unknown: Any,
    Null: NullType,
    Boolean: BooleanType,
    String: StringType,
    Number: NumberType,
    Integer: IntegerType,
    Literal: Literal,
    Enum: Enum,
    Array: ArrayType,
    Tuple: TupleType,
    Union: UnionType,
    Intersect: IntersectType,
    Object: ObjectType,
    Record: RecordType,
    Optional: Optional,
    Readonly: Readonly,
    Unsafe: Unsafe,
    Partial: Partial,
  };

  const mod = { Type: Type, Kind: Symbol.for("pi.typebox.Kind") };
  mod.default = mod;
  return mod;
})();

globalThis.__pi_virtual_modules["typebox"] = __pi_typebox_module;
globalThis.__pi_virtual_modules["@sinclair/typebox"] = __pi_typebox_module;
