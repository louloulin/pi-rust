//! Classifier contract — the Rust counterpart of the classifier slice of
//! `packages/ai/src/types.ts` (`ClassifierApi`, `ClassifierModel`,
//! `ClassifierContext`, `ClassifierQuestion`, `ClassifierAnswer`,
//! `ClassifierResult`, `ClassifierOptions`, `ProviderClassifier`).
//!
//! A classifier model never generates text. The caller hands it a JSON
//! `state`, optionally some images, and a set of named questions (choice,
//! score or bool); the service answers each question with probabilities.
//!
//! # Deliberate differences from upstream
//!
//! * `ClassifierApi` is an enum with a [`ClassifierApi::Custom`] escape
//!   hatch instead of `KnownClassifierApi | (string & {})`.
//! * `ClassifierOptions` has no `telemetryContext` and its hooks take the
//!   [`ClassifierModel`] rather than a chat `Model`.
//! * [`ClassifierResult::usage`] reuses [`pi_protocol::Usage`], so token
//!   counts are `u32`.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use async_trait::async_trait;
use futures::future::BoxFuture;
use indexmap::IndexMap;
use pi_protocol::{ImageContent, ProviderId, Usage};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::auth::ProviderHeaders;
use crate::images::ImageModality;
use crate::types::AbortSignal;

/// The classifier wire protocols pi knows. Mirrors upstream
/// `KnownClassifierApi`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KnownClassifierApi {
    /// TypeSafe's native System One protocol (`POST {base}/systemone`).
    /// OpenRouter and the Vercel AI Gateway serve the same protocol.
    TypesafeSystemOne,
    /// System One models on the Cloudflare Workers AI REST endpoint
    /// (`POST {base}/run`).
    CloudflareWorkersAiSystemOne,
    /// Label-logprob classification with a chat model on llama.cpp's
    /// `llama-server` (no API key needed).
    LlamaCppClassify,
    /// OpenAI's Decisions API (`POST {base}/decisions`).
    OpenAiDecisions,
}

impl KnownClassifierApi {
    /// Every known api, in upstream's declaration order.
    pub const ALL: [KnownClassifierApi; 4] = [
        KnownClassifierApi::TypesafeSystemOne,
        KnownClassifierApi::CloudflareWorkersAiSystemOne,
        KnownClassifierApi::LlamaCppClassify,
        KnownClassifierApi::OpenAiDecisions,
    ];

    /// Upstream's wire id (`"typesafe-system-one"`, ...).
    pub const fn as_str(self) -> &'static str {
        match self {
            KnownClassifierApi::TypesafeSystemOne => "typesafe-system-one",
            KnownClassifierApi::CloudflareWorkersAiSystemOne => "cloudflare-workers-ai-system-one",
            KnownClassifierApi::LlamaCppClassify => "llama-cpp-classify",
            KnownClassifierApi::OpenAiDecisions => "openai-decisions",
        }
    }

    /// Inverse of [`KnownClassifierApi::as_str`].
    pub fn parse(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|api| api.as_str() == id)
    }
}

/// Classifier API id: one of the [`KnownClassifierApi`] protocols, or a
/// custom id a host registered an adapter for.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ClassifierApi {
    /// A protocol pi ships.
    Known(KnownClassifierApi),
    /// Any other id.
    Custom(String),
}

impl ClassifierApi {
    /// Wire id.
    pub fn as_str(&self) -> &str {
        match self {
            ClassifierApi::Known(api) => api.as_str(),
            ClassifierApi::Custom(id) => id,
        }
    }

    /// Parse a wire id; unknown ids become [`ClassifierApi::Custom`].
    pub fn from_id(id: &str) -> Self {
        KnownClassifierApi::parse(id)
            .map(ClassifierApi::Known)
            .unwrap_or_else(|| ClassifierApi::Custom(id.to_string()))
    }
}

impl From<KnownClassifierApi> for ClassifierApi {
    fn from(api: KnownClassifierApi) -> Self {
        ClassifierApi::Known(api)
    }
}

impl fmt::Display for ClassifierApi {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl Serialize for ClassifierApi {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for ClassifierApi {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let id = String::deserialize(deserializer)?;
        Ok(ClassifierApi::from_id(&id))
    }
}

/// USD per million tokens. Mirrors upstream `ModelCostRates`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct ClassifierCostRates {
    /// Input tokens.
    pub input: f64,
    /// Output tokens.
    pub output: f64,
    /// Cache reads.
    #[serde(rename = "cacheRead")]
    pub cache_read: f64,
    /// Cache writes.
    #[serde(rename = "cacheWrite")]
    pub cache_write: f64,
}

/// A request-wide pricing tier. Mirrors upstream `ModelCostTier`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct ClassifierCostTier {
    /// Use this tier when the total request input exceeds this token count.
    #[serde(rename = "inputTokensAbove")]
    pub input_tokens_above: u64,
    /// The tier's rates.
    #[serde(flatten)]
    pub rates: ClassifierCostRates,
}

/// A classifier model's price list. Mirrors upstream `ModelCost`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ClassifierCost {
    /// Base rates.
    #[serde(flatten)]
    pub rates: ClassifierCostRates,
    /// Tiers; the highest matching threshold prices the whole request.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tiers: Vec<ClassifierCostTier>,
}

/// A structured classifier model: usable with [`crate::classifier::classify`]
/// only. Mirrors upstream `ClassifierModel`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClassifierModel {
    /// Model id sent on the wire.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Wire protocol.
    pub api: ClassifierApi,
    /// Provider id.
    pub provider: ProviderId,
    /// Service base URL.
    #[serde(rename = "baseUrl")]
    pub base_url: String,
    /// Accepted input modalities.
    pub input: Vec<ImageModality>,
    /// Price list.
    pub cost: ClassifierCost,
    /// Extra request headers merged under the caller's.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    /// Context window in tokens.
    #[serde(rename = "contextWindow")]
    pub context_window: u32,
}

impl ClassifierModel {
    /// Whether the model accepts image input.
    pub fn accepts_images(&self) -> bool {
        self.input.contains(&ImageModality::Image)
    }
}

/// Pick one of several named choices.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClassifierChoiceQuestion {
    /// What to judge.
    pub instructions: String,
    /// Choice key to its meaning, in the order shown to the model.
    pub criteria: IndexMap<String, String>,
}

/// Rate on an ordered scale.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClassifierScoreQuestion {
    /// What to judge.
    pub instructions: String,
    /// One label per level, lowest first.
    pub criteria: Vec<String>,
}

/// What `true` and `false` mean for a [`ClassifierBoolQuestion`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClassifierBoolCriteria {
    /// Meaning of `true`.
    #[serde(rename = "true")]
    pub when_true: String,
    /// Meaning of `false`.
    #[serde(rename = "false")]
    pub when_false: String,
}

/// Yes or no.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClassifierBoolQuestion {
    /// What to judge.
    pub instructions: String,
    /// What `true` and `false` mean.
    pub criteria: ClassifierBoolCriteria,
}

/// One question about the state. Mirrors upstream `ClassifierQuestion`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum ClassifierQuestion {
    /// Pick one of several named choices.
    Choice(ClassifierChoiceQuestion),
    /// Rate on an ordered scale.
    Score(ClassifierScoreQuestion),
    /// Yes or no.
    Bool(ClassifierBoolQuestion),
}

/// The input of one classification. Mirrors upstream `ClassifierContext`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ClassifierContext {
    /// The data to judge.
    pub state: Map<String, Value>,
    /// Images judged together with `state`. Only models whose `input`
    /// includes `image` accept them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<ImageContent>,
    /// Questions by id.
    pub questions: IndexMap<String, ClassifierQuestion>,
}

/// Answer to a choice question.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClassifierChoiceAnswer {
    /// The chosen key.
    pub choice: String,
    /// Probability per choice key.
    pub probabilities: BTreeMap<String, f64>,
    /// Confidence in the choice.
    pub confidence: f64,
}

/// Answer to a score question.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClassifierScoreAnswer {
    /// The score.
    pub score: f64,
    /// Confidence in the score.
    pub confidence: f64,
}

/// Answer to a bool question.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClassifierBoolAnswer {
    /// Probability that the answer is `true`.
    pub probability: f64,
}

/// One answer. Mirrors upstream `ClassifierAnswer`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum ClassifierAnswer {
    /// Answer to a choice question.
    Choice(ClassifierChoiceAnswer),
    /// Answer to a score question.
    Score(ClassifierScoreAnswer),
    /// Answer to a bool question.
    Bool(ClassifierBoolAnswer),
}

/// How a classification ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ClassifierStopReason {
    /// All questions answered.
    Stop,
    /// Provider or transport error; see [`ClassifierResult::error_message`].
    Error,
    /// Cancelled through [`ClassifierOptions::signal`].
    Aborted,
}

/// The output of one classification. Mirrors upstream `ClassifierResult`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClassifierResult {
    /// Protocol that produced the result.
    pub api: ClassifierApi,
    /// Provider id.
    pub provider: ProviderId,
    /// Model id.
    pub model: String,
    /// Answers by question id. Empty unless `stop_reason` is `stop`.
    pub answers: IndexMap<String, ClassifierAnswer>,
    /// Token counts and their cost at the catalog price, when the service
    /// reports counts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<Usage>,
    /// How the call ended.
    #[serde(rename = "stopReason")]
    pub stop_reason: ClassifierStopReason,
    /// Failure text; set for `error` / `aborted`.
    #[serde(
        rename = "errorMessage",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub error_message: Option<String>,
    /// Unix milliseconds when the call started.
    pub timestamp: i64,
}

impl ClassifierResult {
    /// An empty successful result for `model`; adapters fill it in.
    pub fn new(model: &ClassifierModel) -> Self {
        Self {
            api: model.api.clone(),
            provider: model.provider.clone(),
            model: model.id.clone(),
            answers: IndexMap::new(),
            usage: None,
            stop_reason: ClassifierStopReason::Stop,
            error_message: None,
            timestamp: now_millis(),
        }
    }

    /// Upstream `classifierErrorResult`: an error (or aborted) result.
    pub fn failure(model: &ClassifierModel, message: impl Into<String>, aborted: bool) -> Self {
        let mut result = Self::new(model);
        result.stop_reason = if aborted {
            ClassifierStopReason::Aborted
        } else {
            ClassifierStopReason::Error
        };
        result.error_message = Some(message.into());
        result
    }
}

/// HTTP response metadata handed to [`ClassifierResponseHook`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClassifierResponseInfo {
    /// HTTP status.
    pub status: u16,
    /// Response headers (lower-case names).
    pub headers: BTreeMap<String, String>,
}

/// Upstream `onPayload` for classifiers: inspect or replace the request body.
#[derive(Clone)]
pub struct ClassifierPayloadHook(
    Arc<dyn Fn(Value, ClassifierModel) -> BoxFuture<'static, Option<Value>> + Send + Sync>,
);

impl ClassifierPayloadHook {
    /// Wrap an async hook; `None` keeps the payload.
    pub fn new(
        hook: impl Fn(Value, ClassifierModel) -> BoxFuture<'static, Option<Value>>
            + Send
            + Sync
            + 'static,
    ) -> Self {
        Self(Arc::new(hook))
    }

    /// Wrap a synchronous hook.
    pub fn sync(
        hook: impl Fn(&Value, &ClassifierModel) -> Option<Value> + Send + Sync + 'static,
    ) -> Self {
        Self(Arc::new(move |payload, model| {
            let replaced = hook(&payload, &model);
            Box::pin(async move { replaced })
        }))
    }

    pub(crate) async fn apply(&self, payload: Value, model: &ClassifierModel) -> Value {
        match (self.0)(payload.clone(), model.clone()).await {
            Some(replacement) => replacement,
            None => payload,
        }
    }
}

impl fmt::Debug for ClassifierPayloadHook {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ClassifierPayloadHook(..)")
    }
}

/// Upstream `onResponse` for classifiers: called after a response arrives.
#[derive(Clone)]
pub struct ClassifierResponseHook(
    Arc<dyn Fn(ClassifierResponseInfo, ClassifierModel) -> BoxFuture<'static, ()> + Send + Sync>,
);

impl ClassifierResponseHook {
    /// Wrap an async hook.
    pub fn new(
        hook: impl Fn(ClassifierResponseInfo, ClassifierModel) -> BoxFuture<'static, ()>
            + Send
            + Sync
            + 'static,
    ) -> Self {
        Self(Arc::new(hook))
    }

    /// Wrap a synchronous hook.
    pub fn sync(
        hook: impl Fn(&ClassifierResponseInfo, &ClassifierModel) + Send + Sync + 'static,
    ) -> Self {
        Self(Arc::new(move |info, model| {
            hook(&info, &model);
            Box::pin(async {})
        }))
    }

    pub(crate) async fn call(&self, info: ClassifierResponseInfo, model: &ClassifierModel) {
        (self.0)(info, model.clone()).await
    }
}

impl fmt::Debug for ClassifierResponseHook {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ClassifierResponseHook(..)")
    }
}

/// Request options for one classification. Mirrors upstream
/// `ClassifierOptions` (`ProviderRequestOptions` plus `temperature`).
#[derive(Debug, Clone, Default)]
pub struct ClassifierOptions {
    /// Divides the answer logits before they become probabilities; must be
    /// positive. APIs that cannot apply it ignore it.
    pub temperature: Option<f64>,
    /// Bearer key. [`crate::classifier::classify`] resolves one from the
    /// environment when this is `None`.
    pub api_key: Option<String>,
    /// Extra request headers; a `None` value suppresses a default of the
    /// same name.
    pub headers: ProviderHeaders,
    /// Provider-scoped environment values, consulted before the process
    /// environment.
    pub env: Option<crate::auth::ProviderEnv>,
    /// Cancellation signal.
    pub signal: Option<AbortSignal>,
    /// Time allowed per attempt (request and body), in milliseconds.
    pub timeout_ms: Option<u64>,
    /// Retry budget (default 2).
    pub max_retries: Option<u32>,
    /// Cap on a server-requested retry delay, in milliseconds.
    pub max_retry_delay_ms: Option<u64>,
    /// HTTP client to send with; defaults to the shared client.
    pub http_client: Option<reqwest::Client>,
    /// Hook that may replace the request body.
    pub on_payload: Option<ClassifierPayloadHook>,
    /// Hook called after the response headers arrive.
    pub on_response: Option<ClassifierResponseHook>,
}

/// The uniform contract of a classifier API module. Implementations never
/// fail: errors come back as a [`ClassifierResult`] with
/// [`ClassifierStopReason::Error`].
#[async_trait]
pub trait ProviderClassifier: Send + Sync {
    /// Classify `context` with `model`.
    async fn classify(
        &self,
        model: &ClassifierModel,
        context: &ClassifierContext,
        options: &ClassifierOptions,
    ) -> ClassifierResult;
}

fn now_millis() -> i64 {
    #[cfg(not(target_arch = "wasm32"))]
    {
        use std::time::{SystemTime, UNIX_EPOCH};
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|elapsed| elapsed.as_millis() as i64)
            .unwrap_or(0)
    }
    #[cfg(target_arch = "wasm32")]
    {
        js_sys::Date::now() as i64
    }
}
