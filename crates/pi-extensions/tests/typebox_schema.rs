//! `typebox`'s schema algebra, end to end through `registerTool`.
//!
//! `tests/host.rs` already pins the common shapes (`Type.Object`, the
//! `@sinclair/typebox` alias, a rejected `Type.Literal(null)`). What it does
//! not reach is the two derivations that moved into Rust in the P3 round —
//! `Type.Enum`'s reverse-mapping filter and `Type.Record`'s literal-key walk
//! — so this file covers exactly those, plus the two things the move itself
//! could have broken: the order contract and the SDK re-export.
//!
//! The observable surface is one thing: the `parameters` JSON the host
//! records for a registered tool. That is the whole point of the module —
//! upstream extensions declare tool parameters with `Type.*` and the model
//! receives the result — so asserting anywhere else would be asserting a
//! detail no extension depends on.

use std::path::PathBuf;

use pi_extensions::{ExtensionEntry, JsExtensionHost};
use serde_json::{json, Value};

fn entry(id: &str) -> ExtensionEntry {
    ExtensionEntry {
        source: PathBuf::from(format!("/tmp/pi_typebox_schema/{id}.mjs")),
        id: id.to_string(),
        label: None,
        package_root: None,
    }
}

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build tokio runtime")
}

/// Load `source` as an extension and return the `parameters` of the single
/// tool it registered.
fn parameters_of(id: &str, source: &str) -> Value {
    rt().block_on(async {
        let host = JsExtensionHost::new().await.expect("host");
        host.load(entry(id), source).await.expect("load");
        let tools = host.registered_tools();
        assert_eq!(tools.len(), 1, "{tools:?}");
        tools[0].parameters.clone()
    })
}

/// A TypeScript numeric enum compiles to an object carrying reverse mappings
/// in both directions, and the *declared* members are the numbers. The Rust
/// rule drops the two string values the compiler added; getting it backwards
/// emits `[0, 1]` where the extension wrote `["Low", "High"]`, which is a
/// schema the model can never satisfy.
#[test]
fn a_typescript_numeric_enum_keeps_its_declared_members() {
    assert_eq!(
        parameters_of(
            "numeric-enum",
            r#"
                import { Type } from "typebox";
                const Level = { 0: "Low", 1: "High", Low: 0, High: 1 };
                export default function (pi) {
                    pi.registerTool({
                        name: "pick", label: "Pick", description: "pick",
                        parameters: Type.Object({ level: Type.Enum(Level) }),
                        execute: () => ({ content: [] }),
                    });
                }
            "#,
        ),
        json!({
            "type": "object",
            "required": ["level"],
            "properties": { "level": { "enum": [0, 1] } }
        })
    );
}

/// A string enum has no reverse mappings, and its members come back in
/// declaration order. This is the case `serde_json::Map` would get wrong —
/// it is sorted by key — and the reason the caller's `Object.keys` order
/// travels over the bridge beside the map.
#[test]
fn a_string_enum_keeps_its_declaration_order() {
    for (id, expected, source) in [
        (
            "declaration-order",
            json!(["z", "a", "m"]),
            r#"
                import { Type } from "typebox";
                export default function (pi) {
                    pi.registerTool({
                        name: "pick", label: "Pick", description: "pick",
                        parameters: Type.Object({
                            level: Type.Enum({ Zebra: "z", Apple: "a", Mango: "m" }),
                        }),
                        execute: () => ({ content: [] }),
                    });
                }
            "#,
        ),
        // The second key set already *is* sorted, so together the two show
        // the order is the caller's and not an accident of the alphabet:
        // a `serde_json::Map` round trip would answer `a, m, z` for both.
        (
            "already-sorted",
            json!(["a", "m", "z"]),
            r#"
                import { Type } from "typebox";
                export default function (pi) {
                    pi.registerTool({
                        name: "pick", label: "Pick", description: "pick",
                        parameters: Type.Object({
                            level: Type.Enum({ Apple: "a", Mango: "m", Zebra: "z" }),
                        }),
                        execute: () => ({ content: [] }),
                    });
                }
            "#,
        ),
    ] {
        assert_eq!(
            parameters_of(id, source),
            json!({
                "type": "object",
                "required": ["level"],
                "properties": { "level": { "enum": expected } }
            }),
            "{id}: a string enum must keep the order it was written in"
        );
    }
}

/// `Type.Record` walks the key schema: a literal set expands to
/// `properties` + `required`, anything else becomes `patternProperties`.
#[test]
fn a_literal_record_key_expands_to_properties() {
    assert_eq!(
        parameters_of(
            "record-literal",
            r#"
                import { Type } from "typebox";
                export default function (pi) {
                    pi.registerTool({
                        name: "bag", label: "Bag", description: "bag",
                        parameters: Type.Object({
                            byName: Type.Record(Type.Literal("alpha"), Type.Number()),
                            byEnum: Type.Record(Type.Enum(["x", "y"]), Type.Boolean()),
                        }),
                        execute: () => ({ content: [] }),
                    });
                }
            "#,
        ),
        json!({
            "type": "object",
            "required": ["byName", "byEnum"],
            "properties": {
                "byName": {
                    "type": "object",
                    "required": ["alpha"],
                    "properties": { "alpha": { "type": "number" } }
                },
                "byEnum": {
                    "type": "object",
                    "required": ["x", "y"],
                    "properties": {
                        "x": { "type": "boolean" },
                        "y": { "type": "boolean" }
                    }
                }
            }
        })
    );
}

/// A union of literals is one key set, not three — which is why the rule is
/// a recursive walk and not a lookup.
#[test]
fn a_union_of_literals_is_one_record_key_set() {
    assert_eq!(
        parameters_of(
            "record-union",
            r#"
                import { Type } from "typebox";
                export default function (pi) {
                    pi.registerTool({
                        name: "bag", label: "Bag", description: "bag",
                        parameters: Type.Object({
                            by: Type.Record(
                                Type.Union([Type.Literal("a"), Type.Literal("b")]),
                                Type.String(),
                            ),
                        }),
                        execute: () => ({ content: [] }),
                    });
                }
            "#,
        ),
        json!({
            "type": "object",
            "required": ["by"],
            "properties": {
                "by": {
                    "type": "object",
                    "required": ["a", "b"],
                    "properties": { "a": { "type": "string" }, "b": { "type": "string" } }
                }
            }
        })
    );
}

/// One non-literal branch makes the whole union a pattern. Picking the
/// literal half instead would silently drop a key the caller declared, and
/// a model that satisfies the schema would still be rejected by the handler.
#[test]
fn a_mixed_union_record_key_falls_back_to_a_pattern() {
    assert_eq!(
        parameters_of(
            "record-mixed-union",
            r#"
                import { Type } from "typebox";
                export default function (pi) {
                    pi.registerTool({
                        name: "bag", label: "Bag", description: "bag",
                        parameters: Type.Object({
                            by: Type.Record(
                                Type.Union([Type.Literal("a"), Type.String()]),
                                Type.String(),
                            ),
                            free: Type.Record(Type.String(), Type.String()),
                        }),
                        execute: () => ({ content: [] }),
                    });
                }
            "#,
        ),
        json!({
            "type": "object",
            "required": ["by", "free"],
            "properties": {
                "by": {
                    "type": "object",
                    "patternProperties": { "^.*$": { "type": "string" } }
                },
                "free": {
                    "type": "object",
                    "patternProperties": { "^.*$": { "type": "string" } }
                }
            }
        })
    );
}

/// `Type.Partial` reads the `Optional` markers the fragment owns and drops
/// `required`. It is the half of the module that could *not* move to Rust —
/// the marker is a non-enumerable symbol on the caller's own object — so it
/// is worth pinning from the outside.
#[test]
fn partial_drops_required_without_touching_the_caller() {
    assert_eq!(
        parameters_of(
            "partial",
            r#"
                import { Type } from "typebox";
                const base = Type.Object({ a: Type.String(), b: Type.Number() });
                export default function (pi) {
                    pi.registerTool({
                        name: "patch", label: "Patch", description: "patch",
                        parameters: Type.Partial(base),
                        execute: () => ({ content: [] }),
                    });
                }
            "#,
        ),
        json!({
            "type": "object",
            "properties": {
                "a": { "type": "string" },
                "b": { "type": "number" }
            }
        })
    );
}

/// `@earendil-works/pi-ai` re-exports `Type`, and `typebox` is Rust-owned:
/// its install script runs *after* the prelude, so the re-export is a lazy
/// getter rather than a captured value. Both halves of that have to hold —
/// the named import has to link, and the export has to stay visible to
/// `Object.keys`, the export table and the manifest.
#[test]
fn the_sdk_re_export_of_type_is_lazy_but_still_an_export() {
    let observed = rt().block_on(async {
        let host = JsExtensionHost::new().await.expect("host");
        host.load(
            entry("sdk-type-reexport"),
            r#"
                import { Type, StringEnum } from "@earendil-works/pi-ai";
                import * as piAi from "@earendil-works/pi-ai";
                export default function (pi) {
                    pi.registerTool({
                        name: "pick", label: "Pick", description: "pick",
                        parameters: Type.Object({
                            level: Type.Enum({ Low: "low" }),
                            viaHelper: StringEnum(["a", "b"]),
                        }),
                        execute: () => ({ content: [] }),
                    });
                    pi.registerTool({
                        name: "keys",
                        label: "keys",
                        description: "reports the namespace keys",
                        parameters: Type.Object({}),
                        execute: () => ({
                            content: [{ type: "text", text: Object.keys(piAi).sort().join(",") }],
                        }),
                    });
                }
            "#,
        )
        .await
        .expect("load");
        let tools = host.registered_tools();
        assert_eq!(tools.len(), 2, "{tools:?}");
        let outcome = host
            .execute_tool("keys", "{}")
            .await
            .expect("run the keys tool");
        (tools[0].parameters.clone(), outcome.content)
    });

    assert_eq!(
        observed.0,
        json!({
            "type": "object",
            "required": ["level", "viaHelper"],
            "properties": {
                "level": { "enum": ["low"] },
                "viaHelper": { "type": "string", "enum": ["a", "b"] }
            }
        })
    );
    let text = observed.1[0]["text"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    assert!(
        text.contains("Type"),
        "the lazy re-export must still be an own enumerable export: {text}"
    );
}
