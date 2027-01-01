//! Prompt-cache warming and cache-miss notices for a session.
//!
//! Upstream builds the `CacheWarmer` in `createAgentSession` (`sdk.ts`) and
//! the agent session forwards three things to it: `start` before every
//! session request, `onAgentSettled` when a run ends and `onModeChanged` when
//! the setting changes. [`cache_warmer`](crate::cache_warmer) owns the timing
//! and economics; this module is the session side:
//!
//! * [`CacheWarming::wrap`] decorates the agent's stream function. Each
//!   request the agent sends re-arms the warmer with exactly that request
//!   (model, context, options), the way `sdk.ts` does from its `streamFn`.
//!   Compaction and summaries use their own stream function and never reach
//!   it, so only requests that replace the session's cache entry restart
//!   warming.
//! * [`WarmTransport`] is implemented over that same wrapped function: a
//!   refresh replays the request with `max_tokens = 1` through the provider
//!   path the agent itself uses.
//! * Each successful refresh is recorded as a `usage` entry of kind
//!   `cache_warm` ([`UsageEntry`]); the mode drains them with
//!   [`CacheWarming::take_recorded`] and appends them to its session store,
//!   so the cost shows in `/session` and the scan in
//!   [`cache_stats`](crate::cache_stats) treats them as cache refreshes.
//! * The `cache_warming_decision` extension event is emitted before each
//!   refresh; a handler's `{ action }` overrides pi's decision.
//!
//! Cache-miss notices share the state: [`CacheWarming::on_assistant_message`]
//! runs the miss scan for a finished assistant message (before it is
//! persisted, like upstream's `message_end`) and queues the transcript line.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};

use async_trait::async_trait;
use futures::StreamExt;
use parking_lot::Mutex;
use pi_agent_core::Agent;
use pi_ai::stream::{AssistantMessageEventStream, SharedStreamFn, StreamFn};
use pi_ai::types::{AbortSignal, SimpleStreamOptions, StreamError};
use pi_ai::ModelMeta;
use pi_protocol::{
    Api, AssistantMessage, AssistantMessageEvent, Context, ExtensionEvent, Message, Model,
    StopReason, UsageEntry,
};
use tokio::sync::Mutex as AsyncMutex;
use tokio_util::sync::CancellationToken;

use crate::cache_stats::{
    cache_entries, detect_cache_miss, format_cache_miss_notice, show_cache_miss_notices, CacheRow,
    CacheTurn, CatalogPrices,
};
use crate::cache_warmer::{
    CacheRetention, CacheWarmModel, CacheWarmer, CacheWarmingAction, CacheWarmingStatus, Decide,
    ModelRates, RecordWarm, WarmRequest, WarmResult, WarmTransport,
};
use crate::config::{self, ConfigSources};
use crate::extensions::wiring::ExtensionRuntime;
use crate::settings::CacheWarmingMode;

/// Upper bound on queued notices; a UI that never drains must not grow
/// without limit.
const MAX_QUEUED: usize = 256;

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// What the warmer needs to know about `model`, from the catalog metadata
/// (`Model.cost`, `Model.promptCache`, `compat.forceAdaptiveThinking`).
pub fn warm_model(model: &Model) -> CacheWarmModel {
    let meta = ModelMeta::lookup(&model.provider.0, &model.id);
    let cost = meta.cost.unwrap_or_default();
    let ttls = meta.prompt_cache.unwrap_or_default();
    CacheWarmModel {
        rates: ModelRates {
            input: cost.input,
            output: cost.output,
            cache_read: cost.cache_read,
            cache_write: cost.cache_write,
        },
        short_ttl_secs: ttls.short,
        long_ttl_secs: ttls.long,
        // Anthropic budget-based thinking: a Claude model on
        // `anthropic-messages` that does not force adaptive thinking.
        budget_thinking: model.api == Api::AnthropicMessages
            && meta.compat_bool("forceAdaptiveThinking") != Some(true),
    }
}

fn retention_of(options: &SimpleStreamOptions) -> CacheRetention {
    match pi_ai::cache::resolve_cache_retention(options) {
        pi_ai::types::CacheRetention::None => CacheRetention::None,
        pi_ai::types::CacheRetention::Short => CacheRetention::Short,
        pi_ai::types::CacheRetention::Long => CacheRetention::Long,
    }
}

/// Whether the transcript up to `request` is still a prefix of `current`.
fn is_prefix(request: &[Message], current: &[Message]) -> bool {
    request.len() <= current.len() && request.iter().zip(current).all(|(a, b)| a == b)
}

struct State {
    mode: Mutex<CacheWarmingMode>,
    agent: Mutex<Option<Weak<AsyncMutex<Agent>>>>,
    extensions: Mutex<Option<Arc<ExtensionRuntime>>>,
    /// Prompt size of the last real request.
    last_prompt_tokens: AtomicU64,
    /// `(provider, model id)` of the last request sent through the wrapper;
    /// the finished `AssistantMessage` carries no provider.
    last_request: Mutex<Option<(String, String)>>,
    recorded: Mutex<Vec<UsageEntry>>,
    notices: Mutex<VecDeque<String>>,
}

/// Session-side cache warming. Cheap to share behind an `Arc`.
pub struct CacheWarming {
    warmer: CacheWarmer,
    state: Arc<State>,
}

impl CacheWarming {
    /// A warmer in `mode`. `extensions` receives the
    /// `cache_warming_decision` event before each refresh.
    pub fn new(mode: CacheWarmingMode, extensions: Option<Arc<ExtensionRuntime>>) -> Self {
        let state = Arc::new(State {
            mode: Mutex::new(mode),
            agent: Mutex::new(None),
            extensions: Mutex::new(extensions),
            last_prompt_tokens: AtomicU64::new(0),
            last_request: Mutex::new(None),
            recorded: Mutex::new(Vec::new()),
            notices: Mutex::new(VecDeque::new()),
        });

        let get_mode = {
            let state = Arc::clone(&state);
            Arc::new(move || *state.mode.lock())
        };
        let prompt_tokens = {
            let state = Arc::clone(&state);
            Arc::new(move || state.last_prompt_tokens.load(Ordering::Relaxed))
        };
        let decide: Decide = {
            let state = Arc::clone(&state);
            Arc::new(move |event| {
                let runtime = state.extensions.lock().clone();
                Box::pin(async move { decide_with_extensions(runtime, event).await })
            })
        };
        let record: RecordWarm = {
            let state = Arc::clone(&state);
            Arc::new(move |result: &WarmResult, note: Option<&str>| {
                let entry = UsageEntry {
                    kind: UsageEntry::CACHE_WARM.to_string(),
                    provider: result.provider.clone(),
                    model: result.model.clone(),
                    usage: result.usage,
                    note: note.map(str::to_string),
                };
                if show_notices() {
                    push_bounded(
                        &mut state.notices.lock(),
                        crate::cache_warmer::format_cache_warming_usage(
                            note,
                            result.usage.cost.total,
                        ),
                    );
                }
                let mut recorded = state.recorded.lock();
                if recorded.len() < MAX_QUEUED {
                    recorded.push(entry);
                }
            })
        };
        Self {
            warmer: CacheWarmer::new(get_mode, prompt_tokens, Some(decide), record),
            state,
        }
    }

    /// Give the warmer the agent whose model and transcript decide whether a
    /// request is still current.
    pub fn bind_agent(&self, agent: &Arc<AsyncMutex<Agent>>) {
        *self.state.agent.lock() = Some(Arc::downgrade(agent));
    }

    /// Replace the extension runtime (after `/reload`).
    pub fn set_extensions(&self, extensions: Option<Arc<ExtensionRuntime>>) {
        *self.state.extensions.lock() = extensions;
    }

    /// Decorate the agent's stream function so every request it sends
    /// (re)starts warming for that request.
    pub fn wrap(self: &Arc<Self>, inner: SharedStreamFn) -> SharedStreamFn {
        Arc::new(WarmingStreamFn {
            inner,
            warming: Arc::clone(self),
        })
    }

    /// Current warmer state for `/session`.
    pub fn status(&self) -> CacheWarmingStatus {
        self.warmer.status()
    }

    /// The persisted-setting value in effect.
    pub fn mode(&self) -> CacheWarmingMode {
        *self.state.mode.lock()
    }

    /// Apply a changed `cacheWarming` setting and reconcile an active run
    /// (upstream `AgentSession.setCacheWarmingMode`).
    pub fn set_mode(&self, mode: CacheWarmingMode) {
        *self.state.mode.lock() = mode;
        self.warmer.on_mode_changed();
    }

    /// The agent run ended (upstream `_emitAgentSettled`).
    pub fn on_agent_settled(&self) {
        self.warmer.on_agent_settled();
    }

    /// Stop warming (session switch, shutdown).
    pub fn cancel(&self) {
        self.warmer.cancel();
    }

    /// Usage entries for refreshes that succeeded since the last call, for
    /// the mode to append to its session store.
    pub fn take_recorded(&self) -> Vec<UsageEntry> {
        std::mem::take(&mut *self.state.recorded.lock())
    }

    /// Transcript lines (cache-miss and cache-warmed notices) queued since
    /// the last call.
    pub fn take_notices(&self) -> Vec<String> {
        self.state.notices.lock().drain(..).collect()
    }

    /// A real assistant message finished. `rows` are the session's stored
    /// rows **without** this message (it is persisted after this call).
    ///
    /// Remembers the prompt size for the warmer's economics and, when
    /// `showCacheMissNotices` is on, queues a notice for a counted miss.
    pub fn on_assistant_message<'a>(
        &self,
        message: &AssistantMessage,
        rows: impl IntoIterator<Item = CacheRow<'a>>,
    ) {
        let usage = &message.usage;
        let prompt =
            u64::from(usage.input) + u64::from(usage.cache_read) + u64::from(usage.cache_write);
        self.state
            .last_prompt_tokens
            .store(prompt, Ordering::Relaxed);
        if !show_notices() {
            return;
        }
        let provider = self
            .state
            .last_request
            .lock()
            .as_ref()
            .map(|(provider, _)| provider.clone())
            .unwrap_or_default();
        let turn = CacheTurn {
            provider,
            model: message.model.clone(),
            timestamp_ms: now_ms(),
            usage: message.usage,
        };
        let entries = cache_entries(rows);
        if let Some(miss) = detect_cache_miss(&entries, &turn, &CatalogPrices) {
            if let Some(text) = format_cache_miss_notice(&miss) {
                push_bounded(&mut self.state.notices.lock(), text);
            }
        }
    }
}

/// `showCacheMissNotices` from the discovered settings.
fn show_notices() -> bool {
    show_cache_miss_notices(&config::load_settings_default())
}

/// The global `cacheWarming` setting.
pub fn load_cache_warming_mode() -> CacheWarmingMode {
    let cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
    config::load_cache_warming(&ConfigSources::discover(&cwd))
}

fn push_bounded(queue: &mut VecDeque<String>, text: String) {
    if queue.len() >= MAX_QUEUED {
        queue.pop_front();
    }
    queue.push_back(text);
}

/// Upstream `emitCacheWarmingDecision`: the last handler that returns a valid
/// `{ action }` wins; a failure or no answer keeps pi's decision.
async fn decide_with_extensions(
    runtime: Option<Arc<ExtensionRuntime>>,
    event: ExtensionEvent,
) -> Option<CacheWarmingAction> {
    let outcome = runtime?.dispatch_event(&event).await?;
    outcome
        .results
        .iter()
        .filter_map(|result| result.get("action")?.as_str())
        .filter_map(CacheWarmingAction::parse)
        .last()
}

struct WarmingStreamFn {
    inner: SharedStreamFn,
    warming: Arc<CacheWarming>,
}

#[async_trait]
impl StreamFn for WarmingStreamFn {
    async fn stream_simple(
        &self,
        model: &Model,
        ctx: &Context,
        options: &SimpleStreamOptions,
    ) -> Result<AssistantMessageEventStream, StreamError> {
        *self.warming.state.last_request.lock() =
            Some((model.provider.0.clone(), model.id.clone()));
        self.warming.start(&self.inner, model, ctx, options);
        self.inner.stream_simple(model, ctx, options).await
    }
}

impl CacheWarming {
    /// Re-arm the warmer for the request about to be sent. Warming is only
    /// started inside a tokio runtime (the agent loop always runs in one).
    fn start(
        &self,
        inner: &SharedStreamFn,
        model: &Model,
        ctx: &Context,
        options: &SimpleStreamOptions,
    ) {
        if tokio::runtime::Handle::try_current().is_err() {
            return;
        }
        let request_messages = ctx.messages.clone();
        let agent = self.state.agent.lock().clone();
        let (provider, id) = (model.provider.clone(), model.id.clone());
        // Keep warming while the transcript still extends the request's
        // prefix on the same model. While a run is active the agent is
        // locked by its own turn and the answer is "current".
        let is_current: Arc<dyn Fn() -> bool + Send + Sync> = Arc::new(move || {
            let Some(agent) = agent.as_ref().and_then(Weak::upgrade) else {
                return false;
            };
            let Ok(guard) = agent.try_lock() else {
                return true;
            };
            let current = guard.model();
            current.provider == provider
                && current.id == id
                && is_prefix(&request_messages, &guard.state().messages)
        });
        self.warmer.start(WarmRequest {
            model: warm_model(model),
            retention: retention_of(options),
            reasoning: options.reasoning.is_some(),
            transport: Arc::new(ReplayTransport {
                inner: Arc::clone(inner),
                model: model.clone(),
                context: ctx.clone(),
                options: options.clone(),
            }),
            is_current,
        });
    }
}

/// Replays one request with a one-token output cap.
struct ReplayTransport {
    inner: SharedStreamFn,
    model: Model,
    context: Context,
    options: SimpleStreamOptions,
}

#[async_trait]
impl WarmTransport for ReplayTransport {
    async fn send_warm(&self, cancel: CancellationToken) -> Result<WarmResult, String> {
        let mut options = self.options.clone();
        options.max_tokens = Some(1);
        options.signal = Some(AbortSignal::native(cancel));
        let mut stream = self
            .inner
            .stream_simple(&self.model, &self.context, &options)
            .await
            .map_err(|err| err.to_string())?;
        while let Some(event) = stream.next().await {
            match event.map_err(|err| err.to_string())? {
                AssistantMessageEvent::Done {
                    stop_reason, usage, ..
                } => {
                    return Ok(WarmResult {
                        provider: self.model.provider.0.clone(),
                        model: self.model.id.clone(),
                        usage,
                        ok: !matches!(stop_reason, StopReason::Error | StopReason::Aborted),
                    });
                }
                AssistantMessageEvent::Error { message } => return Err(message),
                AssistantMessageEvent::Aborted => return Err("aborted".to_string()),
                _ => {}
            }
        }
        Err("stream ended without a result".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pi_ai::providers::faux::FauxProvider;
    use pi_protocol::{ProviderId, Usage};

    fn anthropic_model() -> Model {
        Model {
            provider: ProviderId::new("anthropic"),
            id: "claude-sonnet-4-5".into(),
            api: Api::AnthropicMessages,
            label: None,
            context_window: 200_000,
            max_output_tokens: 8192,
        }
    }

    #[test]
    fn warm_model_reads_catalog_ttls_and_budget_thinking() {
        let model = warm_model(&anthropic_model());
        assert_eq!(model.short_ttl_secs, Some(300));
        assert_eq!(model.long_ttl_secs, Some(3600));
        assert!(model.budget_thinking);
        let proxied = Model {
            provider: ProviderId::new("openrouter"),
            api: Api::OpenAiChatCompletions,
            ..anthropic_model()
        };
        assert_eq!(warm_model(&proxied).short_ttl_secs, None);
        assert!(!warm_model(&proxied).budget_thinking);
    }

    #[test]
    fn prefix_check_allows_growth_only() {
        let message = |text: &str| Message {
            role: pi_protocol::Role::User,
            content: vec![pi_protocol::Content::text(text)],
            model: None,
        };
        let request = vec![message("a"), message("b")];
        assert!(is_prefix(
            &request,
            &[message("a"), message("b"), message("c")]
        ));
        assert!(!is_prefix(&request, &[message("a")]));
        assert!(!is_prefix(&request, &[message("a"), message("x")]));
    }

    #[tokio::test]
    async fn replay_sends_one_token_and_reports_usage() {
        let transport = ReplayTransport {
            inner: Arc::new(FauxProvider::default()),
            model: Model {
                provider: ProviderId::new("faux"),
                id: "faux".into(),
                api: Api::Faux,
                ..anthropic_model()
            },
            context: Context::new("sys"),
            options: SimpleStreamOptions::default(),
        };
        let result = transport
            .send_warm(CancellationToken::new())
            .await
            .expect("warm");
        assert!(result.ok);
        assert_eq!(result.provider, "faux");
        assert_eq!(result.usage.cost, Usage::default().cost);
    }

    #[test]
    fn a_finished_message_updates_prompt_size_and_records_nothing_else() {
        let warming = CacheWarming::new(CacheWarmingMode::Streaming, None);
        let message = AssistantMessage {
            model: "m".into(),
            content: vec![],
            stop_reason: StopReason::Stop,
            usage: Usage {
                input: 10,
                cache_read: 100,
                cache_write: 5,
                ..Usage::default()
            },
            error_message: None,
        };
        warming.on_assistant_message(&message, std::iter::empty());
        assert_eq!(
            warming.state.last_prompt_tokens.load(Ordering::Relaxed),
            115
        );
        assert!(warming.take_recorded().is_empty());
    }
}
