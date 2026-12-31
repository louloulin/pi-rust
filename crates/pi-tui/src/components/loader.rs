//! Busy / loading indicator — the frame table behind the footer spinner.
//!
//! Ported from upstream's `Loader` (`packages/tui/src/components/loader.ts`)
//! and Martty's App-level spinner (`src/app.rs` `SPINNER` / `spinner_idx` /
//! `spinner()` / `tick()`), which the Rust port follows: one shared frame
//! table, a `usize` cursor, and an `advance()` the render loop calls on its
//! existing tick. There is deliberately no timer, task or thread in here —
//! the caller already has a 50 ms poll beat (see [`crate::App`] and the
//! interactive driver), so the indicator reuses it instead of building a
//! second clock.
//!
//! The frame glyphs and the interval are byte-for-byte the upstream default
//! (`DEFAULT_FRAMES` / `DEFAULT_INTERVAL_MS`), so a user coming from the TS
//! CLI sees the same animation.

use std::time::Duration;

/// Braille spinner frames — upstream `DEFAULT_FRAMES`
/// (`packages/tui/src/components/loader.ts:6-16`), identical to Martty's
/// `pub const SPINNER: [char; 10]` (`src/app.rs`).
pub const SPINNER_FRAMES: [char; 10] = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];

/// Milliseconds a frame stays on screen — upstream `DEFAULT_INTERVAL_MS`.
///
/// The App advances the cursor at most once per interval, so a driver that
/// polls faster than this (crossterm wakes on every key press) still animates
/// at the upstream rate.
pub const SPINNER_INTERVAL_MS: u64 = 80;

/// A cursor into the frame table.
///
/// Upstream's `Loader` reads its frame table and interval from
/// `setIndicator(options)` (`interactive-mode.ts:2164-2170`, the shape
/// `ctx.ui.setWorkingIndicator` hands over), so the table is owned state
/// rather than a constant here. The default is the built-in one; an
/// extension replaces it for the life of the session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Spinner {
    index: usize,
    /// The active frame table. Empty means **hidden** — upstream's
    /// `frames: []`, the documented way to switch the indicator off
    /// (`types.ts:119`).
    frames: Vec<char>,
    /// How long a frame stays on screen, in milliseconds.
    interval_ms: u64,
}

impl Default for Spinner {
    fn default() -> Self {
        Self {
            index: 0,
            frames: SPINNER_FRAMES.to_vec(),
            interval_ms: SPINNER_INTERVAL_MS,
        }
    }
}

impl Spinner {
    /// A spinner sitting on the first frame of the default table.
    pub fn new() -> Self {
        Self::default()
    }

    /// The current cursor position, wrapped into the active table.
    pub fn index(&self) -> usize {
        self.index % self.frames.len().max(1)
    }

    /// Replace the frame table — upstream's `setIndicator({frames})`.
    ///
    /// An empty array hides the indicator (see [`Self::is_hidden`]); a
    /// one-frame table is a static glyph, which is what an extension
    /// animating its own progress wants. The cursor resets, because an
    /// index into the old table means nothing in the new one.
    pub fn set_frames(&mut self, frames: Vec<char>) {
        self.frames = frames;
        self.index = 0;
    }

    /// Restore the built-in frame table and interval.
    pub fn reset_frames(&mut self) {
        self.frames = SPINNER_FRAMES.to_vec();
        self.interval_ms = SPINNER_INTERVAL_MS;
        self.index = 0;
    }

    /// Replace the frame interval — upstream's
    /// `setIndicator({intervalMs})`.
    ///
    /// `0` is honoured as "advance every frame": the App's tick decides
    /// when to ask, so a zero interval is a request to animate at the
    /// driver's own rate rather than an error.
    pub fn set_interval_ms(&mut self, interval_ms: u64) {
        self.interval_ms = interval_ms;
    }

    /// The active frame interval in milliseconds. The App's tick gate
    /// reads this rather than the constant, so a custom interval is
    /// honoured without the tick knowing about extensions.
    pub fn interval_ms(&self) -> u64 {
        self.interval_ms
    }

    /// Whether the indicator is switched off (an empty frame table).
    pub fn is_hidden(&self) -> bool {
        self.frames.is_empty()
    }

    /// The glyph for the current frame.
    ///
    /// A hidden indicator still answers — the first default glyph — so
    /// every caller keeps its shape; what hides it is [`Self::is_hidden`]
    /// at the call sites that paint a row.
    pub fn frame(&self) -> char {
        match self.frames.is_empty() {
            true => SPINNER_FRAMES[0],
            false => self.frames[self.index()],
        }
    }

    /// The current frame as a one-character string, ready to paint.
    pub fn frame_text(&self) -> String {
        self.frame().to_string()
    }

    /// Step to the next frame, wrapping at the end, and return the new glyph.
    ///
    /// A hidden indicator does not move: its table has no frames to wrap,
    /// and pretending otherwise would make the index arithmetic a
    /// division by zero on the way to the first real table.
    pub fn advance(&mut self) -> char {
        if !self.frames.is_empty() {
            self.index = (self.index + 1) % self.frames.len();
        }
        self.frame()
    }

    /// Return to the first frame — called when a turn ends so the next one
    /// starts from a deterministic glyph instead of wherever it stopped.
    pub fn reset(&mut self) {
        self.index = 0;
    }
}

/// Format a turn's wall-clock duration for the busy indicator.
///
/// Seconds while the turn is young (`12s`), then minutes with zero-padded
/// seconds (`1m05s`), then hours with zero-padded minutes (`1h02m`). Once the
/// unit grows the lower unit is still shown, so the number never appears to
/// stall while a long answer streams.
pub fn format_elapsed(elapsed: Duration) -> String {
    let seconds = elapsed.as_secs();
    if seconds < 60 {
        return format!("{seconds}s");
    }
    let minutes = seconds / 60;
    if minutes < 60 {
        return format!("{minutes}m{:02}s", seconds % 60);
    }
    format!("{}h{:02}m", minutes / 60, minutes % 60)
}

/// The single line an indicator renders: `"<frame> <label>"`.
///
/// A blank label renders as just the glyph, so the footer can carry the
/// spinner without a trailing space.
pub fn indicator_line(frame: char, label: &str) -> String {
    if label.is_empty() {
        frame.to_string()
    } else {
        format!("{frame} {label}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_match_the_upstream_default_table() {
        // Same glyphs, same order as `loader.ts` DEFAULT_FRAMES and Martty's
        // `SPINNER`.
        assert_eq!(SPINNER_FRAMES.len(), 10);
        assert_eq!(SPINNER_FRAMES[0], '⠋');
        assert_eq!(SPINNER_FRAMES[9], '⠏');
        assert_eq!(SPINNER_INTERVAL_MS, 80);
    }

    #[test]
    fn advance_walks_the_table_and_wraps() {
        let mut spinner = Spinner::new();
        assert_eq!(spinner.index(), 0);
        assert_eq!(spinner.frame(), '⠋');
        for expected in &SPINNER_FRAMES[1..] {
            assert_eq!(spinner.advance(), *expected);
        }
        // Wrapped back to the first frame.
        assert_eq!(spinner.advance(), SPINNER_FRAMES[0]);
        assert_eq!(spinner.index(), 0);
    }

    #[test]
    fn reset_returns_to_the_first_frame() {
        let mut spinner = Spinner::new();
        spinner.advance();
        spinner.advance();
        spinner.reset();
        assert_eq!(spinner.frame(), SPINNER_FRAMES[0]);
        assert_eq!(spinner.frame_text(), "⠋");
    }

    #[test]
    fn frame_text_matches_the_char_table() {
        let mut spinner = Spinner::new();
        for frame in SPINNER_FRAMES {
            assert_eq!(spinner.frame_text(), frame.to_string());
            spinner.advance();
        }
        // Wraps back to the first frame rather than running off the table.
        assert_eq!(spinner.frame(), SPINNER_FRAMES[0]);
    }

    /// Upstream's `setIndicator(options)` (`interactive-mode.ts:2164`),
    /// which is what `ctx.ui.setWorkingIndicator` reaches: an extension
    /// supplies its own frames and cadence. Every property is pinned
    /// because a spinner that ignored any of them would still animate —
    /// just not the animation the extension asked for.
    #[test]
    fn a_custom_frame_table_replaces_the_builtin_one() {
        let mut spinner = Spinner::new();
        spinner.set_frames(vec!['a', 'b', 'c']);
        assert_eq!(spinner.frame(), 'a');
        assert_eq!(
            spinner.interval_ms(),
            SPINNER_INTERVAL_MS,
            "cadence is untouched by frames alone"
        );
        spinner.advance();
        assert_eq!(spinner.frame(), 'b');
        spinner.advance();
        spinner.advance();
        assert_eq!(spinner.frame(), 'a', "wraps at the end of the custom table");

        // A one-frame table is a static glyph — the shape an extension
        // animating its own progress wants.
        spinner.set_frames(vec!['#']);
        assert_eq!(spinner.frame(), '#');
        spinner.advance();
        assert_eq!(spinner.frame(), '#');

        // Restoring the built-in table brings both knobs back.
        spinner.set_frames(vec!['a']);
        spinner.set_interval_ms(250);
        spinner.reset_frames();
        assert_eq!(spinner.frame(), SPINNER_FRAMES[0]);
        assert_eq!(spinner.interval_ms(), SPINNER_INTERVAL_MS);
        assert!(!spinner.is_hidden());
    }

    /// `frames: []` is upstream's documented way to switch the indicator
    /// off (`types.ts:119`), and an empty table is the only state in
    /// which `advance` has nothing to wrap. A hidden spinner still
    /// answers `frame()` — callers keep their shape; what hides it is
    /// `is_hidden()` at the sites that paint a row.
    #[test]
    fn an_empty_frame_table_hides_the_indicator_without_dividing_by_zero() {
        let mut spinner = Spinner::new();
        spinner.set_frames(vec![]);
        assert!(spinner.is_hidden());
        assert_eq!(
            spinner.advance(),
            SPINNER_FRAMES[0],
            "a hidden spinner does not move"
        );
        assert_eq!(
            spinner.frame_text().chars().count(),
            1,
            "still one glyph wide for callers (the default braille frame is multi-byte)"
        );
    }

    #[test]
    fn the_interval_is_read_back_by_the_tick_gate() {
        let mut spinner = Spinner::new();
        assert_eq!(spinner.interval_ms(), 80);
        spinner.set_interval_ms(0);
        assert_eq!(spinner.interval_ms(), 0, "zero is honoured, not rejected");
        spinner.set_interval_ms(500);
        assert_eq!(spinner.interval_ms(), 500);
    }

    #[test]
    fn formats_elapsed_in_the_largest_unit_with_one_sub_unit() {
        assert_eq!(format_elapsed(Duration::ZERO), "0s");
        assert_eq!(format_elapsed(Duration::from_secs(7)), "7s");
        assert_eq!(format_elapsed(Duration::from_secs(59)), "59s");
        assert_eq!(format_elapsed(Duration::from_secs(60)), "1m00s");
        assert_eq!(format_elapsed(Duration::from_secs(65)), "1m05s");
        assert_eq!(format_elapsed(Duration::from_secs(3599)), "59m59s");
        assert_eq!(format_elapsed(Duration::from_secs(3600)), "1h00m");
        assert_eq!(format_elapsed(Duration::from_secs(7260)), "2h01m");
    }

    #[test]
    fn indicator_line_renders_frame_and_label() {
        assert_eq!(indicator_line('⠋', "12s"), "⠋ 12s");
        assert_eq!(indicator_line('⠙', ""), "⠙");
    }
}
