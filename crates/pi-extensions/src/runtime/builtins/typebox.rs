//! `typebox` — owned by Rust, with the schema builder's live-value half left
//! in one JavaScript fragment.
//!
//! # What is Rust here, and what the move changed
//!
//! Upstream extensions declare tool parameters with `Type.Object(...)` and the
//! host ships the result to the model as JSON Schema, so every byte of this
//! module is a compatibility surface. This file takes over:
//!
//! * the object itself ([`INSTALL_SCRIPT`], evaluated once at boot);
//! * the export list ([`EXPORTS`], checked name-for-name against what the
//!   script published);
//! * the `typebox` / `@sinclair/typebox` identity;
//! * the two derivations that are *rules* rather than object literals —
//!   [`enum_members`] and [`literal_keys_of`] — with the unit tests that
//!   check them exhaustively without an engine.
//!
//! # What stayed in JavaScript, and why it had to
//!
//! `Type.Optional` marks a schema with a non-enumerable `Symbol.for` and hands
//! the *same object* back; `Type.Object` then reads that marker off the
//! caller's own property values to decide `required`. The marker is a live
//! value bound to object identity, and a `host_node_call` round trip cannot
//! reconstruct it: `JSON.stringify` drops non-enumerable keys — which is
//! exactly why the host's `registerTool` path must not see them — and the
//! schema handed back would be a copy, so a later `Type.Partial` on the
//! caller's object would read nothing.
//!
//! The remaining builders are object literals. Moving `{ type: "string" }`
//! into Rust would buy a JSON round trip per call and no rule at all.
//!
//! # The order contract
//!
//! [`enum_members`] is the one place where order is load-bearing, and it
//! cannot be recovered on this side: [`serde_json::Map`] is a `BTreeMap`, so a
//! parsed enum object arrives sorted by key. `Type.Enum({ Low: "low", High:
//! "high" })` would emit `["high", "low"]` — a *different schema*, not the
//! same one written differently, and `tests/host.rs`
//! (`esm_typebox_sinclair_alias_and_enum`) asserts on those exact bytes. So
//! the caller's own `Object.keys` order travels beside the map and this side
//! iterates that, not the parsed one. [`literal_keys_of`] needs no such care:
//! everything it walks is an array, and arrays keep their order.

use super::VirtualModule;

/// `typebox` (and the historical `@sinclair/typebox`).
pub(crate) const MODULE: VirtualModule = VirtualModule {
    specifier: "typebox",
    aliases: &["@sinclair/typebox"],
    exports: EXPORTS,
    install_script: INSTALL_SCRIPT,
};

/// The `typebox` subpaths this host implements when no package on disk does.
///
/// These two are **not** virtual modules, and the difference matters. A
/// virtual module is resolved before any filesystem work, which is right for
/// `node:path` — a name that could never be a file — and wrong here: a project
/// that installs the real `typebox` package ships its own `value` / `compile`
/// subpaths, and those have to win. Registering them as virtual would shadow
/// the installed package for every extension in the process, which is exactly
/// what `tests/package_imports.rs` (`a_subpath_import_reaches_its_own_file`)
/// refuses to allow.
///
/// So the host answers them from the *stub* position instead — where the
/// loader already lands when a bare specifier resolves to no package — and
/// what it answers there is a real ES module rather than the thrower stub.
/// An extension that imports `typebox/value` with the dependency installed
/// gets the dependency; without it, it gets working validation backed by the
/// `schema.validate` op, which is the outcome the five packages in the local
/// corpus needed and the stub could not give them.
pub(crate) fn stub_implementation(specifier: &str) -> Option<&'static str> {
    match specifier {
        "typebox/value" | "@sinclair/typebox/value" => Some(VALUE_MODULE_SOURCE),
        "typebox/compile" | "@sinclair/typebox/compile" => Some(COMPILE_MODULE_SOURCE),
        _ => None,
    }
}

const VALUE_MODULE_SOURCE: &str = include_str!("../../../runtime/typebox-value-module.js");

const COMPILE_MODULE_SOURCE: &str = include_str!("../../../runtime/typebox-compile-module.js");

/// Every name `typebox/value` publishes, `default` excluded.
///
/// `Value` is the namespace object TypeBox also publishes at the top level of
/// the subpath (`import { Value } from "typebox/value"` and
/// `import Value from "typebox/value"` are both real call shapes in the
/// corpus), and it carries the same two functions.
/// Every name `typebox/compile` publishes, `default` excluded.
/// Every name `typebox` publishes, `default` excluded.
pub(crate) const EXPORTS: &[&str] = &["Type", "Kind"];

/// The module object and its historical alias.
const INSTALL_SCRIPT: &str = concat!(
    "(() => {\n",
    include_str!("../../../runtime/typebox-module.js"),
    "\n})();\n"
);

/// The declared members of a TypeBox `Type.Enum` argument.
///
/// `values` is the caller's enum object and `order` its own `Object.keys`
/// sequence — see the module docs for why the order cannot come from here.
///
/// Two rules, both from TypeBox v1:
///
/// * a TypeScript enum object carries **reverse mappings** for its numeric
///   members (`enum Level { Low, High }` compiles to `{ 0: "Low", 1: "High",
///   Low: 0, High: 1 }`). TypeBox keeps only the declared members, so a
///   string value whose key maps back to that string's index is a reverse
///   mapping and is dropped;
/// * the survivors are de-duplicated, because a heterogeneous enum can map
///   two keys to the same value.
pub(crate) fn enum_members(order: &[String], values: &serde_json::Value) -> Vec<serde_json::Value> {
    let serde_json::Value::Object(map) = values else {
        return Vec::new();
    };
    let mut members: Vec<serde_json::Value> = Vec::with_capacity(order.len());
    for key in order {
        let Some(value) = map.get(key) else {
            continue;
        };
        // `values[value] === Number(key)` is the reverse-mapping test. The
        // key is a string, so a non-numeric key can never satisfy it, which
        // is why the `Number(key)` comparison does not need a numeric parse
        // on this side: only `value` has to be a string for the branch to
        // apply at all, and then `map[value]` has to be a number equal to the
        // key read as a number.
        if let serde_json::Value::String(text) = value {
            let maps_back = match map.get(text.as_str()) {
                Some(serde_json::Value::Number(number)) => {
                    number.as_f64() == key.parse::<f64>().ok()
                }
                _ => false,
            };
            if maps_back {
                continue;
            }
        }
        if !members.contains(value) {
            members.push(value.clone());
        }
    }
    members
}

/// The literal keys of a record key schema, or `None` when the key is a
/// pattern (`Type.String()` and friends) and TypeBox would emit
/// `patternProperties` instead of `properties`.
///
/// The walk is the same one TypeBox v1 does, and it is a walk rather than a
/// lookup because the three shapes that carry literal keys can nest: a union
/// of literals is one record key set, not three.
pub(crate) fn literal_keys_of(schema: &serde_json::Value) -> Option<Vec<String>> {
    let serde_json::Value::Object(map) = schema else {
        return None;
    };
    if let Some(serde_json::Value::String(text)) = map.get("const") {
        return Some(vec![text.clone()]);
    }
    if let Some(serde_json::Value::Array(values)) = map.get("enum") {
        if values
            .iter()
            .all(|value| matches!(value, serde_json::Value::String(_)))
        {
            return Some(
                values
                    .iter()
                    .map(|value| match value {
                        serde_json::Value::String(text) => text.clone(),
                        _ => String::new(),
                    })
                    .collect(),
            );
        }
    }
    if let Some(serde_json::Value::Array(branches)) = map.get("anyOf") {
        let mut keys = Vec::new();
        for branch in branches {
            // One non-literal branch makes the whole union a pattern: a
            // record with a literal key set *and* a catch-all is not a shape
            // TypeBox can express, and picking the literal half would drop
            // keys the caller declared.
            keys.extend(literal_keys_of(branch)?);
        }
        return Some(keys);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn members(pairs: &[(&str, serde_json::Value)]) -> Vec<serde_json::Value> {
        let order: Vec<String> = pairs.iter().map(|(key, _)| (*key).to_string()).collect();
        let mut map = serde_json::Map::new();
        for (key, value) in pairs {
            map.insert((*key).to_string(), value.clone());
        }
        enum_members(&order, &serde_json::Value::Object(map))
    }

    #[test]
    fn the_export_list_matches_the_script() {
        for name in EXPORTS {
            assert!(
                INSTALL_SCRIPT.contains(&format!("{name}:")),
                "`{name}` is declared but the fragment does not publish it"
            );
        }
        assert_eq!(EXPORTS.len(), 2);
    }

    #[test]
    fn the_fragment_registers_both_specifiers() {
        for specifier in ["typebox", "@sinclair/typebox"] {
            assert!(
                INSTALL_SCRIPT
                    .contains(&format!("globalThis.__pi_virtual_modules[\"{specifier}\"]")),
                "the fragment does not register `{specifier}`"
            );
        }
    }

    /// The fragment may only reach the documented globals and the registry.
    /// A dependency on the prelude's lexical scope would be invisible here
    /// and a boot failure there.
    #[test]
    fn the_fragment_depends_only_on_documented_globals() {
        assert!(INSTALL_SCRIPT.contains("__pi_node_call"));
        assert!(INSTALL_SCRIPT.contains("__pi_virtual_modules"));
        // Comments are stripped first: the fragment's own header explains the
        // module in prose that mentions `import`, and a substring check over
        // prose is a check that would have to be re-tuned on every rewording.
        let code: String = INSTALL_SCRIPT
            .lines()
            .map(|line| match line.find("//") {
                Some(at) => &line[..at],
                None => line,
            })
            .collect::<Vec<_>>()
            .join("\n");
        // Names that only exist in the prelude's lexical scope. Reaching one
        // would compile here and fail at boot there, which is the failure
        // mode this check exists to catch.
        for forbidden in [
            "__pi_sdk_",
            "__pi_import",
            "__pi_buffer_ctor",
            "require(",
            "import ",
        ] {
            assert!(
                !code.contains(forbidden),
                "the fragment reaches `{forbidden}`, which it may not"
            );
        }
    }

    /// A string enum keeps its declaration order, not its sorted-key order.
    /// This is the case `serde_json::Map` would get wrong, so it is the one
    /// that has to be asserted on the *inputs*, not just the outputs.
    #[test]
    fn a_string_enum_keeps_its_declaration_order() {
        assert_eq!(
            members(&[("Low", json!("low")), ("High", json!("high"))]),
            vec![json!("low"), json!("high")]
        );
        // The same map, read the way `serde_json` would have ordered it.
        assert_eq!(
            members(&[("High", json!("high")), ("Low", json!("low"))]),
            vec![json!("high"), json!("low")]
        );
    }

    /// A TypeScript numeric enum compiles to an object that carries reverse
    /// mappings in *both* directions: `enum Level { Low, High }` is
    /// `{ 0: "Low", 1: "High", Low: 0, High: 1 }`. The declared members are
    /// the numbers, and the two string values are the reverse mappings the
    /// compiler added -- so the answer is `[0, 1]`, and dropping the numbers
    /// instead would emit a schema the model can never satisfy.
    #[test]
    fn reverse_mappings_are_dropped() {
        assert_eq!(
            members(&[
                ("0", json!("Low")),
                ("1", json!("High")),
                ("Low", json!(0)),
                ("High", json!(1)),
            ]),
            vec![json!(0), json!(1)]
        );
    }

    /// The same rule on a *string* enum, whose reverse mappings are absent:
    /// `enum Level { Low = "low" }` is just `{ Low: "low" }`.
    #[test]
    fn a_string_enum_object_is_all_members() {
        assert_eq!(
            members(&[("Low", json!("low")), ("High", json!("high"))]),
            vec![json!("low"), json!("high")]
        );
    }

    #[test]
    fn a_string_value_that_maps_back_to_a_numeric_key_is_kept() {
        // `{ 0: "A", A: "not a number" }` is not a reverse mapping: the test
        // is `values[value] === Number(key)`, and `A` maps to a string.
        assert_eq!(
            members(&[("0", json!("A")), ("A", json!("not a number"))]),
            vec![json!("A"), json!("not a number")]
        );
    }

    #[test]
    fn duplicate_members_are_collapsed() {
        assert_eq!(
            members(&[("A", json!("same")), ("B", json!("same"))]),
            vec![json!("same")]
        );
    }

    #[test]
    fn a_mixed_enum_keeps_every_distinct_member() {
        assert_eq!(
            members(&[("A", json!(1)), ("B", json!("b")), ("C", json!(true))]),
            vec![json!(1), json!("b"), json!(true)]
        );
    }

    #[test]
    fn literal_keys_come_from_const_enum_and_union() {
        assert_eq!(
            literal_keys_of(&json!({ "const": "a" })),
            Some(vec!["a".into()])
        );
        assert_eq!(
            literal_keys_of(&json!({ "enum": ["a", "b"] })),
            Some(vec!["a".into(), "b".into()])
        );
        assert_eq!(
            literal_keys_of(&json!({ "anyOf": [{ "const": "a" }, { "enum": ["b", "c"] }] })),
            Some(vec!["a".into(), "b".into(), "c".into()])
        );
    }

    /// A pattern key, a numeric enum and a mixed union all expand to
    /// `patternProperties`, which is the `None` case.
    #[test]
    fn a_non_literal_key_is_a_pattern() {
        assert_eq!(literal_keys_of(&json!({ "type": "string" })), None);
        assert_eq!(literal_keys_of(&json!({ "enum": [1, 2] })), None);
        assert_eq!(
            literal_keys_of(&json!({ "anyOf": [{ "const": "a" }, { "type": "string" }] })),
            None
        );
        assert_eq!(literal_keys_of(&json!({})), None);
        assert_eq!(literal_keys_of(&json!("not an object")), None);
    }
}
