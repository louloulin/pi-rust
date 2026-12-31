//! Runtime risk telemetry + auto-fallback.
//!
//! Each extension gets a [`RuntimeRiskState`] that counts:
//!
//! - **hostcall_rate**: hostcalls per second (rolling window).
//! - **marshalling_fallback_count**: how often a value couldn't be
//!   serialised by the fast path and had to fall back to the slow
//!   `serde_json::Value` bridge.
//! - **runtime_error_count**: how often an extension call returned an
//!   exception.
//!
//! When any counter exceeds its threshold in
//! [`RuntimeRiskConfig`], the state flips to
//! [`RolloutPhase::Fallback`] and emits an
//! [`ExtensionRepairEvent::RiskThresholdBreached`] so the host can
//! pause the extension, downgrade its capability set, or surface the
//! incident to the operator.
//!
//! ## Port scope
//!
//! Simplified from `pi_agent_rust/src/extensions.rs`'s
//! `RuntimeRiskConfig` + `RolloutPhase` + telemetry:
//!
//! - Rolling window is a single coarse-grained bucket (no
//!   sub-bucketed percentile tracking).
//! - No shadow-mode / bandit policy.
//! - Repair event is a typed enum the host can convert to its own
//!   telemetry; we don't depend on the full extension-manager
//!   surface.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Where the extension is in the rollout lifecycle.
///
/// The progression is monotonic in normal operation: `Disabled →
/// Canary -> Ramp -> Full`. `Fallback` is a side-state entered when
/// thresholds are breached; from `Fallback`, the operator can lift
/// back to `Ramp` (or further).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default,
)]
pub enum RolloutPhase {
    /// Extension is not loaded.
    Disabled,
    /// Single test instance; failures degrade quickly.
    #[default]
    Canary,
    /// Multiple nodes / load observed.
    Ramp,
    /// Fully deployed.
    Full,
    /// Threshold breach — host should refuse hostcalls.
    Fallback,
}

impl RolloutPhase {
    /// Stable snake_case name used in config files and events.
    pub fn name(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::Canary => "canary",
            Self::Ramp => "ramp",
            Self::Full => "full",
            Self::Fallback => "fallback",
        }
    }

    /// True when the phase permits hostcalls.
    pub fn permits_hostcalls(self) -> bool {
        !matches!(self, Self::Disabled | Self::Fallback)
    }

    /// Phase for `name`, or `None` when the name is not recognised.
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "disabled" => Some(Self::Disabled),
            "canary" => Some(Self::Canary),
            "ramp" => Some(Self::Ramp),
            "full" => Some(Self::Full),
            "fallback" => Some(Self::Fallback),
            _ => None,
        }
    }
}

/// Conditions an automatic lift out of [`RolloutPhase::Fallback`] has
/// to meet.
///
/// Escalation out of `Fallback` is immediate — a breach stops hostcalls
/// on the call that caused it. Recovery is the part that needs two
/// conditions, because a single quiet window proves nothing: an
/// extension that sits just under its cap will produce exactly that
/// window by accident on its way back over.
///
/// Ported from pi_agent_rust's `EnforcementHysteresis`
/// (`extensions.rs:6017`), including the constants — `0.10` and `3` are
/// the values that shipped there, not numbers picked here.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct RuntimeRiskHysteresis {
    /// How far below its cap a metric has to sit before the clean streak
    /// starts counting. Expressed as a fraction of the cap, so it keeps
    /// its meaning when a cap is retuned: with `0.10`, an extension must
    /// come down to under 90% of `hostcalls_per_second_max` before its
    /// quiet window counts towards a lift.
    pub de_escalation_margin: f64,
    /// Consecutive qualifying windows required before the lift fires.
    /// This is the anti-flap guard: a burst that trips the cap and a
    /// burst that stays under it are one window apart, and a lift with no
    /// cooldown would put the extension straight back into the state it
    /// just left.
    pub cooldown_windows: u32,
}

impl Default for RuntimeRiskHysteresis {
    fn default() -> Self {
        Self {
            de_escalation_margin: 0.10,
            cooldown_windows: 3,
        }
    }
}

/// Thresholds for the auto-fallback trigger. Counters that exceed
/// their cap cause the state to flip to `Fallback`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RuntimeRiskConfig {
    /// When `false`, the risk layer records telemetry but never
    /// flips the phase.
    pub enabled: bool,
    /// Maximum sustained hostcall rate (calls/sec). The rolling
    /// window is `window` long; if the count in that window exceeds
    /// `hostcalls_per_second_max`, the state falls back.
    pub hostcalls_per_second_max: u32,
    /// Maximum marshalling fallbacks within `window`.
    pub marshalling_fallback_max: u32,
    /// Maximum runtime errors within `window`.
    pub runtime_error_max: u32,
    /// Window length used for the rolling counts.
    pub window: Duration,
    /// Gate on the automatic lift out of `Fallback`.
    pub hysteresis: RuntimeRiskHysteresis,
}

impl Default for RuntimeRiskConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            hostcalls_per_second_max: 1000,
            marshalling_fallback_max: 50,
            runtime_error_max: 25,
            window: Duration::from_secs(60),
            hysteresis: RuntimeRiskHysteresis::default(),
        }
    }
}

impl RuntimeRiskConfig {
    /// Permissive thresholds used when `--no-runtime-risk` is set on
    /// the CLI. Effectively turns the layer into a recording-only
    /// observer.
    pub fn permissive() -> Self {
        Self {
            enabled: false,
            hostcalls_per_second_max: u32::MAX,
            marshalling_fallback_max: u32::MAX,
            runtime_error_max: u32::MAX,
            window: Duration::from_secs(60),
            hysteresis: RuntimeRiskHysteresis::default(),
        }
    }
}

/// Counters tracked per extension.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeRiskCounters {
    /// Total hostcalls observed.
    pub hostcall_count: u64,
    /// Total marshalling fallbacks.
    pub marshalling_fallback_count: u64,
    /// Total runtime errors.
    pub runtime_error_count: u64,
    /// Hostcalls within the current window.
    pub hostcalls_in_window: u64,
    /// Marshalling fallbacks within the current window.
    pub marshalling_in_window: u64,
    /// Runtime errors within the current window.
    pub errors_in_window: u64,
    /// When the current rolling window started.
    #[serde(skip)]
    pub window_started_at: Option<Instant>,
}

/// Per-extension state. Cheap to clone (`Arc` inside).
#[derive(Debug, Clone)]
pub struct RuntimeRiskState {
    inner: Arc<RuntimeRiskStateInner>,
}

#[derive(Debug)]
struct RuntimeRiskStateInner {
    extension_id: String,
    config: Mutex<RuntimeRiskConfig>,
    counters: Mutex<RuntimeRiskCounters>,
    phase: Mutex<RolloutPhase>,
    /// Buffer of emitted repair events. Test-only; the production
    /// path forwards events into the host's telemetry channel.
    events: Mutex<Vec<ExtensionRepairEvent>>,
    /// Last breach reason (cleared when phase advances).
    last_breach: Mutex<Option<String>>,
    /// Consecutive windows that came in under every cap *and* under the
    /// hysteresis margin. Reset by any breach and by [`Self::lift_phase`].
    quiet_windows: Mutex<u32>,
    /// The phase held when the current `Fallback` was entered, so an
    /// automatic lift restores where the extension was rather than
    /// dropping it to the default. Without this, recovering a `Full`
    /// extension would quietly demote it to `Canary` and the operator
    /// would have to notice and fix it.
    pre_breach_phase: Mutex<RolloutPhase>,
}

/// Repair events emitted by the risk layer. The host listens for
/// these and decides whether to pause the extension, downgrade
/// capabilities, or surface the incident to the operator.
// `Eq` was dropped when `RuntimeRiskConfig` gained the hysteresis
// margin: an `f64` is not `Eq`, and the event carries a snapshot of the
// config. Comparing configs for equality is not something the runtime
// does, and `PartialEq` already covers it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ExtensionRepairEvent {
    /// Counter threshold breached — phase flipped to `Fallback`.
    RiskThresholdBreached {
        /// Extension whose counters tripped.
        extension_id: String,
        /// Human-readable explanation of the breach.
        reason: String,
        /// Counter snapshot at the moment of the breach.
        counters: RuntimeRiskCounters,
        /// Config that was in force when the threshold tripped.
        config: RuntimeRiskConfig,
    },
    /// Operator manually lifted the phase from `Fallback` back to
    /// `Ramp`.
    PhaseLifted {
        /// Extension whose phase was lifted.
        extension_id: String,
        /// Phase the operator moved the extension to.
        new_phase: RolloutPhase,
    },
}

impl RuntimeRiskState {
    /// Fresh state for `extension_id`, starting at `config`'s phase.
    pub fn new(extension_id: impl Into<String>, config: RuntimeRiskConfig) -> Self {
        Self {
            inner: Arc::new(RuntimeRiskStateInner {
                extension_id: extension_id.into(),
                config: Mutex::new(config),
                counters: Mutex::new(RuntimeRiskCounters::default()),
                phase: Mutex::new(RolloutPhase::Canary),
                events: Mutex::new(Vec::new()),
                last_breach: Mutex::new(None),
                quiet_windows: Mutex::new(0),
                pre_breach_phase: Mutex::new(RolloutPhase::Canary),
            }),
        }
    }

    /// Replace the active config. The current counters and phase are
    /// preserved; only the thresholds change.
    pub fn set_config(&self, config: RuntimeRiskConfig) {
        *self.inner.config.lock() = config;
    }

    /// Copy of the config in force.
    pub fn config(&self) -> RuntimeRiskConfig {
        self.inner.config.lock().clone()
    }

    /// Current rollout phase for this extension.
    pub fn phase(&self) -> RolloutPhase {
        *self.inner.phase.lock()
    }

    /// Snapshot of the counters driving the phase machine.
    pub fn counters(&self) -> RuntimeRiskCounters {
        self.inner.counters.lock().clone()
    }

    /// Record a hostcall. Returns the resulting phase.
    pub fn record_hostcall(&self) -> RolloutPhase {
        self.record(|c, _now| {
            c.hostcall_count = c.hostcall_count.saturating_add(1);
            c.hostcalls_in_window = c.hostcalls_in_window.saturating_add(1);
        })
    }

    /// Record a marshalling fallback. Returns the resulting phase.
    pub fn record_marshalling_fallback(&self) -> RolloutPhase {
        self.record(|c, _now| {
            c.marshalling_fallback_count = c.marshalling_fallback_count.saturating_add(1);
            c.marshalling_in_window = c.marshalling_in_window.saturating_add(1);
        })
    }

    /// Record a runtime error. Returns the resulting phase.
    pub fn record_runtime_error(&self) -> RolloutPhase {
        self.record(|c, _now| {
            c.runtime_error_count = c.runtime_error_count.saturating_add(1);
            c.errors_in_window = c.errors_in_window.saturating_add(1);
        })
    }

    /// Lift the phase. Used by the operator to recover from
    /// `Fallback` without restarting the extension.
    ///
    /// This is no longer the only way out of `Fallback` — a quiet streak
    /// lifts on its own (see [`RuntimeRiskHysteresis`]). It stays
    /// because an operator who knows an extension is fixed should not
    /// have to wait out `cooldown_windows`.
    pub fn lift_phase(&self, new_phase: RolloutPhase) {
        // Read the phase and release before touching anything else.
        // `record` holds the counters guard while it takes the phase
        // guard, so nesting them the other way round here would be a
        // lock-order inversion an operator lift could hit against an
        // in-flight hostcall.
        let previous = *self.inner.phase.lock();
        *self.inner.pre_breach_phase.lock() = new_phase;
        let recovered = previous == RolloutPhase::Fallback && new_phase != RolloutPhase::Fallback;
        if recovered {
            *self.inner.last_breach.lock() = None;
            *self.inner.quiet_windows.lock() = 0;
            // Reset window counts — the breach is over.
            let mut counters = self.inner.counters.lock();
            counters.hostcalls_in_window = 0;
            counters.marshalling_in_window = 0;
            counters.errors_in_window = 0;
            counters.window_started_at = Some(Instant::now());
        }
        *self.inner.phase.lock() = new_phase;
        if recovered {
            self.inner
                .events
                .lock()
                .push(ExtensionRepairEvent::PhaseLifted {
                    extension_id: self.extension_id().to_string(),
                    new_phase,
                });
        }
    }

    /// Last breach reason (if any). Cleared on `lift_phase`.
    pub fn last_breach(&self) -> Option<String> {
        self.inner.last_breach.lock().clone()
    }

    /// Drain the repair event buffer. Production forwards each
    /// event into the host's telemetry channel; tests inspect the
    /// buffer directly via `take_events`.
    pub fn take_events(&self) -> Vec<ExtensionRepairEvent> {
        std::mem::take(&mut *self.inner.events.lock())
    }

    /// `true` when the current phase allows the extension to keep
    /// making hostcalls.
    pub fn permits_hostcalls(&self) -> bool {
        self.phase().permits_hostcalls()
    }

    fn record<F>(&self, mut apply: F) -> RolloutPhase
    where
        F: FnMut(&mut RuntimeRiskCounters, Instant),
    {
        let config = self.inner.config.lock().clone();
        let mut counters = self.inner.counters.lock();
        // Rotate the rolling window if it has expired. The counters
        // about to be zeroed are a window that has *finished*, and they
        // are the ones the hysteresis decision is made against: a burst
        // inside one window walks the rate up through every value in
        // between, so judging on the running total would bank a lift
        // while the extension is still on its way to the cap.
        let now = Instant::now();
        let should_rotate = counters
            .window_started_at
            .map(|start| now.duration_since(start) >= config.window)
            .unwrap_or(true);
        let mut closed_window = None;
        if should_rotate {
            if counters.window_started_at.is_some() {
                closed_window = Some(counters.clone());
            }
            counters.hostcalls_in_window = 0;
            counters.marshalling_in_window = 0;
            counters.errors_in_window = 0;
            counters.window_started_at = Some(now);
        }
        apply(&mut counters, now);
        // Check thresholds. `enabled` is checked last so we always
        // record the count even when the layer is in passive mode.
        if !config.enabled {
            return *self.inner.phase.lock();
        }
        let window_secs = config.window.as_secs_f64().max(0.001);
        let hostcall_rate = counters.hostcalls_in_window as f64 / window_secs;
        let breach = if hostcall_rate > config.hostcalls_per_second_max as f64 {
            Some(format!(
                "hostcall rate {:.1}/s exceeded cap {}/s",
                hostcall_rate, config.hostcalls_per_second_max
            ))
        } else if counters.marshalling_in_window > config.marshalling_fallback_max as u64 {
            Some(format!(
                "marshalling fallbacks {} exceeded cap {}",
                counters.marshalling_in_window, config.marshalling_fallback_max
            ))
        } else if counters.errors_in_window > config.runtime_error_max as u64 {
            Some(format!(
                "runtime errors {} exceeded cap {}",
                counters.errors_in_window, config.runtime_error_max
            ))
        } else {
            None
        };
        if let Some(reason) = breach {
            let mut phase = self.inner.phase.lock();
            if *phase != RolloutPhase::Fallback {
                *self.inner.pre_breach_phase.lock() = *phase;
                *phase = RolloutPhase::Fallback;
                *self.inner.last_breach.lock() = Some(reason.clone());
                // No streak reset here. A window that breached is by
                // definition not quiet, so the judgement on the closed
                // window below clears the streak anyway — and a breach
                // that arrives mid-window always gets followed by that
                // judgement when the window closes.
                self.inner
                    .events
                    .lock()
                    .push(ExtensionRepairEvent::RiskThresholdBreached {
                        extension_id: self.extension_id().to_string(),
                        reason,
                        counters: counters.clone(),
                        config,
                    });
            }
        } else if *self.inner.phase.lock() == RolloutPhase::Fallback {
            // Only a window that actually closed can be judged, and only
            // against its own final tallies. A window that merely avoided
            // a breach is what an extension sitting on its cap produces,
            // so it resets the streak rather than extending it.
            match closed_window {
                Some(done) if Self::window_is_quiet(&done, &config) => {
                    let mut quiet = self.inner.quiet_windows.lock();
                    *quiet = quiet.saturating_add(1);
                    let reached = *quiet >= config.hysteresis.cooldown_windows;
                    drop(quiet);
                    if reached {
                        let target = *self.inner.pre_breach_phase.lock();
                        drop(counters);
                        self.lift_phase(target);
                    }
                }
                // A window closed and did not qualify.
                Some(_) => *self.inner.quiet_windows.lock() = 0,
                // No window closed. A call that lands mid-window has
                // nothing to say about the streak — clearing it here
                // would wipe the credit the call that rotated just
                // banked, since the two are usually the same burst.
                None => {}
            }
        }
        *self.inner.phase.lock()
    }

    /// True when every metric in the window sits under its cap by more
    /// than the configured margin.
    ///
    /// The hostcall cap is a *rate* and the other two are counts, so
    /// each is compared against its own scale — comparing a per-second
    /// rate against a per-window count would make one of the two
    /// conditions unreachable.
    fn window_is_quiet(counters: &RuntimeRiskCounters, config: &RuntimeRiskConfig) -> bool {
        let margin = config.hysteresis.de_escalation_margin.clamp(0.0, 1.0);
        let window_secs = config.window.as_secs_f64().max(0.001);
        let rate = counters.hostcalls_in_window as f64 / window_secs;
        let rate_cap = config.hostcalls_per_second_max as f64;
        let marshalling_cap = config.marshalling_fallback_max as f64;
        let error_cap = config.runtime_error_max as f64;
        rate < rate_cap * (1.0 - margin)
            && (counters.marshalling_in_window as f64) < marshalling_cap * (1.0 - margin)
            && (counters.errors_in_window as f64) < error_cap * (1.0 - margin)
    }

    fn extension_id(&self) -> &str {
        &self.inner.extension_id
    }
}

/// Bookkeeping for many extensions. One per host.
#[derive(Debug, Clone, Default)]
pub struct RuntimeRiskRegistry {
    inner: Arc<Mutex<HashMap<String, RuntimeRiskState>>>,
}

impl RuntimeRiskRegistry {
    /// Registry with no tracked extensions.
    pub fn new() -> Self {
        Self::default()
    }

    /// Get or create the state for `extension_id`. Always returns a
    /// state; the caller decides whether to configure it further.
    pub fn state_for(&self, extension_id: &str, config: RuntimeRiskConfig) -> RuntimeRiskState {
        let mut map = self.inner.lock();
        if let Some(state) = map.get(extension_id) {
            return state.clone();
        }
        let state = RuntimeRiskState::new(extension_id, config);
        map.insert(extension_id.to_string(), state.clone());
        state
    }
}

#[derive(Debug, Error)]
/// Every way the runtime risk layer can refuse an operation.
pub enum RuntimeRiskError {
    #[error("runtime risk layer disabled but record_* still called")]
    /// A `record_*` call arrived while the layer is disabled.
    Disabled,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(cfg: RuntimeRiskConfig) -> RuntimeRiskState {
        RuntimeRiskState::new("test-ext", cfg)
    }

    fn strict_config() -> RuntimeRiskConfig {
        RuntimeRiskConfig {
            enabled: true,
            hostcalls_per_second_max: 5,
            marshalling_fallback_max: 2,
            runtime_error_max: 1,
            window: Duration::from_secs(60),
            hysteresis: RuntimeRiskHysteresis::default(),
        }
    }

    #[test]
    fn phase_starts_at_canary_by_default() {
        let s = state(RuntimeRiskConfig::default());
        assert_eq!(s.phase(), RolloutPhase::Canary);
    }

    #[test]
    fn phase_canary_permits_hostcalls() {
        let s = state(RuntimeRiskConfig::default());
        assert!(s.permits_hostcalls());
    }

    #[test]
    fn phase_disabled_does_not_permit_hostcalls() {
        let s = state(RuntimeRiskConfig::default());
        s.lift_phase(RolloutPhase::Disabled);
        assert!(!s.permits_hostcalls());
    }

    #[test]
    fn hostcall_rate_breach_triggers_fallback() {
        let s = state(strict_config());
        // Fire 6 hostcalls in tight succession; the rolling window
        // is 60s, so the rate is 6/60 = 0.1/s. Wait — that doesn't
        // breach the cap of 5/s. The window counters only reset on
        // rotation. To trigger breach under the cap of 5/s within a
        // 60s window, we'd need > 300 calls. Reduce the window for
        // the test.
        let cfg = RuntimeRiskConfig {
            enabled: true,
            hostcalls_per_second_max: 5,
            marshalling_fallback_max: 2,
            runtime_error_max: 1,
            window: Duration::from_millis(100),
            hysteresis: RuntimeRiskHysteresis::default(),
        };
        s.set_config(cfg);
        for _ in 0..10 {
            s.record_hostcall();
        }
        assert_eq!(s.phase(), RolloutPhase::Fallback);
        assert!(s.last_breach().unwrap().contains("hostcall rate"));
    }

    #[test]
    fn marshalling_fallback_breach_triggers_fallback() {
        let cfg = RuntimeRiskConfig {
            enabled: true,
            hostcalls_per_second_max: 1_000_000,
            marshalling_fallback_max: 2,
            runtime_error_max: 1_000_000,
            window: Duration::from_millis(100),
            hysteresis: RuntimeRiskHysteresis::default(),
        };
        let s = state(cfg);
        s.record_marshalling_fallback();
        s.record_marshalling_fallback();
        s.record_marshalling_fallback();
        assert_eq!(s.phase(), RolloutPhase::Fallback);
        assert!(s.last_breach().unwrap().contains("marshalling"));
    }

    #[test]
    fn runtime_error_breach_triggers_fallback() {
        let cfg = RuntimeRiskConfig {
            enabled: true,
            hostcalls_per_second_max: 1_000_000,
            marshalling_fallback_max: 1_000_000,
            runtime_error_max: 1,
            window: Duration::from_millis(100),
            hysteresis: RuntimeRiskHysteresis::default(),
        };
        let s = state(cfg);
        s.record_runtime_error();
        s.record_runtime_error();
        assert_eq!(s.phase(), RolloutPhase::Fallback);
        assert!(s.last_breach().unwrap().contains("runtime errors"));
    }

    #[test]
    fn disabled_config_does_not_flip_phase() {
        let cfg = RuntimeRiskConfig {
            enabled: false,
            ..strict_config()
        };
        let s = state(cfg);
        for _ in 0..10 {
            s.record_hostcall();
            s.record_runtime_error();
        }
        assert_ne!(s.phase(), RolloutPhase::Fallback);
    }

    #[test]
    fn lift_phase_resets_window_counters() {
        let cfg = RuntimeRiskConfig {
            enabled: true,
            hostcalls_per_second_max: 1_000_000,
            marshalling_fallback_max: 1,
            runtime_error_max: 1_000_000,
            window: Duration::from_millis(100),
            hysteresis: RuntimeRiskHysteresis::default(),
        };
        let s = state(cfg);
        s.record_marshalling_fallback();
        s.record_marshalling_fallback();
        assert_eq!(s.phase(), RolloutPhase::Fallback);
        s.lift_phase(RolloutPhase::Ramp);
        assert_eq!(s.phase(), RolloutPhase::Ramp);
        assert!(s.last_breach().is_none());
        // Window reset: marshalling count back to zero.
        let c = s.counters();
        assert_eq!(c.marshalling_in_window, 0);
    }

    #[test]
    fn emits_repair_event_on_first_breach() {
        let cfg = RuntimeRiskConfig {
            enabled: true,
            hostcalls_per_second_max: 1_000_000,
            marshalling_fallback_max: 0,
            runtime_error_max: 1_000_000,
            window: Duration::from_millis(100),
            hysteresis: RuntimeRiskHysteresis::default(),
        };
        let s = state(cfg);
        s.record_marshalling_fallback();
        let events = s.take_events();
        assert_eq!(events.len(), 1);
        assert!(matches!(
            events[0],
            ExtensionRepairEvent::RiskThresholdBreached { ref extension_id, .. }
                if extension_id == "test-ext"
        ));
    }

    #[test]
    fn does_not_emit_second_event_when_already_fallback() {
        let cfg = RuntimeRiskConfig {
            enabled: true,
            hostcalls_per_second_max: 1_000_000,
            marshalling_fallback_max: 0,
            runtime_error_max: 1_000_000,
            window: Duration::from_millis(100),
            hysteresis: RuntimeRiskHysteresis::default(),
        };
        let s = state(cfg);
        s.record_marshalling_fallback();
        s.record_marshalling_fallback();
        s.record_marshalling_fallback();
        let events = s.take_events();
        assert_eq!(
            events.len(),
            1,
            "second breach should not re-emit: {:?}",
            events
        );
    }

    #[test]
    fn phase_lift_event_emitted_on_recovery() {
        let cfg = RuntimeRiskConfig {
            enabled: true,
            hostcalls_per_second_max: 1_000_000,
            marshalling_fallback_max: 0,
            runtime_error_max: 1_000_000,
            window: Duration::from_millis(100),
            hysteresis: RuntimeRiskHysteresis::default(),
        };
        let s = state(cfg);
        s.record_marshalling_fallback();
        // Drain the breach event.
        let _ = s.take_events();
        s.lift_phase(RolloutPhase::Ramp);
        let events = s.take_events();
        assert!(matches!(
            events[0],
            ExtensionRepairEvent::PhaseLifted {
                new_phase: RolloutPhase::Ramp,
                ..
            }
        ));
    }

    #[test]
    fn registry_returns_same_state_per_id() {
        let reg = RuntimeRiskRegistry::new();
        let s1 = reg.state_for("ext-a", RuntimeRiskConfig::default());
        let s2 = reg.state_for("ext-a", RuntimeRiskConfig::default());
        assert!(std::sync::Arc::ptr_eq(&s1.inner, &s2.inner));
    }

    #[test]
    fn registry_creates_separate_instances_for_distinct_ids() {
        let reg = RuntimeRiskRegistry::new();
        let s1 = reg.state_for("ext-a", RuntimeRiskConfig::default());
        let s2 = reg.state_for("ext-b", RuntimeRiskConfig::default());
        assert!(!std::sync::Arc::ptr_eq(&s1.inner, &s2.inner));
    }

    #[test]
    fn rollout_phase_name_round_trips() {
        for phase in [
            RolloutPhase::Disabled,
            RolloutPhase::Canary,
            RolloutPhase::Ramp,
            RolloutPhase::Full,
            RolloutPhase::Fallback,
        ] {
            assert_eq!(RolloutPhase::from_name(phase.name()), Some(phase));
        }
        assert_eq!(RolloutPhase::from_name("unknown"), None);
    }

    #[test]
    fn counters_accumulate_totals() {
        let s = state(RuntimeRiskConfig::permissive());
        for _ in 0..5 {
            s.record_hostcall();
        }
        s.record_marshalling_fallback();
        s.record_runtime_error();
        let c = s.counters();
        assert_eq!(c.hostcall_count, 5);
        assert_eq!(c.marshalling_fallback_count, 1);
        assert_eq!(c.runtime_error_count, 1);
    }

    // --- hysteresis ---------------------------------------------------
    //
    // The window is driven by real time, so these tests sleep between
    // windows rather than poking the clock. Over a 250 ms window each
    // hostcall is worth 4/s, against a 25/s cap whose 10% margin puts
    // the quiet floor at 22.5/s. That leaves three distinct positions to
    // test, which is the point — a window landing *exactly* on the cap
    // would be excluded by a strict `<` with or without the margin, and
    // would prove nothing about it:
    //
    //   1 call  =  4.0/s   comfortably quiet
    //   6 calls = 24.0/s   under the cap, over the margin  <- the case
    //   7 calls = 28.0/s   over the cap, trips immediately
    //
    // The window is 250 ms rather than something tighter so the seven-
    // call bursts cannot straddle a rotation under parallel load; a
    // rotation mid-burst silently turns the burst into a quiet window,
    // which is a test flake, not a finding.
    const HYSTERESIS_WINDOW: Duration = Duration::from_millis(250);
    const QUIET_SLEEP: Duration = Duration::from_millis(350);
    const CALLS_JUST_UNDER_THE_CAP: usize = 6;
    const CALLS_OVER_THE_CAP: usize = 7;

    fn hysteresis_config() -> RuntimeRiskConfig {
        RuntimeRiskConfig {
            enabled: true,
            hostcalls_per_second_max: 25,
            marshalling_fallback_max: 1_000_000,
            runtime_error_max: 1_000_000,
            window: HYSTERESIS_WINDOW,
            hysteresis: RuntimeRiskHysteresis::default(),
        }
    }

    /// Drive a fresh state into `Fallback` and hand it back ready for a
    /// quiet streak.
    fn tripped() -> RuntimeRiskState {
        let s = state(hysteresis_config());
        for _ in 0..CALLS_OVER_THE_CAP {
            s.record_hostcall();
        }
        assert_eq!(
            s.phase(),
            RolloutPhase::Fallback,
            "setup: 28/s over a 25/s cap should trip immediately"
        );
        s
    }

    /// One step of window rotation. Sleeps past the window, then records
    /// a single runtime error, which closes the previous window at 4/s —
    /// under the 22.5/s a 10% margin demands.
    ///
    /// The *first* call after a trip does not count towards the streak:
    /// it is the one that closes the breaching window, and a breaching
    /// window cannot be the first qualifying one.
    fn quiet_window(s: &RuntimeRiskState) -> RolloutPhase {
        std::thread::sleep(QUIET_SLEEP);
        s.record_runtime_error()
    }

    /// `quiet_window` calls needed after a fresh trip, the first of
    /// which only closes the breaching window.
    const WINDOWS_AFTER_A_TRIP: usize = 4;

    #[test]
    fn hysteresis_defaults_match_the_reference_state_machine() {
        let h = RuntimeRiskHysteresis::default();
        assert_eq!(h.de_escalation_margin, 0.10);
        assert_eq!(h.cooldown_windows, 3);
    }

    #[test]
    fn a_quiet_streak_lifts_the_phase_without_an_operator() {
        let s = tripped();
        let _ = s.take_events();
        assert!(!s.permits_hostcalls(), "a tripped state refuses hostcalls");

        for _ in 0..WINDOWS_AFTER_A_TRIP {
            quiet_window(&s);
        }

        assert_eq!(
            s.phase(),
            RolloutPhase::Canary,
            "three consecutive qualifying windows should lift on their own"
        );
        assert!(s.last_breach().is_none());
        assert!(s.permits_hostcalls(), "the lift is what re-opens hostcalls");
        assert!(matches!(
            s.take_events().last(),
            Some(ExtensionRepairEvent::PhaseLifted {
                new_phase: RolloutPhase::Canary,
                ..
            })
        ));
    }

    #[test]
    fn a_single_quiet_window_does_not_lift_the_phase() {
        let s = tripped();
        for _ in 0..(WINDOWS_AFTER_A_TRIP - 1) {
            quiet_window(&s);
        }
        assert_eq!(
            s.phase(),
            RolloutPhase::Fallback,
            "one short of the three required windows must not lift"
        );
        assert!(!s.permits_hostcalls());
    }

    #[test]
    fn a_window_just_under_the_cap_does_not_count_as_quiet() {
        let s = tripped();
        for _ in 0..5 {
            std::thread::sleep(QUIET_SLEEP);
            // Six calls is 24/s: under the 25/s cap, so no new breach,
            // and over the 22.5/s the margin demands, so not a quiet
            // window either. This is the anti-flap case the margin
            // exists for — an extension running hard at its limit must
            // not be handed back its hostcalls, and must not be able to
            // bank a lift just by staying under the cap.
            for _ in 0..CALLS_JUST_UNDER_THE_CAP {
                s.record_hostcall();
            }
            assert_eq!(
                s.phase(),
                RolloutPhase::Fallback,
                "a window over the margin but under the cap is neither a \
                 breach nor a lift"
            );
        }
    }

    #[test]
    fn a_breach_during_the_cooldown_restarts_the_streak() {
        let s = tripped();
        // Bank two qualifying windows — one short of the three needed.
        for _ in 0..(WINDOWS_AFTER_A_TRIP - 2) {
            quiet_window(&s);
        }
        assert_eq!(s.phase(), RolloutPhase::Fallback);

        for _ in 0..CALLS_OVER_THE_CAP {
            s.record_hostcall();
        }
        assert_eq!(s.phase(), RolloutPhase::Fallback, "still tripped");

        // One window closes the burst; the next two would complete a
        // streak of three if the banked windows had survived the breach.
        for _ in 0..3 {
            quiet_window(&s);
        }
        assert_eq!(
            s.phase(),
            RolloutPhase::Fallback,
            "a breach mid-cooldown should reset the streak, not add to it"
        );
    }

    #[test]
    fn an_operator_lift_picks_where_a_later_automatic_lift_returns_to() {
        let s = tripped();
        s.lift_phase(RolloutPhase::Ramp);
        assert_eq!(s.phase(), RolloutPhase::Ramp);

        for _ in 0..CALLS_OVER_THE_CAP {
            s.record_hostcall();
        }
        assert_eq!(s.phase(), RolloutPhase::Fallback);

        for _ in 0..WINDOWS_AFTER_A_TRIP {
            quiet_window(&s);
        }
        assert_eq!(
            s.phase(),
            RolloutPhase::Ramp,
            "recovery should return to the phase in force when the breach \
             happened, not demote an operator's Ramp back to Canary"
        );
    }

    #[test]
    fn the_permissive_configuration_never_trips_or_recovers() {
        let s = state(RuntimeRiskConfig::permissive());
        for _ in 0..4 {
            s.record_runtime_error();
        }
        assert_eq!(s.phase(), RolloutPhase::Canary);
        for _ in 0..5 {
            std::thread::sleep(QUIET_SLEEP);
            s.record_hostcall();
        }
        assert_eq!(
            s.phase(),
            RolloutPhase::Canary,
            "a disabled layer stays out of the state machine entirely"
        );
    }
}
