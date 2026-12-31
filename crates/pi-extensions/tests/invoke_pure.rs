//! End-to-end tests for the synchronous pure-module call channel.
//!
//! The host's RPC lane is built around tool / command / event dispatch
//! and a JS Promise per call. Pure-function libraries (grok-mermaid
//! being the prime example) want a synchronous, one-shot call: the host
//! hands the JS export a single value, gets back a single value. This
//! file exercises [`JsExtensionHost::load_pure`] + [`JsExtensionHost::invoke_pure`]
//! for the three module shapes we expect to encounter:
//!
//!   1. CJS object exports: `module.exports = { add, render }`.
//!   2. ESM named exports: `export function render(...)` (the grok-mermaid shape).
//!   3. ESM with both a default and a named export — the default
//!      survives under `default`, named exports under their own keys.
//!
//! The fourth case (unknown export name) proves the failure surface stays
//! structured: `invoke_pure` returns `ExtensionError::Runtime` with the
//! JS-side message intact, instead of silently returning `None`.
//!
//! The re-export cases at the bottom are here for a reason that is not
//! obvious from the test names: the pure lane (`_pi_register_pure`) and
//! the relative-import lane (`__pi_load_relative_module`) are **two
//! separate copies** of the same export-capture code. Fixing the ESM
//! re-export bug in one and testing only that one leaves the other
//! silently wrong — mutating the copy here while the `relative_imports`
//! suite stayed 12/12 green is how that was found.

use pi_extensions::JsExtensionHost;
use serde::Deserialize;

const CJS_PURE_JS: &str = r#"
module.exports = {
    add: function (args) { return args[0] + args[1]; },
    render: function (text) {
        return { plain: [String(text)], styled: [[{ text: String(text), cls: "text" }]], width: String(text).length, warnings: [] };
    },
};
"#;

const ESM_PURE_JS: &str = r#"
export function render(text) {
    return {
        plain: [String(text)],
        styled: [[{ text: String(text), cls: "text" }]],
        width: String(text).length,
        warnings: [],
    };
}
"#;

const ESM_DEFAULT_AND_NAMED_JS: &str = r#"
export default function (text) {
    return String(text).toUpperCase();
}
export function side(x) {
    return x * 2;
}
"#;

#[derive(Debug, Deserialize, PartialEq)]
struct MermaidArt {
    plain: Vec<String>,
    #[allow(dead_code)]
    styled: Vec<Vec<Span>>,
    width: usize,
    warnings: Vec<String>,
}

#[derive(Debug, Deserialize, PartialEq)]
struct Span {
    #[allow(dead_code)]
    text: String,
    #[allow(dead_code)]
    cls: String,
}

fn assert_mermaid_art(art: MermaidArt, expected_text: &str) {
    assert_eq!(art.plain, vec![expected_text.to_string()]);
    assert_eq!(art.width, expected_text.len());
    assert!(art.warnings.is_empty());
    assert_eq!(art.styled.len(), 1);
    assert_eq!(art.styled[0].len(), 1);
    assert_eq!(art.styled[0][0].text, expected_text);
}

#[tokio::test(flavor = "current_thread")]
async fn cjs_pure_module_invokes_named_export() {
    let host = JsExtensionHost::new().await.expect("host boots");
    let exports = host
        .load_pure("cjs_pure", CJS_PURE_JS, "<inline cjs pure>")
        .await
        .expect("cjs pure loads");
    assert!(
        exports.contains(&"add".to_string()) && exports.contains(&"render".to_string()),
        "expected add and render in exports, got {exports:?}",
    );

    let sum: i64 = host
        .invoke_pure("cjs_pure", "add", serde_json::json!([2, 3]))
        .await
        .expect("add succeeds");
    assert_eq!(sum, 5);

    let art: MermaidArt = host
        .invoke_pure("cjs_pure", "render", serde_json::json!("hello"))
        .await
        .expect("render succeeds");
    assert_mermaid_art(art, "hello");
}

#[tokio::test(flavor = "current_thread")]
async fn esm_pure_module_invokes_named_export() {
    let host = JsExtensionHost::new().await.expect("host boots");
    let exports = host
        .load_pure("esm_pure", ESM_PURE_JS, "<inline esm pure>")
        .await
        .expect("esm pure loads");
    assert_eq!(exports, vec!["render".to_string()]);

    let art: MermaidArt = host
        .invoke_pure("esm_pure", "render", serde_json::json!("flowchart"))
        .await
        .expect("render succeeds");
    assert_mermaid_art(art, "flowchart");
}

#[tokio::test(flavor = "current_thread")]
async fn esm_pure_module_preserves_default_and_named_exports() {
    let host = JsExtensionHost::new().await.expect("host boots");
    let exports = host
        .load_pure("esm_mixed", ESM_DEFAULT_AND_NAMED_JS, "<inline esm mixed>")
        .await
        .expect("esm mixed loads");
    assert!(
        exports.contains(&"default".to_string()) && exports.contains(&"side".to_string()),
        "expected default and side in exports, got {exports:?}",
    );

    let upper: String = host
        .invoke_pure("esm_mixed", "default", serde_json::json!("abc"))
        .await
        .expect("default succeeds");
    assert_eq!(upper, "ABC");

    let doubled: i64 = host
        .invoke_pure("esm_mixed", "side", serde_json::json!([21]))
        .await
        .expect("side succeeds");
    assert_eq!(doubled, 42);
}

#[tokio::test(flavor = "current_thread")]
async fn invoke_pure_unknown_export_surfaces_js_message() {
    let host = JsExtensionHost::new().await.expect("host boots");
    host.load_pure("cjs_pure", CJS_PURE_JS, "<inline cjs pure>")
        .await
        .expect("cjs pure loads");

    let err = host
        .invoke_pure::<serde_json::Value>("cjs_pure", "missing", serde_json::json!(null))
        .await
        .expect_err("unknown export must error");
    let message = format!("{err}");
    assert!(
        message.contains("missing") && message.contains("cjs_pure"),
        "JS-side message should name the missing export and module, got: {message}",
    );
}

#[tokio::test(flavor = "current_thread")]
async fn invoke_pure_unknown_module_surfaces_js_message() {
    let host = JsExtensionHost::new().await.expect("host boots");
    let err = host
        .invoke_pure::<serde_json::Value>("never_registered", "render", serde_json::json!("x"))
        .await
        .expect_err("unknown module must error");
    let message = format!("{err}");
    assert!(
        message.contains("never_registered"),
        "JS-side message should name the missing module, got: {message}",
    );
}

// ---------------------------------------------------------------------------
// Re-exports
//
// `export { A } from "…"` and `export * from "…"` are rewritten by the shim
// into ordinary statements plus a synthesized binding object, because
// `new Function` cannot parse a top-level `export`. The statements are
// the same in both lanes; the *capture* is not. These three cases pin the
// pure lane's copy.
//
// They re-export from a virtual module (`node:path`) rather than a
// relative file on purpose: the pure lane has no importer binding — a
// relative specifier there would fail for a reason that has nothing to do
// with the rewriter, and every assertion below would be satisfied by the
// wrong failure.
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "current_thread")]
async fn a_pure_module_re_exports_a_named_binding_from_another_module() {
    let host = JsExtensionHost::new().await.expect("host boots");
    let exports = host
        .load_pure(
            "pure_renamed",
            r#"export { basename as basenameOf } from "node:path";"#,
            "<inline pure re-export>",
        )
        .await
        .expect("a pure module that only re-exports must load");

    assert_eq!(
        exports,
        vec!["basenameOf".to_string()],
        "the barrel publishes the name it renames to, not the name it imported",
    );

    let base: String = host
        .invoke_pure("pure_renamed", "basenameOf", serde_json::json!("/a/b.txt"))
        .await
        .expect("the re-exported binding is callable");
    assert_eq!(base, "b.txt");
}

#[tokio::test(flavor = "current_thread")]
async fn a_pure_module_star_re_export_spreads_the_whole_namespace() {
    let host = JsExtensionHost::new().await.expect("host boots");
    let exports = host
        .load_pure(
            "pure_star",
            r#"export * from "node:path";"#,
            "<inline pure star re-export>",
        )
        .await
        .expect("a star re-export must load");

    assert!(
        !exports.is_empty(),
        "a star re-export has no written-down name list, so an empty export \
         set is the signature of the star namespace never being merged. Got: {exports:?}",
    );

    // Two unrelated names, so an implementation that publishes a fixed
    // subset cannot pass.
    let base: String = host
        .invoke_pure("pure_star", "basename", serde_json::json!("/x/y.txt"))
        .await
        .expect("a name that came from the star must be callable");
    assert_eq!(base, "y.txt");
    let ext: String = host
        .invoke_pure("pure_star", "extname", serde_json::json!("/a/b.txt"))
        .await
        .expect("extname must be reachable through the star too");
    assert_eq!(ext, ".txt");
}

#[tokio::test(flavor = "current_thread")]
async fn an_explicit_pure_export_beats_a_star_re_export_of_the_same_name() {
    let host = JsExtensionHost::new().await.expect("host boots");
    // The star comes first in the source, so only an implementation that
    // merges stars *before* explicit names resolves this correctly.
    let exports = host
        .load_pure(
            "pure_shadow",
            "export * from \"node:path\";\nexport function basename(p) { return \"OVERRIDDEN:\" + p; }\n",
            "<inline pure star then explicit>",
        )
        .await
        .expect("a mixed pure module must load");

    assert!(
        exports.contains(&"basename".to_string()),
        "an explicit declaration must be published even when a star also \
         offers the name. Got: {exports:?}",
    );
    // The other star-provided names must survive the shadowing: an
    // implementation that simply overwrote the whole namespace with the
    // explicit bindings would pass the check above and lose `dirname`.
    assert!(
        exports.contains(&"dirname".to_string()),
        "a star-provided name unrelated to the shadowed one must still be \
         published. Got: {exports:?}",
    );

    let base: String = host
        .invoke_pure("pure_shadow", "basename", serde_json::json!("/x/y.txt"))
        .await
        .expect("basename is callable");
    assert_eq!(
        base, "OVERRIDDEN:/x/y.txt",
        "ESM resolution order: a local declaration shadows a star re-export",
    );
}

/// `default` must not travel through the named-export capture.
///
/// `__pi_named_capture` spells its operand as a bare identifier, so a
/// `default` in the named list becomes `return default;` — a SyntaxError
/// that kills the whole module. It only becomes reachable when a star
/// re-export is also present, because that is the only path that
/// materializes the capture object at all; a pure module whose only
/// export is `default` never calls `__pi_named_capture` and would pass
/// while the hazard sat one edit away.
///
/// The fix routes a `default` specifier straight to `__pi_default_export`,
/// which `load_pure` already folds into the namespace as `default`. This
/// is the second of the two copies of the export-capture code (the other
/// is `relative_imports.rs`); per this file's header, fixing one and
/// testing only that one is how the pair drifts apart.
#[tokio::test(flavor = "current_thread")]
async fn a_pure_module_default_survives_alongside_a_star_re_export() {
    let host = JsExtensionHost::new().await.expect("host boots");
    let exports = host
        .load_pure(
            "pure_default_star",
            concat!(
                "export * from \"node:path\";\n",
                "const shout = function (s) { return String(s).toUpperCase(); };\n",
                "export { shout as default };\n",
            ),
            "<inline pure star plus default alias>",
        )
        .await
        .expect("a star re-export plus a default alias must load");

    assert!(
        exports.contains(&"default".to_string()),
        "the default must be published alongside the star's names. Got: {exports:?}",
    );
    // A name from the star, so this cannot pass by a capture that only
    // recorded `default`.
    assert!(
        exports.contains(&"basename".to_string()),
        "the star's own names must still be published. Got: {exports:?}",
    );

    let shouted: String = host
        .invoke_pure("pure_default_star", "default", serde_json::json!("hi"))
        .await
        .expect("the default is callable through the same lane");
    assert_eq!(shouted, "HI");
}

/// The exclusion is a property of the star itself, so it needs a case
/// with no real `default` to shadow. Without this, "a star plus a default
/// works" could be satisfied by a capture that simply dropped every
/// `default` — including the module's own.
#[tokio::test(flavor = "current_thread")]
async fn a_star_re_export_publishes_no_default() {
    let host = JsExtensionHost::new().await.expect("host boots");
    let exports = host
        .load_pure(
            "pure_star_only",
            r#"export * from "node:path";"#,
            "<inline pure star only>",
        )
        .await
        .expect("a star re-export must load");

    assert!(
        !exports.contains(&"default".to_string()),
        "`export *` never re-exports `default`, and this host's own \
         `mod.default = mod` CJS interop puts that self-reference on every \
         namespace. Publishing it here hands callers a `default` that is \
         the module object rather than anything a barrel wrote. Got: {exports:?}",
    );
    // The star still published its own names — an implementation that
    // empties the namespace would pass the check above.
    assert!(
        exports.contains(&"basename".to_string()),
        "the star's own names must still be published. Got: {exports:?}",
    );
}
