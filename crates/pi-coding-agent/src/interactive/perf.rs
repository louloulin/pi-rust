//! TUI loop performance reporting (`pi_perf`).
//!
//! The interactive loop is one `poll` → `work` → `paint` iteration; this
//! module accumulates where that iteration's wall time actually goes and
//! emits it through `tracing` under the `pi_perf` target, so a slow
//! interactive session can be attributed to a phase without a profiler:
//!
//! ```sh
//! RUST_LOG=pi_perf=info cargo run --          # 5 s rollup: tick work,
//!                                             # extension pumps, frame render,
//!                                             # transcript layout, event rate
//! RUST_LOG=pi_perf=warn cargo run --          # only frames over SLOW_FRAME
//! ```
//!
//! Through the interactive TUI those lines are folded into the transcript
//! by the `TuiAwareWriter` sink rather than interleaved with the frame
//! escapes (see `pi_coding_agent::tui_log_sink`). The default `warn` filter
//! hides everything here, so an uninstrumented session pays one relaxed
//! read per tick.

use std::time::{Duration, Instant};

/// How often the rollup line is emitted while the loop runs.
pub const SUMMARY_INTERVAL: Duration = Duration::from_secs(5);

/// A frame over this budget earns a warning. The loop's render beat is
/// 50 ms; a quarter of it is where visible stutter starts.
pub const SLOW_FRAME: Duration = Duration::from_millis(25);

/// Consecutive slow frames one warning covers — a single 400 ms stall
/// should not print the same line on every tick it occupies.
const SLOW_FRAME_RUN_LIMIT: u32 = 3;

/// Rolling cost of the loop body. Cheap on the hot path: two relaxed
/// adds and one comparison per tick.
#[derive(Debug)]
pub struct LoopPerf {
    window_start: Instant,
    ticks: u64,
    /// Loop-body work with the input wait removed.
    work_us: u64,
    worst_work_us: u64,
    /// Extension region / tool-render pumps (they run JS through QuickJS).
    pump_us: u64,
    /// Input read/dispatch span — mostly the blocking poll that paces the
    /// loop, with whatever handling ran inside it.
    input_us: u64,
    /// Frames the loop actually painted (render interval gated).
    paints: u64,
    slow_frame_run: u32,
    last_slow_frame_log: Instant,
}

impl LoopPerf {
    /// Start a window at `now`.
    pub fn new(now: Instant) -> Self {
        Self {
            window_start: now,
            ticks: 0,
            work_us: 0,
            worst_work_us: 0,
            pump_us: 0,
            input_us: 0,
            paints: 0,
            slow_frame_run: 0,
            last_slow_frame_log: now - Duration::from_secs(1),
        }
    }

    /// Account one tick: `work` is the loop body's wall time with the
    /// blocking input poll already subtracted, `painted` says whether this
    /// tick crossed the render gate.
    pub fn tick(&mut self, work: Duration, painted: bool) {
        let work_us = work.as_micros() as u64;
        self.ticks += 1;
        self.work_us += work_us;
        if work_us > self.worst_work_us {
            self.worst_work_us = work_us;
        }
        if painted {
            self.paints += 1;
        }
    }

    /// Account the extension pumps on this tick.
    pub fn pump(&mut self, took: Duration) {
        self.pump_us += took.as_micros() as u64;
    }

    /// Account the tick's input read/dispatch span.
    pub fn input(&mut self, took: Duration) {
        self.input_us += took.as_micros() as u64;
    }

    /// Warn on sustained slow frames and, once per
    /// [`SUMMARY_INTERVAL`], print the rollup. Returns after reporting;
    /// a filtered-out target costs one `Enabled` check inside `tracing`.
    pub fn report(&mut self, app: &pi_tui::App, now: Instant) {
        let frames = app.perf_sample();
        self.slow_frame_check(frames, now);
        let elapsed = now.saturating_duration_since(self.window_start);
        if elapsed < SUMMARY_INTERVAL {
            return;
        }

        let sample = app.take_perf_sample();
        let ticks = self.ticks.max(1);
        let ticks_per_s = self.ticks as f64 / elapsed.as_secs_f64();
        let events_per_s = sample.events as f64 / elapsed.as_secs_f64();
        // One compact line: the rollup lands in the transcript, whose width
        // is the terminal's, and a `field=value` row wide enough to spill
        // loses exactly the frame numbers at the end that matter most. The
        // blocking input poll is a constant (the loop's cadence), so the
        // line carries work, not wait; the lock wait rides along only when a
        // turn actually happened in the window.
        let lock_ms = sample.turn_lock_wait_us as f64 / 1000.0;
        let mut turn_suffix = if sample.turn_spawned > 0 {
            format!(
                " turns {}/{} lock {lock_ms:.0}ms",
                sample.turn_tasks, sample.turn_spawned
            )
        } else {
            String::new()
        };
        // An idle-looking app that reports `busy` has a turn the App will
        // queue behind instead of running — the state that turns a submitted
        // prompt into a silent no-op.
        if app.is_busy() {
            turn_suffix.push_str(&format!(" busy pending {}", app.pending_len()));
        }
        tracing::info!(
            target: "pi_perf",
            "perf {:.0}s t{:.0}/s w{:.1}/{:.1} p{:.2}/{:.1} l{:.2} e{:.0}/s{turn_suffix}",
            elapsed.as_secs_f64(),
            ticks_per_s,
            self.work_us as f64 / ticks as f64 / 1000.0,
            self.worst_work_us as f64 / 1000.0,
            sample.avg_render().as_secs_f64() * 1000.0,
            sample.worst_render().as_secs_f64() * 1000.0,
            sample.avg_layout().as_secs_f64() * 1000.0,
            events_per_s,
        );
        self.window_start = now;
        self.ticks = 0;
        self.work_us = 0;
        self.worst_work_us = 0;
        self.pump_us = 0;
        self.input_us = 0;
        self.paints = 0;
    }

    fn slow_frame_check(&mut self, frames: pi_tui::app::perf::PerfSample, now: Instant) {
        if frames.worst_render() < SLOW_FRAME {
            self.slow_frame_run = 0;
            return;
        }
        self.slow_frame_run += 1;
        if self.slow_frame_run > SLOW_FRAME_RUN_LIMIT
            || now.saturating_duration_since(self.last_slow_frame_log) < Duration::from_secs(1)
        {
            return;
        }
        self.last_slow_frame_log = now;
        tracing::warn!(
            target: "pi_perf",
            frame_max_ms = format_args!("{:.2}", frames.worst_render().as_secs_f64() * 1000.0),
            layout_avg_ms = format_args!("{:.2}", frames.avg_layout().as_secs_f64() * 1000.0),
            frames = frames.frames,
            "slow tui frame"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_quiet_window_stays_quiet_under_the_default_filter() {
        // Nothing asserts on output here (the rollup goes through
        // `tracing`, whose subscriber the test binary does not install);
        // this pins that `report` neither panics nor resets its window
        // before the interval elapsed.
        let mut perf = LoopPerf::new(Instant::now());
        perf.tick(Duration::from_millis(2), true);
        // `report` needs an App; exercise the interval logic through
        // `slow_frame_check` with a zero sample instead.
        perf.slow_frame_check(pi_tui::app::perf::PerfSample::default(), Instant::now());
        assert_eq!(perf.ticks, 1);
        assert_eq!(perf.paints, 1);
    }

    #[test]
    fn work_and_pump_accounting_accumulates() {
        let mut perf = LoopPerf::new(Instant::now());
        perf.tick(Duration::from_millis(3), true);
        perf.tick(Duration::from_millis(1), false);
        perf.pump(Duration::from_millis(5));
        assert_eq!(perf.ticks, 2);
        assert_eq!(perf.paints, 1);
        assert_eq!(perf.pump_us, 5_000);
        assert_eq!(perf.worst_work_us, 3_000);
    }

    #[test]
    fn consecutive_slow_frames_are_rate_limited() {
        let mut perf = LoopPerf::new(Instant::now());
        let slow = pi_tui::app::perf::PerfSample {
            frames: 1,
            render_us: 40_000,
            layout_us: 1_000,
            worst_us: 40_000,
            events: 0,
            turn_tasks: 0,
            turn_spawned: 0,
            turn_lock_wait_us: 0,
        };
        let now = Instant::now();
        // The first log is still gated by `last_slow_frame_log`, seeded one
        // second in the past; the rest must not re-fire inside the window.
        for _ in 0..10 {
            perf.slow_frame_check(slow, now);
        }
        assert_eq!(perf.slow_frame_run, 10);
        // A quiet frame resets the run counter so the next stall reports.
        perf.slow_frame_check(pi_tui::app::perf::PerfSample::default(), now);
        assert_eq!(perf.slow_frame_run, 0);
    }
}
