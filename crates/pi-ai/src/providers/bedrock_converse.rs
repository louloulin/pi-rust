//! AWS Bedrock Converse provider.
//!
//! Mirrors `packages/ai/src/api/bedrock-converse-stream.ts`. Bedrock's
//! `ConverseStream` is a single JSON request (`POST
//! {base}/model/{modelId}/converse-stream`) whose *response* is an AWS
//! binary event stream, not SSE — so this adapter pairs the hand-written
//! [`crate::utils::event_stream`] decoder with the hand-written
//! [`crate::utils::sigv4`] request signer instead of pulling in the AWS SDK.
//!
//! # Deliberate differences from upstream
//!
//! * **Credentials come from the environment only.** `AWS_ACCESS_KEY_ID` /
//!   `AWS_SECRET_ACCESS_KEY` / `AWS_SESSION_TOKEN`, or the API-key bearer
//!   `AWS_BEARER_TOKEN_BEDROCK`. Upstream additionally resolves
//!   `~/.aws/credentials` profiles, SSO, `AssumeRole`, ECS task roles, IMDS
//!   and IRSA through the SDK's provider chain. This port refuses those with
//!   an actionable error instead of half-supporting them, because a silently
//!   unauthenticated request is far harder to debug than a named refusal.
//!   `AWS_PROFILE` is likewise reported rather than honoured.
//! * **The node-http proxy agents are absent.** pi-rust's HTTP client has no
//!   per-target agent injection; `HTTPS_PROXY` still applies through the
//!   client-level proxy configuration.
//! * Prompt-cache `cachePoint` blocks and `additionalModelRequestFields`
//!   (reasoning / effort, [`crate::reasoning::bedrock_reasoning`]) follow
//!   upstream. Not ported: `requestMetadata` cost-allocation tags, GovCloud
//!   detection, `thinking.block_binding`, and the model *name* fallback for
//!   application inference profiles (the Rust model carries no name; use
//!   `AWS_BEDROCK_FORCE_CACHE=1` for caching there).
//! * Reasoning blocks are persisted as [`Content::Thinking`]: the Anthropic
//!   signature, or (for encrypted reasoning) the base64 `redactedContent`
//!   with `redacted: true`, and replayed on the next turn.
//!
//! # Field mapping
//!
//! | Bedrock                                    | Rust                              |
//! | ------------------------------------------ | --------------------------------- |
//! | `stopReason` `end_turn` / `stop_sequence`  | `StopReason::Stop`                |
//! | `stopReason` `max_tokens` / `model_context_window_exceeded` | `StopReason::MaxTokens` |
//! | `stopReason` `tool_use`                    | `StopReason::ToolUse`             |
//! | any other `stopReason`                     | `StopReason::Error`               |
//! | `usage.inputTokens`                        | `Usage::input`                    |
//! | `usage.outputTokens`                       | `Usage::output`                   |
//! | `usage.cacheReadInputTokens`               | `Usage::cache_read`               |
//! | `usage.cacheWriteInputTokens`              | `Usage::cache_write`              |
//! | `contentBlockStart.start.toolUse`          | `AssistantMessageEvent::ToolCallDelta` |
//! | `contentBlockDelta.delta.text`             | `AssistantMessageEvent::TextDelta` |
//! | `contentBlockDelta.delta.toolUse.input`    | `AssistantMessageEvent::ToolCallDelta` |
//! | `contentBlockDelta.delta.reasoningContent` | `AssistantMessageEvent::ThinkingDelta` |

use std::collections::BTreeMap;
use std::collections::VecDeque;

use async_trait::async_trait;
use bytes::Bytes;
#[cfg(not(target_arch = "wasm32"))]
use futures::TryStreamExt;
use pi_protocol::{
    AssistantMessageEvent, Content, Context, Message, Model, Role, StopReason, TextContent,
    ToolCall, Usage,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::json_parse::parse_streaming_json;
use crate::stream::AssistantMessageEventStream;
use crate::types::{SimpleStreamOptions, StreamError, ToolChoice};
use crate::utils::event_stream::{EventStreamDecoder, EventStreamMessage};
use crate::utils::sigv4::{sign_request, AwsCredentials, SigningRequest, Timestamp};
use crate::StreamFn;

/// SigV4 credential scope service for the Bedrock runtime endpoint.
pub const SIGNING_SERVICE: &str = "bedrock";

/// Region used when nothing else resolves one. Matches the upstream
/// browser-side fallback and its Node-side "no profile configured" default.
pub const DEFAULT_REGION: &str = "us-east-1";

/// Placeholder Bedrock requires in place of an empty text block. Bedrock
/// rejects a message whose content array is empty, so a user turn that is
/// entirely whitespace becomes this.
pub const EMPTY_TEXT_PLACEHOLDER: &str = "<empty>";

/// Visible text for an encrypted (`redactedContent`) reasoning block.
pub const REDACTED_THINKING_PLACEHOLDER: &str = "[Reasoning redacted]";

/// Default `maxTokens` when neither the options nor the model descriptor
/// supplies one. Bedrock defaults to the model's own maximum, which is far
/// larger than any context window allows in practice, so the port sends an
/// explicit cap instead.
pub const DEFAULT_MAX_TOKENS: u32 = 4096;

/// Environment variable holding the Bedrock API-key bearer token.
pub const BEARER_TOKEN_ENV: &str = "AWS_BEARER_TOKEN_BEDROCK";
/// Environment variable holding the SigV4 access key id.
pub const ACCESS_KEY_ID_ENV: &str = "AWS_ACCESS_KEY_ID";
/// Environment variable holding the SigV4 secret access key.
pub const SECRET_ACCESS_KEY_ENV: &str = "AWS_SECRET_ACCESS_KEY";
/// Environment variable holding the SigV4 session token.
pub const SESSION_TOKEN_ENV: &str = "AWS_SESSION_TOKEN";
/// Region environment variables, in precedence order.
pub const REGION_ENVS: [&str; 2] = ["AWS_REGION", "AWS_DEFAULT_REGION"];
/// Profile name environment variable. Read only so the port can refuse it
/// with a message that names the variable — see the module docs.
pub const PROFILE_ENV: &str = "AWS_PROFILE";

/// How the port authenticates against Bedrock.
#[derive(Debug, Clone, PartialEq)]
pub enum BedrockCredentials {
    /// SigV4 with a static key pair.
    SigV4(AwsCredentials),
    /// Bedrock API key (`Authorization: Bearer …`). Requires the
    /// `bedrock:CallWithBearerToken` permission on the token's identity.
    Bearer(String),
}

/// AWS Bedrock Converse provider.
#[derive(Debug, Clone)]
pub struct BedrockConverseProvider {
    /// Resolved credentials. `None` until [`Self::from_env`] succeeds, at
    /// which point every request is authenticated.
    pub credentials: BedrockCredentials,
    /// Explicit region. Empty means "resolve from the model id, the
    /// environment, the endpoint host, then [`DEFAULT_REGION`]".
    pub region: String,
    /// Endpoint override (VPC endpoint, proxy, LocalStack). Empty derives
    /// `https://bedrock-runtime.{region}.amazonaws.com`.
    pub base_url: String,
    /// Fixed signing timestamp, for tests. `None` uses the wall clock.
    pub fixed_timestamp: Option<Timestamp>,
}

impl BedrockConverseProvider {
    /// Build a provider from explicit values.
    pub fn new(credentials: BedrockCredentials) -> Self {
        Self {
            credentials,
            region: String::new(),
            base_url: String::new(),
            fixed_timestamp: None,
        }
    }

    /// Pin the region, bypassing every resolution step.
    pub fn with_region(mut self, region: impl Into<String>) -> Self {
        self.region = region.into();
        self
    }

    /// Pin the endpoint, bypassing the standard-host derivation.
    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = base_url.into();
        self
    }

    /// Resolve credentials and region from the process environment.
    ///
    /// The bearer token wins over the key pair, matching upstream where
    /// `options.bearerToken` short-circuits the SigV4 signer. A profile name
    /// is an error rather than a silent fallback: this port cannot read a
    /// profile, and quietly signing with ambient environment keys instead
    /// would produce a confusing 403 from the wrong identity.
    pub fn from_env() -> Result<Self, StreamError> {
        if let Some(token) = env_var(BEARER_TOKEN_ENV) {
            return Ok(Self::new(BedrockCredentials::Bearer(token)));
        }
        if let Some(profile) = env_var(PROFILE_ENV) {
            return Err(StreamError::Malformed(format!(
                "AWS_PROFILE={profile} is not supported: pi-rust resolves Bedrock credentials \
                 from the environment only. Unset AWS_PROFILE and export \
                 {ACCESS_KEY_ID_ENV} / {SECRET_ACCESS_KEY_ENV} (plus {SESSION_TOKEN_ENV} for \
                 temporary credentials), or set {BEARER_TOKEN_ENV} for a Bedrock API key."
            )));
        }
        let access_key_id = env_var(ACCESS_KEY_ID_ENV);
        let secret_access_key = env_var(SECRET_ACCESS_KEY_ENV);
        match (access_key_id, secret_access_key) {
            (Some(access_key_id), Some(secret_access_key)) => {
                Ok(Self::new(BedrockCredentials::SigV4(AwsCredentials::new(
                    access_key_id,
                    secret_access_key,
                    env_var(SESSION_TOKEN_ENV),
                ))))
            }
            (None, None) => Err(StreamError::Malformed(format!(
                "AWS Bedrock credentials are not configured: set {ACCESS_KEY_ID_ENV} and \
                 {SECRET_ACCESS_KEY_ENV} (plus {SESSION_TOKEN_ENV} when using temporary \
                 credentials), or {BEARER_TOKEN_ENV} for a Bedrock API key."
            ))),
            _ => Err(StreamError::Malformed(format!(
                "AWS Bedrock credentials are incomplete: {ACCESS_KEY_ID_ENV} and \
                 {SECRET_ACCESS_KEY_ENV} must be set together."
            ))),
        }
    }

    /// Build a provider from the credential `pi-coding-agent` already
    /// resolved for the registry entry.
    ///
    /// `api_key` is whatever the shared resolver produced. It is the bearer
    /// token when `AWS_BEARER_TOKEN_BEDROCK` is set, and the
    /// `AUTHENTICATED` sentinel when an ambient source (an IAM key pair,
    /// `AWS_PROFILE`, a container or web-identity credential) was detected.
    /// Only the bearer case consumes `api_key` as a credential, and only
    /// when the value is the token the env actually holds — the sentinel
    /// must never be sent as a token.
    ///
    /// SigV4 always reads the env for itself, because a key *pair* cannot
    /// fit through the resolver's single-value return.
    ///
    /// Returns `None` when neither credential is fully configured, so the
    /// caller leaves the provider unregistered and `pi list-models` does not
    /// advertise 155 models that cannot authenticate.
    pub fn from_resolved(api_key: &str, base_url: &str) -> Option<Self> {
        let credentials = if Some(api_key) == env_var(BEARER_TOKEN_ENV).as_deref() {
            BedrockCredentials::Bearer(api_key.to_string())
        } else {
            BedrockCredentials::SigV4(AwsCredentials::new(
                env_var(ACCESS_KEY_ID_ENV)?,
                env_var(SECRET_ACCESS_KEY_ENV)?,
                env_var(SESSION_TOKEN_ENV),
            ))
        };
        Some(Self {
            credentials,
            region: String::new(),
            base_url: base_url.to_string(),
            fixed_timestamp: None,
        })
    }

    /// Resolve the region for `model_id`.
    ///
    /// Precedence mirrors upstream: a region embedded in an inference-profile
    /// ARN, then the explicit region, then `AWS_REGION` /
    /// `AWS_DEFAULT_REGION`, then the region of a standard endpoint host.
    pub fn resolve_region(&self, model_id: &str) -> String {
        self.resolve_region_with_env(model_id, None)
    }

    /// [`Self::resolve_region`] with the request's provider-scoped `env`
    /// (upstream `options.env`) consulted before the process environment.
    pub fn resolve_region_with_env(
        &self,
        model_id: &str,
        env: Option<&crate::auth::types::ProviderEnv>,
    ) -> String {
        if let Some(region) = region_from_model_arn(model_id) {
            return region;
        }
        let explicit = self.region.trim();
        if !explicit.is_empty() {
            return explicit.to_string();
        }
        for name in REGION_ENVS {
            if let Some(value) = crate::utils::provider_env::get_provider_env_value(name, env) {
                return value;
            }
        }
        if let Some(region) = region_from_standard_endpoint(&self.base_url) {
            return region;
        }
        DEFAULT_REGION.to_string()
    }

    /// The host to talk to, given an already-resolved `region`.
    ///
    /// A configured `base_url` wins unless it is a *standard* Bedrock runtime
    /// host, in which case the region-derived host is used — a catalog default
    /// of `us-east-1` must not override an `AWS_REGION` the operator set.
    pub fn resolve_base_url(&self, region: &str) -> String {
        let configured = self.base_url.trim();
        if configured.is_empty() {
            return format!("https://bedrock-runtime.{region}.amazonaws.com");
        }
        if region_from_standard_endpoint(configured).is_some() {
            return format!("https://bedrock-runtime.{region}.amazonaws.com");
        }
        configured.trim_end_matches('/').to_string()
    }

    /// The full `ConverseStream` URL for `model_id`.
    ///
    /// The model id is embedded raw: SigV4 canonicalisation re-encodes the
    /// path itself, and an inference-profile ARN contains `/` and `:`
    /// characters that must be escaped exactly once.
    pub fn endpoint(&self, model_id: &str, region: &str) -> String {
        format!(
            "{}/model/{model_id}/converse-stream",
            self.resolve_base_url(region)
        )
    }

    /// Build the `ConverseStream` request body.
    ///
    /// Public so callers and tests can inspect the wire payload without a
    /// network call.
    pub fn build_request(
        model: &Model,
        ctx: &Context,
        options: &SimpleStreamOptions,
    ) -> Result<ConverseStreamRequest, StreamError> {
        let meta = crate::model_meta::model_meta(model);
        let normalize = |id: &str, _: &Message| normalize_tool_call_id(id);
        let transformed =
            crate::transform::transform_messages(&ctx.messages, model, &meta, Some(&normalize));
        let retention = crate::cache::resolve_cache_retention(options);
        let caching = retention != crate::types::CacheRetention::None
            && crate::reasoning::bedrock_supports_prompt_caching(&model.id);
        let mut messages =
            convert_message_list(&transformed, crate::reasoning::bedrock_is_claude(&model.id))?;
        if caching {
            // Upstream: a cache point after the last user turn.
            if let Some(last) = messages.last_mut().filter(|m| m.role == "user") {
                last.content.push(ContentBlock::CachePoint {
                    cache_point: cache_point_value(retention),
                });
            }
        }
        // Later system messages fold into the system prompt.
        let mut system_text = ctx.system_prompt.clone();
        for msg in transformed.iter().filter(|m| m.role == Role::System) {
            for block in &msg.content {
                if let Content::Text(text) = block {
                    if text.text.trim().is_empty() {
                        continue;
                    }
                    if !system_text.is_empty() {
                        system_text.push_str("\n\n");
                    }
                    system_text.push_str(&text.text);
                }
            }
        }
        let system = if system_text.is_empty() {
            None
        } else {
            let mut blocks = vec![SystemBlock::Text { text: system_text }];
            if caching {
                blocks.push(SystemBlock::CachePoint {
                    cache_point: cache_point_value(retention),
                });
            }
            Some(blocks)
        };
        let reasoning = crate::reasoning::bedrock_reasoning(model, ctx, &meta, options);
        let tool_config = if ctx.tools.is_empty() {
            None
        } else {
            Some(ToolConfig {
                tools: ctx
                    .tools
                    .iter()
                    .map(|tool| ToolEntry {
                        tool_spec: ToolSpec {
                            name: tool.name.clone(),
                            description: tool.description.clone(),
                            input_schema: json::JsonSchema {
                                json: sanitize_document(&tool.parameters),
                            },
                        },
                    })
                    .collect(),
            })
        };
        let tool_config = tool_config.filter(|_| options.tool_choice != Some(ToolChoice::None));
        Ok(ConverseStreamRequest {
            messages,
            system,
            inference_config: InferenceConfig {
                max_tokens: Some(reasoning.max_tokens.unwrap_or_else(|| {
                    options
                        .max_tokens
                        .unwrap_or(model.max_output_tokens.max(DEFAULT_MAX_TOKENS))
                })),
                temperature: options.temperature,
            },
            tool_config,
            additional_model_request_fields: reasoning.additional_fields,
        })
    }

    /// Serialize `body` and apply the auth headers.
    ///
    /// Returns the JSON bytes alongside the request so the caller signs
    /// exactly the bytes that go on the wire — a re-serialization would
    /// produce a different payload hash whenever a map key order shifted.
    fn signed_request(
        &self,
        url: &str,
        region: &str,
        body: &impl Serialize,
    ) -> Result<(Vec<u8>, SignedHeaders), StreamError> {
        let bytes = serde_json::to_vec(body)
            .map_err(|error| StreamError::Malformed(format!("Bedrock request body: {error}")))?;
        let timestamp = self
            .fixed_timestamp
            .clone()
            .unwrap_or_else(|| Timestamp::from_unix_seconds(now_epoch_seconds()));
        let signed = match &self.credentials {
            BedrockCredentials::SigV4(credentials) => {
                let request = SigningRequest {
                    method: "POST",
                    url,
                    region,
                    service: SIGNING_SERVICE,
                    body: &bytes,
                    timestamp,
                    extra_headers: vec![(
                        "content-type".to_string(),
                        "application/json".to_string(),
                    )],
                };
                let signed = sign_request(credentials, &request)
                    .map_err(|error| StreamError::Malformed(format!("Bedrock SigV4: {error}")))?;
                SignedHeaders {
                    amz_date: signed.amz_date,
                    content_sha256: signed.content_sha256,
                    authorization: Some(signed.authorization),
                    security_token: signed.security_token,
                }
            }
            BedrockCredentials::Bearer(token) => SignedHeaders {
                amz_date: timestamp.amz_date,
                content_sha256: String::new(),
                authorization: Some(format!("Bearer {token}")),
                security_token: None,
            },
        };
        Ok((bytes, signed))
    }
}

// ---------------------------------------------------------------------------
// Wire types
// ---------------------------------------------------------------------------

/// `ConverseStream` request body.
///
/// `modelId` is absent: Bedrock carries it in the URL path, not the body.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ConverseStreamRequest {
    /// Conversation turns. Tool results are folded into `user` messages.
    pub messages: Vec<ConverseMessage>,
    /// System prompt blocks. Omitted when there is no system prompt.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub system: Option<Vec<SystemBlock>>,
    /// Sampling parameters.
    #[serde(rename = "inferenceConfig")]
    pub inference_config: InferenceConfig,
    /// Tool descriptors. Omitted when the model has no tools.
    #[serde(skip_serializing_if = "Option::is_none", rename = "toolConfig")]
    pub tool_config: Option<ToolConfig>,
    /// Model-specific fields (thinking / reasoning effort).
    #[serde(
        skip_serializing_if = "Option::is_none",
        rename = "additionalModelRequestFields"
    )]
    pub additional_model_request_fields: Option<Value>,
}

/// One conversation turn.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ConverseMessage {
    /// `"user"` or `"assistant"`. Bedrock has no distinct tool role.
    pub role: String,
    /// Content blocks.
    pub content: Vec<ContentBlock>,
}

/// One system-prompt block: text, or a prompt-cache point.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum SystemBlock {
    /// Prompt text.
    Text {
        /// UTF-8 text.
        text: String,
    },
    /// Prompt-cache breakpoint.
    CachePoint {
        /// `{"type": "default"}` (+ `ttl`).
        #[serde(rename = "cachePoint")]
        cache_point: Value,
    },
}

/// Bedrock `cachePoint` body for `retention`.
fn cache_point_value(retention: crate::types::CacheRetention) -> Value {
    crate::cache::bedrock_cache_point(retention)["cachePoint"].clone()
}

/// One turn content block.
///
/// Serialised untagged: Bedrock's `ContentBlock` union is identified by which
/// single member is present, not by a `type` discriminator.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum ContentBlock {
    /// Plain text.
    Text {
        /// UTF-8 text.
        text: String,
    },
    /// Image attachment.
    Image {
        /// Format and bytes.
        image: ImageBlock,
    },
    /// A tool call the model made.
    ToolUse {
        /// The tool invocation.
        #[serde(rename = "toolUse")]
        tool_use: ToolUseBlock,
    },
    /// The result of a tool call, carried on a `user` turn.
    ToolResult {
        /// The tool result.
        #[serde(rename = "toolResult")]
        tool_result: ToolResultBlock,
    },
    /// Replayed reasoning (`reasoningText` with signature, or
    /// `redactedContent`).
    Reasoning {
        /// The reasoning payload.
        #[serde(rename = "reasoningContent")]
        reasoning_content: Value,
    },
    /// Prompt-cache breakpoint.
    CachePoint {
        /// `{"type": "default"}` (+ `ttl`).
        #[serde(rename = "cachePoint")]
        cache_point: Value,
    },
}

/// Image format and payload.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ImageBlock {
    /// Container format.
    pub format: String,
    /// Byte payload.
    pub source: ImageSource,
}

/// Image byte payload.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ImageSource {
    /// Base64-encoded image bytes. The AWS SDK serialises its `Uint8Array`
    /// the same way, so the wire form matches byte for byte.
    pub bytes: String,
}

/// A tool invocation.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ToolUseBlock {
    /// Provider-issued call id, echoed by the matching `toolResult`.
    #[serde(rename = "toolUseId")]
    pub tool_use_id: String,
    /// Registered tool name.
    pub name: String,
    /// JSON arguments object.
    pub input: Value,
}

/// A tool invocation's result.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ToolResultBlock {
    /// Echoes [`ToolUseBlock::tool_use_id`].
    #[serde(rename = "toolUseId")]
    pub tool_use_id: String,
    /// Result content (text and/or images).
    pub content: Vec<ToolResultContent>,
    /// `"success"` or `"error"`.
    pub status: String,
}

/// One block inside a tool result.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum ToolResultContent {
    /// Text output.
    Text {
        /// UTF-8 text.
        text: String,
    },
    /// Image output.
    Image {
        /// Format and bytes.
        image: ImageBlock,
    },
}

/// Sampling parameters.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct InferenceConfig {
    /// Output-token cap.
    #[serde(rename = "maxTokens")]
    pub max_tokens: Option<u32>,
    /// Sampling temperature.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
}

/// Tool declarations.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ToolConfig {
    /// The tools the model may call.
    pub tools: Vec<ToolEntry>,
}

/// One entry of the `toolConfig.tools` array.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ToolEntry {
    /// The tool declaration.
    #[serde(rename = "toolSpec")]
    pub tool_spec: ToolSpec,
}

/// A tool declaration.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ToolSpec {
    /// Registered tool name.
    pub name: String,
    /// Description shown to the model.
    pub description: String,
    /// JSON Schema of the parameters object.
    #[serde(rename = "inputSchema")]
    pub input_schema: json::JsonSchema,
}

/// Namespace matching the wire layout of the JSON-Schema wrapper.
pub mod json {
    use serde::Serialize;

    /// Bedrock wraps a tool's JSON Schema as `{ "json": { … } }`.
    #[derive(Debug, Clone, PartialEq, Serialize)]
    pub struct JsonSchema {
        /// The schema itself.
        pub json: serde_json::Value,
    }
}

/// Auth headers applied to a signed request.
#[derive(Debug, Clone, PartialEq)]
struct SignedHeaders {
    amz_date: String,
    content_sha256: String,
    /// `None` for the bearer path, which has no SigV4 signature.
    authorization: Option<String>,
    security_token: Option<String>,
}

// ---------------------------------------------------------------------------
// Request conversion
// ---------------------------------------------------------------------------

/// Convert a pi [`Context`] into Bedrock messages.
///
/// Two shapes differ from the other adapters:
///
/// * Bedrock has no `tool` role, so every tool result rides on a `user`
///   turn, and *consecutive* tool results must share one turn — Bedrock
///   rejects a conversation with two `user` turns in a row that each carry
///   only tool results.
/// * Bedrock rejects an empty content array, so a turn that filters down to
///   nothing becomes [`EMPTY_TEXT_PLACEHOLDER`], and an assistant turn that
///   filters down to nothing is dropped entirely.
pub fn convert_messages(ctx: &Context) -> Result<Vec<ConverseMessage>, StreamError> {
    convert_message_list(&ctx.messages, true)
}

/// [`convert_messages`] over an already transformed message list.
/// `signatures` is upstream `supportsThinkingSignature` (Claude only).
fn convert_message_list(
    messages: &[Message],
    signatures: bool,
) -> Result<Vec<ConverseMessage>, StreamError> {
    let mut result: Vec<ConverseMessage> = Vec::new();
    let mut index = 0;
    while index < messages.len() {
        let message = &messages[index];
        index += 1;
        match message.role {
            Role::System => continue,
            Role::User => {
                let mut content: Vec<ContentBlock> = Vec::new();
                for block in &message.content {
                    match block {
                        Content::Text(text) => {
                            if let Some(text) = non_blank_text(&text.text) {
                                content.push(ContentBlock::Text { text });
                            }
                        }
                        Content::Image(image) => {
                            content.push(ContentBlock::Image {
                                image: image_block(&image.mime_type, &image.data)?,
                            });
                        }
                        Content::Thinking(_) | Content::ToolCall(_) | Content::ToolResult(_) => {
                            continue
                        }
                    }
                }
                if content.is_empty() {
                    content.push(ContentBlock::Text {
                        text: EMPTY_TEXT_PLACEHOLDER.to_string(),
                    });
                }
                result.push(ConverseMessage {
                    role: "user".to_string(),
                    content,
                });
            }
            Role::Assistant => {
                let mut content: Vec<ContentBlock> = Vec::new();
                for block in &message.content {
                    match block {
                        Content::Text(text) => {
                            if let Some(text) = non_blank_text(&text.text) {
                                content.push(ContentBlock::Text { text });
                            }
                        }
                        Content::ToolCall(call) => content.push(ContentBlock::ToolUse {
                            tool_use: ToolUseBlock {
                                tool_use_id: normalize_tool_call_id(&call.id),
                                name: call.name.clone(),
                                input: sanitize_document(&call.arguments),
                            },
                        }),
                        Content::Thinking(thinking) => {
                            if let Some(block) = reasoning_block(thinking, signatures) {
                                content.push(block);
                            }
                        }
                        Content::Image(_) | Content::ToolResult(_) => continue,
                    }
                }
                if content.is_empty() {
                    continue;
                }
                result.push(ConverseMessage {
                    role: "assistant".to_string(),
                    content,
                });
            }
            Role::Tool => {
                // Collect every consecutive tool result into one user turn.
                let mut content: Vec<ContentBlock> = vec![tool_result_block(message)?];
                while index < messages.len() && messages[index].role == Role::Tool {
                    content.push(tool_result_block(&messages[index])?);
                    index += 1;
                }
                result.push(ConverseMessage {
                    role: "user".to_string(),
                    content,
                });
            }
        }
    }
    Ok(result)
}

/// Upstream's assistant `thinking` branch: encrypted reasoning replays as
/// `redactedContent`; signed Claude thinking as `reasoningText` with its
/// signature (unsigned → plain text); other models get `reasoningText`
/// without a signature.
fn reasoning_block(
    thinking: &pi_protocol::ThinkingContent,
    signatures: bool,
) -> Option<ContentBlock> {
    if thinking.redacted {
        let data = thinking.signature.as_deref().filter(|s| !s.is_empty())?;
        return Some(ContentBlock::Reasoning {
            reasoning_content: serde_json::json!({"redactedContent": data}),
        });
    }
    let text = non_blank_text(&thinking.thinking)?;
    if !signatures {
        return Some(ContentBlock::Reasoning {
            reasoning_content: serde_json::json!({"reasoningText": {"text": text}}),
        });
    }
    match thinking
        .signature
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        Some(signature) => Some(ContentBlock::Reasoning {
            reasoning_content: serde_json::json!({
                "reasoningText": {"text": text, "signature": signature}
            }),
        }),
        None => Some(ContentBlock::Text { text }),
    }
}

/// One `toolResult` content block for a `Role::Tool` message.
fn tool_result_block(message: &Message) -> Result<ContentBlock, StreamError> {
    let Some(result) = message.content.iter().find_map(|block| match block {
        Content::ToolResult(result) => Some(result),
        _ => None,
    }) else {
        return Err(StreamError::Malformed(
            "Bedrock: a tool message carried no toolResult content block".to_string(),
        ));
    };

    let mut content: Vec<ToolResultContent> = Vec::new();
    for image in std::iter::once(&*result.content).filter_map(|c| match c {
        Content::Image(image) => Some(image),
        _ => None,
    }) {
        content.push(ToolResultContent::Image {
            image: image_block(&image.mime_type, &image.data)?,
        });
    }
    for image in &result.images {
        content.push(ToolResultContent::Image {
            image: image_block(&image.mime_type, &image.data)?,
        });
    }
    if let Content::Text(text) = &*result.content {
        if let Some(text) = non_blank_text(&text.text) {
            content.push(ToolResultContent::Text { text });
        }
    }
    if content.is_empty() {
        content.push(ToolResultContent::Text {
            text: EMPTY_TEXT_PLACEHOLDER.to_string(),
        });
    }

    Ok(ContentBlock::ToolResult {
        tool_result: ToolResultBlock {
            tool_use_id: normalize_tool_call_id(&result.tool_call_id),
            content,
            status: if result.is_error {
                "error".to_string()
            } else {
                "success".to_string()
            },
        },
    })
}

/// A text block, or `None` when the text is empty or all whitespace.
///
/// Bedrock rejects both an empty content array and a blank text block, so
/// the filter runs on every outgoing turn.
fn non_blank_text(text: &str) -> Option<String> {
    if text.trim().is_empty() {
        return None;
    }
    Some(text.to_string())
}

/// Map a MIME type to Bedrock's image format enum.
fn image_block(mime_type: &str, base64_data: &str) -> Result<ImageBlock, StreamError> {
    let format = match mime_type {
        "image/jpeg" | "image/jpg" => "jpeg",
        "image/png" => "png",
        "image/gif" => "gif",
        "image/webp" => "webp",
        other => {
            return Err(StreamError::Malformed(format!(
                "Bedrock: unknown image type: {other}"
            )))
        }
    };
    Ok(ImageBlock {
        format: format.to_string(),
        source: ImageSource {
            bytes: base64_data.to_string(),
        },
    })
}

/// Clamp a tool-call id to the character set and length Bedrock accepts.
fn normalize_tool_call_id(id: &str) -> String {
    let sanitized: String = id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if sanitized.chars().count() > 64 {
        sanitized.chars().take(64).collect()
    } else {
        sanitized
    }
}

/// Drop empty object keys recursively; Bedrock rejects them in tool schemas.
fn sanitize_document(value: &Value) -> Value {
    match value {
        Value::Array(items) => Value::Array(items.iter().map(sanitize_document).collect()),
        Value::Object(map) => Value::Object(
            map.iter()
                .filter(|(key, _)| !key.is_empty())
                .map(|(key, nested)| (key.clone(), sanitize_document(nested)))
                .collect(),
        ),
        other => other.clone(),
    }
}

// ---------------------------------------------------------------------------
// Region resolution
// ---------------------------------------------------------------------------

/// Extract the region from an inference-profile or foundation-model ARN.
pub fn region_from_model_arn(model_id: &str) -> Option<String> {
    // `arn:<partition>:<service>:<region>:<account>:<resource>`, where the
    // partition carries a suffix in the gov and china partitions
    // (`aws-us-gov`, `aws-cn`) and the resource may itself contain colons
    // (`inference-profile/us.model`).
    let fields: Vec<&str> = model_id.split(':').collect();
    let [arn, partition, service, region, _account, rest @ ..] = fields.as_slice() else {
        return None;
    };
    if *arn != "arn" || !partition.starts_with("aws") || *service != "bedrock" {
        return None;
    }
    // Require a resource so a bare `arn:aws:bedrock:us-east-1:` is not
    // mistaken for a usable model id.
    if region.is_empty() || rest.is_empty() {
        return None;
    }
    Some((*region).to_string())
}

/// Extract the region from a standard Bedrock runtime endpoint host.
///
/// Matches `bedrock-runtime[.fips].<region>.amazonaws.com[.cn]` and nothing
/// else, so a VPC endpoint or proxy host is never mistaken for a region
/// override.
pub fn region_from_standard_endpoint(base_url: &str) -> Option<String> {
    let host = base_url
        .trim()
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or_else(|| base_url.trim());
    let host = host.split('/').next().unwrap_or(host);
    let host = host.split(':').next().unwrap_or(host);
    let host = host.strip_prefix("bedrock-runtime")?;
    let host = host.strip_prefix("-fips").unwrap_or(host);
    let host = host.strip_prefix('.')?;
    let region = match host.strip_suffix(".amazonaws.com.cn") {
        Some(region) => region,
        None => host.strip_suffix(".amazonaws.com")?,
    };
    if region.is_empty()
        || !region
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return None;
    }
    Some(region.to_string())
}

// ---------------------------------------------------------------------------
// Stream decoding
// ---------------------------------------------------------------------------

/// Parse a Bedrock event-stream byte stream into [`AssistantMessageEvent`]s.
pub fn parse_event_stream(
    bytes: impl futures::Stream<Item = Result<Bytes, StreamError>> + Send + 'static,
    model_id: String,
) -> AssistantMessageEventStream {
    Box::pin(BedrockStream::new(bytes, model_id))
}

struct BedrockStream {
    inner: std::pin::Pin<Box<dyn futures::Stream<Item = Result<Bytes, StreamError>> + Send>>,
    decoder: EventStreamDecoder,
    /// Events produced by the current frame but not yet yielded.
    pending: VecDeque<Result<AssistantMessageEvent, StreamError>>,
    finished: bool,
    started: bool,
    model_id: String,
    state: StreamState,
}

#[derive(Default)]
struct StreamState {
    /// Per-content-block accumulators, keyed by Bedrock's
    /// `contentBlockIndex`.
    blocks: BTreeMap<u32, BlockState>,
    /// Blocks Bedrock has already closed, kept so their content survives
    /// into the final message. Indexed so a block closed out of order still
    /// lands in the right place.
    finished: BTreeMap<u32, BlockState>,
    usage: Usage,
    stop_reason: Option<StopReason>,
    /// Set when Bedrock delivered an `end_turn` without any content. Kept
    /// apart from `stop_reason` so a mid-stream exception can be reported
    /// as a failure rather than a clean stop.
    error_message: Option<String>,
}

#[derive(Default)]
struct BlockState {
    kind: BlockKind,
}

#[derive(Default)]
enum BlockKind {
    /// Opened by a text delta; Bedrock sends no `contentBlockStart` for
    /// text blocks.
    #[default]
    Empty,
    Text(String),
    /// Reasoning block: text, Claude signature, or encrypted
    /// `redactedContent` chunks (decoded bytes).
    Thinking(ThinkingBlockState),
    ToolUse(ToolUseBlockState),
}

#[derive(Default)]
struct ThinkingBlockState {
    text: String,
    signature: String,
    redacted: Vec<u8>,
    is_redacted: bool,
}

#[derive(Default)]
struct ToolUseBlockState {
    id: Option<String>,
    name: Option<String>,
    arguments: String,
}

impl BedrockStream {
    fn new(
        bytes: impl futures::Stream<Item = Result<Bytes, StreamError>> + Send + 'static,
        model_id: String,
    ) -> Self {
        Self {
            inner: Box::pin(bytes),
            decoder: EventStreamDecoder::new(),
            pending: VecDeque::new(),
            finished: false,
            started: false,
            model_id,
            state: StreamState::default(),
        }
    }

    fn ensure_started(&mut self) {
        if self.started {
            return;
        }
        self.started = true;
        let model = self.model_id.clone();
        self.pending
            .push_back(Ok(AssistantMessageEvent::Start { model }));
    }

    fn feed(&mut self, chunk: &[u8]) -> Result<(), StreamError> {
        self.decoder.push(chunk);
        loop {
            match self.decoder.next_message() {
                Ok(Some(message)) => self.handle_message(message)?,
                Ok(None) => return Ok(()),
                Err(error) => return Err(StreamError::Malformed(error.to_string())),
            }
        }
    }

    fn handle_message(&mut self, message: EventStreamMessage) -> Result<(), StreamError> {
        if message.is_exception() {
            let exception_type = message
                .headers
                .get(":exception-type")
                .and_then(|value| value.as_str())
                .unwrap_or("UnknownException")
                .to_string();
            return Err(StreamError::Malformed(format_exception(
                &exception_type,
                &message.payload,
            )));
        }
        let Some(event_type) = message.event_type() else {
            return Ok(());
        };
        self.ensure_started();
        let event_type = event_type.to_string();
        let payload = message.payload;
        match event_type.as_str() {
            "messageStart" => Ok(()),
            "contentBlockStart" => self.handle_content_block_start(&payload),
            "contentBlockDelta" => self.handle_content_block_delta(&payload),
            "contentBlockStop" => self.handle_content_block_stop(&payload),
            "messageStop" => self.handle_message_stop(&payload),
            "metadata" => self.handle_metadata(&payload),
            // Guard frames (`:content-type`, keep-alives) and anything a
            // future Bedrock revision adds.
            _ => Ok(()),
        }
    }

    fn handle_content_block_start(&mut self, payload: &[u8]) -> Result<(), StreamError> {
        #[derive(Deserialize)]
        struct WireContentBlockStart {
            #[serde(rename = "contentBlockIndex")]
            content_block_index: u32,
            start: WireBlockStart,
        }
        #[derive(Deserialize)]
        struct WireBlockStart {
            #[serde(rename = "toolUse")]
            tool_use: Option<WireToolUseStart>,
        }
        #[derive(Deserialize)]
        struct WireToolUseStart {
            #[serde(default, rename = "toolUseId")]
            tool_use_id: String,
            #[serde(default)]
            name: String,
        }
        let parsed: WireContentBlockStart = serde_json::from_slice(payload).map_err(|error| {
            StreamError::Malformed(format!("Bedrock contentBlockStart: {error}"))
        })?;
        let index = parsed.content_block_index;
        let Some(tool_use) = parsed.start.tool_use else {
            // Only tool calls announce a start; text and reasoning blocks
            // are created by their first delta.
            self.state.blocks.insert(index, BlockState::default());
            return Ok(());
        };
        let state = ToolUseBlockState {
            id: (!tool_use.tool_use_id.is_empty()).then(|| tool_use.tool_use_id.clone()),
            name: (!tool_use.name.is_empty()).then(|| tool_use.name.clone()),
            arguments: String::new(),
        };
        self.pending
            .push_back(Ok(AssistantMessageEvent::ToolCallDelta {
                index,
                id: state.id.clone(),
                name: state.name.clone(),
                arguments_delta: None,
            }));
        self.state.blocks.insert(
            index,
            BlockState {
                kind: BlockKind::ToolUse(state),
            },
        );
        Ok(())
    }

    fn handle_content_block_delta(&mut self, payload: &[u8]) -> Result<(), StreamError> {
        #[derive(Deserialize)]
        struct WireContentBlockDelta {
            #[serde(rename = "contentBlockIndex")]
            content_block_index: u32,
            delta: WireBlockDelta,
        }
        #[derive(Deserialize)]
        struct WireBlockDelta {
            #[serde(default)]
            text: Option<String>,
            #[serde(rename = "toolUse")]
            tool_use: Option<WireToolUseDelta>,
            #[serde(rename = "reasoningContent")]
            reasoning_content: Option<WireReasoningDelta>,
        }
        #[derive(Deserialize)]
        struct WireToolUseDelta {
            /// A fragment of the JSON arguments, not a whole document.
            #[serde(default)]
            input: String,
        }
        /// Bedrock's `reasoningContent`: text, the replay `signature`, or
        /// base64 `redactedContent` (encrypted reasoning).
        #[derive(Deserialize)]
        struct WireReasoningDelta {
            #[serde(default)]
            text: Option<String>,
            #[serde(default)]
            signature: Option<String>,
            #[serde(default, rename = "redactedContent")]
            redacted_content: Option<String>,
        }
        let parsed: WireContentBlockDelta = serde_json::from_slice(payload).map_err(|error| {
            StreamError::Malformed(format!("Bedrock contentBlockDelta: {error}"))
        })?;
        let index = parsed.content_block_index;
        let delta = parsed.delta;

        if let Some(text) = delta.text {
            let state = self.state.blocks.entry(index).or_default();
            if matches!(state.kind, BlockKind::ToolUse(_)) {
                // A text delta on a tool block would corrupt the argument
                // accumulator; Bedrock does not send one.
                return Ok(());
            }
            state.kind = match std::mem::replace(&mut state.kind, BlockKind::Empty) {
                BlockKind::Text(existing) => BlockKind::Text(format!("{existing}{text}")),
                _ => BlockKind::Text(text.clone()),
            };
            self.pending
                .push_back(Ok(AssistantMessageEvent::TextDelta { delta: text }));
            return Ok(());
        }

        if let Some(tool_use) = delta.tool_use {
            let state = self.state.blocks.entry(index).or_default();
            let BlockKind::ToolUse(ref mut block) = state.kind else {
                return Ok(());
            };
            block.arguments.push_str(&tool_use.input);
            self.pending
                .push_back(Ok(AssistantMessageEvent::ToolCallDelta {
                    index,
                    id: None,
                    name: None,
                    arguments_delta: (!tool_use.input.is_empty()).then_some(tool_use.input),
                }));
            return Ok(());
        }

        if let Some(reasoning) = delta.reasoning_content {
            let state = self.state.blocks.entry(index).or_default();
            if matches!(state.kind, BlockKind::ToolUse(_)) {
                return Ok(());
            }
            if !matches!(state.kind, BlockKind::Thinking(_)) {
                state.kind = BlockKind::Thinking(ThinkingBlockState::default());
            }
            let BlockKind::Thinking(ref mut block) = state.kind else {
                return Ok(());
            };
            if let Some(text) = reasoning.text.filter(|text| !text.is_empty()) {
                block.text.push_str(&text);
                self.pending
                    .push_back(Ok(AssistantMessageEvent::ThinkingDelta { delta: text }));
            }
            if let Some(signature) = reasoning.signature.filter(|_| !block.is_redacted) {
                block.signature.push_str(&signature);
            }
            if let Some(chunk) = reasoning.redacted_content.filter(|c| !c.is_empty()) {
                use base64::Engine as _;
                if !block.is_redacted {
                    block.is_redacted = true;
                    block.signature.clear();
                    block.text.push_str(REDACTED_THINKING_PLACEHOLDER);
                    self.pending
                        .push_back(Ok(AssistantMessageEvent::ThinkingDelta {
                            delta: REDACTED_THINKING_PLACEHOLDER.to_string(),
                        }));
                }
                if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(chunk) {
                    block.redacted.extend(bytes);
                }
            }
        }
        Ok(())
    }

    fn handle_content_block_stop(&mut self, payload: &[u8]) -> Result<(), StreamError> {
        #[derive(Deserialize)]
        struct WireContentBlockStop {
            #[serde(rename = "contentBlockIndex")]
            content_block_index: u32,
        }
        let parsed: WireContentBlockStop = serde_json::from_slice(payload).map_err(|error| {
            StreamError::Malformed(format!("Bedrock contentBlockStop: {error}"))
        })?;
        // Move the accumulator aside rather than dropping it: a later delta
        // for the same index must start fresh, but the block's content is
        // still part of the message.
        if let Some(block) = self.state.blocks.remove(&parsed.content_block_index) {
            self.state
                .finished
                .insert(parsed.content_block_index, block);
        }
        Ok(())
    }

    fn handle_message_stop(&mut self, payload: &[u8]) -> Result<(), StreamError> {
        #[derive(Deserialize)]
        struct WireMessageStop {
            #[serde(default, rename = "stopReason")]
            stop_reason: Option<String>,
        }
        let parsed: WireMessageStop = serde_json::from_slice(payload)
            .map_err(|error| StreamError::Malformed(format!("Bedrock messageStop: {error}")))?;
        let (stop_reason, error_message) = map_stop_reason(parsed.stop_reason.as_deref());
        self.state.stop_reason = Some(stop_reason);
        self.state.error_message = error_message;
        Ok(())
    }

    fn handle_metadata(&mut self, payload: &[u8]) -> Result<(), StreamError> {
        #[derive(Deserialize)]
        struct WireMetadata {
            #[serde(default)]
            usage: Option<WireUsage>,
        }
        #[derive(Deserialize, Default)]
        struct WireUsage {
            #[serde(default, rename = "inputTokens")]
            input_tokens: u32,
            #[serde(default, rename = "outputTokens")]
            output_tokens: u32,
            #[serde(default, rename = "cacheReadInputTokens")]
            cache_read_input_tokens: Option<u32>,
            #[serde(default, rename = "cacheWriteInputTokens")]
            cache_write_input_tokens: Option<u32>,
        }
        let parsed: WireMetadata = serde_json::from_slice(payload)
            .map_err(|error| StreamError::Malformed(format!("Bedrock metadata: {error}")))?;
        if let Some(usage) = parsed.usage {
            self.state.usage.input = usage.input_tokens;
            self.state.usage.output = usage.output_tokens;
            self.state.usage.cache_read = usage.cache_read_input_tokens.unwrap_or(0);
            self.state.usage.cache_write = usage.cache_write_input_tokens.unwrap_or(0);
        }
        Ok(())
    }

    fn finalize(&mut self) {
        // A stream that ends without `messageStop` is a failure, matching
        // upstream's "Bedrock stream ended without a stop reason".
        let (stop_reason, error_message) = match self.state.stop_reason {
            Some(reason) => (reason, self.state.error_message.clone()),
            None => (
                StopReason::Error,
                Some("Bedrock stream ended without a stop reason".to_string()),
            ),
        };
        // A stream that was cut off mid-block still contributes whatever
        // arrived, so merge the open blocks into the closed ones by index.
        let mut blocks = std::mem::take(&mut self.state.finished);
        blocks.extend(std::mem::take(&mut self.state.blocks));
        let content: Vec<Content> = blocks
            .into_values()
            .filter_map(|block| match block.kind {
                BlockKind::Text(text) if !text.is_empty() => {
                    Some(Content::Text(TextContent { text }))
                }
                BlockKind::ToolUse(tool_use) => Some(Content::ToolCall(ToolCall {
                    id: tool_use.id.unwrap_or_default(),
                    name: tool_use.name.unwrap_or_default(),
                    arguments: parse_streaming_json(Some(tool_use.arguments.as_str())),
                })),
                BlockKind::Thinking(block) => {
                    use base64::Engine as _;
                    let signature = if block.is_redacted {
                        base64::engine::general_purpose::STANDARD.encode(&block.redacted)
                    } else {
                        block.signature
                    };
                    Some(Content::Thinking(pi_protocol::ThinkingContent {
                        thinking: block.text,
                        signature: Some(signature).filter(|s| !s.is_empty()),
                        redacted: block.is_redacted,
                    }))
                }
                BlockKind::Text(_) | BlockKind::Empty => None,
            })
            .collect();
        let mut usage = self.state.usage;
        usage.fill_missing_total();
        self.pending.push_back(Ok(AssistantMessageEvent::Done {
            content,
            stop_reason,
            usage,
        }));
        if let Some(message) = error_message {
            if stop_reason == StopReason::Error {
                self.pending
                    .push_back(Ok(AssistantMessageEvent::Error { message }));
            }
        }
    }
}

impl futures::Stream for BedrockStream {
    type Item = Result<AssistantMessageEvent, StreamError>;

    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        if let Some(event) = self.pending.pop_front() {
            return std::task::Poll::Ready(Some(event));
        }
        if self.finished {
            return std::task::Poll::Ready(None);
        }
        loop {
            match self.inner.as_mut().poll_next(cx) {
                std::task::Poll::Pending => return std::task::Poll::Pending,
                std::task::Poll::Ready(None) => {
                    self.finished = true;
                    self.decoder.finish();
                    if let Err(error) = self.drain() {
                        return std::task::Poll::Ready(Some(Err(error)));
                    }
                    self.ensure_started();
                    self.finalize();
                    if let Some(event) = self.pending.pop_front() {
                        return std::task::Poll::Ready(Some(event));
                    }
                    return std::task::Poll::Ready(None);
                }
                std::task::Poll::Ready(Some(Err(error))) => {
                    self.finished = true;
                    return std::task::Poll::Ready(Some(Err(error)));
                }
                std::task::Poll::Ready(Some(Ok(chunk))) => {
                    if let Err(error) = self.feed(&chunk) {
                        self.finished = true;
                        return std::task::Poll::Ready(Some(Err(error)));
                    }
                    if let Some(event) = self.pending.pop_front() {
                        return std::task::Poll::Ready(Some(event));
                    }
                }
            }
        }
    }
}

impl BedrockStream {
    /// Decode whatever frames remain in the buffer after the transport
    /// ended. A partial trailing frame is an error: silently dropping it
    /// would report a truncated message as complete.
    fn drain(&mut self) -> Result<(), StreamError> {
        loop {
            match self.decoder.next_message() {
                Ok(Some(message)) => self.handle_message(message)?,
                Ok(None) => return Ok(()),
                Err(error) => return Err(StreamError::Malformed(error.to_string())),
            }
        }
    }
}

/// Map Bedrock's `stopReason` onto pi's [`StopReason`].
///
/// An unrecognised reason becomes `Error` with a message, because Bedrock
/// signals refusals and guardrail interventions this way and forwarding them
/// as a clean stop would hide them from the caller.
pub fn map_stop_reason(reason: Option<&str>) -> (StopReason, Option<String>) {
    match reason {
        Some("end_turn") | Some("stop_sequence") => (StopReason::Stop, None),
        Some("max_tokens") | Some("model_context_window_exceeded") => (StopReason::MaxTokens, None),
        Some("tool_use") => (StopReason::ToolUse, None),
        Some(other) => (
            StopReason::Error,
            Some(format!("Provider stopped with: {other}")),
        ),
        None => (StopReason::Error, None),
    }
}

/// Human-readable prefix for a Bedrock exception name.
///
/// The wording is load-bearing: the agent session's retry logic matches
/// `server.?error` and `service.?unavailable` against these strings, so the
/// legacy phrasing is preserved rather than the raw SDK exception name.
pub fn exception_prefix(exception_type: &str) -> String {
    match exception_type {
        "InternalServerException" => "Internal server error",
        "ModelStreamErrorException" => "Model stream error",
        "ValidationException" => "Validation error",
        "ThrottlingException" => "Throttling error",
        "ServiceUnavailableException" => "Service unavailable",
        other => other,
    }
    .to_string()
}

/// Render a Bedrock exception frame the way the agent session expects.
fn format_exception(exception_type: &str, payload: &[u8]) -> String {
    let message = serde_json::from_slice::<Value>(payload)
        .ok()
        .and_then(|value| {
            value
                .get("message")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_else(|| String::from_utf8_lossy(payload).trim().to_string());
    if message.is_empty() {
        return exception_prefix(exception_type);
    }
    format!("{}: {message}", exception_prefix(exception_type))
}

/// Seconds since the Unix epoch.
fn now_epoch_seconds() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as i64)
        .unwrap_or(0)
}

/// Read an environment variable, treating empty as absent.
fn env_var(name: &str) -> Option<String> {
    match std::env::var(name) {
        Ok(value) if !value.is_empty() => Some(value),
        _ => None,
    }
}

#[async_trait]
impl StreamFn for BedrockConverseProvider {
    async fn stream_simple(
        &self,
        model: &Model,
        ctx: &Context,
        options: &SimpleStreamOptions,
    ) -> Result<AssistantMessageEventStream, StreamError> {
        let region = self.resolve_region_with_env(&model.id, options.env.as_ref());
        let url = self.endpoint(&model.id, &region);
        let body = Self::build_request(model, ctx, options)?;
        // `onPayload` runs before signing: the signature covers the bytes.
        #[cfg(not(target_arch = "wasm32"))]
        let body = crate::http::prepare_payload(&body, model, options, false).await?;
        let (bytes, signed) = self.signed_request(&url, &region, &body)?;

        #[cfg(not(target_arch = "wasm32"))]
        {
            let client = crate::http::client_for(options);
            let mut request = client
                .post(&url)
                .header("content-type", "application/json")
                .header("accept", "application/vnd.amazon.eventstream")
                .body(bytes);
            request = crate::http::with_attribution_headers(
                request,
                &model.provider.0,
                &self.base_url,
                options,
            );
            // Caller headers, minus the ones SigV4 owns (the signature
            // covers them).
            let extra: crate::types::ProviderHeaders = options
                .headers
                .iter()
                .filter(|(name, _)| {
                    let name = name.to_ascii_lowercase();
                    name != "authorization" && name != "host" && !name.starts_with("x-amz-")
                })
                .map(|(name, value)| (name.clone(), value.clone()))
                .collect();
            request = crate::http::with_option_headers(request, &extra);
            if !signed.content_sha256.is_empty() {
                request = request
                    .header("x-amz-content-sha256", &signed.content_sha256)
                    .header("x-amz-date", &signed.amz_date);
            }
            if let Some(authorization) = &signed.authorization {
                request = request.header("authorization", authorization);
            }
            if let Some(token) = &signed.security_token {
                request = request.header("x-amz-security-token", token);
            }
            let response = crate::http::send(request, options).await?;
            let status = response.status();
            if !status.is_success() {
                let hint = crate::retry::retry_hint_from_headers(response.headers());
                let text = response.text().await.unwrap_or_default();
                return Err(StreamError::provider_with_hint(
                    status.as_u16(),
                    crate::utils::error_body::truncate_provider_error_body(&text),
                    hint,
                ));
            }
            let model_id = model.id.clone();
            let byte_stream = response.bytes_stream();
            let mapped = byte_stream.map_err(StreamError::Transport);
            Ok(parse_event_stream(Box::pin(mapped), model_id))
        }

        #[cfg(target_arch = "wasm32")]
        {
            let _ = signed;
            Err(StreamError::Malformed(
                "BedrockConverseProvider is not yet implemented for wasm32-unknown-unknown".into(),
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::utils::event_stream::encode_message;
    use pi_protocol::{Api, ImageContent, ProviderId, ToolDefinition, ToolResult};
    use serde_json::json;

    fn model(id: &str) -> Model {
        Model {
            provider: ProviderId::new("amazon-bedrock"),
            id: id.to_string(),
            api: Api::BedrockConverse,
            label: None,
            context_window: 200_000,
            max_output_tokens: 8_192,
        }
    }

    fn provider() -> BedrockConverseProvider {
        BedrockConverseProvider::new(BedrockCredentials::SigV4(AwsCredentials::new(
            "AKIDEXAMPLE",
            "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY",
            None,
        )))
        .with_region("us-east-1")
    }

    fn user_text(text: &str) -> Message {
        Message {
            role: Role::User,
            content: vec![Content::text(text)],
            model: None,
        }
    }

    /// Encode `event_type` + JSON payload into one event-stream frame.
    fn frame(event_type: &str, payload: Value) -> Vec<u8> {
        encode_message(
            &[
                (":event-type", event_type),
                (":content-type", "application/json"),
                (":message-type", "event"),
            ],
            payload.to_string().as_bytes(),
        )
    }

    /// An exception frame: `:message-type=exception` plus the SDK's
    /// `:exception-type` header.
    fn exception_frame(exception_type: &str, message: &str) -> Vec<u8> {
        encode_message(
            &[
                (":exception-type", exception_type),
                (":content-type", "application/json"),
                (":message-type", "exception"),
            ],
            json!({ "message": message }).to_string().as_bytes(),
        )
    }

    /// Drive a stream to completion, collecting every event.
    fn collect(bytes: Vec<Vec<u8>>) -> Vec<Result<AssistantMessageEvent, StreamError>> {
        let chunks: Vec<Result<Bytes, StreamError>> = bytes
            .into_iter()
            .map(|chunk| Ok(Bytes::from(chunk)))
            .collect();
        let stream = parse_event_stream(futures::stream::iter(chunks), "test-model".to_string());
        futures::executor::block_on(futures::StreamExt::collect(stream))
    }

    // -- request shape ----------------------------------------------------

    #[test]
    fn the_request_carries_the_system_prompt_as_a_block_array() {
        let mut ctx = Context::new("be brief");
        ctx.messages.push(user_text("hi"));
        let body = BedrockConverseProvider::build_request(
            &model("m"),
            &ctx,
            &SimpleStreamOptions::default(),
        )
        .unwrap();
        let json = serde_json::to_value(&body).unwrap();
        assert_eq!(json["system"], json!([{ "text": "be brief" }]));
        assert_eq!(
            json["messages"],
            json!([{ "role": "user", "content": [{ "text": "hi" }] }])
        );
        // `modelId` lives in the URL, not the body.
        assert!(json.get("modelId").is_none());
        // The model descriptor's own cap wins over the default.
        assert_eq!(json["inferenceConfig"]["maxTokens"], json!(8_192));
        assert!(json.get("toolConfig").is_none());
    }

    #[test]
    fn consecutive_tool_results_share_one_user_turn() {
        let mut ctx = Context::new("");
        ctx.messages.push(user_text("run both"));
        for (id, text) in [("call_a", "a"), ("call_b", "b")] {
            ctx.messages.push(Message {
                role: Role::Tool,
                content: vec![Content::ToolResult(ToolResult {
                    tool_call_id: id.to_string(),
                    content: Box::new(Content::text(text)),
                    ..ToolResult::default()
                })],
                model: None,
            });
        }
        let body = BedrockConverseProvider::build_request(
            &model("m"),
            &ctx,
            &SimpleStreamOptions::default(),
        )
        .unwrap();
        // Bedrock rejects two user turns in a row that each carry only tool
        // results, so the two results must be one turn.
        assert_eq!(body.messages.len(), 2);
        assert_eq!(body.messages[1].role, "user");
        assert_eq!(body.messages[1].content.len(), 2);
        let json = serde_json::to_value(&body).unwrap();
        assert_eq!(
            json["messages"][1]["content"][0]["toolResult"]["toolUseId"],
            json!("call_a")
        );
        assert_eq!(
            json["messages"][1]["content"][1]["toolResult"]["status"],
            json!("success")
        );
    }

    #[test]
    fn a_tool_result_marks_failure_and_carries_every_image() {
        let mut ctx = Context::new("");
        ctx.messages.push(Message {
            role: Role::Tool,
            content: vec![Content::ToolResult(ToolResult {
                tool_call_id: "call_a".to_string(),
                content: Box::new(Content::Image(ImageContent {
                    mime_type: "image/png".to_string(),
                    data: "AAAA".to_string(),
                })),
                is_error: true,
                images: vec![ImageContent {
                    mime_type: "image/jpeg".to_string(),
                    data: "BBBB".to_string(),
                }],
                ..ToolResult::default()
            })],
            model: None,
        });
        let body = BedrockConverseProvider::build_request(
            &model("m"),
            &ctx,
            &SimpleStreamOptions::default(),
        )
        .unwrap();
        let json = serde_json::to_value(&body).unwrap();
        let result = &json["messages"][0]["content"][0]["toolResult"];
        assert_eq!(result["status"], json!("error"));
        // One block for `content` and one for each entry of `images`.
        assert_eq!(result["content"].as_array().unwrap().len(), 2);
        assert_eq!(result["content"][0]["image"]["format"], json!("png"));
        assert_eq!(result["content"][1]["image"]["format"], json!("jpeg"));
    }

    #[test]
    fn a_blank_user_turn_becomes_the_empty_placeholder() {
        let mut ctx = Context::new("");
        ctx.messages.push(user_text("   \n  "));
        let body = BedrockConverseProvider::build_request(
            &model("m"),
            &ctx,
            &SimpleStreamOptions::default(),
        )
        .unwrap();
        // Bedrock rejects an empty content array outright.
        assert_eq!(
            serde_json::to_value(&body).unwrap()["messages"][0]["content"],
            json!([{ "text": EMPTY_TEXT_PLACEHOLDER }])
        );
    }

    #[test]
    fn an_assistant_turn_that_filters_to_nothing_is_dropped() {
        let mut ctx = Context::new("");
        ctx.messages.push(user_text("hi"));
        ctx.messages.push(Message {
            role: Role::Assistant,
            content: vec![Content::text("")],
            model: None,
        });
        let body = BedrockConverseProvider::build_request(
            &model("m"),
            &ctx,
            &SimpleStreamOptions::default(),
        )
        .unwrap();
        // An empty assistant content array is a 400 from Bedrock.
        assert_eq!(body.messages.len(), 1);
    }

    #[test]
    fn tool_call_ids_are_clamped_to_bedrocks_character_set() {
        assert_eq!(normalize_tool_call_id("call:abc/123"), "call_abc_123");
        assert_eq!(normalize_tool_call_id(&"x".repeat(80)).len(), 64);
        assert_eq!(normalize_tool_call_id("ok_-AZ09"), "ok_-AZ09");
    }

    #[test]
    fn an_unknown_image_mime_type_is_rejected_by_name() {
        let mut ctx = Context::new("");
        ctx.messages.push(Message {
            role: Role::User,
            content: vec![Content::Image(ImageContent {
                mime_type: "image/tiff".to_string(),
                data: "AAAA".to_string(),
            })],
            model: None,
        });
        let error = BedrockConverseProvider::build_request(
            &model("m"),
            &ctx,
            &SimpleStreamOptions::default(),
        )
        .unwrap_err();
        assert!(
            error.to_string().contains("image/tiff"),
            "error should name the offending type, got: {error}"
        );
    }

    #[test]
    fn tools_are_wrapped_in_a_tool_spec_with_a_json_schema() {
        let mut ctx = Context::new("");
        ctx.tools.push(ToolDefinition {
            name: "read".to_string(),
            label: "Read".to_string(),
            description: "read a file".to_string(),
            parameters: json!({ "type": "object", "properties": { "": "dropped" } }),
            metadata: None,
        });
        let body = BedrockConverseProvider::build_request(
            &model("m"),
            &ctx,
            &SimpleStreamOptions::default(),
        )
        .unwrap();
        let json = serde_json::to_value(&body).unwrap();
        let spec = &json["toolConfig"]["tools"][0]["toolSpec"];
        assert_eq!(spec["name"], json!("read"));
        assert_eq!(spec["description"], json!("read a file"));
        assert_eq!(spec["inputSchema"]["json"]["type"], json!("object"));
        // Bedrock rejects an empty property key.
        assert!(spec["inputSchema"]["json"]["properties"]
            .as_object()
            .unwrap()
            .is_empty());
    }

    // -- endpoint and region ---------------------------------------------

    #[test]
    fn the_endpoint_embeds_the_model_id_under_the_runtime_host() {
        let provider = provider();
        assert_eq!(
            provider.endpoint("anthropic.claude-sonnet-4-5-v1:0", "us-east-1"),
            "https://bedrock-runtime.us-east-1.amazonaws.com/model/anthropic.claude-sonnet-4-5-v1:0/converse-stream"
        );
    }

    #[test]
    fn a_catalog_default_host_never_overrides_the_resolved_region() {
        // Upstream pins every catalog entry to us-east-1; that must not
        // defeat an operator's AWS_REGION.
        let provider = provider().with_base_url("https://bedrock-runtime.us-east-1.amazonaws.com");
        assert_eq!(
            provider.resolve_base_url("eu-west-1"),
            "https://bedrock-runtime.eu-west-1.amazonaws.com"
        );
    }

    #[test]
    fn a_custom_endpoint_survives_region_resolution() {
        // A VPC endpoint or a proxy is not a standard host, so it is used
        // verbatim.
        let provider = provider()
            .with_base_url("https://vpce-abc.bedrock-runtime.us-east-1.vpce.amazonaws.com/");
        assert_eq!(
            provider.resolve_base_url("eu-west-1"),
            "https://vpce-abc.bedrock-runtime.us-east-1.vpce.amazonaws.com"
        );
    }

    #[test]
    fn an_inference_profile_arn_outranks_every_other_region_source() {
        let provider = provider().with_region("ap-south-1");
        assert_eq!(
            provider.resolve_region("arn:aws:bedrock:us-gov-west-1:123456789012:inference-profile/us.anthropic.claude-3-5-sonnet-20241022-v2:0"),
            "us-gov-west-1"
        );
    }

    #[test]
    fn a_plain_model_id_leaves_the_region_to_the_explicit_value() {
        assert_eq!(
            provider().resolve_region("anthropic.claude-sonnet-4-5-v1:0"),
            "us-east-1"
        );
    }

    #[test]
    fn arn_region_extraction_rejects_non_bedrock_and_malformed_arns() {
        assert_eq!(
            region_from_model_arn("arn:aws:bedrock:eu-central-1:1:foundation-model/x"),
            Some("eu-central-1".to_string())
        );
        assert_eq!(
            region_from_model_arn("arn:aws-us-gov:bedrock:us-gov-east-1:1:foundation-model/x"),
            Some("us-gov-east-1".to_string())
        );
        assert_eq!(
            region_from_model_arn("arn:aws:s3:us-east-1:1:bucket/x"),
            None
        );
        assert_eq!(
            region_from_model_arn("anthropic.claude-sonnet-4-5-v1:0"),
            None
        );
        assert_eq!(region_from_model_arn("arn:aws:bedrock:us-east-1:"), None);
    }

    #[test]
    fn only_standard_runtime_hosts_yield_a_region() {
        for (url, expected) in [
            (
                "https://bedrock-runtime.eu-west-2.amazonaws.com",
                Some("eu-west-2"),
            ),
            (
                "https://bedrock-runtime-fips.us-gov-west-1.amazonaws.com",
                Some("us-gov-west-1"),
            ),
            (
                "https://bedrock-runtime.cn-north-1.amazonaws.com.cn",
                Some("cn-north-1"),
            ),
            (
                "https://bedrock-runtime.us-east-1.amazonaws.com:443",
                Some("us-east-1"),
            ),
            ("https://vpce-abc.vpce.amazonaws.com", None),
            (
                "https://example.com/bedrock-runtime.us-east-1.amazonaws.com",
                None,
            ),
            ("", None),
        ] {
            assert_eq!(
                region_from_standard_endpoint(url),
                expected.map(str::to_string),
                "{url}"
            );
        }
    }

    #[test]
    fn an_explicit_region_beats_the_endpoint_host() {
        let provider = BedrockConverseProvider::new(BedrockCredentials::Bearer("t".into()))
            .with_base_url("https://bedrock-runtime.eu-west-2.amazonaws.com");
        assert_eq!(provider.resolve_region("m"), "eu-west-2");
    }

    // -- signing ----------------------------------------------------------

    #[test]
    fn a_sigv4_request_carries_the_authorization_and_content_hash() {
        let mut provider = provider();
        provider.fixed_timestamp = Some(Timestamp::from_unix_seconds(1_700_000_000));
        let body = ConverseStreamRequest {
            messages: vec![],
            system: None,
            inference_config: InferenceConfig {
                max_tokens: None,
                temperature: None,
            },
            tool_config: None,
            additional_model_request_fields: None,
        };
        let expected = serde_json::to_vec(&body).unwrap();
        let (signed_bytes, signed) = provider
            .signed_request(
                "https://bedrock-runtime.us-east-1.amazonaws.com/model/m/converse-stream",
                "us-east-1",
                &body,
            )
            .unwrap();
        // The bytes that get signed are the bytes that go on the wire.
        assert_eq!(signed_bytes, expected);
        assert_eq!(
            signed.content_sha256,
            crate::utils::sigv4::sha256_hex(&expected)
        );
        let authorization = signed.authorization.unwrap();
        assert!(authorization.starts_with(
            "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20231114/us-east-1/bedrock/aws4_request,"
        ));
        assert!(authorization
            .contains("SignedHeaders=content-type;host;x-amz-content-sha256;x-amz-date"));
        assert_eq!(signed.amz_date, "20231114T221320Z");
    }

    #[test]
    fn a_bearer_request_skips_sigv4_entirely() {
        let mut provider =
            BedrockConverseProvider::new(BedrockCredentials::Bearer("bedrock-key".into()))
                .with_region("us-east-1");
        provider.fixed_timestamp = Some(Timestamp::from_unix_seconds(1_700_000_000));
        let body = ConverseStreamRequest {
            messages: vec![],
            system: None,
            inference_config: InferenceConfig {
                max_tokens: None,
                temperature: None,
            },
            tool_config: None,
            additional_model_request_fields: None,
        };
        let (_, signed) = provider
            .signed_request(
                "https://bedrock-runtime.us-east-1.amazonaws.com/model/m/converse-stream",
                "us-east-1",
                &body,
            )
            .unwrap();
        // An empty content hash tells the transport not to send the SigV4
        // headers at all.
        assert!(signed.content_sha256.is_empty());
        assert_eq!(signed.authorization.as_deref(), Some("Bearer bedrock-key"));
        assert!(signed.security_token.is_none());
    }

    // -- streaming --------------------------------------------------------

    #[test]
    fn a_text_only_stream_emits_start_deltas_and_a_done() {
        let events = collect(vec![
            frame("messageStart", json!({ "role": "assistant" })),
            frame(
                "contentBlockDelta",
                json!({ "contentBlockIndex": 0, "delta": { "text": "Hel" } }),
            ),
            frame(
                "contentBlockDelta",
                json!({ "contentBlockIndex": 0, "delta": { "text": "lo" } }),
            ),
            frame("contentBlockStop", json!({ "contentBlockIndex": 0 })),
            frame("messageStop", json!({ "stopReason": "end_turn" })),
            frame(
                "metadata",
                json!({ "usage": { "inputTokens": 11, "outputTokens": 2, "totalTokens": 13 } }),
            ),
        ]);
        assert!(events.iter().all(Result::is_ok), "{events:?}");
        let events: Vec<AssistantMessageEvent> = events.into_iter().map(Result::unwrap).collect();
        assert!(
            matches!(&events[0], AssistantMessageEvent::Start { model } if model == "test-model")
        );
        assert!(matches!(&events[1], AssistantMessageEvent::TextDelta { delta } if delta == "Hel"));
        assert!(matches!(&events[2], AssistantMessageEvent::TextDelta { delta } if delta == "lo"));
        let AssistantMessageEvent::Done {
            content,
            stop_reason,
            usage,
        } = events.last().unwrap()
        else {
            panic!("expected Done, got {:?}", events.last().unwrap());
        };
        assert_eq!(*stop_reason, StopReason::Stop);
        assert_eq!(*content, vec![Content::text("Hello")]);
        assert_eq!(usage.input, 11);
        assert_eq!(usage.output, 2);
        assert_eq!(usage.cache_read, 0);
    }

    #[test]
    fn a_tool_call_stream_joins_partial_json_into_one_tool_call() {
        let events = collect(vec![
            frame("messageStart", json!({ "role": "assistant" })),
            frame(
                "contentBlockStart",
                json!({
                    "contentBlockIndex": 0,
                    "start": { "toolUse": { "toolUseId": "tooluse_1", "name": "read" } },
                }),
            ),
            frame(
                "contentBlockDelta",
                json!({ "contentBlockIndex": 0, "delta": { "toolUse": { "input": "{\"pa" } } }),
            ),
            frame(
                "contentBlockDelta",
                json!({ "contentBlockIndex": 0, "delta": { "toolUse": { "input": "th\":\"a.txt\"}" } } }),
            ),
            frame("contentBlockStop", json!({ "contentBlockIndex": 0 })),
            frame("messageStop", json!({ "stopReason": "tool_use" })),
        ]);
        let events: Vec<AssistantMessageEvent> = events.into_iter().map(|e| e.unwrap()).collect();
        assert!(matches!(
            &events[1],
            AssistantMessageEvent::ToolCallDelta { index: 0, id: Some(id), name: Some(name), arguments_delta: None }
                if id == "tooluse_1" && name == "read"
        ));
        let AssistantMessageEvent::Done {
            content,
            stop_reason,
            ..
        } = events.last().unwrap()
        else {
            panic!("expected Done");
        };
        assert_eq!(*stop_reason, StopReason::ToolUse);
        assert_eq!(content.len(), 1);
        let Content::ToolCall(call) = &content[0] else {
            panic!("expected a tool call, got {content:?}");
        };
        assert_eq!(call.id, "tooluse_1");
        assert_eq!(call.name, "read");
        assert_eq!(call.arguments, json!({ "path": "a.txt" }));
    }

    #[test]
    fn reasoning_deltas_stream_and_are_kept_as_a_thinking_block() {
        let events = collect(vec![
            frame("messageStart", json!({ "role": "assistant" })),
            frame(
                "contentBlockDelta",
                json!({ "contentBlockIndex": 0, "delta": { "reasoningContent": { "text": "think" } } }),
            ),
            frame(
                "contentBlockDelta",
                json!({ "contentBlockIndex": 0, "delta": { "reasoningContent": { "signature": "opaque" } } }),
            ),
            frame(
                "contentBlockDelta",
                json!({ "contentBlockIndex": 1, "delta": { "text": "answer" } }),
            ),
            frame("messageStop", json!({ "stopReason": "end_turn" })),
        ]);
        let events: Vec<AssistantMessageEvent> = events.into_iter().map(|e| e.unwrap()).collect();
        assert!(
            matches!(&events[1], AssistantMessageEvent::ThinkingDelta { delta } if delta == "think")
        );
        // Upstream keeps the reasoning block, signature included, so it can
        // be replayed on the next request.
        let AssistantMessageEvent::Done { content, .. } = events.last().unwrap() else {
            panic!("expected Done");
        };
        assert_eq!(content.len(), 2, "{content:?}");
        assert!(matches!(
            &content[0],
            Content::Thinking(thinking)
                if thinking.thinking == "think"
                    && thinking.signature.as_deref() == Some("opaque")
                    && !thinking.redacted
        ));
        assert_eq!(content[1], Content::text("answer"));
    }

    #[test]
    fn a_frame_split_across_chunks_is_reassembled() {
        let whole = [
            frame("messageStart", json!({ "role": "assistant" })),
            frame(
                "contentBlockDelta",
                json!({ "contentBlockIndex": 0, "delta": { "text": "split" } }),
            ),
            frame("messageStop", json!({ "stopReason": "end_turn" })),
        ]
        .concat();
        // One byte at a time: every frame boundary lands mid-chunk.
        let chunks: Vec<Vec<u8>> = whole.chunks(1).map(|chunk| chunk.to_vec()).collect();
        let events = collect(chunks);
        assert!(events.iter().all(Result::is_ok), "{events:?}");
        let events: Vec<AssistantMessageEvent> = events.into_iter().map(Result::unwrap).collect();
        let AssistantMessageEvent::Done { content, .. } = events.last().unwrap() else {
            panic!("expected Done");
        };
        assert_eq!(*content, vec![Content::text("split")]);
    }

    #[test]
    fn an_empty_stream_still_reports_start_and_done() {
        let events = collect(vec![]);
        let events: Vec<AssistantMessageEvent> = events.into_iter().map(|e| e.unwrap()).collect();
        assert!(matches!(&events[0], AssistantMessageEvent::Start { .. }));
        // A stream that ends without a `messageStop` is a failure, not a
        // clean stop.
        let AssistantMessageEvent::Done { stop_reason, .. } = events[1] else {
            panic!("expected Done");
        };
        assert_eq!(stop_reason, StopReason::Error);
        assert!(
            matches!(&events[2], AssistantMessageEvent::Error { message } if message.contains("without a stop reason"))
        );
    }

    #[test]
    fn an_exception_frame_becomes_a_typed_error_and_ends_the_stream() {
        let events = collect(vec![
            frame("messageStart", json!({ "role": "assistant" })),
            exception_frame("ThrottlingException", "Rate exceeded"),
            frame("messageStop", json!({ "stopReason": "end_turn" })),
        ]);
        let errors: Vec<String> = events
            .iter()
            .filter_map(|e| e.as_ref().err().map(ToString::to_string))
            .collect();
        // The prefix wording is load-bearing: the agent session's retry
        // logic pattern-matches against it.
        assert_eq!(errors.len(), 1);
        assert_eq!(
            errors[0],
            "malformed stream: Throttling error: Rate exceeded"
        );
        // Nothing after the exception is decoded.
        assert_eq!(events.len(), 2);
    }

    #[test]
    fn a_truncated_trailing_frame_is_an_error_not_a_silent_truncation() {
        let mut bytes = frame("messageStart", json!({ "role": "assistant" }));
        bytes.extend(frame("messageStop", json!({ "stopReason": "end_turn" })));
        bytes.truncate(bytes.len() - 4);
        let events = collect(vec![bytes]);
        assert!(
            events.iter().any(Result::is_err),
            "a partial frame must not be reported as a complete message: {events:?}"
        );
    }

    #[test]
    fn stop_reasons_map_the_way_the_agent_session_expects() {
        for (wire, expected) in [
            ("end_turn", StopReason::Stop),
            ("stop_sequence", StopReason::Stop),
            ("max_tokens", StopReason::MaxTokens),
            ("model_context_window_exceeded", StopReason::MaxTokens),
            ("tool_use", StopReason::ToolUse),
            ("guardrail_intervened", StopReason::Error),
        ] {
            assert_eq!(map_stop_reason(Some(wire)).0, expected, "{wire}");
        }
        assert_eq!(map_stop_reason(None).0, StopReason::Error);
        assert_eq!(
            map_stop_reason(Some("guardrail_intervened")).1.as_deref(),
            Some("Provider stopped with: guardrail_intervened")
        );
    }

    #[test]
    fn an_unknown_stop_reason_reports_an_error_after_the_done() {
        let events = collect(vec![frame(
            "messageStop",
            json!({ "stopReason": "content_filtered" }),
        )]);
        let events: Vec<AssistantMessageEvent> = events.into_iter().map(|e| e.unwrap()).collect();
        let AssistantMessageEvent::Done { stop_reason, .. } = &events[1] else {
            panic!("expected Done");
        };
        assert_eq!(*stop_reason, StopReason::Error);
        assert!(
            matches!(&events[2], AssistantMessageEvent::Error { message }
            if message == "Provider stopped with: content_filtered")
        );
    }

    #[test]
    fn exception_prefixes_use_the_legacy_wording() {
        // `server.?error` and `service.?unavailable` are matched by the
        // agent session's retry logic, so these strings are a contract.
        assert_eq!(
            exception_prefix("InternalServerException"),
            "Internal server error"
        );
        assert_eq!(
            exception_prefix("ServiceUnavailableException"),
            "Service unavailable"
        );
        assert_eq!(exception_prefix("ValidationException"), "Validation error");
        assert_eq!(
            exception_prefix("ModelStreamErrorException"),
            "Model stream error"
        );
        assert_eq!(exception_prefix("ThrottlingException"), "Throttling error");
        assert_eq!(exception_prefix("SomethingNew"), "SomethingNew");
    }
}
