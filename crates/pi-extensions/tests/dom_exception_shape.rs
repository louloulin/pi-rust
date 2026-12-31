//! `DOMException`'s shape: the enumerability of `name` / `message` / `code`.
//!
//! The engine ships `DOMException`, so the host does not implement it — but
//! the engine's implementation changed between the two rquickjs versions
//! this workspace has used, and the change is not in the WHATWG spec's
//! prose. It is in quickjs-ng's `.c` file:
//!
//! ```c
//! // rquickjs-sys 0.12.2, bundled quickjs.c
//! JS_CGETSET_MAGIC_DEF("name", js_domexception_getfield, NULL, offsetof(..))
//! // rquickjs-sys 0.14.0
//! JS_CGETSET_MAGIC_DEF2("name", js_domexception_getfield, NULL, offsetof(..),
//!                       JS_PROP_CONFIGURABLE | JS_PROP_ENUMERABLE)
//! ```
//!
//! On 0.12.2 all three were non-enumerable, so `for..in` over a
//! `DOMException` visited 25 keys where node visits 28 — the three accessors
//! were missing. `performance.measure(name, unknownMark)` is the corpus-visible
//! case: an extension that enumerates the caught error sees a different object
//! on the two versions.
//!
//! This test exists so the upgrade is *pinned*, not merely done. Writing it
//! after the upgrade would have proved nothing; the two `assert`s below are
//! the same statements that failed on 0.12.2.
//!
//! Node's values were recorded on v24.16.0:
//! `{enumName:true, enumMsg:true, enumCode:true, code:12, forIn:28}`.

use std::path::PathBuf;

use pi_extensions::{ExtensionEntry, HostOptions, JsExtensionHost, ToolContext};
use serde_json::json;

#[tokio::test(flavor = "current_thread")]
async fn dom_exception_accessors_are_enumerable_like_node() {
    let dir = std::env::temp_dir().join("pi_dom_exception_shape");
    std::fs::create_dir_all(&dir).expect("scratch dir");

    let host = JsExtensionHost::with_options(HostOptions {
        tool_context: ToolContext {
            mode: "print".to_string(),
            has_ui: false,
            cwd: dir.to_string_lossy().into_owned(),
            project_trusted: true,
        },
        ..HostOptions::default()
    })
    .await
    .expect("host");

    let source = r#"
function descriptor(name) {
    const d = Object.getOwnPropertyDescriptor(DOMException.prototype, name);
    return { enumerable: d.enumerable, configurable: d.configurable, get: typeof d.get };
}
export default function (pi) {
    pi.registerTool({
        name: "shape",
        label: "DOMException shape",
        description: "reports the enumerability of the legacy accessors",
        parameters: { type: "object", properties: {} },
        execute: async () => {
            const error = new DOMException("m", "SyntaxError");
            const seen = [];
            for (const key in error) seen.push(key);
            return {
                content: [{ type: "text", text: "ok" }],
                details: {
                    name: descriptor("name"),
                    message: descriptor("message"),
                    code: descriptor("code"),
                    codeValue: error.code,
                    forInCount: seen.length,
                    forInHasCode: seen.includes("code"),
                    // The constructor's legacy table is the other half: node
                    // exposes both the `*_ERR` constants and a numeric `code`.
                    legacyConstant: DOMException.SYNTAX_ERR,
                },
            };
        },
    });
}
"#;

    host.load(
        ExtensionEntry {
            source: PathBuf::from("/tmp/pi_dom_exception_shape/shape.mjs"),
            id: "shape".to_string(),
            label: None,
            package_root: None,
        },
        source,
    )
    .await
    .expect("load shape extension");

    let outcome = host
        .execute_tool("shape", &json!({}).to_string())
        .await
        .expect("run shape");
    assert!(!outcome.is_error, "{outcome:?}");
    let details = outcome.details.expect("details");

    for accessor in ["name", "message", "code"] {
        assert_eq!(
            details[accessor]["enumerable"],
            json!(true),
            "`{accessor}` must be enumerable like node's; on rquickjs 0.12.2 this was false \
             and `for..in` over a DOMException was short three keys"
        );
        assert_eq!(
            details[accessor]["get"],
            json!("function"),
            "`{accessor}` must stay a prototype accessor, not become a data property"
        );
    }
    assert_eq!(details["codeValue"], json!(12));
    assert_eq!(details["forInCount"], json!(28));
    assert_eq!(details["forInHasCode"], json!(true));
    assert_eq!(details["legacyConstant"], json!(12));
}
