//! P20 / Batch 1.1 — assistant blocks must not be prefixed with `[model]`.
//!
//! Upstream `assistant-message.ts` emits the body as-is; the model is shown
//! in the footer status bar instead. The Rust port used to write
//! `[{model}]` directly into `item.text` on `MessageStart`, which leaked
//! a `[gpt] hello` chip into every transcript. The fix stashes the model
//! id on `MessageItem::assistant_model` and keeps `item.text` clean —
//! these tests pin both sides of that contract.

use pi_tui::message::{MessageItem, MessageView};

#[test]
fn begin_assistant_stream_does_not_prefix_the_body_with_the_model() {
    let mut view = MessageView::new();
    view.begin_assistant_stream("gpt");
    view.append_assistant_delta("hello");

    let item = view.items().last().expect("one assistant item");
    assert_eq!(item.text, "hello", "body must not contain [model]");
    assert!(
        !item.text.contains("[gpt]"),
        "body must not contain the literal [model]: {:?}",
        item.text
    );

    let rendered = view.render_lines(40).join("\n");
    assert!(
        !rendered.contains("[gpt]"),
        "rendered lines must not contain [model]: {rendered:?}"
    );
}

#[test]
fn begin_assistant_stream_records_the_model_id_for_overlay_consumers() {
    let mut view = MessageView::new();
    view.begin_assistant_stream("lumos/deepseek-v4.1-flash");
    let item = view.items().last().expect("one assistant item");
    assert_eq!(
        item.assistant_model.as_deref(),
        Some("lumos/deepseek-v4.1-flash"),
        "model id stays on the item for status-bar / overlay chips"
    );
}

#[test]
fn finalized_assistant_blocks_keep_the_clean_body() {
    let item = MessageItem::assistant("clean answer");
    assert_eq!(item.text, "clean answer");
    assert!(
        !item.text.contains('['),
        "no chip-style prefix leaks into a finalized block: {:?}",
        item.text
    );
    assert!(item.assistant_model.is_none());
}
