//! `typebox/value` and `typebox/compile` — the validator half of TypeBox.
//!
//! An extension declares a tool with `Type.Object(...)` and then has to check
//! data against that same schema at run time, which is what these two subpaths
//! are for. They used to fall through to the missing-package stub: the import
//! linked (the stub answers every name) and the first `Check(...)` threw
//! "not implemented". Five of the twenty-two installed packages in the local
//! corpus were in exactly that state — loaded, then dead on first use — which
//! is why the assertions here are about *answers*, not about linking.
//!
//! The validator behind them is the `jsonschema` crate through one host op, so
//! these tests also pin the dialect: the schemas are the ones `Type.Object`
//! emits, not hand-written JSON Schema.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

use pi_extensions::{ExtensionEntry, HostOptions, JsExtensionHost, ToolContext};
use serde_json::json;

static SCRATCH_COUNTER: AtomicU32 = AtomicU32::new(0);

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build tokio runtime")
}

/// A unique scratch directory, removed when the test ends.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let unique = SCRATCH_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "pi_typebox_value/{}-{name}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create scratch dir");
        Self(dir)
    }

    fn as_str(&self) -> String {
        self.0.to_string_lossy().into_owned()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Run one probe extension and return its `details`.
fn probe(name: &str, source: &str) -> serde_json::Value {
    rt().block_on(async {
        let scratch = Scratch::new(name);
        let host = JsExtensionHost::with_options(HostOptions {
            tool_context: ToolContext {
                mode: "print".to_string(),
                has_ui: false,
                cwd: scratch.as_str(),
                project_trusted: true,
            },
            ..HostOptions::default()
        })
        .await
        .expect("host");
        host.load(
            ExtensionEntry {
                source: PathBuf::from(format!("/tmp/pi_typebox_value/{name}.mjs")),
                id: name.to_string(),
                label: None,
                package_root: None,
            },
            source,
        )
        .await
        .expect("load probe extension");

        let outcome = host
            .execute_tool(name, &json!({ "dir": scratch.as_str() }).to_string())
            .await
            .expect("execute probe");
        assert!(!outcome.is_error, "{outcome:?}");
        outcome.details.expect("details")
    })
}

/// `Check` and `Errors` answer for schemas `Type.*` actually builds.
#[test]
fn check_and_errors_validate_typebox_schemas() {
    let details = probe(
        "typebox_check",
        r#"
            import { Type } from "typebox";
            import { Check, Errors } from "typebox/value";

            export default function (pi) {
                pi.registerTool({
                    name: "typebox_check",
                    label: "typebox check",
                    description: "validates against a Type.Object schema",
                    parameters: { type: "object", properties: {} },
                    execute: async () => {
                        const schema = Type.Object({
                            name: Type.String(),
                            port: Type.Number({ minimum: 1, maximum: 65535 }),
                            tags: Type.Optional(Type.Array(Type.String())),
                            mode: Type.Union([Type.Literal("fast"), Type.Literal("safe")]),
                        });

                        const good = { name: "server", port: 8080, tags: ["a"], mode: "fast" };
                        const wrongType = { name: "server", port: "8080", mode: "fast" };
                        const outOfRange = { name: "server", port: 70000, mode: "safe" };
                        const missing = { port: 80, mode: "fast" };
                        const badUnion = { name: "x", port: 80, mode: "turbo" };

                        const errors = Errors(schema, missing);
                        const rangeErrors = Errors(schema, outOfRange);
                        const typeErrors = Errors(schema, wrongType);

                        return {
                            content: [{ type: "text", text: "ok" }],
                            details: {
                                good: Check(schema, good),
                                wrongType: Check(schema, wrongType),
                                outOfRange: Check(schema, outOfRange),
                                missing: Check(schema, missing),
                                badUnion: Check(schema, badUnion),
                                // The optional member really is optional:
                                // the same object without `tags` still passes.
                                optionalAbsent: Check(schema, { name: "s", port: 1, mode: "safe" }),
                                errorCount: errors.length,
                                errorShape: errors.length > 0 ? Object.keys(errors[0]) : [],
                                firstMessage: errors.length > 0 ? errors[0].message : null,
                                firstPath: errors.length > 0 ? errors[0].instancePath : null,
                                // A *property* failure carries the path; a
                                // `required` failure points at the object
                                // itself, which is the `jsonschema` crate's
                                // convention and node's TypeBox's too.
                                rangePath: rangeErrors.length > 0 ? rangeErrors[0].instancePath : null,
                                typePath: typeErrors.length > 0 ? typeErrors[0].instancePath : null,
                            },
                        };
                    },
                });
            }
        "#,
    );

    assert_eq!(details["good"], json!(true), "{details}");
    assert_eq!(
        details["wrongType"],
        json!(false),
        "`port: \"8080\"` is not a number: {details}"
    );
    assert_eq!(
        details["outOfRange"],
        json!(false),
        "`maximum: 65535` has to bite: {details}"
    );
    assert_eq!(
        details["missing"],
        json!(false),
        "a required member: {details}"
    );
    assert_eq!(
        details["badUnion"],
        json!(false),
        "a union of literals: {details}"
    );
    assert_eq!(details["optionalAbsent"], json!(true), "{details}");
    assert!(
        details["errorCount"].as_u64().unwrap_or(0) >= 1,
        "the failure has to be reported: {details}"
    );
    assert_eq!(
        details["firstPath"],
        json!(""),
        "a missing member is reported against its object: {details}"
    );
    assert_eq!(
        details["rangePath"],
        json!("/port"),
        "a property failure names the property: {details}"
    );
    assert_eq!(
        details["typePath"],
        json!("/port"),
        "a type failure names the property too: {details}"
    );
}

/// `Compile(schema)` binds the schema once and answers the same questions.
#[test]
fn compile_binds_one_schema_and_answers_like_check() {
    let details = probe(
        "typebox_compile",
        r#"
            import { Type } from "typebox";
            import { Compile } from "typebox/compile";
            import { Check } from "typebox/value";

            export default function (pi) {
                pi.registerTool({
                    name: "typebox_compile",
                    label: "typebox compile",
                    description: "compiles a schema once",
                    parameters: { type: "object", properties: {} },
                    execute: async () => {
                        const schema = Type.Object({ id: Type.Integer({ minimum: 1 }) });
                        const compiled = Compile(schema);
                        const agree = (value) =>
                            compiled.Check(value) === Check(schema, value);
                        return {
                            content: [{ type: "text", text: "ok" }],
                            details: {
                                good: compiled.Check({ id: 3 }),
                                bad: compiled.Check({ id: 0 }),
                                wrongType: compiled.Check({ id: "3" }),
                                agreesOnGood: agree({ id: 1 }),
                                agreesOnBad: agree({ id: -1 }),
                                errorsOnBad: compiled.Errors({ id: -1 }).length,
                                compiledKeys: Object.keys(compiled).sort(),
                            },
                        };
                    },
                });
            }
        "#,
    );

    assert_eq!(details["good"], json!(true), "{details}");
    assert_eq!(
        details["bad"],
        json!(false),
        "`minimum: 1` has to bite: {details}"
    );
    assert_eq!(details["wrongType"], json!(false), "{details}");
    assert_eq!(
        details["agreesOnGood"],
        json!(true),
        "`Compile` and `Check` must not disagree: {details}"
    );
    assert_eq!(details["agreesOnBad"], json!(true), "{details}");
    assert!(
        details["errorsOnBad"].as_u64().unwrap_or(0) >= 1,
        "{details}"
    );
    assert_eq!(
        details["compiledKeys"],
        json!(["Check", "Errors"]),
        "the compiled validator carries what it claims to: {details}"
    );
}

/// `Convert` moves a value toward the schema, which is what its call site in
/// the corpus does with the result.
#[test]
fn convert_moves_values_toward_the_schema() {
    let details = probe(
        "typebox_convert",
        r#"
            import { Type } from "typebox";
            import { Convert } from "typebox/value";

            export default function (pi) {
                pi.registerTool({
                    name: "typebox_convert",
                    label: "typebox convert",
                    description: "coerces values toward a schema",
                    parameters: { type: "object", properties: {} },
                    execute: async () => {
                        return {
                            content: [{ type: "text", text: "ok" }],
                            details: {
                                numberFromString: Convert(Type.Number(), "42"),
                                numberFromBlank: Convert(Type.Number(), "  "),
                                numberFromBoolean: Convert(Type.Number(), true),
                                stringFromNumber: Convert(Type.String(), 42),
                                booleanFromString: Convert(Type.Boolean(), "true"),
                                booleanFromOne: Convert(Type.Boolean(), 1),
                                arrayFromScalar: Convert(Type.Array(Type.Number()), 7),
                                arrayFromStrings: Convert(Type.Array(Type.Number()), ["1", "2"]),
                                // The object case recurses into `properties`
                                // and leaves unknown keys as they are, which
                                // is what an extension reading a config blob
                                // depends on.
                                objectRecurses: Convert(
                                    Type.Object({ port: Type.Number(), name: Type.String() }),
                                    { port: "3000", name: 7, extra: true },
                                ),
                                // A kind this host does not convert comes back
                                // untouched rather than guessed at.
                                untouched: Convert({}, { keep: "me" }),
                            },
                        };
                    },
                });
            }
        "#,
    );

    assert_eq!(details["numberFromString"], json!(42), "{details}");
    assert_eq!(
        details["numberFromBlank"],
        json!("  "),
        "a blank string is not a number: {details}"
    );
    assert_eq!(details["numberFromBoolean"], json!(1), "{details}");
    assert_eq!(details["stringFromNumber"], json!("42"), "{details}");
    assert_eq!(details["booleanFromString"], json!(true), "{details}");
    assert_eq!(details["booleanFromOne"], json!(true), "{details}");
    assert_eq!(details["arrayFromScalar"], json!([7]), "{details}");
    assert_eq!(details["arrayFromStrings"], json!([1, 2]), "{details}");
    assert_eq!(
        details["objectRecurses"],
        json!({"port": 3000, "name": "7", "extra": true}),
        "{details}"
    );
    assert_eq!(details["untouched"], json!({"keep": "me"}), "{details}");
}

/// `Default` fills, `Clean` drops, `Decode` composes them with `Convert` —
/// the three transforms that make TypeBox's value module a pipeline rather
/// than a predicate.
#[test]
fn default_clean_and_decode_transform_a_value_toward_the_schema() {
    let details = probe(
        "typebox_decode",
        r#"
            import { Type } from "typebox";
            import { Default, Clean, Decode, Check } from "typebox/value";

            export default function (pi) {
                pi.registerTool({
                    name: "typebox_decode",
                    label: "typebox decode",
                    description: "runs the value pipeline",
                    parameters: { type: "object", properties: {} },
                    execute: async () => {
                        const schema = Type.Object({
                            name: Type.String(),
                            port: Type.Number({ default: 8080 }),
                            tags: Type.Array(Type.String()),
                        });

                        const decoded = Decode(schema, {
                            name: 42,
                            tags: ["a", 7],
                            stray: true,
                        });

                        // A schema that admits extras keeps them: cleaning a
                        // value whose schema allows `additionalProperties`
                        // would lose data the caller meant to keep.
                        const openSchema = Type.Object(
                            { name: Type.String() },
                            { additionalProperties: true },
                        );

                        return {
                            content: [{ type: "text", text: "ok" }],
                            details: {
                                defaulted: Default(schema, { name: "s", tags: [] }),
                                // A present `null` is not "missing".
                                defaultUntouched: Default(schema, { name: "s", tags: [], port: null }).port,
                                cleaned: Clean(schema, { name: "s", port: 1, tags: [], stray: true }),
                                keptExtra: Clean(openSchema, { name: "s", extra: 1 }),
                                decoded,
                                decodedValidates: Check(schema, decoded),
                                nestedDefaults: Default(
                                    Type.Object({ nested: Type.Object({ depth: Type.Number({ default: 3 }) }) }),
                                    { nested: {} },
                                ),
                            },
                        };
                    },
                });
            }
        "#,
    );

    assert_eq!(
        details["defaulted"],
        json!({"name": "s", "tags": [], "port": 8080}),
        "{details}"
    );
    assert_eq!(
        details["defaultUntouched"],
        json!(null),
        "a present null is not a missing member: {details}"
    );
    assert_eq!(
        details["cleaned"],
        json!({"name": "s", "port": 1, "tags": []}),
        "`stray` is not in the schema: {details}"
    );
    assert_eq!(
        details["keptExtra"],
        json!({"name": "s", "extra": 1}),
        "an open schema keeps its extras: {details}"
    );
    assert_eq!(
        details["decoded"],
        json!({"name": "42", "port": 8080, "tags": ["a", "7"]}),
        "defaults, then conversion, then cleaning: {details}"
    );
    assert_eq!(
        details["decodedValidates"],
        json!(true),
        "the decoded value satisfies its own schema: {details}"
    );
    assert_eq!(
        details["nestedDefaults"],
        json!({"nested": {"depth": 3}}),
        "defaults reach into a nested object: {details}"
    );
}
