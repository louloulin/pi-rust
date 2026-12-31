//! Terminal progress indicator (OSC 9;4), the port of upstream's
//! `Terminal.setProgress` (`packages/tui/src/terminal.ts:587-601`).
//!
//! Upstream writes `ESC ] 9 ; 4 ; 3 BEL` (indeterminate progress) when the
//! agent starts working and repeats it every second as a keepalive (some
//! terminals drop the indicator after a few seconds of silence), then writes
//! `ESC ] 9 ; 4 ; 0 BEL` to clear it. The interactive mode only does this
//! when `terminal.showTerminalProgress` is on.
//!
//! `pi-tui` never touches stdout: [`TerminalProgress`] is a small state
//! machine the App ticks with "should progress be shown now" and the driver
//! writes whatever sequence comes back, outside the frame buffer.

use std::time::{Duration, Instant};

/// OSC 9;4;3 - indeterminate progress.
pub const PROGRESS_ACTIVE_SEQUENCE: &str = "\u{1b}]9;4;3\u{7}";

/// OSC 9;4;0 - clear progress.
pub const PROGRESS_CLEAR_SEQUENCE: &str = "\u{1b}]9;4;0\u{7}";

/// Keepalive period (`TERMINAL_PROGRESS_KEEPALIVE_MS`).
pub const PROGRESS_KEEPALIVE: Duration = Duration::from_millis(1000);

/// Emits the OSC 9;4 sequences for a wanted on/off state.
#[derive(Debug, Clone, Default)]
pub struct TerminalProgress {
    last_active_write: Option<Instant>,
}

impl TerminalProgress {
    /// Advance the state machine. Returns the sequence to write now, if any.
    ///
    /// * wanted and not yet shown: the active sequence;
    /// * wanted and shown more than [`PROGRESS_KEEPALIVE`] ago: the active
    ///   sequence again;
    /// * not wanted but shown: the clear sequence;
    /// * otherwise nothing.
    pub fn tick(&mut self, wanted: bool, now: Instant) -> Option<&'static str> {
        match (wanted, self.last_active_write) {
            (true, None) => {
                self.last_active_write = Some(now);
                Some(PROGRESS_ACTIVE_SEQUENCE)
            }
            (true, Some(last)) if now.saturating_duration_since(last) >= PROGRESS_KEEPALIVE => {
                self.last_active_write = Some(now);
                Some(PROGRESS_ACTIVE_SEQUENCE)
            }
            (true, Some(_)) => None,
            (false, Some(_)) => {
                self.last_active_write = None;
                Some(PROGRESS_CLEAR_SEQUENCE)
            }
            (false, None) => None,
        }
    }

    /// Whether the indicator is currently shown.
    pub fn is_active(&self) -> bool {
        self.last_active_write.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn starts_keeps_alive_and_clears() {
        let mut progress = TerminalProgress::default();
        let t0 = Instant::now();
        assert_eq!(progress.tick(false, t0), None);
        assert_eq!(progress.tick(true, t0), Some(PROGRESS_ACTIVE_SEQUENCE));
        assert_eq!(progress.tick(true, t0 + Duration::from_millis(500)), None);
        assert_eq!(
            progress.tick(true, t0 + Duration::from_millis(1000)),
            Some(PROGRESS_ACTIVE_SEQUENCE)
        );
        assert_eq!(
            progress.tick(false, t0 + Duration::from_millis(1100)),
            Some(PROGRESS_CLEAR_SEQUENCE)
        );
        assert!(!progress.is_active());
        assert_eq!(progress.tick(false, t0 + Duration::from_millis(1200)), None);
    }
}
