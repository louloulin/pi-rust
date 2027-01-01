//! JSON Schema helpers — port of `packages/chord/src/schema.ts`.
//!
//! Schemas are plain JSON Schema as [`serde_json::Value`] (what TypeBox emits).
//! Three things must match the TypeScript runtime byte for byte because they
//! cross the wire: [`canonical_json`], [`hash64`] (the contract fingerprint)
//! and [`fits`] (whether a provider covers a consumer). Validation uses the
//! `jsonschema` crate; defaults and unknown-field stripping are reimplemented
//! on `Value` because that is what TypeBox's `Value.Default` / `Value.Clean` do.

use std::cmp::Ordering;

use serde_json::{Map, Value};

use super::errors::{invalid, ChordResult};

/// Compare two strings by UTF-16 code units, as JavaScript's default `sort`.
fn cmp_utf16(a: &str, b: &str) -> Ordering {
    a.encode_utf16().cmp(b.encode_utf16())
}

/// JavaScript `Number.prototype.toString` for a finite double.
fn js_number(value: f64) -> String {
    if value == 0.0 {
        return "0".into();
    }
    // `{:e}` yields the shortest round-trip digits: "d.ddde<exp>".
    let sci = format!("{:e}", value.abs());
    let (mantissa, exp) = sci.split_once('e').unwrap_or((&sci, "0"));
    let exp: i32 = exp.parse().unwrap_or(0);
    let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
    let k = digits.len() as i32;
    let n = exp + 1;
    let sign = if value < 0.0 { "-" } else { "" };
    let body = if k <= n && n <= 21 {
        format!("{digits}{}", "0".repeat((n - k) as usize))
    } else if 0 < n && n <= 21 {
        format!("{}.{}", &digits[..n as usize], &digits[n as usize..])
    } else if -6 < n && n <= 0 {
        format!("0.{}{}", "0".repeat((-n) as usize), digits)
    } else {
        let e = n - 1;
        let sign_e = if e < 0 { "-" } else { "+" };
        if k == 1 {
            format!("{digits}e{sign_e}{}", e.abs())
        } else {
            format!("{}.{}e{sign_e}{}", &digits[..1], &digits[1..], e.abs())
        }
    };
    format!("{sign}{body}")
}

fn write_canonical(value: &Value, out: &mut String) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(flag) => out.push_str(if *flag { "true" } else { "false" }),
        Value::Number(number) => match number.as_f64() {
            Some(float) if number.is_f64() => out.push_str(&js_number(float)),
            _ => out.push_str(&number.to_string()),
        },
        Value::String(text) => out.push_str(&serde_json::to_string(text).unwrap_or_default()),
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_canonical(item, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort_by(|a, b| cmp_utf16(a, b));
            out.push('{');
            for (index, key) in keys.into_iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(key).unwrap_or_default());
                out.push(':');
                write_canonical(&map[key], out);
            }
            out.push('}');
        }
    }
}

/// Canonical JSON: sorted object keys (UTF-16 order), JavaScript number text.
pub fn canonical_json(value: &Value) -> String {
    let mut out = String::new();
    write_canonical(value, &mut out);
    out
}

/// Non-cryptographic 64-bit hash (two FNV-1a lanes), over UTF-16 code units.
/// Contracts are trusted, so collisions are not an attack surface.
pub fn hash64(text: &str) -> String {
    let mut a: u32 = 0x811c_9dc5;
    let mut b: u32 = 0x0100_0193 ^ 0x5bd1_e995;
    for code in text.encode_utf16() {
        let code = u32::from(code);
        a = (a ^ code).wrapping_mul(0x0100_0193);
        b = (b ^ code).wrapping_mul(0x5bd1_e995) ^ (b >> 13);
    }
    format!("{a:08x}{b:08x}")
}

/// Structural equality by canonical form.
pub fn deep_equal(a: &Value, b: &Value) -> bool {
    a == b || canonical_json(a) == canonical_json(b)
}

/// Fails with `invalid/<reason>` and the first schema errors when `value`
/// does not match `schema`.
pub fn assert_valid(reason: &str, what: &str, schema: &Value, value: &Value) -> ChordResult<()> {
    let compiled = jsonschema::JSONSchema::compile(schema)
        .map_err(|error| invalid("schema", format!("{what}: unusable schema: {error}"), None))?;
    let Err(errors) = compiled.validate(value) else {
        return Ok(());
    };
    let errors: Vec<String> = errors
        .take(3)
        .map(|error| {
            let path = error.instance_path.to_string();
            format!("{} {}", if path.is_empty() { "/" } else { &path }, error)
        })
        .collect();
    Err(invalid(
        reason,
        format!("{what}: {}", errors.join("; ")),
        Some(Value::Array(
            errors.into_iter().map(Value::String).collect(),
        )),
    ))
}

fn object_of(value: &Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map.clone(),
        Value::Bool(false) => {
            let mut map = Map::new();
            map.insert("not".into(), Value::Object(Map::new()));
            map
        }
        _ => Map::new(),
    }
}

fn apply_defaults(schema: &Map<String, Value>, value: &mut Value) {
    match value {
        Value::Object(map) => {
            if let Some(Value::Object(properties)) = schema.get("properties") {
                for (key, property) in properties {
                    let property = object_of(property);
                    match map.get_mut(key) {
                        Some(present) => apply_defaults(&property, present),
                        None => {
                            if let Some(default) = property.get("default") {
                                map.insert(key.clone(), default.clone());
                            }
                        }
                    }
                }
            }
        }
        Value::Array(items) => match schema.get("items") {
            Some(Value::Array(tuple)) => {
                for (item, schema) in items.iter_mut().zip(tuple) {
                    apply_defaults(&object_of(schema), item);
                }
            }
            Some(single) => {
                let single = object_of(single);
                for item in items {
                    apply_defaults(&single, item);
                }
            }
            None => {}
        },
        _ => {}
    }
}

/// Strips fields the schema does not know (TypeBox's `Value.Clean`), on a copy.
pub fn clean_value(schema: &Value, value: &Value) -> Value {
    let mut copy = value.clone();
    clean(&object_of(schema), &mut copy);
    copy
}

fn clean(schema: &Map<String, Value>, value: &mut Value) {
    match value {
        Value::Object(map) => {
            let properties = match schema.get("properties") {
                Some(Value::Object(properties)) => Some(properties),
                _ => None,
            };
            let Some(properties) = properties else {
                return;
            };
            let extra = schema.get("additionalProperties");
            if matches!(extra, None | Some(Value::Bool(false))) {
                map.retain(|key, _| properties.contains_key(key));
            }
            for (key, item) in map.iter_mut() {
                match properties.get(key) {
                    Some(property) => clean(&object_of(property), item),
                    None => {
                        if let Some(extra @ Value::Object(_)) = extra {
                            clean(&object_of(extra), item);
                        }
                    }
                }
            }
        }
        Value::Array(items) => match schema.get("items") {
            Some(Value::Array(tuple)) => {
                for (item, schema) in items.iter_mut().zip(tuple) {
                    clean(&object_of(schema), item);
                }
            }
            Some(single) => {
                let single = object_of(single);
                for item in items {
                    clean(&single, item);
                }
            }
            None => {}
        },
        _ => {}
    }
}

/// Applies defaults, strips unknown fields, validates. Returns a fresh value.
///
/// `null` is treated as an empty object, as upstream's `value ?? {}`. Defaults
/// and stripping follow `properties` / `items` / `additionalProperties`; they
/// do not look inside `anyOf` branches.
pub fn normalize(schema: &Value, value: &Value, what: &str) -> ChordResult<Value> {
    let mut normalized = if value.is_null() {
        Value::Object(Map::new())
    } else {
        value.clone()
    };
    let schema_map = object_of(schema);
    apply_defaults(&schema_map, &mut normalized);
    clean(&schema_map, &mut normalized);
    assert_valid("input", what, schema, &normalized)?;
    Ok(normalized)
}

fn strip_defaults(schema: &Map<String, Value>, value: &Value) -> Value {
    match value {
        Value::Array(items) => {
            let items_schema = schema.get("items");
            Value::Array(
                items
                    .iter()
                    .enumerate()
                    .map(|(index, item)| {
                        let item_schema = match items_schema {
                            Some(Value::Array(tuple)) => {
                                tuple.get(index).map(object_of).unwrap_or_default()
                            }
                            Some(single) => object_of(single),
                            None => Map::new(),
                        };
                        strip_defaults(&item_schema, item)
                    })
                    .collect(),
            )
        }
        Value::Object(map) => {
            let properties = match schema.get("properties") {
                Some(Value::Object(properties)) => Some(properties),
                _ => None,
            };
            let mut result = Map::new();
            for (key, item) in map {
                let property = properties
                    .and_then(|properties| properties.get(key))
                    .map(object_of)
                    .unwrap_or_default();
                if property.get("default").is_some_and(|d| deep_equal(d, item)) {
                    continue;
                }
                result.insert(key.clone(), strip_defaults(&property, item));
            }
            Value::Object(result)
        }
        other => other.clone(),
    }
}

/// Canonical identity of a normalized value: fields equal to their schema
/// default are omitted.
pub fn canonical_identity(schema: &Value, value: &Value) -> String {
    canonical_json(&strip_defaults(&object_of(schema), value))
}

const CONSTRAINTS: [&str; 14] = [
    "minLength",
    "maxLength",
    "pattern",
    "format",
    "minimum",
    "maximum",
    "exclusiveMinimum",
    "exclusiveMaximum",
    "multipleOf",
    "minItems",
    "maxItems",
    "uniqueItems",
    "minProperties",
    "maxProperties",
];

/// Keywords `fits` reasons about. Any other validation keyword in the
/// provider's schema forces exact equality.
const KNOWN: [&str; 24] = [
    "minLength",
    "maxLength",
    "pattern",
    "format",
    "minimum",
    "maximum",
    "exclusiveMinimum",
    "exclusiveMaximum",
    "multipleOf",
    "minItems",
    "maxItems",
    "uniqueItems",
    "minProperties",
    "maxProperties",
    "type",
    "properties",
    "required",
    "additionalProperties",
    "patternProperties",
    "items",
    "additionalItems",
    "const",
    "enum",
    "anyOf",
];

/// Annotations: no effect on validity.
const ANNOTATIONS: [&str; 10] = [
    "title",
    "description",
    "default",
    "examples",
    "$id",
    "$schema",
    "$comment",
    "readOnly",
    "writeOnly",
    "deprecated",
];

fn without_annotations(schema: &Value) -> Map<String, Value> {
    let mut map = object_of(schema);
    map.retain(|key, _| !ANNOTATIONS.contains(&key.as_str()));
    map
}

fn types_of(schema: &Map<String, Value>) -> Option<Vec<String>> {
    match schema.get("type") {
        Some(Value::String(one)) => Some(vec![one.clone()]),
        Some(Value::Array(many)) => Some(
            many.iter()
                .filter_map(|item| item.as_str().map(str::to_owned))
                .collect(),
        ),
        _ => None,
    }
}

fn null_if_absent(value: Option<&Value>) -> Value {
    value.cloned().unwrap_or(Value::Null)
}

fn string_list(value: Option<&Value>) -> Vec<String> {
    match value {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|item| item.as_str().map(str::to_owned))
            .collect(),
        _ => Vec::new(),
    }
}

fn is_known_keyword(key: &str) -> bool {
    KNOWN.contains(&key) || key == "parameters" || key == "returnType"
}

/// Conservative structural subtyping: true only if every value valid under
/// `sub_schema` is valid under `sup_schema`, where object fields missing from
/// `sub` but optional in `sup` count as fine (unknown fields are stripped at
/// the provider). A provider schema using a keyword this function does not
/// model (`not`, `allOf`, `contains`, `$ref`, ...) or an
/// `additionalProperties` schema only fits an identical consumer schema.
pub fn fits(sub_schema: &Value, sup_schema: &Value) -> bool {
    let sub = without_annotations(sub_schema);
    let sup = without_annotations(sup_schema);
    if sup.is_empty() {
        return true;
    }
    if deep_equal(&Value::Object(sub.clone()), &Value::Object(sup.clone())) {
        return true;
    }
    if sup.keys().any(|key| !is_known_keyword(key)) {
        return false;
    }
    if let Some(extra) = sup.get("additionalProperties") {
        if !extra.is_boolean() {
            return false;
        }
    }
    if let Some(Value::Array(branches)) = sub.get("anyOf") {
        return branches.iter().all(|branch| fits(branch, sup_schema));
    }
    if let Some(Value::Array(branches)) = sup.get("anyOf") {
        return branches.iter().any(|branch| fits(sub_schema, branch));
    }
    if let Some(constant) = sup.get("const") {
        return sub
            .get("const")
            .is_some_and(|sub_const| deep_equal(sub_const, constant));
    }
    if let Some(Value::Array(allowed)) = sup.get("enum") {
        let values: Option<Vec<Value>> = if let Some(constant) = sub.get("const") {
            Some(vec![constant.clone()])
        } else if let Some(Value::Array(values)) = sub.get("enum") {
            Some(values.clone())
        } else {
            None
        };
        return values.is_some_and(|values| {
            values
                .iter()
                .all(|item| allowed.iter().any(|a| deep_equal(a, item)))
        });
    }
    for key in CONSTRAINTS {
        if let Some(wanted) = sup.get(key) {
            if !deep_equal(&null_if_absent(sub.get(key)), wanted) {
                return false;
            }
        }
    }
    let (Some(sup_types), Some(sub_types)) = (types_of(&sup), types_of(&sub)) else {
        return false;
    };
    let types_fit = sub_types.iter().all(|kind| {
        sup_types.contains(kind) || (kind == "integer" && sup_types.iter().any(|t| t == "number"))
    });
    if !types_fit {
        return false;
    }
    if sub.contains_key("const") || matches!(sub.get("enum"), Some(Value::Array(_))) {
        return true;
    }
    if sub_types.iter().any(|t| t == "object") && !object_fits(&sub, &sup) {
        return false;
    }
    if sub_types.iter().any(|t| t == "array") && !array_fits(&sub, &sup) {
        return false;
    }
    if sub_types.iter().any(|t| t == "function") {
        return function_fits(&sub, &sup);
    }
    true
}

fn properties_of(schema: &Map<String, Value>, key: &str) -> Map<String, Value> {
    match schema.get(key) {
        Some(Value::Object(map)) => map.clone(),
        _ => Map::new(),
    }
}

fn object_fits(sub: &Map<String, Value>, sup: &Map<String, Value>) -> bool {
    let sub_properties = properties_of(sub, "properties");
    let sup_properties = properties_of(sup, "properties");
    let sub_required = string_list(sub.get("required"));
    for key in string_list(sup.get("required")) {
        if !sub_required.contains(&key) {
            return false;
        }
    }
    let sub_extra = sub.get("additionalProperties");
    for (key, property) in &sup_properties {
        match sub_properties.get(key) {
            Some(sub_property) => {
                if !fits(sub_property, property) {
                    return false;
                }
            }
            None => {
                // The consumer may send this name with any value its
                // `additionalProperties` allows. Open consumer objects are
                // fine: unknown names are stripped before the call.
                if let Some(extra @ Value::Object(_)) = sub_extra {
                    if !fits(extra, property) {
                        return false;
                    }
                }
            }
        }
    }
    if sup.get("additionalProperties") == Some(&Value::Bool(false)) {
        if sub_extra != Some(&Value::Bool(false)) {
            return false;
        }
        if sub_properties
            .keys()
            .any(|key| !sup_properties.contains_key(key))
        {
            return false;
        }
    }
    let sup_patterns = properties_of(sup, "patternProperties");
    if !sup_patterns.is_empty() {
        // Every value the consumer may put under a matching name must fit, and
        // the consumer must not allow arbitrary extra names.
        let sub_patterns = properties_of(sub, "patternProperties");
        if sub_extra != Some(&Value::Bool(false)) && sub_patterns.is_empty() {
            return false;
        }
        for (pattern, property) in &sup_patterns {
            let Ok(matcher) = regex::Regex::new(pattern) else {
                return false;
            };
            for (key, sub_property) in &sub_properties {
                if !sup_properties.contains_key(key)
                    && matcher.is_match(key)
                    && !fits(sub_property, property)
                {
                    return false;
                }
            }
            if !sub_patterns.is_empty() {
                match sub_patterns.get(pattern) {
                    Some(sub_pattern) if fits(sub_pattern, property) => {}
                    _ => return false,
                }
            }
        }
        if sub_patterns
            .keys()
            .any(|pattern| !sup_patterns.contains_key(pattern))
        {
            return false;
        }
    }
    true
}

fn array_fits(sub: &Map<String, Value>, sup: &Map<String, Value>) -> bool {
    let undefined = Value::Null;
    match (sub.get("items"), sup.get("items")) {
        (Some(Value::Array(sub_items)), Some(Value::Array(sup_items))) => {
            sub_items.len() == sup_items.len()
                && sub_items.iter().zip(sup_items).all(|(a, b)| fits(a, b))
        }
        (_, Some(Value::Array(_))) => false,
        (Some(Value::Array(sub_items)), sup_items) => sub_items
            .iter()
            .all(|item| fits(item, sup_items.unwrap_or(&undefined))),
        (sub_items, sup_items) => fits(
            sub_items.unwrap_or(&undefined),
            sup_items.unwrap_or(&undefined),
        ),
    }
}

fn function_fits(sub: &Map<String, Value>, sup: &Map<String, Value>) -> bool {
    let list = |schema: &Map<String, Value>| match schema.get("parameters") {
        Some(Value::Array(items)) => items.clone(),
        _ => Vec::new(),
    };
    let sub_parameters = list(sub);
    let sup_parameters = list(sup);
    // A function accepting fewer parameters is fine; each shared parameter is
    // contravariant.
    if sub_parameters.len() > sup_parameters.len() {
        return false;
    }
    if !sub_parameters
        .iter()
        .enumerate()
        .all(|(index, parameter)| fits(&sup_parameters[index], parameter))
    {
        return false;
    }
    let undefined = Value::Null;
    fits(
        sub.get("returnType").unwrap_or(&undefined),
        sup.get("returnType").unwrap_or(&undefined),
    )
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn hash64_matches_the_typescript_runtime() {
        // Vectors generated by running `hash64` from schema.ts under node.
        assert_eq!(hash64(""), "811c9dc55ad1e806");
        assert_eq!(hash64("a"), "e40c292c41cbd47c");
        assert_eq!(hash64("hello world"), "d58b3fa7003f1fcb");
        assert_eq!(hash64("é😀"), "44cc4da103274033");
    }

    #[test]
    fn canonical_json_sorts_keys_by_utf16_and_formats_numbers_like_js() {
        let value = json!({"b": 1, "a": [1.5, 1e21, -0.0, "x\u{7f}\n"], "é": null, "😀": 1});
        assert_eq!(
            canonical_json(&value),
            "{\"a\":[1.5,1e+21,0,\"x\u{7f}\\n\"],\"b\":1,\"é\":null,\"😀\":1}"
        );
        assert_eq!(canonical_json(&json!(1.0)), "1");
        assert_eq!(canonical_json(&json!(0.000001)), "0.000001");
        assert_eq!(canonical_json(&json!(1e-7)), "1e-7");
        assert_eq!(
            canonical_json(&json!(123456789012345680000.0)),
            "123456789012345680000"
        );
    }

    fn view() -> Value {
        json!({"type":"object","properties":{"text":{"type":"string"}},"required":["text"]})
    }

    #[test]
    fn normalizes_input_and_omits_defaults_from_the_identity() {
        let input = json!({
            "type": "object",
            "properties": {"session": {"type": "string"}, "conversation": {"type": "number", "default": 0}},
            "required": ["session"]
        });
        let a = normalize(&input, &json!({"session": "s", "extra": 1}), "input").unwrap();
        assert_eq!(a, json!({"session": "s", "conversation": 0}));
        let b = normalize(&input, &json!({"conversation": 0, "session": "s"}), "input").unwrap();
        assert_eq!(
            canonical_identity(&input, &a),
            canonical_identity(&input, &b)
        );
        assert_eq!(canonical_identity(&input, &a), "{\"session\":\"s\"}");
        let error = normalize(&input, &json!({"session": 1}), "input").unwrap_err();
        assert_eq!(error.code.as_str(), "invalid");
        assert_eq!(error.reason.as_deref(), Some("input"));
    }

    #[test]
    fn null_input_normalizes_like_an_empty_object() {
        let schema = json!({"type":"object","properties":{"n":{"type":"number","default":3}}});
        assert_eq!(
            normalize(&schema, &Value::Null, "input").unwrap(),
            json!({"n": 3})
        );
    }

    #[test]
    fn fits_handles_objects_required_fields_and_integers() {
        assert!(fits(&view(), &view()));
        let wider = json!({"type":"object","properties":{"text":{"type":"string"},"x":{"type":"number"}},"required":["text","x"]});
        assert!(fits(&wider, &view()), "extra provided fields are fine");
        assert!(!fits(&view(), &wider), "a required field the sub lacks");
        assert!(fits(&json!({"type":"integer"}), &json!({"type":"number"})));
        assert!(!fits(&json!({"type":"number"}), &json!({"type":"integer"})));
        assert!(fits(&json!({"const": 1}), &json!({"enum": [1, 2]})));
        assert!(!fits(&json!({"enum": [1, 3]}), &json!({"enum": [1, 2]})));
    }

    #[test]
    fn fits_treats_unmodelled_provider_keywords_as_exact_match_only() {
        let sup = json!({"type": "string", "not": {"const": "x"}});
        assert!(fits(&sup, &sup));
        assert!(!fits(&json!({"type": "string"}), &sup));
    }

    #[test]
    fn fits_compares_function_schemas_contravariantly() {
        let f = |param: Value| json!({"type": "function", "parameters": [param], "returnType": {"type": "void"}});
        assert!(fits(&f(json!({})), &f(json!({"type": "string"}))));
        assert!(!fits(&f(json!({"type": "string"})), &f(json!({}))));
    }

    #[test]
    fn assert_valid_reports_the_first_errors() {
        let error = assert_valid("args", "call", &view(), &json!({})).unwrap_err();
        assert_eq!(error.reason.as_deref(), Some("args"));
        assert!(error.message.starts_with("call: "), "{}", error.message);
    }
}
