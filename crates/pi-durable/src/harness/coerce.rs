//! Tool argument coercion before validation. Port of `normalizeOptionalNulls` and `coerceWithJsonSchema` from
//! `packages/ai/src/utils/validation.ts`, which `validateToolArguments` runs for plain JSON Schemas.
//!
//! Example: for `{"n": {"type": "number"}}` the arguments `{"n": "5"}` become `{"n": 5}`, so a checkpoint never
//! stores `"5"` for a number parameter.
//!
//! Deviation: TypeBox's `Value.Convert` pass is not ported, and the "does this value already match" checks use the
//! small strict matcher below (type, enum/const, properties, required, items, additionalProperties, combinators)
//! instead of a compiled validator.

use serde_json::{Map, Number, Value};

fn schema_types(schema: &Value) -> Vec<&str> {
    match schema.get("type") {
        Some(Value::String(ty)) => vec![ty.as_str()],
        Some(Value::Array(types)) => types.iter().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    }
}

fn is_integer(number: &Number) -> bool {
    number.is_i64() || number.is_u64() || number.as_f64().is_some_and(|f| f.fract() == 0.0)
}

fn matches_json_type(value: &Value, ty: &str) -> bool {
    match ty {
        "number" => value.is_number(),
        "integer" => matches!(value, Value::Number(n) if is_integer(n)),
        "boolean" => value.is_boolean(),
        "string" => value.is_string(),
        "null" => value.is_null(),
        "array" => value.is_array(),
        "object" => value.is_object(),
        _ => false,
    }
}

/// A JS-style number: integral values stay integers so they serialize as `5`, not `5.0`.
fn number(value: f64) -> Value {
    if value.fract() == 0.0 && value.abs() < 9_007_199_254_740_992.0 {
        Value::from(value as i64)
    } else {
        Number::from_f64(value).map_or(Value::Null, Value::Number)
    }
}

/// `String(number)` in JS.
fn number_text(n: &Number) -> String {
    match n.as_f64() {
        Some(f) if n.is_f64() && f.fract() == 0.0 && f.abs() < 1e21 => format!("{}", f as i128),
        _ => n.to_string(),
    }
}

/// `Some` with the coerced value when coercion to `ty` changes it.
fn coerce_primitive(value: &Value, ty: &str) -> Option<Value> {
    match ty {
        "number" | "integer" => match value {
            Value::Null => Some(Value::from(0)),
            Value::String(text) if !text.trim().is_empty() => {
                let parsed: f64 = text.trim().parse().ok()?;
                (parsed.is_finite() && (ty == "number" || parsed.fract() == 0.0))
                    .then(|| number(parsed))
            }
            Value::Bool(flag) => Some(Value::from(i64::from(*flag))),
            _ => None,
        },
        "boolean" => match value {
            Value::Null => Some(Value::Bool(false)),
            Value::String(text) if text == "true" => Some(Value::Bool(true)),
            Value::String(text) if text == "false" => Some(Value::Bool(false)),
            Value::Number(n) if n.as_f64() == Some(1.0) => Some(Value::Bool(true)),
            Value::Number(n) if n.as_f64() == Some(0.0) => Some(Value::Bool(false)),
            _ => None,
        },
        "string" => match value {
            Value::Null => Some(Value::String(String::new())),
            Value::Number(n) => Some(Value::String(number_text(n))),
            Value::Bool(flag) => Some(Value::String(flag.to_string())),
            _ => None,
        },
        "null" => match value {
            Value::String(text) if text.is_empty() => Some(Value::Null),
            Value::Number(n) if n.as_f64() == Some(0.0) => Some(Value::Null),
            Value::Bool(false) => Some(Value::Null),
            _ => None,
        },
        _ => None,
    }
}

/// Strict check: does `value` already satisfy `schema` without coercion.
fn matches_schema(value: &Value, schema: &Value) -> bool {
    let Value::Object(schema_map) = schema else {
        return true;
    };
    if let Some(Value::Array(all)) = schema_map.get("allOf") {
        if !all.iter().all(|nested| matches_schema(value, nested)) {
            return false;
        }
    }
    if let Some(Value::Array(any)) = schema_map.get("anyOf") {
        if !any.iter().any(|nested| matches_schema(value, nested)) {
            return false;
        }
    }
    if let Some(Value::Array(one)) = schema_map.get("oneOf") {
        if one
            .iter()
            .filter(|nested| matches_schema(value, nested))
            .count()
            != 1
        {
            return false;
        }
    }
    if let Some(Value::Array(options)) = schema_map.get("enum") {
        if !options.contains(value) {
            return false;
        }
    }
    if schema_map
        .get("const")
        .is_some_and(|constant| constant != value)
    {
        return false;
    }
    let types = schema_types(schema);
    if !types.is_empty() && !types.iter().any(|ty| matches_json_type(value, ty)) {
        return false;
    }
    match value {
        Value::Object(map) => {
            let required = schema_map.get("required").and_then(Value::as_array);
            if required.is_some_and(|names| {
                names
                    .iter()
                    .filter_map(Value::as_str)
                    .any(|name| !map.contains_key(name))
            }) {
                return false;
            }
            let properties = schema_map.get("properties").and_then(Value::as_object);
            if let Some(properties) = properties {
                for (key, property) in properties {
                    if map
                        .get(key)
                        .is_some_and(|child| !matches_schema(child, property))
                    {
                        return false;
                    }
                }
            }
            match schema_map.get("additionalProperties") {
                Some(Value::Bool(false)) => properties
                    .is_none_or(|properties| map.keys().all(|key| properties.contains_key(key))),
                Some(extra @ Value::Object(_)) => map
                    .iter()
                    .filter(|(key, _)| {
                        properties.is_none_or(|properties| !properties.contains_key(*key))
                    })
                    .all(|(_, child)| matches_schema(child, extra)),
                _ => true,
            }
        }
        Value::Array(items) => match schema_map.get("items") {
            Some(Value::Array(tuple)) => items
                .iter()
                .zip(tuple)
                .all(|(item, schema)| matches_schema(item, schema)),
            Some(item_schema @ Value::Object(_)) => {
                items.iter().all(|item| matches_schema(item, item_schema))
            }
            _ => true,
        },
        _ => true,
    }
}

fn coerce_object(value: &mut Map<String, Value>, schema: &Value) {
    let properties = schema.get("properties").and_then(Value::as_object);
    if let Some(properties) = properties {
        for (key, property) in properties {
            if let Some(child) = value.get_mut(key) {
                *child = coerce_with_json_schema(child.take(), property);
            }
        }
    }
    if let Some(extra @ Value::Object(_)) = schema.get("additionalProperties") {
        for (key, child) in value.iter_mut() {
            if properties.is_some_and(|properties| properties.contains_key(key)) {
                continue;
            }
            *child = coerce_with_json_schema(child.take(), extra);
        }
    }
}

fn coerce_array(value: &mut [Value], schema: &Value) {
    match schema.get("items") {
        Some(Value::Array(tuple)) => {
            for (item, item_schema) in value.iter_mut().zip(tuple) {
                *item = coerce_with_json_schema(item.take(), item_schema);
            }
        }
        Some(item_schema @ Value::Object(_)) => {
            for item in value.iter_mut() {
                *item = coerce_with_json_schema(item.take(), item_schema);
            }
        }
        _ => {}
    }
}

fn coerce_with_union(value: Value, schemas: &[Value]) -> Value {
    if schemas.iter().any(|schema| matches_schema(&value, schema)) {
        return value;
    }
    for schema in schemas {
        let coerced = coerce_with_json_schema(value.clone(), schema);
        if matches_schema(&coerced, schema) {
            return coerced;
        }
    }
    value
}

fn coerce_with_json_schema(value: Value, schema: &Value) -> Value {
    let mut next = value;
    if let Some(Value::Array(all)) = schema.get("allOf") {
        for nested in all {
            next = coerce_with_json_schema(next, nested);
        }
    }
    for keyword in ["anyOf", "oneOf"] {
        if let Some(Value::Array(alternatives)) = schema.get(keyword) {
            next = coerce_with_union(next, alternatives);
        }
    }
    let types = schema_types(schema);
    let matches_member = types.len() > 1 && types.iter().any(|ty| matches_json_type(&next, ty));
    if !types.is_empty() && !matches_member {
        if let Some(candidate) = types.iter().find_map(|ty| coerce_primitive(&next, ty)) {
            next = candidate;
        }
    }
    match &mut next {
        Value::Object(map) if types.contains(&"object") => coerce_object(map, schema),
        Value::Array(items) if types.contains(&"array") => coerce_array(items, schema),
        _ => {}
    }
    next
}

fn normalize_optional_nulls(value: &mut Value, schema: &Value) {
    match value {
        Value::Array(items) => match schema.get("items") {
            Some(Value::Array(tuple)) => {
                for (item, item_schema) in items.iter_mut().zip(tuple) {
                    normalize_optional_nulls(item, item_schema);
                }
            }
            Some(item_schema @ Value::Object(_)) => {
                for item in items.iter_mut() {
                    normalize_optional_nulls(item, item_schema);
                }
            }
            _ => {}
        },
        Value::Object(map) => {
            let Some(properties) = schema.get("properties").and_then(Value::as_object) else {
                return;
            };
            let required: Vec<&str> = schema
                .get("required")
                .and_then(Value::as_array)
                .map(|names| names.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            for (key, property) in properties {
                let Some(child) = map.get_mut(key) else {
                    continue;
                };
                let drop = child.is_null()
                    && !required.contains(&key.as_str())
                    && !property.get("$ref").is_some_and(Value::is_string)
                    && !matches_schema(&Value::Null, property);
                if drop {
                    map.shift_remove(key);
                } else {
                    normalize_optional_nulls(child, property);
                }
            }
        }
        _ => {}
    }
}

/// Arguments after the optional-null cleanup and primitive coercion `validateToolArguments` applies.
pub fn coerce_arguments(schema: &Value, arguments: Value) -> Value {
    let mut args = arguments;
    normalize_optional_nulls(&mut args, schema);
    coerce_with_json_schema(args, schema)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn coerces_primitives_like_pi_ai() {
        let schema = json!({"type": "object", "properties": {
            "n": {"type": "number"}, "i": {"type": "integer"}, "b": {"type": "boolean"}, "s": {"type": "string"},
            "list": {"type": "array", "items": {"type": "number"}},
            "nested": {"type": "object", "properties": {"k": {"type": "boolean"}}},
            "u": {"anyOf": [{"type": "number"}, {"type": "boolean"}]},
        }});
        let args = json!({"n": "5", "i": "7", "b": "true", "s": 1.5, "list": ["1", 2, true], "nested": {"k": 1}, "u": "false"});
        assert_eq!(
            coerce_arguments(&schema, args),
            json!({"n": 5, "i": 7, "b": true, "s": "1.5", "list": [1, 2, 1], "nested": {"k": true}, "u": false})
        );
    }

    #[test]
    fn leaves_what_cannot_be_coerced_and_matching_union_members() {
        let schema = json!({"type": "object", "properties": {
            "n": {"type": "number"}, "i": {"type": "integer"}, "t": {"type": ["string", "number"]},
        }});
        let args = json!({"n": "abc", "i": "1.5", "t": 3});
        assert_eq!(coerce_arguments(&schema, args.clone()), args);
        assert_eq!(
            coerce_arguments(&schema, json!({"s": {"x": 1}})),
            json!({"s": {"x": 1}})
        );
    }

    #[test]
    fn drops_null_for_optional_properties_that_reject_null() {
        let schema = json!({"type": "object", "required": ["a"], "properties": {
            "a": {"type": "string"}, "b": {"type": "number"}, "c": {"type": ["number", "null"]},
        }});
        // `a` is required, so null is coerced to ""; `b` is optional and rejects null, so it is dropped.
        assert_eq!(
            coerce_arguments(&schema, json!({"a": null, "b": null, "c": null})),
            json!({"a": "", "c": null})
        );
    }
}
