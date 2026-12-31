//! GitHub Copilot per-request headers.
//!
//! Port of `packages/ai/src/api/github-copilot-headers.ts` plus the static
//! headers upstream bakes into every Copilot model (`COPILOT_STATIC_HEADERS`
//! in `scripts/generate-models.ts`). Copilot rejects chat requests that do
//! not look like an editor integration, so these go on **every** request
//! (not just the token exchange, which `auth::oauth::github_copilot` covers):
//!
//! | header                   | value                                           |
//! |--------------------------|-------------------------------------------------|
//! | `User-Agent`             | `GitHubCopilotChat/0.35.0`                       |
//! | `Editor-Version`         | `vscode/1.107.0`                                 |
//! | `Editor-Plugin-Version`  | `copilot-chat/0.35.0`                            |
//! | `Copilot-Integration-Id` | `vscode-chat`                                    |
//! | `X-Initiator`            | `agent` when the last message is not a user message, else `user` |
//! | `Openai-Intent`          | `conversation-edits`                             |
//! | `Copilot-Vision-Request` | `true` when a user / tool-result message holds an image |
//!
//! The Anthropic family additionally gets `anthropic-dangerous-direct-browser-access`
//! and drops `x-api-key`: upstream authenticates Copilot with a Bearer token
//! only.
//!
//! The headers travel as [`SimpleStreamOptions::headers`], which every
//! adapter applies after its own defaults, so no adapter needs a Copilot
//! branch. Headers the caller already set are never overridden.

use async_trait::async_trait;
use pi_protocol::{Api, Content, Context, Message, Model, Role};

use crate::stream::{AssistantMessageEventStream, SharedStreamFn};
use crate::types::{ProviderHeaders, SimpleStreamOptions, StreamError};
use crate::StreamFn;

/// Provider id these headers apply to.
pub const PROVIDER_ID: &str = "github-copilot";

const STATIC_HEADERS: &[(&str, &str)] = &[
    ("User-Agent", "GitHubCopilotChat/0.35.0"),
    ("Editor-Version", "vscode/1.107.0"),
    ("Editor-Plugin-Version", "copilot-chat/0.35.0"),
    ("Copilot-Integration-Id", "vscode-chat"),
];

/// `inferCopilotInitiator`.
pub fn infer_initiator(messages: &[Message]) -> &'static str {
    match messages.last() {
        Some(last) if last.role != Role::User => "agent",
        _ => "user",
    }
}

/// `hasCopilotVisionInput`.
pub fn has_vision_input(messages: &[Message]) -> bool {
    messages.iter().any(|message| match message.role {
        Role::User => message
            .content
            .iter()
            .any(|block| matches!(block, Content::Image(_))),
        Role::Tool => message.content.iter().any(|block| match block {
            Content::Image(_) => true,
            Content::ToolResult(result) => {
                matches!(&*result.content, Content::Image(_)) || !result.images.is_empty()
            }
            _ => false,
        }),
        _ => false,
    })
}

/// The Copilot headers for one request.
pub fn copilot_headers(model: &Model, ctx: &Context) -> Vec<(&'static str, Option<String>)> {
    let mut headers: Vec<(&'static str, Option<String>)> = STATIC_HEADERS
        .iter()
        .map(|(name, value)| (*name, Some((*value).to_string())))
        .collect();
    headers.push((
        "X-Initiator",
        Some(infer_initiator(&ctx.messages).to_string()),
    ));
    headers.push(("Openai-Intent", Some("conversation-edits".to_string())));
    if has_vision_input(&ctx.messages) {
        headers.push(("Copilot-Vision-Request", Some("true".to_string())));
    }
    if model.api == Api::AnthropicMessages {
        headers.push((
            "anthropic-dangerous-direct-browser-access",
            Some("true".to_string()),
        ));
        // Bearer-only auth: suppress the adapter's default `x-api-key`.
        headers.push(("x-api-key", None));
    }
    headers
}

/// Wraps an adapter so every request carries the Copilot headers.
pub struct CopilotHeadersStreamFn {
    inner: SharedStreamFn,
}

impl CopilotHeadersStreamFn {
    /// Wrap `inner`.
    pub fn shared(inner: SharedStreamFn) -> SharedStreamFn {
        std::sync::Arc::new(Self { inner })
    }
}

/// `options` plus the Copilot headers the caller did not already set.
fn with_copilot_headers(
    model: &Model,
    ctx: &Context,
    options: &SimpleStreamOptions,
) -> SimpleStreamOptions {
    let mut options = options.clone();
    let existing: ProviderHeaders = std::mem::take(&mut options.headers);
    let mut merged: ProviderHeaders = copilot_headers(model, ctx)
        .into_iter()
        .map(|(name, value)| (name.to_string(), value))
        .collect();
    merged.extend(existing);
    options.headers = merged;
    options
}

#[async_trait]
impl StreamFn for CopilotHeadersStreamFn {
    async fn stream_simple(
        &self,
        model: &Model,
        ctx: &Context,
        options: &SimpleStreamOptions,
    ) -> Result<AssistantMessageEventStream, StreamError> {
        let options = with_copilot_headers(model, ctx, options);
        self.inner.stream_simple(model, ctx, &options).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pi_protocol::{ImageContent, ProviderId};

    fn model(api: Api) -> Model {
        Model {
            provider: ProviderId::new(PROVIDER_ID),
            id: "gpt-5".to_string(),
            api,
            label: None,
            context_window: 0,
            max_output_tokens: 0,
        }
    }

    fn message(role: Role, content: Vec<Content>) -> Message {
        Message {
            role,
            content,
            model: None,
        }
    }

    #[test]
    fn initiator_follows_the_last_message() {
        assert_eq!(infer_initiator(&[]), "user");
        let user = message(Role::User, vec![Content::text("hi")]);
        let tool = message(Role::Tool, vec![]);
        assert_eq!(infer_initiator(&[user.clone()]), "user");
        assert_eq!(infer_initiator(&[user, tool]), "agent");
    }

    #[test]
    fn images_in_user_messages_set_the_vision_header() {
        let image = Content::Image(ImageContent {
            mime_type: "image/png".into(),
            data: "AA".into(),
        });
        let mut ctx = Context::new("");
        ctx.messages.push(message(Role::User, vec![image]));
        let headers = copilot_headers(&model(Api::OpenAiChatCompletions), &ctx);
        assert!(headers
            .iter()
            .any(|(name, value)| *name == "Copilot-Vision-Request" && value.is_some()));
        assert!(headers
            .iter()
            .any(|(name, _)| *name == "Copilot-Integration-Id"));
    }

    #[test]
    fn caller_headers_win_and_anthropic_drops_the_api_key_header() {
        let ctx = Context::new("");
        let mut options = SimpleStreamOptions::default();
        options
            .headers
            .insert("X-Initiator".to_string(), Some("custom".to_string()));
        let merged = with_copilot_headers(&model(Api::AnthropicMessages), &ctx, &options);
        assert_eq!(merged.headers["X-Initiator"].as_deref(), Some("custom"));
        assert_eq!(merged.headers["x-api-key"], None);
        assert_eq!(
            merged.headers["Openai-Intent"].as_deref(),
            Some("conversation-edits")
        );
    }
}
