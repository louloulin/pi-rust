//! `node:assert` and `node:assert/strict`.
//!
//! Assert is the most-imported builtin the shim was still missing (99 corpus
//! files), and the cheapest: it only reads the values it is handed, so it adds
//! no host op and needs no capability declaration. It sits on the ungated
//! surface alongside `os.eol`.
//!
//! The tests are weighted toward the *distinctions*, not the happy paths. A
//! wrong `deepEqual` — comparing prototypes when it should not, skipping them
//! when it should, treating `+0` and `-0` as equal — passes every "does it
//! throw" test and silently changes what a library author's own suite means.
//! So each comparison mode is pinned against the cases that separate it from
//! its neighbours, and the `assert/strict` aliasing is pinned by identity,
//! because code branches on `strict.equal === strict.strictEqual`.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

use pi_extensions::{ExtensionEntry, HostOptions, JsExtensionHost, ToolContext};
use serde_json::{json, Value};

static SCRATCH_COUNTER: AtomicU32 = AtomicU32::new(0);

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build tokio runtime")
}

struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let unique = SCRATCH_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("pi_assert/{}-{name}-{unique}", std::process::id()));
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

fn entry_at(id: &str, path: &str) -> ExtensionEntry {
    ExtensionEntry {
        source: PathBuf::from(path),
        id: id.to_string(),
        label: None,
        package_root: None,
    }
}

async fn host_with_cwd(cwd: &str) -> JsExtensionHost {
    JsExtensionHost::with_options(HostOptions {
        tool_context: ToolContext {
            mode: "print".to_string(),
            has_ui: false,
            cwd: cwd.to_string(),
            project_trusted: true,
        },
        ..HostOptions::default()
    })
    .await
    .expect("host")
}

fn probe(name: &str, source: &str) -> Value {
    let runtime = rt();
    runtime.block_on(async {
        let scratch = Scratch::new(name);
        let host = host_with_cwd(&scratch.as_str()).await;
        host.load(
            entry_at(name, &format!("/tmp/pi_assert/{name}.mjs")),
            source,
        )
        .await
        .unwrap_or_else(|e| panic!("load {name}: {e}"));
        let outcome = host
            .execute_tool("probe", "{}")
            .await
            .unwrap_or_else(|e| panic!("execute {name}: {e}"));
        assert!(!outcome.is_error, "{name} reported an error: {outcome:?}");
        outcome.details.expect("details")
    })
}

/// Does `fn` throw, and what kind of error?
///
/// Assert's whole product is "throws, and names the problem", so the tests
/// assert on the *class* of failure as well as its presence. A
/// `TypeError: x is not a function` where an `AssertionError` was expected is
/// a broken shim, and "it threw" would have hidden it.
fn tool_source(body: &str) -> String {
    format!(
        r#"
            import assert from "node:assert";
            import * as assertNs from "node:assert";
            import strict from "node:assert/strict";
            import * as strictNs from "node:assert/strict";
            export default function (pi) {{
                pi.registerTool({{
                    name: "probe",
                    label: "probe",
                    description: "assert probe",
                    parameters: {{ type: "object", properties: {{}} }},
                    execute: async () => {{
                        const seen = {{}};
                        // Record whether `fn` threw, and if so the error's
                        // name, code and operator — the fields library authors
                        // actually branch on.
                        const attempt = (key, fn) => {{
                            try {{ fn(); seen[key] = "passed"; }}
                            catch (err) {{
                                seen[key] = {{
                                    threw: true,
                                    name: err && err.name,
                                    code: err && err.code,
                                    operator: err && err.operator,
                                    isAssertionError: err instanceof assert.AssertionError,
                                    isError: err instanceof Error,
                                    hasActual: "actual" in (err || {{}}),
                                    // `actual`/`expected` are what an author
                                    // reads to work out which side was wrong.
                                    actual: err && err.actual,
                                    expected: err && err.expected,
                                    hasExpected: "expected" in (err || {{}}),
                                    message: err && typeof err.message === "string"
                                        ? err.message.split("\n")[0]
                                        : undefined,
                                }};
                            }}
                        }};
                        {body}
                        return {{ content: [{{ type: "text", text: "ok" }}], details: seen }};
                    }},
                }});
            }}
        "#
    )
}

/// The comparison modes differ in exactly three ways: `==` vs `===` for
/// primitives, prototype comparison in the deep modes, and `-0`/`NaN`.
#[test]
fn the_comparison_modes_differ_where_they_are_supposed_to() {
    let d = probe(
        "modes",
        &tool_source(
            r#"
            // Loose vs strict primitives: "1" == 1.
            attempt("equalLooseString", () => assert.equal("1", 1));
            attempt("equalStrictString", () => assert.strictEqual("1", 1));
            // notEqual mirrors it.
            attempt("notEqualLoose", () => assert.notEqual("1", 1));
            attempt("notEqualStrict", () => assert.notStrictEqual("1", 1));
            // null == undefined, and only loosely.
            attempt("equalLooseNullish", () => assert.equal(null, undefined));
            attempt("equalStrictNullish", () => assert.strictEqual(null, undefined));
            // Object.is semantics: NaN equals NaN, +0 does not equal -0.
            attempt("strictEqualNaN", () => assert.strictEqual(NaN, NaN));
            attempt("equalZeroes", () => assert.equal(0, -0));
            attempt("strictEqualZeroes", () => assert.strictEqual(0, -0));
            // The happy paths still pass.
            attempt("equalHappy", () => assert.equal(1, 1));
            attempt("strictEqualHappy", () => assert.strictEqual("a", "a"));
            // Prototypes: loose deep ignores them, strict deep requires them.
            class Box { constructor() { this.v = 1; } }
            attempt("deepEqualAcrossPrototypes", () =>
                assert.deepEqual(new Box(), { v: 1 }));
            attempt("deepStrictEqualAcrossPrototypes", () =>
                assert.deepStrictEqual(new Box(), { v: 1 }));
            attempt("deepEqualNullProto", () =>
                assert.deepEqual({}, Object.create(null)));
            attempt("deepStrictEqualSameProto", () =>
                assert.deepStrictEqual({ a: [1, { b: 2 }] }, { a: [1, { b: 2 }] }));
            attempt("deepStrictEqualNestedDiffers", () =>
                assert.deepStrictEqual({ a: [1, { b: 2 }] }, { a: [1, { b: 3 }] }));
            // Key-count and key-presence differences.
            attempt("deepStrictEqualKeyCount", () =>
                assert.deepStrictEqual({ a: 1 }, { a: 1, b: 2 }));
            attempt("deepStrictEqualKeyName", () =>
                assert.deepStrictEqual({ a: 1 }, { b: 1 }));
            // Dates, regexps, typed arrays.
            attempt("deepStrictEqualDates", () =>
                assert.deepStrictEqual(new Date(0), new Date(0)));
            attempt("deepStrictEqualDatesDiffer", () =>
                assert.deepStrictEqual(new Date(0), new Date(1)));
            attempt("deepStrictEqualRegExps", () =>
                assert.deepStrictEqual(/a/g, /a/g));
            attempt("deepStrictEqualRegExpsFlags", () =>
                assert.deepStrictEqual(/a/g, /a/i));
            attempt("deepStrictEqualTypedArrays", () =>
                assert.deepStrictEqual(new Uint8Array([1, 2]), new Uint8Array([1, 2])));
            attempt("deepStrictEqualTypedArraysDiffer", () =>
                assert.deepStrictEqual(new Uint8Array([1, 2]), new Uint8Array([1, 3])));
            // notDeep* is the mirror.
            attempt("notDeepStrictEqual", () => assert.notDeepStrictEqual({ a: 1 }, { a: 2 }));
            attempt("notDeepStrictEqualSame", () => assert.notDeepStrictEqual({ a: 1 }, { a: 1 }));
            "#,
        ),
    );

    // Loose primitives pass; strict ones throw an AssertionError.
    assert_eq!(d["equalLooseString"], "passed");
    assert_eq!(d["equalStrictString"]["threw"], true);
    assert_eq!(d["equalStrictString"]["isAssertionError"], true);
    assert_eq!(d["equalStrictString"]["operator"], "strictEqual");
    assert_eq!(d["notEqualLoose"]["threw"], true);
    assert_eq!(d["notEqualStrict"], "passed");
    assert_eq!(d["equalLooseNullish"], "passed");
    assert_eq!(d["equalStrictNullish"]["threw"], true);

    // Object.is: NaN === NaN, 0 !== -0.
    assert_eq!(d["strictEqualNaN"], "passed", "Object.is(NaN, NaN)");
    assert_eq!(
        d["equalZeroes"], "passed",
        "loose == treats 0 and -0 as equal"
    );
    assert_eq!(
        d["strictEqualZeroes"]["threw"], true,
        "Object.is(0, -0) is false"
    );

    // Prototypes.
    assert_eq!(
        d["deepEqualAcrossPrototypes"], "passed",
        "loose deep ignores prototypes"
    );
    assert_eq!(
        d["deepStrictEqualAcrossPrototypes"]["threw"], true,
        "strict deep requires them"
    );
    assert_eq!(d["deepEqualNullProto"], "passed");
    assert_eq!(d["deepStrictEqualSameProto"], "passed");
    assert_eq!(d["deepStrictEqualNestedDiffers"]["threw"], true);
    assert_eq!(d["deepStrictEqualKeyCount"]["threw"], true);
    assert_eq!(d["deepStrictEqualKeyName"]["threw"], true);

    // Dates / regexps / typed arrays.
    assert_eq!(d["deepStrictEqualDates"], "passed");
    assert_eq!(d["deepStrictEqualDatesDiffer"]["threw"], true);
    assert_eq!(d["deepStrictEqualRegExps"], "passed");
    assert_eq!(
        d["deepStrictEqualRegExpsFlags"]["threw"], true,
        "flags are part of a regexp's identity"
    );
    assert_eq!(d["deepStrictEqualTypedArrays"], "passed");
    assert_eq!(d["deepStrictEqualTypedArraysDiffer"]["threw"], true);
    assert_eq!(d["notDeepStrictEqual"], "passed");
    assert_eq!(d["notDeepStrictEqualSame"]["threw"], true);
}

/// The callable form, `ok`, `match`, `ifError` and `fail`.
#[test]
fn the_falsy_and_pattern_assertions_behave() {
    let d = probe(
        "falsy",
        &tool_source(
            r#"
            // `assert` is callable and is `ok`.
            attempt("callableTrue", () => assert(1));
            attempt("callableFalse", () => assert(0));
            attempt("okTrue", () => assert.ok("truthy"));
            attempt("okEmptyString", () => assert.ok(""));
            attempt("okNaN", () => assert.ok(NaN));
            // A falsy failure names the operator and the expectation.
            attempt("okFalse", () => assert.ok(false));
            // match / doesNotMatch.
            attempt("matchHit", () => assert.match("hello world", /wor/));
            attempt("matchMiss", () => assert.match("hello", /nope/));
            attempt("doesNotMatchHit", () => assert.doesNotMatch("hello", /nope/));
            attempt("doesNotMatchMiss", () => assert.doesNotMatch("hello", /ell/));
            attempt("matchBadRegExp", () => assert.match("x", "notaregexp"));
            attempt("matchNonString", () => assert.match(42, /x/));
            // ifError throws the value when it is one, passes otherwise.
            attempt("ifErrorNull", () => assert.ifError(null));
            attempt("ifErrorUndefined", () => assert.ifError(undefined));
            attempt("ifErrorValue", () => assert.ifError(new Error("boom")));
            // fail always throws.
            attempt("failNoMessage", () => assert.fail());
            attempt("failMessage", () => assert.fail("explicit"));
            // A message is not validated up front: `ok(true, 42)` passes
            // because the message is never read. Only a *failing* assertion
            // turns it into text, and then it is `String(42)`.
            attempt("badMessageType", () => assert.ok(false, 42));
            "#,
        ),
    );

    assert_eq!(d["callableTrue"], "passed");
    assert_eq!(d["callableFalse"]["isAssertionError"], true);
    assert_eq!(d["okTrue"], "passed");
    assert_eq!(d["okEmptyString"]["isAssertionError"], true);
    assert_eq!(d["okNaN"]["isAssertionError"], true, "NaN is falsy");
    assert_eq!(d["okFalse"]["operator"], "==");
    assert_eq!(d["okFalse"]["expected"], true);
    // Node appends the call-site source here (`assert.ok(false)`), which is
    // the one thing QuickJS cannot give an op; without it Node itself falls
    // back to this sentence. Pinned as the fallback, and listed as an
    // accepted divergence in the differential gate below.
    assert_eq!(d["okFalse"]["message"], "false == true");

    assert_eq!(d["matchHit"], "passed");
    assert_eq!(d["matchMiss"]["isAssertionError"], true);
    assert_eq!(d["matchMiss"]["operator"], "match");
    assert_eq!(d["doesNotMatchHit"], "passed");
    assert_eq!(d["doesNotMatchMiss"]["isAssertionError"], true);
    // A string is not a RegExp: the validator's argument error, not the
    // engine's TypeError (which carries no `code`).
    assert_eq!(d["matchBadRegExp"]["name"], "TypeError");
    assert_eq!(d["matchBadRegExp"]["code"], "ERR_INVALID_ARG_TYPE");
    assert_eq!(
        d["matchBadRegExp"]["message"],
        "The \"regexp\" argument must be an instance of RegExp. Received type string ('notaregexp')"
    );
    // A non-string *input* is an assertion failure in Node, not an argument
    // error: it takes the same branch a mismatch takes.
    assert_eq!(d["matchNonString"]["name"], "AssertionError");
    assert_eq!(d["matchNonString"]["code"], "ERR_ASSERTION");

    assert_eq!(d["ifErrorNull"], "passed");
    assert_eq!(d["ifErrorUndefined"], "passed");
    assert_eq!(
        d["ifErrorValue"]["isError"], true,
        "ifError rethrows the value itself"
    );
    assert_eq!(d["ifErrorValue"]["operator"], "ifError");
    assert_eq!(
        d["ifErrorValue"]["message"],
        "ifError got unwanted exception: boom"
    );

    assert_eq!(d["failNoMessage"]["isAssertionError"], true);
    assert_eq!(d["failNoMessage"]["message"], "Failed");
    assert_eq!(d["failMessage"]["message"], "explicit");
    assert_eq!(d["badMessageType"]["code"], "ERR_ASSERTION");
    assert_eq!(d["badMessageType"]["message"], "42");
}

/// `throws` / `doesNotThrow` and every form of the `error` argument.
#[test]
fn throws_resolves_every_form_of_its_error_argument() {
    let d = probe(
        "throws",
        &tool_source(
            r#"
            class CustomError extends Error {}
            // No error argument: must simply throw.
            attempt("throwsPlain", () => assert.throws(() => { throw new Error("x"); }));
            attempt("throwsNoThrow", () => assert.throws(() => {}));
            // Constructor: passes on a match, throws on the wrong class.
            attempt("throwsCtor", () => assert.throws(() => { throw new CustomError("x"); }, CustomError));
            attempt("throwsWrongCtor", () => assert.throws(() => { throw new Error("x"); }, CustomError));
            // RegExp matches against the message.
            attempt("throwsRegExp", () => assert.throws(() => { throw new Error("boom 42"); }, /boom/));
            attempt("throwsRegExpMiss", () => assert.throws(() => { throw new Error("boom"); }, /nope/));
            // A plain object is a property bag.
            attempt("throwsObject", () => assert.throws(() => { throw new CustomError("m"); }, { message: "m" }));
            attempt("throwsObjectMiss", () => assert.throws(() => { throw new CustomError("m"); }, { message: "other" }));
            // A validation function is called and must return true.
            attempt("throwsValidator", () => assert.throws(
                () => { throw new Error("code=7"); },
                (err) => err.message.includes("code="),
            ));
            attempt("throwsValidatorFalse", () => assert.throws(
                () => { throw new Error("x"); },
                (err) => err.message.includes("y"),
            ));
            // `throws(fn, "message")` — a string second argument is a message.
            attempt("throwsStringMessage", () => assert.throws(() => {}, "custom text"));
            // doesNotThrow.
            attempt("doesNotThrowOk", () => assert.doesNotThrow(() => {}));
            attempt("doesNotThrowThrew", () => assert.doesNotThrow(() => { throw new Error("bad"); }));
            // A non-function body is an argument error.
            attempt("throwsNonFunction", () => assert.throws(42));
            "#,
        ),
    );

    assert_eq!(d["throwsPlain"], "passed");
    assert_eq!(d["throwsNoThrow"]["isAssertionError"], true);
    assert_eq!(d["throwsNoThrow"]["message"], "Missing expected exception.");
    assert_eq!(d["throwsCtor"], "passed");
    assert_eq!(d["throwsWrongCtor"]["isAssertionError"], true);
    assert_eq!(d["throwsRegExp"], "passed");
    assert_eq!(d["throwsRegExpMiss"]["isAssertionError"], true);
    assert_eq!(d["throwsObject"], "passed");
    assert_eq!(d["throwsObjectMiss"]["isAssertionError"], true);
    assert_eq!(d["throwsValidator"], "passed");
    assert_eq!(d["throwsValidatorFalse"]["isAssertionError"], true);
    assert_eq!(
        d["throwsStringMessage"]["message"],
        "Missing expected exception: custom text"
    );
    assert_eq!(d["doesNotThrowOk"], "passed");
    assert_eq!(d["doesNotThrowThrew"]["isAssertionError"], true);
    assert_eq!(d["throwsNonFunction"]["code"], "ERR_INVALID_ARG_TYPE");
}

/// The async variants settle on rejection, not on throw.
#[test]
fn the_async_variants_settle_on_rejection() {
    let d = probe(
        "async",
        &tool_source(
            r#"
            class CustomError extends Error {}
            const settle = async (key, fn) => {                try { await fn(); seen[key] = "passed"; }
                catch (err) {
                    seen[key] = {
                        threw: true,
                        name: err && err.name,
                        operator: err && err.operator,
                        message: err && typeof err.message === "string"
                            ? err.message.split("\n")[0] : undefined,
                    };
                }
            };
            // A promise that rejects passes; one that resolves fails.
            await settle("rejectsRejected", () => assert.rejects(Promise.reject(new Error("bad"))));
            await settle("rejectsResolved", () => assert.rejects(Promise.resolve(1)));
            await settle("rejectsFn", () => assert.rejects(async () => { throw new Error("bad"); }));
            await settle("rejectsWrongCtor", () => assert.rejects(
                Promise.reject(new Error("bad")), CustomError));
            // A thrown (not rejected) error still satisfies rejects, because a
            // throw inside the async function becomes a rejection.
            //
            // `assert.throwsAsync` / `rejectsAsync` were removed from Node and
            // are `undefined` in v24, so these use the surviving spelling.
            await settle("throwsAsyncRejected", () => assert.rejects(async () => { throw new Error("bad"); }));
            await settle("throwsAsyncResolved", () => assert.rejects(async () => 1));
            await settle("throwsAsyncRegExp", () => assert.rejects(
                async () => { throw new Error("boom 42"); }, /boom/));
            "#,
        ),
    );

    assert_eq!(d["rejectsRejected"], "passed");
    assert_eq!(d["rejectsResolved"]["name"], "AssertionError");
    assert_eq!(
        d["rejectsResolved"]["message"],
        "Missing expected rejection."
    );
    assert_eq!(d["rejectsFn"], "passed");
    assert_eq!(d["rejectsWrongCtor"]["name"], "AssertionError");
    assert_eq!(d["throwsAsyncRejected"], "passed");
    assert_eq!(d["throwsAsyncResolved"]["name"], "AssertionError");
    assert_eq!(
        d["throwsAsyncResolved"]["message"],
        "Missing expected rejection."
    );
    assert_eq!(d["throwsAsyncRegExp"], "passed");
}

/// `assert/strict` is the same surface with the loose comparators aliased, by
/// identity — and the namespace/default spellings both resolve.
#[test]
fn strict_is_the_same_surface_with_loose_comparators_aliased() {
    let d = probe(
        "strict",
        &tool_source(
            r#"
            // Identity, not coincidence: code branches on this.
            seen.identity = {
                equalIsStrictEqual: strict.equal === strict.strictEqual,
                notEqualIsNotStrictEqual: strict.notEqual === strict.notStrictEqual,
                deepEqualIsDeepStrictEqual: strict.deepEqual === strict.deepStrictEqual,
                notDeepEqualIsNotDeepStrictEqual:
                    strict.notDeepEqual === strict.notDeepStrictEqual,
                // The loose module does NOT alias them.
                looseEqualIsLoose: assertNs.equal !== assertNs.strictEqual,
                sameAssertionErrorClass: strict.AssertionError === assert.AssertionError,
                // The default export IS the callable module object, so
                // `import assert` and `import * as assert`'s `.default`
                // agree. What they do NOT give is the same object as the
                // *namespace*: Node's ESM namespace is a distinct object
                // from what it exports as `default`, and a named binding
                // (`strictNs.default`) is the only spelling that reaches
                // the strict module.
                defaultIsNamespace: assert === assertNs.default,
                strictDefaultIsNamespace: strict === strictNs.default,
                strictNamespaceIsStrict: strict === strictNs,
                // `assert.strict` is the strict module, not `strictEqual` —
                // and it is the same object `node:assert/strict` exports as
                // `default`, which is how Node ships it.
                assertStrictIsStrictModule: assert.strict === strictNs.default,
                assertStrictIsNotStrictEqual: assert.strict !== assert.strictEqual,
            };
            // And strict mode actually behaves strictly.
            attempt("strictLooseString", () => strict.equal("1", 1));
            attempt("strictDeepAcrossPrototypes", () =>
                strict.deepEqual(Object.assign(Object.create(null), { a: 1 }), { a: 1 }));
            attempt("strictHappy", () => strict.equal(1, 1));
            attempt("strictDeepHappy", () => strict.deepEqual({ a: 1 }, { a: 1 }));
            "#,
        ),
    );

    assert_eq!(d["identity"]["equalIsStrictEqual"], true);
    assert_eq!(d["identity"]["notEqualIsNotStrictEqual"], true);
    assert_eq!(d["identity"]["deepEqualIsDeepStrictEqual"], true);
    assert_eq!(d["identity"]["notDeepEqualIsNotDeepStrictEqual"], true);
    assert_eq!(d["identity"]["looseEqualIsLoose"], true);
    assert_eq!(d["identity"]["sameAssertionErrorClass"], true);
    assert_eq!(d["identity"]["defaultIsNamespace"], true);
    assert_eq!(d["identity"]["strictDefaultIsNamespace"], true);
    // Measured on node v24: an ESM namespace is never the same object as
    // its own `default` export, so `strict === strictNs` is false even
    // though `strict === strictNs.default` is true.
    assert_eq!(d["identity"]["strictNamespaceIsStrict"], false);
    assert_eq!(d["identity"]["assertStrictIsStrictModule"], true);
    assert_eq!(d["identity"]["assertStrictIsNotStrictEqual"], true);

    assert_eq!(
        d["strictLooseString"]["isAssertionError"], true,
        "strict.equal is ==="
    );
    assert_eq!(
        d["strictDeepAcrossPrototypes"]["isAssertionError"], true,
        "strict.deepEqual requires matching prototypes"
    );
    assert_eq!(d["strictHappy"], "passed");
    assert_eq!(d["strictDeepHappy"], "passed");
}

// ---------------------------------------------------------------------------
// Differential against real Node.
//
// The tests above pin the *distinctions* — which mode throws where — but they
// were written against this host's own reading of Node, so a mode that was
// wrong in the same way in the test and the implementation would pass both.
// `fixtures/assert_probe.mjs` closes that: it runs verbatim here and under
// node v24.16.0, which recorded `fixtures/assert_node.json` — 1,652 leaves
// over nine groups. Every case is a *value pair* recorded as the error the
// comparison raises, because a boolean is the one answer that hides which
// rule decided it.
//
// `assert` is the family where "the message is wrong" and "the comparison is
// wrong" are the same failure: `assert.deepStrictEqual` promises both a
// verdict and a diff, and a library author debugs from the diff.
// ---------------------------------------------------------------------------

/// The probe plus the tool the test drives it through. The differential is
/// async only because the probe's own recording walks a tree of promises
/// (`assert.rejects` settles asynchronously); the tool awaits it so a
/// rejection surfaces as a tool failure rather than a stray one.
fn differential_source(probe_body: &str) -> String {
    format!(
        r#"{probe_body}
export default function (pi) {{
    pi.registerTool({{
        name: "probe",
        label: "node:assert differential",
        description: "runs the node:assert differential probe",
        parameters: {{ type: "object", properties: {{}} }},
        execute: async () => ({{
            content: [{{ type: "text", text: "ok" }}],
            details: await __pi_assert_differential(),
        }}),
    }});
}}
"#
    )
}

/// Every leaf where `want` differs from `got`, as `(path, want, got)`.
fn collect_differences(
    want: &Value,
    got: &Value,
    path: &str,
    out: &mut Vec<(String, Value, Value)>,
) {
    match (want, got) {
        (Value::Object(a), Value::Object(b)) => {
            for (key, value) in a {
                match b.get(key) {
                    Some(other) => collect_differences(value, other, &format!("{path}/{key}"), out),
                    None => out.push((format!("{path}/{key}"), value.clone(), Value::Null)),
                }
            }
            for key in b.keys() {
                if !a.contains_key(key) {
                    out.push((format!("{path}/{key}"), Value::Null, b[key].clone()));
                }
            }
        }
        (Value::Array(a), Value::Array(b)) => {
            if a.len() != b.len() {
                out.push((format!("{path}/length"), json!(a.len()), json!(b.len())));
                return;
            }
            for (i, (x, y)) in a.iter().zip(b).enumerate() {
                collect_differences(x, y, &format!("{path}/{i}"), out);
            }
        }
        (x, y) if x != y => out.push((path.to_string(), x.clone(), y.clone())),
        _ => {}
    }
}

fn recorded() -> Value {
    serde_json::from_str(include_str!("fixtures/assert_node.json")).expect("baseline parses")
}

fn leaf_count(value: &Value) -> usize {
    match value {
        Value::Object(map) => 1 + map.values().map(leaf_count).sum::<usize>(),
        Value::Array(items) => 1 + items.iter().map(leaf_count).sum::<usize>(),
        _ => 1,
    }
}

/// The leaves this host cannot close, exact-set enforced.
///
/// Each entry is a *rule*, checked by `assert_divergence_is_documented`, not a
/// name on an allowlist: if the difference stops looking like the one
/// described here the test fails, and if a new path starts diverging it is not
/// covered by any rule. Closing a rule also fails, because the expected set is
/// compared for equality — so this list can only shrink by editing it.
///
/// Both rules are engine boundaries, not unfinished work:
///
/// 1. A `stack` is the engine's. V8 writes `file:///…/assert_probe.mjs:153:6`
///    plus four internal frames; QuickJS writes one `<anonymous>` frame with
///    the host's temp path. The contract (an error prints as
///    `Error: x` followed by its frames) holds on both; the frames themselves
///    cannot, and synthesising V8's would mean inventing line numbers.
/// 2. `assert.ok(false)` with no message asks the engine for the *call-site
///    source* (`assert.ok(false)`) and Node prints
///    `The expression evaluated to a falsy value:\n\n  <that source>`. QuickJS
///    exposes no call-site source, so this host falls back to the sentence
///    Node itself uses when the lookup fails: `false == true`.
const ACCEPTED_DIVERGENCES: &[(&str, &str)] = &[
    (
        "/deepStrictEqual/builtins/9/equal/message",
        "V8's stack frames are not QuickJS's",
    ),
    (
        "/deepStrictEqual/builtins/9/message/value",
        "V8's stack frames are not QuickJS's",
    ),
    (
        "/shallow/ok/1/message",
        "QuickJS exposes no call-site source for `assert.ok(false)`",
    ),
];

/// Confirm an accepted path is still the documented difference.
fn assert_divergence_is_documented(path: &str, want: &Value, got: &Value) {
    let want = want.as_str().expect("recorded leaf is a string");
    let got = got.as_str().expect("host leaf is a string");
    match path {
        "/deepStrictEqual/builtins/9/equal/message"
        | "/deepStrictEqual/builtins/9/message/value" => {
            assert!(
                want.starts_with("Expected values to be strictly deep-equal:")
                    && got.starts_with("Expected values to be strictly deep-equal:"),
                "the sentence around the diff changed at {path}\n  node: {want}\n  host: {got}"
            );
            assert!(
                want.contains("+ Error: x\n") && got.contains("+ Error: x\n"),
                "the error's own head changed at {path}\n  node: {want}\n  host: {got}"
            );
            assert!(
                want.contains("- {\n-   message: 'x',\n-   name: 'Error'\n- }")
                    && got.contains("- {\n-   message: 'x',\n-   name: 'Error'\n- }"),
                "the plain-object half changed at {path}\n  node: {want}\n  host: {got}"
            );
            assert!(
                want.contains("assert_probe.mjs:153") && got.contains("    at "),
                "one side stopped rendering frames at {path}\n  node: {want}\n  host: {got}"
            );
        }
        "/shallow/ok/1/message" => {
            assert_eq!(
                want, "The expression evaluated to a falsy value:\n\n  assert.ok(false)\n",
                "Node's ok(false) message changed shape"
            );
            assert_eq!(
                got, "false == true",
                "the host stopped producing Node's own lookup-failure fallback"
            );
        }
        other => panic!("a divergence at {other} has no documented rule"),
    }
}

#[test]
fn node_assert_matches_node_on_every_recorded_case() {
    let expected = recorded();
    assert!(
        leaf_count(&expected) > 1_000,
        "the baseline is suspiciously small ({} leaves) — re-record it under node v24",
        leaf_count(&expected)
    );

    let source = differential_source(include_str!("fixtures/assert_probe.mjs"));
    let got = probe("assert_diff", &source);

    let mut all = Vec::new();
    collect_differences(&expected, &got, "", &mut all);

    let mut unexplained = Vec::new();
    let mut accepted = Vec::new();
    for (path, want, got) in &all {
        if ACCEPTED_DIVERGENCES
            .iter()
            .any(|(known, _)| *known == path.as_str())
        {
            assert_divergence_is_documented(path, want, got);
            accepted.push(path.clone());
        } else {
            unexplained.push(format!("  {path}\n    node: {want}\n    host: {got}"));
        }
    }
    assert!(
        unexplained.is_empty(),
        "node:assert diverges from Node at {} undocumented path(s):\n{}",
        unexplained.len(),
        unexplained.join("\n")
    );

    accepted.sort();
    let mut expected_paths: Vec<String> = ACCEPTED_DIVERGENCES
        .iter()
        .map(|(path, _)| (*path).to_string())
        .collect();
    expected_paths.sort();
    assert_eq!(
        accepted, expected_paths,
        "the set of documented divergences changed — close the rule, or document the new one"
    );
}
