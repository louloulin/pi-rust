//! Per-call preparation — the Rust port of `prepareToolCall` in
//! `packages/agent/src/agent-loop.ts`.
//!
//! Before a model-issued tool call may reach the executor the loop:
//!
//! 1. looks the tool up among the definitions advertised to the model this
//!    turn — an unknown name (or a turn with no executor at all) becomes an
//!    `is_error` result `Tool <name> not found`;
//! 2. runs the executor's [`prepare_arguments`](ToolExecutor::prepare_arguments)
//!    shim (upstream `AgentTool.prepareArguments`);
//! 3. validates the prepared arguments against the tool's parameter schema
//!    ([`ToolExecutor::validate_arguments`], by default
//!    [`validate_tool_arguments`]);
//! 4. asks the `before_tool_call` hook, re-checking the abort signal right
//!    after it returns;
//! 5. re-checks the abort signal once more before handing the call over.
//!
//! Any failure short-circuits into an immediate error result; nothing here
//! aborts the turn.

use std::sync::Arc;

use pi_protocol::{Content, ToolCall, ToolDefinition, ToolResult};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::hooks::AgentHookAdapter;
use crate::tools::ToolExecutor;

/// Outcome of [`prepare_tool_call`].
pub(crate) enum CallPreparation {
    /// The call may be dispatched, with the prepared / validated / hook
    /// patched arguments.
    Execute(ToolCall),
    /// The call is already finalized and must not reach the executor.
    Immediate {
        /// The error result reported for the call.
        result: ToolResult,
        /// Result-level `terminate` (set by a blocking hook only).
        terminate: bool,
    },
}

impl CallPreparation {
    fn error(call: &ToolCall, message: impl Into<String>) -> Self {
        Self::Immediate {
            result: error_tool_result(call, message),
            terminate: false,
        }
    }
}

/// An `is_error` tool result carrying `message` as its only text — upstream
/// `createErrorToolResult`.
pub(crate) fn error_tool_result(call: &ToolCall, message: impl Into<String>) -> ToolResult {
    ToolResult {
        tool_call_id: call.id.clone(),
        content: Box::new(Content::text(message)),
        is_error: true,
        details: None,
        added_tool_names: None,
        images: Vec::new(),
    }
}

/// The error result for a call that found the run aborted.
pub(crate) fn aborted_tool_result(call: &ToolCall) -> ToolResult {
    error_tool_result(call, "Operation aborted")
}

/// Prepare one call for execution. See the module docs for the steps.
pub(crate) async fn prepare_tool_call(
    tools: &[ToolDefinition],
    executor: Option<&Arc<dyn ToolExecutor>>,
    hooks: &AgentHookAdapter,
    call: &ToolCall,
    signal: &CancellationToken,
) -> CallPreparation {
    let definition = tools.iter().find(|tool| tool.name == call.name);
    let (Some(definition), Some(executor)) = (definition, executor) else {
        return CallPreparation::error(call, format!("Tool {} not found", call.name));
    };

    let arguments = match executor.prepare_arguments(call).await {
        Ok(arguments) => arguments,
        Err(message) => return CallPreparation::error(call, message),
    };
    if let Err(message) = executor.validate_arguments(definition, &arguments) {
        return CallPreparation::error(call, message);
    }
    let mut prepared = ToolCall {
        arguments,
        ..call.clone()
    };

    if hooks.before_tool_call.is_some() {
        let decision = match hooks.try_invoke_before_tool_call(&prepared).await {
            Ok(decision) => decision,
            // A failing hook is an error result, not a failed run.
            Err(message) => return CallPreparation::error(call, message),
        };
        // The hook may have awaited for a long time (a permission prompt);
        // an abort that landed meanwhile wins over its decision.
        if signal.is_cancelled() {
            return CallPreparation::Immediate {
                result: aborted_tool_result(call),
                terminate: false,
            };
        }
        if decision.block {
            let reason = decision
                .reason
                .filter(|reason| !reason.is_empty())
                .unwrap_or_else(|| "Tool execution was blocked".to_string());
            return CallPreparation::Immediate {
                result: error_tool_result(call, reason),
                terminate: decision.terminate,
            };
        }
        // A hook may have patched the arguments (upstream's "mutate
        // `event.input` in place"): the executor runs the patched call.
        if let Some(input) = decision.input {
            prepared.arguments = input;
        }
    }
    if signal.is_cancelled() {
        return CallPreparation::Immediate {
            result: aborted_tool_result(call),
            terminate: false,
        };
    }
    CallPreparation::Execute(prepared)
}

/// Validation of tool-call arguments against a tool's JSON Schema.
///
/// Upstream validates with a compiled TypeBox/JSON-Schema validator after
/// coercing mis-typed primitives (`validateToolArguments`,
/// `packages/ai/src/utils/validation.ts`). This crate keeps a small,
/// dependency-free validator (it also builds for `wasm32`) covering `type`,
/// `required`, `enum` / `const`, `properties`, `items` (single schema or
/// tuple), `additionalProperties`, `allOf`, `anyOf` and `oneOf`. Everything
/// else in a schema is ignored, so a loose extension schema never rejects a
/// call: unknown properties are only rejected when the schema says
/// `additionalProperties: false`.
///
/// Coercion is the executor's job (it runs inside
/// [`ToolExecutor::prepare_arguments`] / [`ToolExecutor::execute`]), so a
/// primitive whose upstream coercion (`"5"` for a number, `1` for a boolean,
/// `null` for a string ...) would make it match the declared type is
/// accepted here and left for the executor to coerce.
///
/// The error text follows upstream's shape so the model sees the same
/// feedback: `Validation failed for tool "<name>":` followed by one
/// `  - <path>: <message>` line per problem and the received arguments.
pub fn validate_tool_arguments(
    definition: &ToolDefinition,
    arguments: &Value,
) -> Result<(), String> {
    let mut problems: Vec<String> = Vec::new();
    check_value(
        arguments,
        &definition.parameters,
        "root",
        true,
        &mut problems,
    );
    if problems.is_empty() {
        return Ok(());
    }
    let received =
        serde_json::to_string_pretty(arguments).unwrap_or_else(|_| arguments.to_string());
    Err(format!(
        "Validation failed for tool \"{}\":\n{}\n\nReceived arguments:\n{received}",
        definition.name,
        problems.join("\n")
    ))
}

fn schema_types(schema: &Value) -> Vec<&str> {
    match schema.get("type") {
        Some(Value::String(ty)) => vec![ty.as_str()],
        Some(Value::Array(types)) => types.iter().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    }
}

fn matches_type(value: &Value, ty: &str) -> bool {
    match ty {
        "string" => value.is_string(),
        "number" => value.is_number(),
        "integer" => match value {
            Value::Number(number) => {
                number.is_i64()
                    || number.is_u64()
                    || number.as_f64().is_some_and(|float| float.fract() == 0.0)
            }
            _ => false,
        },
        "boolean" => value.is_boolean(),
        "null" => value.is_null(),
        "array" => value.is_array(),
        "object" => value.is_object(),
        _ => true,
    }
}

/// Upstream `coercePrimitiveByType`, reduced to "would it match afterwards".
fn coerces_to_type(value: &Value, ty: &str) -> bool {
    match ty {
        "number" | "integer" => match value {
            Value::Null | Value::Bool(_) => true,
            Value::String(text) => text
                .trim()
                .parse::<f64>()
                .ok()
                .filter(|parsed| parsed.is_finite())
                .is_some_and(|parsed| ty == "number" || parsed.fract() == 0.0),
            _ => false,
        },
        "boolean" => match value {
            Value::Null => true,
            Value::String(text) => text == "true" || text == "false",
            Value::Number(number) => number.as_f64().is_some_and(|n| n == 0.0 || n == 1.0),
            _ => false,
        },
        "string" => matches!(value, Value::Null | Value::Number(_) | Value::Bool(_)),
        "null" => match value {
            Value::String(text) => text.is_empty(),
            Value::Bool(flag) => !flag,
            Value::Number(number) => number.as_f64().is_some_and(|n| n == 0.0),
            _ => false,
        },
        _ => false,
    }
}

fn child_path(path: &str, key: &str) -> String {
    if path == "root" {
        key.to_string()
    } else {
        format!("{path}.{key}")
    }
}

fn is_valid(value: &Value, schema: &Value) -> bool {
    let mut problems = Vec::new();
    check_value(value, schema, "root", false, &mut problems);
    problems.is_empty()
}

fn check_value(value: &Value, schema: &Value, path: &str, root: bool, problems: &mut Vec<String>) {
    let Value::Object(schema_map) = schema else {
        return;
    };
    if let Some(Value::Array(all_of)) = schema_map.get("allOf") {
        for nested in all_of {
            check_value(value, nested, path, root, problems);
        }
    }
    for keyword in ["anyOf", "oneOf"] {
        if let Some(Value::Array(alternatives)) = schema_map.get(keyword) {
            if !alternatives.is_empty()
                && !alternatives
                    .iter()
                    .any(|alternative| is_valid(value, alternative))
            {
                problems.push(format!("  - {path}: must match a schema in {keyword}"));
                return;
            }
        }
    }
    if let Some(Value::Array(options)) = schema_map.get("enum") {
        if !options.iter().any(|option| option == value) {
            problems.push(format!(
                "  - {path}: must be equal to one of the allowed values"
            ));
            return;
        }
    }
    if let Some(constant) = schema_map.get("const") {
        if constant != value {
            problems.push(format!("  - {path}: must be equal to constant"));
            return;
        }
    }

    let types = schema_types(schema);
    if !types.is_empty()
        && !types
            .iter()
            .any(|ty| matches_type(value, ty) || coerces_to_type(value, ty))
    {
        // A root `null` is how providers send an argument-less call; for an
        // object schema it falls through to the `required` check below.
        if !(root && value.is_null() && types.contains(&"object")) {
            problems.push(format!("  - {path}: must be {}", types.join(" or ")));
        }
        if !(root && value.is_null()) {
            return;
        }
    }

    match value {
        Value::Object(map) => check_object(map, schema_map, path, problems),
        Value::Null if root => check_object(&serde_json::Map::new(), schema_map, path, problems),
        Value::Array(items) => check_array(items, schema_map, path, problems),
        _ => {}
    }
}

fn check_object(
    map: &serde_json::Map<String, Value>,
    schema: &serde_json::Map<String, Value>,
    path: &str,
    problems: &mut Vec<String>,
) {
    let required: Vec<&str> = match schema.get("required") {
        Some(Value::Array(required)) => required.iter().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    };
    for name in &required {
        if map.get(*name).is_none_or(Value::is_null) {
            problems.push(format!(
                "  - {}: must have required property '{name}'",
                child_path(path, name)
            ));
        }
    }
    let properties = schema.get("properties").and_then(Value::as_object);
    if let Some(properties) = properties {
        for (key, property_schema) in properties {
            let Some(item) = map.get(key) else { continue };
            // Upstream drops a `null` for an optional property before
            // validating (`normalizeOptionalNulls`); a missing required one
            // is already reported above.
            if item.is_null() {
                continue;
            }
            check_value(
                item,
                property_schema,
                &child_path(path, key),
                false,
                problems,
            );
        }
    }
    match schema.get("additionalProperties") {
        Some(Value::Bool(false)) => {
            for key in map.keys() {
                if !properties.is_some_and(|properties| properties.contains_key(key)) {
                    problems.push(format!(
                        "  - {path}: must not have additional property '{key}'"
                    ));
                }
            }
        }
        Some(extra @ Value::Object(_)) => {
            for (key, item) in map {
                if !properties.is_some_and(|properties| properties.contains_key(key)) {
                    check_value(item, extra, &child_path(path, key), false, problems);
                }
            }
        }
        _ => {}
    }
}

fn check_array(
    items: &[Value],
    schema: &serde_json::Map<String, Value>,
    path: &str,
    problems: &mut Vec<String>,
) {
    match schema.get("items") {
        Some(item_schema @ Value::Object(_)) => {
            for (index, item) in items.iter().enumerate() {
                check_value(
                    item,
                    item_schema,
                    &format!("{path}[{index}]"),
                    false,
                    problems,
                );
            }
        }
        Some(Value::Array(tuple)) => {
            for (index, item) in items.iter().enumerate() {
                if let Some(item_schema) = tuple.get(index) {
                    check_value(
                        item,
                        item_schema,
                        &format!("{path}[{index}]"),
                        false,
                        problems,
                    );
                }
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn definition(parameters: Value) -> ToolDefinition {
        ToolDefinition {
            name: "read".to_string(),
            label: "read".to_string(),
            description: String::new(),
            parameters,
            metadata: None,
        }
    }

    #[test]
    fn missing_required_property_fails_with_upstream_shape() {
        let def = definition(serde_json::json!({
            "type": "object",
            "required": ["path"],
            "properties": {"path": {"type": "string"}}
        }));
        let error = validate_tool_arguments(&def, &serde_json::json!({})).unwrap_err();
        assert!(error.starts_with("Validation failed for tool \"read\":\n  - path:"));
        assert!(error.contains("Received arguments:\n{}"));
        assert!(validate_tool_arguments(&def, &serde_json::json!({"path": "a"})).is_ok());
    }

    #[test]
    fn non_object_arguments_fail_an_object_schema() {
        let def = definition(serde_json::json!({"type": "object"}));
        assert!(validate_tool_arguments(&def, &serde_json::json!("x")).is_err());
        assert!(validate_tool_arguments(&def, &Value::Null).is_ok());
    }
}
