//! Extension popularity tracking.
//!
//! Mirrors `pi_agent_rust::extension_popularity`. Maintains a
//! process-local sliding-window count of "signals" per extension
//! (load, invocation, error) and exposes a normalised score in
//! `[0.0, 1.0]` for the scoring layer.
//!
//! Signals come from [`PopularitySignal`]. The window is a fixed-size
//! ring of recent observations — old signals fall off naturally and
//! no periodic flush is required.
//!
//! The default ceiling (`max_signal_count = 1024`) keeps memory
//! bounded for hosts that load thousands of extensions.

use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// An observation about an extension's real-world usage.
pub enum PopularitySignal {
    /// The extension was loaded into a session.
    Load,
    /// A tool, command, or handler on the extension ran.
    Invoke,
    /// The extension failed; drives the score down.
    Error,
}

impl PopularitySignal {
    /// How much this signal moves the score.
    pub fn weight(self) -> f64 {
        match self {
            // Successful invocations count more than loads; errors
            // count negatively so a flaky extension's score decays.
            PopularitySignal::Load => 1.0,
            PopularitySignal::Invoke => 2.0,
            PopularitySignal::Error => -3.0,
        }
    }
}

#[derive(Debug, Clone)]
/// Bounded per-extension window of recent signal weights.
pub struct PopularityTracker {
    max_signal_count: usize,
    signals: HashMap<String, Vec<f64>>,
}

impl Default for PopularityTracker {
    fn default() -> Self {
        Self::with_capacity(1024)
    }
}

impl PopularityTracker {
    /// A tracker retaining at most `max_signal_count` signals per extension.
    ///     ///
    ///     /// Zero is raised to one: an extension must always have room for
    ///     /// its most recent observation, or `record` would erase it as fast
    ///     /// as it was written.
    pub fn with_capacity(max_signal_count: usize) -> Self {
        Self {
            // Floor at 1 so we always retain at least the most-recent
            // signal. Callers asking for 0 effectively opt out of
            // tracking (every record evicts itself).
            max_signal_count: max_signal_count.max(1),
            signals: HashMap::new(),
        }
    }

    /// Fold one observation in, evicting the oldest if the window is full.
    pub fn record(&mut self, ext_id: &str, signal: PopularitySignal) {
        let bucket = self.signals.entry(ext_id.to_string()).or_default();
        bucket.push(signal.weight());
        while bucket.len() > self.max_signal_count {
            bucket.remove(0);
        }
    }

    /// Normalised score in `[0, 1]`. Unknown extensions score `0.0`.
    pub fn score(&self, ext_id: &str) -> f64 {
        let bucket = match self.signals.get(ext_id) {
            Some(b) => b,
            None => return 0.0,
        };
        if bucket.is_empty() {
            return 0.0;
        }
        let sum: f64 = bucket.iter().sum();
        // Clamp into [0, 1]. Negative totals (very flaky) drop to 0;
        // large positive totals saturate at 1.
        (sum / 16.0).clamp(0.0, 1.0)
    }

    /// Scores for every extension seen so far.
    pub fn snapshot(&self) -> HashMap<String, f64> {
        self.signals
            .keys()
            .map(|k| (k.clone(), self.score(k)))
            .collect()
    }

    /// Drop all recorded signals.
    pub fn clear(&mut self) {
        self.signals.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn score_zero_without_signals() {
        let t = PopularityTracker::default();
        assert_eq!(t.score("any"), 0.0);
    }

    #[test]
    fn invokes_increase_score() {
        let mut t = PopularityTracker::default();
        t.record("a", PopularitySignal::Load);
        t.record("a", PopularitySignal::Invoke);
        assert!(t.score("a") > t.score("b"));
    }

    #[test]
    fn errors_decrease_score() {
        let mut t = PopularityTracker::default();
        t.record("flaky", PopularitySignal::Load);
        t.record("flaky", PopularitySignal::Invoke);
        t.record("flaky", PopularitySignal::Error);
        t.record("flaky", PopularitySignal::Error);
        let s = t.score("flaky");
        assert!(s < 0.3, "score={s}");
    }

    #[test]
    fn ring_is_bounded() {
        let mut t = PopularityTracker::with_capacity(4);
        for _ in 0..10 {
            t.record("a", PopularitySignal::Invoke);
        }
        // The ring should have exactly 4 entries (2.0 * 4 = 8.0 / 16 = 0.5).
        let s = t.score("a");
        assert!((s - 0.5).abs() < 0.01, "score={s}");
    }

    #[test]
    fn snapshot_returns_all_tracked() {
        let mut t = PopularityTracker::default();
        t.record("a", PopularitySignal::Load);
        t.record("b", PopularitySignal::Load);
        let snap = t.snapshot();
        assert_eq!(snap.len(), 2);
    }
}
