//! Prompt-cache warming (upstream `core/cache-warmer.ts`).
//!
//! A prompt cache entry expires a few minutes after the request that wrote
//! it. While the agent is busy (or, in `idle` mode, also afterwards) the
//! warmer replays that request with a one-token output cap shortly before
//! the entry expires, so the next real request reads the prompt at the cache
//! rate instead of paying a full re-write. Each refresh is only sent when the
//! expected saving covers its price, and an extension can override the
//! decision through the `cache_warming_decision` event.
//!
//! The warmer owns timing and economics. How the request is actually sent
//! (provider, context, options) is behind [`WarmTransport`], and where the
//! result is recorded behind the `record` callback, so the session wiring is
//! a small adapter.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use parking_lot::Mutex;
use pi_protocol::{ExtensionEvent, Usage};
use tokio_util::sync::CancellationToken;

use crate::settings::CacheWarmingMode;

/// Streaming warming never continues past this long after the real request.
const MAX_WARMING_AGE_MS: i64 = 60 * 60_000;
/// Idle warming uses a shorter horizon: continuation estimates degrade with age.
const MAX_IDLE_WARMING_AGE_MS: i64 = 30 * 60_000;
/// A refresh is sent only when expected to save at least this many dollars.
const MINIMUM_EXPECTED_SAVINGS: f64 = 0.05;
/// Chance a real request arrives before the entry expires while idle.
const IDLE_CONTINUATION_PROBABILITY: f64 = 0.15;

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Refresh at 90% of the TTL, keeping at least ten seconds of margin.
pub fn cache_warming_delay_ms(ttl_ms: i64) -> Option<i64> {
    if ttl_ms <= 10_000 {
        return None;
    }
    let ninety = (ttl_ms as f64 * 0.9).floor() as i64;
    Some(ninety.min(ttl_ms - 10_000).max(1))
}

/// Cache retention a request used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheRetention {
    /// Caching disabled.
    None,
    /// Provider default lifetime.
    Short,
    /// Extended lifetime.
    Long,
}

/// Per-million-token prices.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ModelRates {
    /// Input price.
    pub input: f64,
    /// Output price.
    pub output: f64,
    /// Cache read price.
    pub cache_read: f64,
    /// Cache write price.
    pub cache_write: f64,
}

/// What the warmer needs to know about the model of the request it keeps warm.
#[derive(Debug, Clone, PartialEq)]
pub struct CacheWarmModel {
    /// Prices.
    pub rates: ModelRates,
    /// `promptCache.short`, seconds.
    pub short_ttl_secs: Option<u64>,
    /// `promptCache.long`, seconds.
    pub long_ttl_secs: Option<u64>,
    /// Anthropic budget-based thinking (a Claude model on `anthropic-messages`
    /// without adaptive thinking): the replay would get a different
    /// `budget_tokens`, which keys Anthropic's message cache.
    pub budget_thinking: bool,
}

/// Lifetime of the cache entry the request writes, `None` when the model has
/// no lifetime for that tier or caching is off.
pub fn prompt_cache_ttl_ms(model: &CacheWarmModel, retention: CacheRetention) -> Option<i64> {
    let secs = match retention {
        CacheRetention::None => return None,
        CacheRetention::Short => model.short_ttl_secs,
        CacheRetention::Long => model.long_ttl_secs,
    }?;
    Some(secs as i64 * 1000)
}

/// Whether replaying with a one-token cap leaves the cache entry untouched.
pub fn is_replayable(model: &CacheWarmModel, reasoning: bool) -> bool {
    !reasoning || !model.budget_thinking
}

/// `warm` or `stop`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheWarmingAction {
    /// Send the refresh.
    Warm,
    /// End warming until the next real request.
    Stop,
}

impl CacheWarmingAction {
    fn as_str(self) -> &'static str {
        match self {
            Self::Warm => "warm",
            Self::Stop => "stop",
        }
    }

    /// Parse the `action` an extension returned.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "warm" => Some(Self::Warm),
            "stop" => Some(Self::Stop),
            _ => None,
        }
    }
}

/// `streaming` while the run that sent the request is active, then `idle`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WarmingPhase {
    /// The agent run is still active.
    Streaming,
    /// The agent run settled.
    Idle,
}

/// Inputs and outcome of one warm-or-stop decision, as shown by `/session`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CacheWarmingDecision {
    /// Phase at decision time.
    pub phase: WarmingPhase,
    /// Price of this refresh: a cache read of the prompt plus one output token.
    pub warm_cost: f64,
    /// Extra price of the next real request if the entry is lost.
    pub miss_cost: f64,
    /// Chance a real request arrives before the entry expires.
    pub continuation_probability: f64,
    /// `continuation_probability * miss_cost - warm_cost`.
    pub expected_savings: f64,
    /// False when the prompt size or the model prices are unknown.
    pub economics_available: bool,
    /// `warm` when `expected_savings` is at least $0.05.
    pub action: CacheWarmingAction,
}

/// Compute the decision for a prompt of `prompt_tokens`.
pub fn evaluate_decision(
    model: &CacheWarmModel,
    prompt_tokens: u64,
    phase: WarmingPhase,
) -> CacheWarmingDecision {
    let rates = &model.rates;
    let tokens = prompt_tokens as f64;
    let hit_cost = rates.cache_read * tokens / 1e6;
    let miss_price = if rates.cache_write > 0.0 {
        rates.cache_write
    } else {
        rates.input
    };
    let cache_miss_cost = miss_price * tokens / 1e6;
    let warm_cost = hit_cost + rates.output / 1e6;
    let miss_cost = (cache_miss_cost - hit_cost).max(0.0);
    let continuation_probability = match phase {
        WarmingPhase::Idle => IDLE_CONTINUATION_PROBABILITY,
        WarmingPhase::Streaming => 1.0,
    };
    let expected_savings = continuation_probability * miss_cost - warm_cost;
    CacheWarmingDecision {
        phase,
        warm_cost,
        miss_cost,
        continuation_probability,
        expected_savings,
        economics_available: prompt_tokens > 0 && (hit_cost > 0.0 || cache_miss_cost > 0.0),
        action: if expected_savings >= MINIMUM_EXPECTED_SAVINGS {
            CacheWarmingAction::Warm
        } else {
            CacheWarmingAction::Stop
        },
    }
}

/// Warmer state, as shown by `/session`.
#[derive(Debug, Clone, PartialEq)]
pub struct CacheWarmingStatus {
    /// `Scheduled`: a timer is armed; `Refreshing`: a warm request is in flight.
    pub state: WarmingState,
    /// Why nothing is scheduled.
    pub reason: Option<String>,
    /// Unix ms of the next refresh.
    pub next_warm_at: Option<i64>,
    /// The pending decision, or the one that stopped warming.
    pub decision: Option<CacheWarmingDecision>,
    /// An extension changed `decision.action`.
    pub extension_override: bool,
}

/// See [`CacheWarmingStatus::state`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WarmingState {
    /// Nothing scheduled.
    Inactive,
    /// A refresh timer is armed.
    Scheduled,
    /// A warm request is in flight.
    Refreshing,
}

impl CacheWarmingStatus {
    fn inactive(reason: &str) -> Self {
        Self {
            state: WarmingState::Inactive,
            reason: Some(reason.to_string()),
            next_warm_at: None,
            decision: None,
            extension_override: false,
        }
    }
}

/// Outcome of one replayed request.
#[derive(Debug, Clone, PartialEq)]
pub struct WarmResult {
    /// Provider that served it.
    pub provider: String,
    /// Model (the response model when the provider reports one).
    pub model: String,
    /// Reported usage.
    pub usage: Usage,
    /// False when the request ended in `error` or `aborted`.
    pub ok: bool,
}

/// Sends the one-token replay of the request being kept warm.
#[async_trait]
pub trait WarmTransport: Send + Sync {
    /// Replay with `maxTokens: 1`, no retries, aborting when `cancel` fires.
    async fn send_warm(&self, cancel: CancellationToken) -> Result<WarmResult, String>;
}

/// Everything [`CacheWarmer::start`] needs about the request.
pub struct WarmRequest {
    /// The request's model.
    pub model: CacheWarmModel,
    /// Retention the request used (`None` = provider default, short).
    pub retention: CacheRetention,
    /// The request had `reasoning` set.
    pub reasoning: bool,
    /// Replays the request.
    pub transport: Arc<dyn WarmTransport>,
    /// False once the session's model or messages no longer match the request.
    pub is_current: Arc<dyn Fn() -> bool + Send + Sync>,
}

/// Lets an extension override the decision; `None` keeps pi's own.
pub type DecideFuture = Pin<Box<dyn Future<Output = Option<CacheWarmingAction>> + Send>>;
/// Called with the `cache_warming_decision` event before each refresh.
pub type Decide = Arc<dyn Fn(ExtensionEvent) -> DecideFuture + Send + Sync>;
/// Called after each successful refresh with the result and an optional note.
pub type RecordWarm = Arc<dyn Fn(&WarmResult, Option<&str>) + Send + Sync>;

struct ActiveRun {
    id: u64,
    request: WarmRequest,
    ttl_ms: i64,
    delay_ms: i64,
    refresh_deadline_at: i64,
    started_at: i64,
    cancel: CancellationToken,
    phase: WarmingPhase,
    next_warm_at: i64,
    extension_override: bool,
    /// False while a refresh is in flight.
    timer_armed: bool,
}

struct Inner {
    run: Option<ActiveRun>,
    inactive: CacheWarmingStatus,
    next_id: u64,
}

struct Shared {
    inner: Mutex<Inner>,
    get_mode: Arc<dyn Fn() -> CacheWarmingMode + Send + Sync>,
    /// Prompt size of the most recent real request on the branch.
    prompt_tokens: Arc<dyn Fn() -> u64 + Send + Sync>,
    decide: Option<Decide>,
    record: RecordWarm,
}

/// Keeps one prompt cache entry alive. `start` replaces any previous run;
/// refreshes never extend the fixed safety windows.
pub struct CacheWarmer {
    shared: Arc<Shared>,
}

fn mode_stop_reason(mode: CacheWarmingMode, phase: WarmingPhase) -> Option<&'static str> {
    match mode {
        CacheWarmingMode::Off => Some("cache warming disabled"),
        CacheWarmingMode::Streaming if phase == WarmingPhase::Idle => Some("agent run settled"),
        _ => None,
    }
}

impl Inner {
    fn clear_run(&mut self) {
        if let Some(run) = self.run.take() {
            run.cancel.cancel();
        }
    }

    fn stop(&mut self, reason: &str, decision: Option<(CacheWarmingDecision, bool)>) {
        self.clear_run();
        self.inactive = CacheWarmingStatus {
            state: WarmingState::Inactive,
            reason: Some(reason.to_string()),
            next_warm_at: None,
            decision: decision.map(|d| d.0),
            extension_override: decision.is_some_and(|d| d.1),
        };
    }
}

impl Shared {
    /// Arm the timer for `run_id`'s next refresh, or stop at a safety limit.
    fn schedule(self: &Arc<Self>, inner: &mut Inner) {
        let Some(run) = inner.run.as_mut() else {
            return;
        };
        run.extension_override = false;
        let now = now_ms();
        run.next_warm_at = now + run.delay_ms;
        // A timer can run late after sleep or a blocked loop. Keep half of the
        // planned pre-expiry margin for that delay and request dispatch; a late
        // refresh is likely a full-price cache write, not a warm.
        run.refresh_deadline_at = run.next_warm_at + (run.ttl_ms - run.delay_ms) / 2;
        let (horizon, reason) = match run.phase {
            WarmingPhase::Idle => (
                MAX_IDLE_WARMING_AGE_MS,
                "30-minute idle safety limit reached",
            ),
            WarmingPhase::Streaming => (MAX_WARMING_AGE_MS, "one-hour safety limit reached"),
        };
        let deadline = run.started_at + horizon;
        if run.next_warm_at > deadline || now >= deadline {
            inner.stop(reason, None);
            return;
        }
        run.timer_armed = true;
        let id = run.id;
        let wait = Duration::from_millis((run.next_warm_at - now).max(0) as u64);
        let cancel = run.cancel.clone();
        let this = Arc::clone(self);
        tokio::spawn(async move {
            tokio::select! {
                _ = cancel.cancelled() => {}
                _ = tokio::time::sleep(wait) => this.refresh(id).await,
            }
        });
    }

    fn evaluate(&self, run: &ActiveRun) -> CacheWarmingDecision {
        evaluate_decision(&run.request.model, (self.prompt_tokens)(), run.phase)
    }

    /// Whether the run is still the active one and allowed to continue;
    /// stops it otherwise.
    fn validate(&self, inner: &mut Inner, id: u64) -> bool {
        let Some(run) = inner.run.as_ref().filter(|r| r.id == id) else {
            return false;
        };
        let reason = mode_stop_reason((self.get_mode)(), run.phase)
            .or_else(|| (!(run.request.is_current)()).then_some("conversation context changed"));
        match reason {
            None => true,
            Some(reason) => {
                inner.stop(reason, None);
                false
            }
        }
    }

    fn deadline_missed(inner: &mut Inner, id: u64) -> bool {
        let missed = inner
            .run
            .as_ref()
            .is_some_and(|r| r.id == id && now_ms() > r.refresh_deadline_at);
        if missed {
            inner.stop("cache refresh deadline missed", None);
        }
        missed
    }

    async fn refresh(self: Arc<Self>, id: u64) {
        let (decision, transport, cancel) = {
            let mut inner = self.inner.lock();
            let Some(run) = inner.run.as_mut().filter(|r| r.id == id) else {
                return;
            };
            run.timer_armed = false;
            if !self.validate(&mut inner, id) || Self::deadline_missed(&mut inner, id) {
                return;
            }
            let run = inner.run.as_ref().expect("validated");
            (
                self.evaluate(run),
                Arc::clone(&run.request.transport),
                run.cancel.clone(),
            )
        };

        let mut action = decision.action;
        if let Some(decide) = &self.decide {
            let event = ExtensionEvent::CacheWarmingDecision {
                warm_cost: decision.warm_cost,
                miss_cost: decision.miss_cost,
                continuation_probability: decision.continuation_probability,
                action: action.as_str().to_string(),
            };
            // An extension failure (no answer) falls back to pi's decision.
            if let Some(overridden) = decide(event).await {
                action = overridden;
            }
        }

        let extension_override = action != decision.action;
        {
            let mut inner = self.inner.lock();
            if !self.validate(&mut inner, id) || Self::deadline_missed(&mut inner, id) {
                return;
            }
            if action == CacheWarmingAction::Stop {
                let reason = if extension_override {
                    "stopped by extension"
                } else if decision.economics_available {
                    "expected savings below threshold"
                } else {
                    "cache economics unavailable"
                };
                inner.stop(reason, Some((decision, extension_override)));
                return;
            }
            if let Some(run) = inner.run.as_mut() {
                run.extension_override = extension_override;
            }
        }

        // Best-effort: a failure must not affect the active agent run.
        let sent = tokio::select! {
            _ = cancel.cancelled() => None,
            result = transport.send_warm(cancel.clone()) => result.ok(),
        };

        let mut inner = self.inner.lock();
        if !self.validate(&mut inner, id) {
            return;
        }
        if let Some(result) = sent.filter(|r| r.ok) {
            let note = extension_override.then_some("extension override");
            (self.record)(&result, note);
        }
        self.schedule(&mut inner);
    }
}

impl CacheWarmer {
    /// `get_mode` reads the persisted `cacheWarming` setting on every use;
    /// `prompt_tokens` returns the last real request's prompt size.
    pub fn new(
        get_mode: Arc<dyn Fn() -> CacheWarmingMode + Send + Sync>,
        prompt_tokens: Arc<dyn Fn() -> u64 + Send + Sync>,
        decide: Option<Decide>,
        record: RecordWarm,
    ) -> Self {
        Self {
            shared: Arc::new(Shared {
                inner: Mutex::new(Inner {
                    run: None,
                    inactive: CacheWarmingStatus::inactive("waiting for first request"),
                    next_id: 1,
                }),
                get_mode,
                prompt_tokens,
                decide,
                record,
            }),
        }
    }

    /// Current state for `/session`.
    pub fn status(&self) -> CacheWarmingStatus {
        let shared = &self.shared;
        if (shared.get_mode)() == CacheWarmingMode::Off {
            return CacheWarmingStatus::inactive("cache warming disabled");
        }
        let inner = shared.inner.lock();
        let Some(run) = inner.run.as_ref() else {
            return inner.inactive.clone();
        };
        if !(run.request.is_current)() {
            return CacheWarmingStatus::inactive("conversation context changed");
        }
        let decision = shared.evaluate(run);
        if !decision.economics_available && run.timer_armed {
            return CacheWarmingStatus::inactive("cache economics unavailable");
        }
        CacheWarmingStatus {
            state: if run.timer_armed {
                WarmingState::Scheduled
            } else {
                WarmingState::Refreshing
            },
            reason: None,
            next_warm_at: Some(run.next_warm_at),
            decision: Some(decision),
            extension_override: run.extension_override,
        }
    }

    /// Keep the cache entry written by `request` warm while it stays current.
    /// Must run inside a tokio runtime.
    pub fn start(&self, request: WarmRequest) {
        let mut inner = self.shared.inner.lock();
        inner.clear_run();
        if (self.shared.get_mode)() == CacheWarmingMode::Off {
            inner.stop("cache warming disabled", None);
            return;
        }
        if !is_replayable(&request.model, request.reasoning) {
            inner.stop("request cannot be replayed safely", None);
            return;
        }
        let Some(ttl_ms) = prompt_cache_ttl_ms(&request.model, request.retention) else {
            let reason = if request.retention == CacheRetention::None {
                "request disabled prompt caching"
            } else {
                "cache lifetime unavailable"
            };
            inner.stop(reason, None);
            return;
        };
        let Some(delay_ms) = cache_warming_delay_ms(ttl_ms) else {
            inner.stop("cache lifetime unavailable", None);
            return;
        };
        let id = inner.next_id;
        inner.next_id += 1;
        inner.run = Some(ActiveRun {
            id,
            request,
            ttl_ms,
            delay_ms,
            refresh_deadline_at: 0,
            started_at: now_ms(),
            cancel: CancellationToken::new(),
            phase: WarmingPhase::Streaming,
            next_warm_at: 0,
            extension_override: false,
            timer_armed: false,
        });
        self.shared.schedule(&mut inner);
    }

    /// The agent run ended: stop in `streaming` mode, go idle otherwise.
    pub fn on_agent_settled(&self) {
        let mut inner = self.shared.inner.lock();
        let Some(run) = inner.run.as_mut() else {
            return;
        };
        if (self.shared.get_mode)() == CacheWarmingMode::Streaming {
            inner.stop("agent run settled", None);
            return;
        }
        run.phase = WarmingPhase::Idle;
        let deadline = run.started_at + MAX_IDLE_WARMING_AGE_MS;
        if run.next_warm_at > deadline || now_ms() >= deadline {
            inner.stop("30-minute idle safety limit reached", None);
        }
    }

    /// Reconcile an active run after the persisted mode changes.
    pub fn on_mode_changed(&self) {
        let mut inner = self.shared.inner.lock();
        let reason = inner
            .run
            .as_ref()
            .and_then(|run| mode_stop_reason((self.shared.get_mode)(), run.phase));
        if let Some(reason) = reason {
            inner.stop(reason, None);
        }
    }

    /// Stop warming.
    pub fn cancel(&self) {
        self.shared.inner.lock().stop("inactive", None);
    }
}

impl Drop for CacheWarmer {
    fn drop(&mut self) {
        self.shared.inner.lock().clear_run();
    }
}

fn format_dollars(value: f64) -> String {
    if value < 0.0 {
        format!("-${:.3}", value.abs())
    } else {
        format!("${value:.3}")
    }
}

fn format_economics(decision: &CacheWarmingDecision) -> String {
    if !decision.economics_available {
        return "cache economics unavailable".to_string();
    }
    let probability = (decision.continuation_probability * 100.0).round() as i64;
    let probability_text = match decision.phase {
        WarmingPhase::Streaming => {
            format!("{probability}% continuation probability while agent is running")
        }
        WarmingPhase::Idle => format!("{probability}% continuation probability"),
    };
    let comparison = if decision.action == CacheWarmingAction::Warm {
        ">="
    } else {
        "<"
    };
    format!(
        "{probability_text}, expected savings {} {comparison} ${MINIMUM_EXPECTED_SAVINGS:.3}",
        format_dollars(decision.expected_savings)
    )
}

fn format_decision_time(next_warm_at: Option<i64>, now: i64) -> String {
    let Some(at) = next_warm_at.filter(|at| *at > now) else {
        return "Decision now".to_string();
    };
    let mut remaining = (at - now + 999) / 1000;
    let hours = remaining / 3600;
    remaining %= 3600;
    let minutes = remaining / 60;
    let seconds = remaining % 60;
    let mut parts = Vec::new();
    if hours > 0 {
        parts.push(format!("{hours}h"));
    }
    if minutes > 0 {
        parts.push(format!("{minutes}m"));
    }
    if seconds > 0 || parts.is_empty() {
        parts.push(format!("{seconds}s"));
    }
    format!("Decision in {}", parts.join(" "))
}

/// One-line status for `/session`.
pub fn format_cache_warming_status(status: &CacheWarmingStatus, now: i64) -> String {
    let inactive_reason = || {
        format!(
            "Inactive ({})",
            status.reason.as_deref().unwrap_or("unknown reason")
        )
    };
    // A decision is attached once pi (or an extension) acted on it.
    let Some(decision) = status.decision.as_ref() else {
        return inactive_reason();
    };
    if status.state == WarmingState::Inactive
        && !decision.economics_available
        && !status.extension_override
    {
        return inactive_reason();
    }
    let details = if status.extension_override {
        format!("extension override, {}", format_economics(decision))
    } else {
        format!(
            "{} -> {}",
            format_economics(decision),
            decision.action.as_str()
        )
    };
    match status.state {
        WarmingState::Inactive => format!("Stopped ({details})"),
        WarmingState::Refreshing => format!("Warming cache ({details})"),
        WarmingState::Scheduled => {
            format!(
                "{} ({details})",
                format_decision_time(status.next_warm_at, now)
            )
        }
    }
}

/// One-line transcript text for persisted cache-warming usage.
pub fn format_cache_warming_usage(note: Option<&str>, cost_total: f64) -> String {
    let note = note.map(|n| format!(" ({n})")).unwrap_or_default();
    // Six decimals with trailing zeros trimmed down to three.
    let mut cost = format!("{cost_total:.6}");
    while cost.ends_with('0') && cost.split('.').nth(1).is_some_and(|d| d.len() > 3) {
        cost.pop();
    }
    format!("Cache warmed{note}: ${cost}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn model() -> CacheWarmModel {
        CacheWarmModel {
            rates: ModelRates {
                input: 3.0,
                output: 15.0,
                cache_read: 0.3,
                cache_write: 3.75,
            },
            short_ttl_secs: Some(300),
            long_ttl_secs: Some(3600),
            budget_thinking: false,
        }
    }

    #[test]
    fn delay_is_ninety_percent_with_ten_seconds_margin() {
        assert_eq!(cache_warming_delay_ms(300_000), Some(270_000));
        assert_eq!(cache_warming_delay_ms(20_000), Some(10_000));
        assert_eq!(cache_warming_delay_ms(10_000), None);
    }

    #[test]
    fn ttl_follows_the_retention_tier() {
        let m = model();
        assert_eq!(
            prompt_cache_ttl_ms(&m, CacheRetention::Short),
            Some(300_000)
        );
        assert_eq!(
            prompt_cache_ttl_ms(&m, CacheRetention::Long),
            Some(3_600_000)
        );
        assert_eq!(prompt_cache_ttl_ms(&m, CacheRetention::None), None);
    }

    #[test]
    fn budget_thinking_with_reasoning_is_not_replayable() {
        let mut m = model();
        assert!(is_replayable(&m, true));
        m.budget_thinking = true;
        assert!(!is_replayable(&m, true));
        assert!(is_replayable(&m, false));
    }

    #[test]
    fn decision_warms_when_savings_cover_the_price() {
        // 200k prompt: hit $0.06, miss $0.75, warm $0.060015.
        let d = evaluate_decision(&model(), 200_000, WarmingPhase::Streaming);
        assert!(d.economics_available);
        assert_eq!(d.action, CacheWarmingAction::Warm);
        assert!((d.miss_cost - 0.69).abs() < 1e-9);
        // Idle: 0.15 * 0.69 - 0.06 = 0.0435 < 0.05.
        let idle = evaluate_decision(&model(), 200_000, WarmingPhase::Idle);
        assert_eq!(idle.action, CacheWarmingAction::Stop);
        let none = evaluate_decision(&model(), 0, WarmingPhase::Streaming);
        assert!(!none.economics_available);
    }

    struct Counting(Arc<AtomicUsize>);
    #[async_trait]
    impl WarmTransport for Counting {
        async fn send_warm(&self, _: CancellationToken) -> Result<WarmResult, String> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(WarmResult {
                provider: "anthropic".into(),
                model: "m".into(),
                usage: Usage::default(),
                ok: true,
            })
        }
    }

    fn warmer(
        mode: CacheWarmingMode,
        decide: Option<Decide>,
        records: Arc<Mutex<Vec<Option<String>>>>,
    ) -> CacheWarmer {
        CacheWarmer::new(
            Arc::new(move || mode),
            Arc::new(|| 200_000),
            decide,
            Arc::new(move |_, note| records.lock().push(note.map(str::to_string))),
        )
    }

    fn request(sent: &Arc<AtomicUsize>, model: CacheWarmModel) -> WarmRequest {
        WarmRequest {
            model,
            retention: CacheRetention::Short,
            reasoning: false,
            transport: Arc::new(Counting(sent.clone())),
            is_current: Arc::new(|| true),
        }
    }

    #[tokio::test]
    async fn start_schedules_and_status_reports_the_decision() {
        let sent = Arc::new(AtomicUsize::new(0));
        let w = warmer(CacheWarmingMode::Streaming, None, Default::default());
        assert_eq!(
            w.status().reason.as_deref(),
            Some("waiting for first request")
        );
        w.start(request(&sent, model()));
        let status = w.status();
        assert_eq!(status.state, WarmingState::Scheduled);
        assert_eq!(status.decision.unwrap().action, CacheWarmingAction::Warm);
        w.on_agent_settled();
        assert_eq!(w.status().reason.as_deref(), Some("agent run settled"));
        assert_eq!(sent.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn start_declines_unsafe_or_disabled_requests() {
        let sent = Arc::new(AtomicUsize::new(0));
        let off = warmer(CacheWarmingMode::Off, None, Default::default());
        off.start(request(&sent, model()));
        assert_eq!(
            off.status().reason.as_deref(),
            Some("cache warming disabled")
        );

        let w = warmer(CacheWarmingMode::Idle, None, Default::default());
        let mut no_ttl = model();
        no_ttl.short_ttl_secs = None;
        w.start(request(&sent, no_ttl));
        assert_eq!(
            w.status().reason.as_deref(),
            Some("cache lifetime unavailable")
        );
        let mut req = request(&sent, model());
        req.retention = CacheRetention::None;
        w.start(req);
        assert_eq!(
            w.status().reason.as_deref(),
            Some("request disabled prompt caching")
        );
    }

    #[tokio::test]
    async fn refresh_sends_records_and_reschedules() {
        let sent = Arc::new(AtomicUsize::new(0));
        let records = Arc::new(Mutex::new(Vec::new()));
        let w = warmer(CacheWarmingMode::Streaming, None, records.clone());
        w.start(request(&sent, model()));
        let id = w.shared.inner.lock().run.as_ref().unwrap().id;
        Arc::clone(&w.shared).refresh(id).await;
        assert_eq!(sent.load(Ordering::SeqCst), 1);
        assert_eq!(records.lock().len(), 1);
        assert_eq!(w.status().state, WarmingState::Scheduled);
    }

    #[tokio::test]
    async fn extension_can_stop_a_refresh_and_sees_the_event() {
        let sent = Arc::new(AtomicUsize::new(0));
        let seen = Arc::new(Mutex::new(None));
        let seen2 = seen.clone();
        let decide: Decide = Arc::new(move |event| {
            *seen2.lock() = Some(event);
            Box::pin(async { Some(CacheWarmingAction::Stop) })
        });
        let w = warmer(
            CacheWarmingMode::Streaming,
            Some(decide),
            Default::default(),
        );
        w.start(request(&sent, model()));
        let id = w.shared.inner.lock().run.as_ref().unwrap().id;
        Arc::clone(&w.shared).refresh(id).await;
        assert_eq!(sent.load(Ordering::SeqCst), 0);
        let status = w.status();
        assert_eq!(status.reason.as_deref(), Some("stopped by extension"));
        assert!(status.extension_override);
        match seen.lock().take().unwrap() {
            ExtensionEvent::CacheWarmingDecision { action, .. } => assert_eq!(action, "warm"),
            other => panic!("unexpected event {other:?}"),
        }
        assert!(format_cache_warming_status(&status, now_ms())
            .starts_with("Stopped (extension override"));
    }

    #[tokio::test]
    async fn a_stale_conversation_stops_warming() {
        let sent = Arc::new(AtomicUsize::new(0));
        let current = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let flag = current.clone();
        let mut req = request(&sent, model());
        req.is_current = Arc::new(move || flag.load(Ordering::SeqCst));
        let w = warmer(CacheWarmingMode::Streaming, None, Default::default());
        w.start(req);
        let id = w.shared.inner.lock().run.as_ref().unwrap().id;
        current.store(false, Ordering::SeqCst);
        Arc::clone(&w.shared).refresh(id).await;
        assert_eq!(sent.load(Ordering::SeqCst), 0);
        assert_eq!(
            w.status().reason.as_deref(),
            Some("conversation context changed")
        );
    }

    #[test]
    fn status_and_usage_text() {
        let d = evaluate_decision(&model(), 200_000, WarmingPhase::Streaming);
        let status = CacheWarmingStatus {
            state: WarmingState::Scheduled,
            reason: None,
            next_warm_at: Some(1_000_000 + 61_500),
            decision: Some(d),
            extension_override: false,
        };
        let text = format_cache_warming_status(&status, 1_000_000);
        assert!(
            text.starts_with(
                "Decision in 1m 2s (100% continuation probability while agent is running"
            ),
            "{text}"
        );
        assert!(text.ends_with("-> warm)"), "{text}");
        assert_eq!(
            format_cache_warming_usage(None, 0.0601),
            "Cache warmed: $0.0601"
        );
        assert_eq!(
            format_cache_warming_usage(Some("extension override"), 0.06),
            "Cache warmed (extension override): $0.060"
        );
        assert_eq!(
            format_cache_warming_status(&CacheWarmingStatus::inactive("x"), 0),
            "Inactive (x)"
        );
    }
}
