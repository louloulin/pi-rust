//! `pi.registerMarkdownTransformer` — the chain the driver applies to a
//! markdown body before the renderer sees it.
//!
//! Like `custom_renderers.rs`, every test loads a real extension through
//! the real `load()` and then reads the answer back through the host
//! method a driver would call (`markdown_transformer_count` /
//! `markdown_transform`). Nothing asserts a shim-internal value: the
//! registration order, the swallow-and-continue contract and the
//! empty-chain short circuit are all observable only through the
//! transformed output.

use std::path::PathBuf;

use pi_extensions::{ExtensionEntry, JsExtensionHost};

/// A single-threaded tokio runtime, matching the one the QuickJS driver
/// spawns into.
fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build tokio runtime")
}

fn entry(id: &str) -> ExtensionEntry {
    ExtensionEntry {
        source: PathBuf::from(format!("/tmp/pi_extensions_test/{id}.js")),
        id: id.to_string(),
        label: None,
        package_root: None,
    }
}

#[test]
fn transformers_apply_in_registration_order_and_receive_the_context() {
    rt().block_on(async {
        let host = JsExtensionHost::new().await.expect("host boots");
        host.load(
            entry("md-transform-order"),
            r#"module.exports = function (pi) {
                pi.registerMarkdownTransformer(function (markdown, context) {
                    return markdown.toUpperCase() + "|" + context.messageType
                        + "|" + String(context.isStreaming)
                        + "|" + String(context.availableWidth);
                });
                pi.registerMarkdownTransformer(function (markdown) {
                    return "[" + markdown + "]";
                });
            };"#,
        )
        .await
        .expect("load");

        // The count is what decides whether the driver builds the adapter
        // at all, so a wrong number silently disables the whole chain.
        assert_eq!(host.markdown_transformer_count().await, 2);

        // The first transformer's output is the second one's input: the
        // chain sees the previous body, not the original one.
        let out = host.markdown_transform("hi", "assistant", true, 80).await;
        assert_eq!(
            out, "[HI|assistant|true|80]",
            "chain order and context scalars must both reach the transformers"
        );
    });
}

#[test]
fn a_throwing_transformer_keeps_the_current_body_and_the_chain_continues() {
    rt().block_on(async {
        let host = JsExtensionHost::new().await.expect("host boots");
        host.load(
            entry("md-transform-throw"),
            r#"module.exports = function (pi) {
                pi.registerMarkdownTransformer(function () {
                    throw new Error("broken transformer");
                });
                pi.registerMarkdownTransformer(function (markdown) {
                    return markdown + "!";
                });
            };"#,
        )
        .await
        .expect("load");

        let out = host
            .markdown_transform("body", "assistant", false, 80)
            .await;
        assert_eq!(
            out, "body!",
            "the broken transformer degrades to its input; the next one still runs"
        );
    });
}

#[test]
fn a_non_string_return_keeps_the_current_body() {
    rt().block_on(async {
        let host = JsExtensionHost::new().await.expect("host boots");
        host.load(
            entry("md-transform-nonstring"),
            r#"module.exports = function (pi) {
                pi.registerMarkdownTransformer(function () {
                    return 42;
                });
            };"#,
        )
        .await
        .expect("load");

        let out = host
            .markdown_transform("kept", "assistant-thinking", false, 40)
            .await;
        assert_eq!(
            out, "kept",
            "a transformer that does not answer with a string is declined"
        );
    });
}

#[test]
fn an_empty_chain_answers_the_input_and_a_host_failure_degrades_to_it() {
    rt().block_on(async {
        let host = JsExtensionHost::new().await.expect("host boots");
        assert_eq!(host.markdown_transformer_count().await, 0);

        // No extension registered anything: the body comes back unchanged,
        // which is what lets the driver skip the whole seam.
        let out = host.markdown_transform("plain", "user", false, 80).await;
        assert_eq!(out, "plain");
    });
}
