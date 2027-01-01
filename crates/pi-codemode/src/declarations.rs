//! TypeScript declarations for the script-visible API: tools, globals, and JSON Schema types.

use crate::identifier::{is_identifier, to_codemode_identifier};
use crate::source::js_trim;
use crate::types::{CodemodeJsonSchema, CodemodeTool};
use serde_json::{Map, Value};
use std::collections::HashSet;

const INDENT: &str = "  ";
/// Largest rendered input type, in characters, before it becomes `unknown`.
pub const DEFAULT_INPUT_SCHEMA_MAX_CHARS: usize = 16_000;
/// Local `$ref` expansions per rendered schema, so shared definitions cannot blow up the output.
const MAX_REF_EXPANSIONS: usize = 32;
/// JSON Schema keywords with a number or string value shown as `@keyword value` property tags.
const TAG_KEYWORDS: [&str; 11] = [
    "minimum",
    "exclusiveMinimum",
    "maximum",
    "exclusiveMaximum",
    "multipleOf",
    "minLength",
    "maxLength",
    "pattern",
    "format",
    "minItems",
    "maxItems",
];
/// Tag keywords whose values all hold at once, so only the largest (lower) or smallest (upper) matters.
const LOWER_BOUNDS: [&str; 4] = ["minimum", "exclusiveMinimum", "minLength", "minItems"];
const UPPER_BOUNDS: [&str; 4] = ["maximum", "exclusiveMaximum", "maxLength", "maxItems"];
/// Longest property tag; longer ones (large defaults, long patterns) are left out.
const MAX_TAG_CHARS: usize = 80;

/// Characters that end a `//` comment.
fn is_line_terminator(ch: char) -> bool {
    matches!(ch, '\r' | '\n' | '\u{2028}' | '\u{2029}')
}

/// JavaScript `string.length`: UTF-16 code units.
fn js_len(text: &str) -> usize {
    text.encode_utf16().count()
}

/// What the declaration functions need from a tool.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ToolDeclaration {
    pub name: String,
    pub description: Option<String>,
    pub input_schema: Option<CodemodeJsonSchema>,
    pub output_schema: Option<CodemodeJsonSchema>,
}

impl ToolDeclaration {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            ..Self::default()
        }
    }
}

impl From<&CodemodeTool> for ToolDeclaration {
    fn from(tool: &CodemodeTool) -> Self {
        Self {
            name: tool.name.clone(),
            description: tool.description.clone(),
            input_schema: tool.input_schema.clone(),
            output_schema: tool.output_schema.clone(),
        }
    }
}

/// Render TypeScript declarations for the script-visible API. Tools become members of
/// `declare const tools`, globals become `declare function` statements, and `ns.member` globals
/// members of `declare const ns`. Descriptions become doc comments; schemas become types.
pub fn render_declarations(tools: &[CodemodeTool], globals: &[CodemodeTool]) -> String {
    let mut sections: Vec<String> = Vec::new();
    if !tools.is_empty() {
        let members: Vec<String> = tools
            .iter()
            .map(|tool| {
                format!(
                    "{}{INDENT}{}",
                    doc_comment(tool.description.as_deref(), INDENT),
                    render_tool_signature(&ToolDeclaration::from(tool), None)
                )
            })
            .collect();
        sections.push(format!(
            "declare const tools: {{\n{}\n}};",
            members.join("\n")
        ));
    }
    let mut namespaces: Vec<(String, Vec<String>)> = Vec::new();
    for global in globals {
        let Some(dot) = global.name.find('.') else {
            sections.push(render_global(
                &format!("declare function {}", global.name),
                global,
                "",
            ));
            continue;
        };
        let namespace = &global.name[..dot];
        let rendered = render_global(&global.name[dot + 1..], global, INDENT);
        match namespaces.iter_mut().find(|(name, _)| name == namespace) {
            Some((_, members)) => members.push(rendered),
            None => namespaces.push((namespace.to_string(), vec![rendered])),
        }
    }
    for (namespace, members) in namespaces {
        sections.push(format!(
            "declare const {namespace}: {{\n{}\n}};",
            members.join("\n")
        ));
    }
    sections.join("\n\n")
}

/// One tool as a member of the `tools` object: `name(args: T): Promise<R>;` with the name as the
/// identifier scripts use. Input types longer than `input_max_chars` render as `unknown`.
pub fn render_tool_signature(tool: &ToolDeclaration, input_max_chars: Option<usize>) -> String {
    let input = match &tool.input_schema {
        None => "unknown".to_string(),
        Some(schema) => schema_to_type(
            schema,
            Some(input_max_chars.unwrap_or(DEFAULT_INPUT_SCHEMA_MAX_CHARS)),
        ),
    };
    format!(
        "{}(args: {input}): Promise<{}>;",
        to_codemode_identifier(&tool.name),
        render_tool_output_type(tool.output_schema.as_ref())
    )
}

/// A tool's sample: the description followed by the tool's declaration. Used for tool listings
/// and `ALL_TOOLS` entries.
pub fn render_tool_sample(tool: &ToolDeclaration, input_max_chars: Option<usize>) -> String {
    let declaration = format!(
        "declare const tools: {{ {} }};",
        render_tool_signature(tool, input_max_chars)
    );
    format!(
        "{}\n\ncodemode tool declaration:\n```ts\n{declaration}\n```",
        js_trim(tool.description.as_deref().unwrap_or(""))
    )
}

/// The type a tool call resolves to: the output schema's type, and `unknown` without a schema.
pub fn render_tool_output_type(schema: Option<&CodemodeJsonSchema>) -> String {
    match schema {
        None => "unknown".to_string(),
        Some(schema) => schema_to_type(schema, None),
    }
}

fn render_global(head: &str, global: &CodemodeTool, indent: &str) -> String {
    let doc = doc_comment(global.description.as_deref(), indent);
    if let Some(signature) = &global.signature {
        return format!("{doc}{indent}{head}{signature};");
    }
    let input = global
        .input_schema
        .as_ref()
        .map_or_else(|| "unknown".to_string(), |s| schema_to_type(s, None));
    let output = global
        .output_schema
        .as_ref()
        .map_or_else(|| "unknown".to_string(), |s| schema_to_type(s, None));
    format!("{doc}{indent}{head}(args: {input}): Promise<{output}>;")
}

fn doc_comment(description: Option<&str>, indent: &str) -> String {
    let text = js_trim(description.unwrap_or(""));
    if text.is_empty() {
        return String::new();
    }
    let escaped = text.replace("*/", "*\\/");
    let lines: Vec<&str> = split_lines(&escaped);
    if lines.len() == 1 {
        return format!("{indent}/** {} */\n", lines[0]);
    }
    let body: Vec<String> = lines
        .iter()
        .map(|line| {
            if line.is_empty() {
                format!("{indent} *")
            } else {
                format!("{indent} * {line}")
            }
        })
        .collect();
    format!("{indent}/**\n{}\n{indent} */\n", body.join("\n"))
}

/// `split(/\r?\n/)`.
fn split_lines(text: &str) -> Vec<&str> {
    text.split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .collect()
}

fn property_key(name: &str) -> String {
    if is_identifier(name) {
        name.to_string()
    } else {
        serde_json::to_string(name).unwrap_or_else(|_| format!("\"{name}\""))
    }
}

fn union(types: Vec<String>) -> String {
    let mut unique: Vec<String> = Vec::new();
    for ty in types {
        if !unique.contains(&ty) {
            unique.push(ty);
        }
    }
    if unique.iter().any(|ty| ty == "unknown") {
        return "unknown".to_string();
    }
    if unique.is_empty() {
        "never".to_string()
    } else {
        unique.join(" | ")
    }
}

/// Convert a JSON Schema to a TypeScript type expression: objects on one line
/// (`{ a: string; b?: number; }`) with properties sorted by name, or one property per line with
/// `//` comments when a property has a description or constraints the type cannot express
/// (`// @integer @minimum 1 @default 20`); `Array<T>` for arrays. Local references
/// (`#/$defs/...`, `#/definitions/...`) resolve against `schema`; recursive and remote references
/// render as `unknown`. A result longer than `max_chars` is rendered again without the constraint
/// tags, and renders as `unknown` if it is still too long.
pub fn schema_to_type(schema: &CodemodeJsonSchema, max_chars: Option<usize>) -> String {
    let render = |tags: bool| {
        let mut context = SchemaContext {
            root: schema,
            resolving: HashSet::new(),
            expansions: 0,
            tags,
        };
        to_type(schema, &mut context)
    };
    let ty = render(true);
    let Some(max) = max_chars else {
        return ty;
    };
    if js_len(&ty) <= max {
        return ty;
    }
    let untagged = render(false);
    if js_len(&untagged) <= max {
        untagged
    } else {
        "unknown".to_string()
    }
}

struct SchemaContext<'a> {
    root: &'a Value,
    /// References being expanded on the current path, to stop at recursive types.
    resolving: HashSet<String>,
    expansions: usize,
    /// Whether property comments include constraint tags.
    tags: bool,
}

/// `decodeURIComponent`; `None` on malformed input (where JavaScript throws).
fn percent_decode(segment: &str) -> Option<String> {
    let bytes = segment.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let hex = segment.get(index + 1..index + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn resolve_ref<'a>(reference: &str, root: &'a Value) -> Option<&'a Value> {
    if reference != "#" && !reference.starts_with("#/") {
        return None;
    }
    let mut current = root;
    let path = reference.get(2..).unwrap_or("");
    for segment in path.split('/').filter(|s| !s.is_empty()) {
        let key = percent_decode(segment)?
            .replace("~1", "/")
            .replace("~0", "~");
        current = current.as_object()?.get(&key)?;
    }
    match current {
        Value::Bool(_) | Value::Object(_) => Some(current),
        _ => None,
    }
}

fn to_type(schema: &Value, context: &mut SchemaContext<'_>) -> String {
    let object = match schema {
        Value::Bool(true) => return "unknown".to_string(),
        Value::Bool(false) => return "never".to_string(),
        Value::Object(object) => object,
        _ => return "unknown".to_string(),
    };
    if let Some(Value::String(reference)) = object.get("$ref") {
        if context.resolving.contains(reference) || context.expansions >= MAX_REF_EXPANSIONS {
            return "unknown".to_string();
        }
        let Some(target) = resolve_ref(reference, context.root) else {
            return "unknown".to_string();
        };
        context.expansions += 1;
        context.resolving.insert(reference.clone());
        let rendered = to_type(target, context);
        context.resolving.remove(reference);
        return rendered;
    }

    if let Some(constant) = object.get("const") {
        return serde_json::to_string(constant).unwrap_or_else(|_| "unknown".to_string());
    }
    if let Some(Value::Array(values)) = object.get("enum") {
        return union(
            values
                .iter()
                .map(|v| serde_json::to_string(v).unwrap_or_else(|_| "unknown".to_string()))
                .collect(),
        );
    }

    let variants = match (object.get("anyOf"), object.get("oneOf")) {
        (Some(Value::Array(variants)), _) => Some(variants),
        (_, Some(Value::Array(variants))) => Some(variants),
        _ => None,
    };
    if let Some(variants) = variants {
        return union(variants.iter().map(|v| to_type(v, context)).collect());
    }
    if let Some(Value::Array(parts)) = object.get("allOf") {
        let rendered: Vec<String> = parts
            .iter()
            .map(|part| to_type(part, context))
            .filter(|part| part != "unknown")
            .collect();
        if rendered.is_empty() {
            return "unknown".to_string();
        }
        return rendered
            .into_iter()
            .map(|part| {
                if part.contains(" | ") {
                    format!("({part})")
                } else {
                    part
                }
            })
            .collect::<Vec<_>>()
            .join(" & ");
    }

    match object.get("type") {
        Some(Value::Array(types)) => {
            let rendered = types
                .iter()
                .map(|entry| {
                    let mut single = object.clone();
                    single.insert("type".to_string(), entry.clone());
                    to_type(&Value::Object(single), context)
                })
                .collect();
            union(rendered)
        }
        Some(Value::String(name)) => match name.as_str() {
            "string" => "string".to_string(),
            "number" | "integer" => "number".to_string(),
            "boolean" => "boolean".to_string(),
            "null" => "null".to_string(),
            "array" => array_type(object, context),
            "object" => object_type(object, context),
            _ => "unknown".to_string(),
        },
        Some(_) => "unknown".to_string(),
        None => {
            if object.contains_key("properties")
                || object.contains_key("additionalProperties")
                || object.contains_key("required")
            {
                return object_type(object, context);
            }
            if object.contains_key("items") || object.contains_key("prefixItems") {
                return array_type(object, context);
            }
            "unknown".to_string()
        }
    }
}

fn array_type(schema: &Map<String, Value>, context: &mut SchemaContext<'_>) -> String {
    if let Some(items) = schema.get("items") {
        if !items.is_array() {
            return format!("Array<{}>", to_type(items, context));
        }
    }
    let tuple: &[Value] = match (schema.get("prefixItems"), schema.get("items")) {
        (Some(Value::Array(items)), _) => items,
        (_, Some(Value::Array(items))) => items,
        _ => &[],
    };
    if !tuple.is_empty() {
        let rendered: Vec<String> = tuple.iter().map(|item| to_type(item, context)).collect();
        return format!("[{}]", rendered.join(", "));
    }
    "unknown[]".to_string()
}

fn description_of(property: Option<&Value>) -> String {
    match property
        .and_then(|p| p.as_object())
        .and_then(|o| o.get("description"))
    {
        Some(Value::String(description)) => js_trim(description).to_string(),
        _ => String::new(),
    }
}

/// JavaScript `${number}`.
pub(crate) fn js_number_to_string(value: f64) -> String {
    if value.is_nan() {
        return "NaN".to_string();
    }
    if value.is_infinite() {
        return if value > 0.0 { "Infinity" } else { "-Infinity" }.to_string();
    }
    if value == 0.0 {
        return "0".to_string();
    }
    let magnitude = value.abs();
    if (1e-6..1e21).contains(&magnitude) {
        if value.fract() == 0.0 {
            return format!("{value:.0}");
        }
        return format!("{value}");
    }
    let exponent = format!("{value:e}");
    match exponent.split_once('e') {
        Some((mantissa, exp)) if !exp.starts_with('-') => format!("{mantissa}e+{exp}"),
        _ => exponent,
    }
}

fn is_integer_type(schema: &Map<String, Value>) -> bool {
    match schema.get("type") {
        Some(Value::String(name)) => name == "integer",
        Some(Value::Array(types)) => types.iter().any(|t| t.as_str() == Some("integer")),
        _ => false,
    }
}

/// Constraints of a property that its TypeScript type cannot express, as JSDoc-style tags:
/// `@integer @minimum 1 @maximum 100 @default 20`. Empty when there are none.
fn constraint_tags(schema: Option<&Value>) -> String {
    let Some(Value::Object(property)) = schema else {
        return String::new();
    };
    // Optional fields such as Pydantic's `int | None` keep their constraints in the non-null branch.
    // The branch's constraints apply together with the property's, so both are read.
    let variants = match property.get("anyOf") {
        Some(Value::Array(variants)) => Some(variants),
        _ => match property.get("oneOf") {
            Some(Value::Array(variants)) => Some(variants),
            _ => None,
        },
    };
    let non_null: Vec<&Value> = variants
        .map(|variants| {
            variants
                .iter()
                .filter(|variant| {
                    variant
                        .as_object()
                        .and_then(|o| o.get("type"))
                        .and_then(|t| t.as_str())
                        != Some("null")
                })
                .collect()
        })
        .unwrap_or_default();
    let branch = if non_null.len() == 1 {
        non_null[0].as_object()
    } else {
        None
    };
    let mut branches: Vec<&Map<String, Value>> = vec![property];
    if let Some(branch) = branch {
        branches.push(branch);
    }
    // Draft-04 and OpenAPI 3.0 make `minimum`/`maximum` exclusive with a boolean
    // `exclusiveMinimum`/`exclusiveMaximum`.
    let schemas: Vec<Map<String, Value>> = branches
        .into_iter()
        .map(|schema| {
            let mut schema = schema.clone();
            if schema.get("exclusiveMinimum") == Some(&Value::Bool(true)) {
                match schema.remove("minimum") {
                    Some(minimum) => schema.insert("exclusiveMinimum".to_string(), minimum),
                    None => schema.remove("exclusiveMinimum"),
                };
            }
            if schema.get("exclusiveMaximum") == Some(&Value::Bool(true)) {
                match schema.remove("maximum") {
                    Some(maximum) => schema.insert("exclusiveMaximum".to_string(), maximum),
                    None => schema.remove("exclusiveMaximum"),
                };
            }
            schema
        })
        .collect();

    let mut tags: Vec<String> = Vec::new();
    if schemas.iter().any(is_integer_type) {
        tags.push("@integer".to_string());
    }
    for keyword in TAG_KEYWORDS {
        let values: Vec<Option<&Value>> = schemas.iter().map(|s| s.get(keyword)).collect();
        let lower = LOWER_BOUNDS.contains(&keyword);
        if lower || UPPER_BOUNDS.contains(&keyword) {
            let numbers: Vec<f64> = values
                .iter()
                .filter_map(|v| v.and_then(|v| v.as_f64()))
                .collect();
            if numbers.is_empty() {
                continue;
            }
            let bound = if lower {
                numbers.iter().copied().fold(f64::NEG_INFINITY, f64::max)
            } else {
                numbers.iter().copied().fold(f64::INFINITY, f64::min)
            };
            tags.push(format!("@{keyword} {}", js_number_to_string(bound)));
            continue;
        }
        let mut seen: Vec<&Value> = Vec::new();
        for value in values.into_iter().flatten() {
            if seen.contains(&value) {
                continue;
            }
            seen.push(value);
            match value {
                Value::Number(n) => tags.push(format!(
                    "@{keyword} {}",
                    js_number_to_string(n.as_f64().unwrap_or(f64::NAN))
                )),
                Value::String(s) => tags.push(format!("@{keyword} {s}")),
                _ => {}
            }
        }
    }
    if schemas
        .iter()
        .any(|s| s.get("uniqueItems") == Some(&Value::Bool(true)))
    {
        tags.push("@uniqueItems".to_string());
    }
    // Annotations, unlike constraints, come from the property itself.
    if let Some(default) = property.get("default") {
        if !default.is_null() {
            tags.push(format!(
                "@default {}",
                serde_json::to_string(default).unwrap_or_default()
            ));
        }
    }
    if property.get("deprecated") == Some(&Value::Bool(true)) {
        tags.push("@deprecated".to_string());
    }
    tags.into_iter()
        .filter(|tag| js_len(tag) <= MAX_TAG_CHARS)
        .map(|tag| {
            let mut escaped = String::with_capacity(tag.len());
            for ch in tag.chars() {
                if is_line_terminator(ch) {
                    escaped.push_str(&format!("\\u{:04x}", ch as u32));
                } else {
                    escaped.push(ch);
                }
            }
            escaped
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Object keys sorted like `Array.prototype.sort()`: by UTF-16 code units.
fn sorted_keys(properties: &Map<String, Value>) -> Vec<&String> {
    let mut names: Vec<&String> = properties.keys().collect();
    names.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
    names
}

fn object_type(schema: &Map<String, Value>, context: &mut SchemaContext<'_>) -> String {
    let empty = Map::new();
    let properties = match schema.get("properties") {
        Some(Value::Object(properties)) => properties,
        _ => &empty,
    };
    let required: HashSet<&str> = match schema.get("required") {
        Some(Value::Array(required)) => required.iter().filter_map(|v| v.as_str()).collect(),
        _ => HashSet::new(),
    };
    let names = sorted_keys(properties);
    let mut members: Vec<String> = names
        .iter()
        .map(|name| {
            let optional = if required.contains(name.as_str()) {
                ""
            } else {
                "?"
            };
            format!(
                "{}{optional}: {};",
                property_key(name),
                to_type(&properties[name.as_str()], context)
            )
        })
        .collect();
    match schema.get("additionalProperties") {
        Some(Value::Bool(false)) => {}
        Some(additional) => {
            let ty = if *additional == Value::Bool(true) {
                "unknown".to_string()
            } else {
                to_type(additional, context)
            };
            members.push(format!("[key: string]: {ty};"));
        }
        None if names.is_empty() => members.push("[key: string]: unknown;".to_string()),
        None => {}
    }
    if members.is_empty() {
        return "{}".to_string();
    }
    let comments: Vec<Vec<String>> = names
        .iter()
        .map(|name| {
            let property = properties.get(name.as_str());
            let mut lines: Vec<String> = description_of(property)
                .split(is_line_terminator)
                .map(|line| js_trim(line).to_string())
                .filter(|line| !line.is_empty())
                .collect();
            let tags = if context.tags {
                constraint_tags(property)
            } else {
                String::new()
            };
            if !tags.is_empty() {
                lines.push(tags);
            }
            lines
        })
        .collect();
    if comments.iter().all(|comment| comment.is_empty()) {
        return format!("{{ {} }}", members.join(" "));
    }

    let mut lines = vec!["{".to_string()];
    for (index, comment) in comments.iter().enumerate() {
        for line in comment {
            lines.push(format!("{INDENT}// {line}"));
        }
        lines.push(format!(
            "{INDENT}{}",
            members[index].replace('\n', &format!("\n{INDENT}"))
        ));
    }
    for member in &members[names.len()..] {
        lines.push(format!("{INDENT}{member}"));
    }
    lines.push("}".to_string());
    lines.join("\n")
}
