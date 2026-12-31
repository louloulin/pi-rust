//! The `input` event's result contract.
//!
//! Upstream fires `input` *before* the agent processes a prompt
//! (`packages/coding-agent/src/core/agent-session.ts:1195`) and folds the
//! handlers into a rewritten prompt: `emitInput`
//! (`extensions/runner.ts:1247`) chains them, `{action:"transform"}` replaces
//! the text for every later handler, and `{action:"handled"}` short-circuits
//! the whole chain and drops the prompt. Three handlers therefore cannot
//! disagree — the last transform wins, and a `handled` anywhere ends it.
//!
//! pi-rust's shim does not chain: `_pi_dispatch`
//! (`prelude.mjs:1927`) returns `{ results: [...] }`, one entry per
//! handler, and the host owns the fold. This module is that fold.
//!
//! The second half of the job is tolerance. The TS type is closed —
//! `{action:"continue"} | {action:"transform", text, images?} |
//! {action:"handled"}` — but nothing checks a JS return value against it, so
//! what actually arrives is whatever the extension author felt like
//! returning. The parser below accepts the upstream three, plus the four
//! shapes pi_agent_rust measured in the wild (`extensions/…`: `action:
//! "block"`, a bare `{block: true}`, a bare `{text}`, and a bare string), and
//! treats anything else as "continue with what we had" — a handler that
//! returns a shape we do not understand must not silently swallow a prompt.

use pi_protocol::{
    ExtensionEvent, ExtensionImage, ExtensionStreamingBehavior, ImageContent, InputSource,
};
use serde_json::Value;

use super::wiring::ExtensionRuntime;

/// Run the `input` chain over a prompt that is about to be submitted, and
/// report what the handlers decided.
///
/// This is the pre-hoc half of the contract, and the only position from
/// which it can be honoured: upstream fires `input` inside `prompt()`
/// before the agent sees anything (`agent-session.ts:1195`), so a
/// `{action:"transform"}` can rewrite the prompt and `{action:"handled"}`
/// can drop it. An event emitted after the message is in the transcript can
/// only ever be a notification wearing a decision's name.
///
/// `streaming_behavior` is `None` when nothing is running (upstream sends
/// `undefined` then) and the delivery mode otherwise — an extension
/// appending to a live turn needs to know which queue it lands in, and
/// `steer` / `followUp` drain differently.
pub async fn dispatch(
    runtime: &ExtensionRuntime,
    text: &str,
    images: Vec<ImageContent>,
    streaming_behavior: Option<ExtensionStreamingBehavior>,
) -> InputEventOutcome {
    dispatch_from(
        runtime,
        text,
        images,
        streaming_behavior,
        InputSource::Interactive,
    )
    .await
}

/// [`dispatch`] with an explicit `source` (upstream `InputSource`): the RPC
/// server reports `"rpc"`, an extension-sent message `"extension"`.
pub async fn dispatch_from(
    runtime: &ExtensionRuntime,
    text: &str,
    images: Vec<ImageContent>,
    streaming_behavior: Option<ExtensionStreamingBehavior>,
    source: InputSource,
) -> InputEventOutcome {
    let event = ExtensionEvent::Input {
        text: text.to_string(),
        images: images.iter().map(ExtensionImage::from).collect(),
        source,
        streaming_behavior,
    };
    let Some(outcome) = runtime.dispatch_event(&event).await else {
        // A dispatch that failed or timed out must not also cost the user
        // their prompt: the actionable budget already bounded the handler,
        // and dropping the input on top of that would turn a slow plugin
        // into a silent one.
        return InputEventOutcome::Continue {
            text: text.to_string(),
            images,
        };
    };
    fold_input_event_results(&outcome.results, text.to_string(), images)
}

/// What the chain of `input` handlers decided to do with a prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputEventOutcome {
    /// Submit this text / these images instead of the original.
    Continue {
        /// The (possibly rewritten) text.
        text: String,
        /// The (possibly rewritten) attachments.
        images: Vec<ImageContent>,
    },
    /// Drop the prompt. A handler claimed it.
    Block {
        /// Why, when the handler said.
        reason: Option<String>,
    },
}

/// One handler's verdict on the running text.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Step {
    /// Leave the text alone; keep folding.
    Continue,
    /// Replace the text (and images) for the rest of the chain.
    Transform {
        /// The replacement text.
        text: String,
        /// The replacement attachments, or `None` to keep the current ones.
        images: Option<Vec<ExtensionImage>>,
    },
    /// The prompt is handled; stop and drop it.
    Block {
        /// Why, when the handler said.
        reason: Option<String>,
    },
}

/// Fold every `input` handler's return value into one verdict.
///
/// `results` is the shim's `results` array: one entry per subscribed
/// handler, in subscription order, `null` for a handler that returned
/// nothing. A `handled` at any position ends the chain — later handlers
/// never see the prompt upstream either, so a transform after a `handled`
/// is not a way to rescue it.
#[must_use]
pub fn fold_input_event_results(
    results: &[Value],
    original_text: String,
    original_images: Vec<ImageContent>,
) -> InputEventOutcome {
    let mut text = original_text;
    let mut images = original_images;
    for result in results {
        match classify(result, &text) {
            Step::Continue => {}
            Step::Transform {
                text: next,
                images: next_images,
            } => {
                text = next;
                if let Some(next_images) = next_images {
                    images = next_images.into_iter().map(ImageContent::from).collect();
                }
            }
            Step::Block { reason } => return InputEventOutcome::Block { reason },
        }
    }
    InputEventOutcome::Continue { text, images }
}

/// Classify one handler's return value against the running text.
fn classify(response: &Value, current_text: &str) -> Step {
    if response.is_null() {
        return Step::Continue;
    }
    if let Some(text) = response.as_str() {
        // A bare string is a transform: the shape pi_agent_rust found real
        // extensions returning, and the only reading that carries
        // information (a bare string that is not a prompt is not a verdict).
        return Step::Transform {
            text: text.to_string(),
            images: None,
        };
    }
    let Some(object) = response.as_object() else {
        return Step::Continue;
    };
    let reason = object
        .get("reason")
        .or_else(|| object.get("message"))
        .and_then(Value::as_str)
        .map(str::to_string);

    // `action` is the upstream discriminator. An unknown verb falls through
    // to the key sniffing below rather than being rejected: an extension
    // that grows `action: "review"` should still get its `text` honoured.
    match object
        .get("action")
        .and_then(Value::as_str)
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("handled" | "block" | "blocked") => return Step::Block { reason },
        Some("continue") => return Step::Continue,
        Some("transform") => {
            return Step::Transform {
                text: transform_text(object).unwrap_or_else(|| current_text.to_string()),
                images: parse_images(object),
            };
        }
        _ => {}
    }

    if object.get("block").and_then(Value::as_bool) == Some(true) {
        return Step::Block { reason };
    }
    // A block named `false` alongside a rewritten text is a transform, not a
    // block — `{block: false, text: "…"}` is the shape a handler reaches for
    // when it wants to spell "I looked at it and left it alone".

    let text = transform_text(object);
    let images = parse_images(object);
    if text.is_none() && images.is_none() {
        return Step::Continue;
    }
    Step::Transform {
        text: text.unwrap_or_else(|| current_text.to_string()),
        images,
    }
}

/// `text`, or pi_agent_rust's `content` alias for it.
fn transform_text(object: &serde_json::Map<String, Value>) -> Option<String> {
    object
        .get("text")
        .or_else(|| object.get("content"))
        .and_then(Value::as_str)
        .map(str::to_string)
}

/// `images`, when the handler sent a well-formed list.
///
/// A malformed list is treated as "not sent" rather than as an error: the
/// alternative is dropping the user's attachments because a handler
/// returned `images: "none"`, which is a worse failure than ignoring it.
fn parse_images(object: &serde_json::Map<String, Value>) -> Option<Vec<ExtensionImage>> {
    let value = object.get("images")?;
    serde_json::from_value(value.clone()).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn fold(results: Vec<Value>) -> InputEventOutcome {
        fold_input_event_results(&results, "original".into(), Vec::new())
    }

    #[test]
    fn an_upstream_transform_replaces_the_text() {
        assert_eq!(
            fold(vec![json!({"action": "transform", "text": "rewritten"})]),
            InputEventOutcome::Continue {
                text: "rewritten".into(),
                images: Vec::new()
            }
        );
    }

    #[test]
    fn a_handled_result_drops_the_prompt() {
        assert_eq!(
            fold(vec![json!({"action": "handled"})]),
            InputEventOutcome::Block { reason: None }
        );
    }

    #[test]
    fn handled_short_circuits_later_transforms() {
        // Upstream returns on the first `handled`; a later transform never
        // runs, so it cannot rescue the prompt.
        assert_eq!(
            fold(vec![
                json!({"action": "handled"}),
                json!({"action": "transform", "text": "too late"})
            ]),
            InputEventOutcome::Block { reason: None }
        );
    }

    #[test]
    fn the_last_transform_wins() {
        assert_eq!(
            fold(vec![
                json!({"action": "transform", "text": "first"}),
                json!({"action": "continue"}),
                json!({"action": "transform", "text": "second"}),
            ]),
            InputEventOutcome::Continue {
                text: "second".into(),
                images: Vec::new()
            }
        );
    }

    #[test]
    fn a_transform_chains_into_the_next_handler() {
        // The second handler sees what the first produced, exactly as
        // `emitInput` rebuilds the event per handler.
        assert_eq!(
            fold(vec![
                json!({"action": "transform", "text": "abc"}),
                json!({"action": "transform", "text": "abc!"}),
            ]),
            InputEventOutcome::Continue {
                text: "abc!".into(),
                images: Vec::new()
            }
        );
    }

    #[test]
    fn the_shapes_extensions_actually_return_are_accepted() {
        for response in [
            json!({"action": "block", "reason": "nope"}),
            json!({"block": true, "reason": "nope"}),
        ] {
            assert_eq!(
                fold(vec![response]),
                InputEventOutcome::Block {
                    reason: Some("nope".into())
                },
                "a block in any of its measured spellings must drop the prompt"
            );
        }
        assert_eq!(
            fold(vec![json!("just text")]),
            InputEventOutcome::Continue {
                text: "just text".into(),
                images: Vec::new()
            }
        );
        assert_eq!(
            fold(vec![json!({"text": "bare text"})]),
            InputEventOutcome::Continue {
                text: "bare text".into(),
                images: Vec::new()
            }
        );
    }

    #[test]
    fn an_unrecognised_shape_leaves_the_prompt_alone() {
        // The one failure mode that must never happen: a handler returning
        // something we do not understand takes the user's prompt with it.
        for response in [
            json!({"ok": true}),
            json!({"action": "review"}),
            json!({"action": "transform"}),
            json!(42),
            json!([1, 2, 3]),
            json!({"block": false}),
        ] {
            assert_eq!(
                fold(vec![response.clone()]),
                InputEventOutcome::Continue {
                    text: "original".into(),
                    images: Vec::new()
                },
                "{response} must not change the prompt"
            );
        }
    }

    #[test]
    fn a_handler_that_returns_nothing_is_not_a_block() {
        assert_eq!(
            fold(vec![Value::Null, Value::Null]),
            InputEventOutcome::Continue {
                text: "original".into(),
                images: Vec::new()
            }
        );
    }

    #[test]
    fn a_malformed_image_list_keeps_the_original_attachments() {
        let image = json!({"type": "image", "mimeType": "image/png", "data": "AAAA"});
        let original = vec![serde_json::from_value(image.clone()).expect("image")];
        let outcome = fold_input_event_results(
            &[json!({"action": "transform", "text": "t", "images": "none"})],
            "original".into(),
            original.clone(),
        );
        assert_eq!(
            outcome,
            InputEventOutcome::Continue {
                text: "t".into(),
                images: original
            },
            "a handler that sends `images: \"none\"` must not cost the user their attachments"
        );
    }

    #[test]
    fn a_transform_without_text_keeps_the_running_text() {
        assert_eq!(
            fold(vec![json!({"action": "transform"})]),
            InputEventOutcome::Continue {
                text: "original".into(),
                images: Vec::new()
            }
        );
    }
}
