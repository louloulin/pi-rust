//! Frame and event-drain timing for the interactive path.
//!
//! `pi-tui` carries no `tracing` dependency, so the counters here are plain
//! relaxed atomics and the driver (`pi-coding-agent`) reads them once per
//! summary interval and emits a `pi_perf` tracing line. A session with the
//! default `warn` filter pays only the relaxed adds — no formatting, no
//! allocation, no locks.
//!
//! Enable the report with `RUST_LOG=pi_perf=info` (add `pi_perf=warn` to see
//! only frames slower than a quarter of the 50 ms render beat).

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// Counters accumulated since the last [`FramePerf::take`].
#[derive(Debug, Default)]
pub struct FramePerf {
    frames: AtomicU64,
    render_us: AtomicU64,
    layout_us: AtomicU64,
    worst_us: AtomicU64,
    events: AtomicU64,
    /// Turn tasks that reached the agent-lock acquire.
    turn_tasks: AtomicU64,
    /// Turn tasks spawned. `turn_spawned - turn_tasks` is the number of
    /// submits whose task is still waiting for the agent lock — the
    /// difference between "the runtime never polled it" and "something
    /// holds the agent".
    turn_spawned: AtomicU64,
    /// Summed agent-lock wait across those tasks. Non-zero on a busy
    /// session, growing without bound on a contended one — the signal that
    /// separates "the model is slow" from "the loop is holding the agent".
    turn_lock_wait_us: AtomicU64,
}

/// One reading of the counters, in microseconds.
#[derive(Debug, Clone, Copy, Default)]
pub struct PerfSample {
    /// Frames rendered in the window.
    pub frames: u64,
    /// Summed `render_to_buffer` wall time.
    pub render_us: u64,
    /// Summed transcript-layout segment (the messages paint inside a frame).
    pub layout_us: u64,
    /// Slowest single frame in the window.
    pub worst_us: u64,
    /// Agent events drained in the window.
    pub events: u64,
    /// Turn tasks that acquired the agent lock in the window.
    pub turn_tasks: u64,
    /// Turn tasks spawned in the window (before the lock wait).
    pub turn_spawned: u64,
    /// Summed agent-lock wait over those tasks, in microseconds.
    pub turn_lock_wait_us: u64,
}

impl PerfSample {
    /// Mean frame render time.
    pub fn avg_render(&self) -> Duration {
        match self.frames {
            0 => Duration::ZERO,
            frames => Duration::from_micros(self.render_us / frames),
        }
    }

    /// Slowest frame in the window.
    pub fn worst_render(&self) -> Duration {
        Duration::from_micros(self.worst_us)
    }

    /// Mean transcript-layout time per frame.
    pub fn avg_layout(&self) -> Duration {
        match self.frames {
            0 => Duration::ZERO,
            frames => Duration::from_micros(self.layout_us / frames),
        }
    }
}

impl FramePerf {
    /// Add one rendered frame's wall time.
    ///
    /// The transcript segment inside the frame is recorded separately by
    /// [`FramePerf::add_layout`], from where that segment is measured.
    pub fn record_frame(&self, render: Duration) {
        let render_us = render.as_micros() as u64;
        self.frames.fetch_add(1, Ordering::Relaxed);
        self.render_us.fetch_add(render_us, Ordering::Relaxed);
        // `fetch_max` rather than a compare-exchange loop: a lost race
        // under-reports the window's worst by at most one frame, and the
        // report is a watermark to steer by, not a meter to bill from.
        self.worst_us.fetch_max(render_us, Ordering::Relaxed);
    }

    /// Add the transcript-layout segment measured inside a frame.
    pub fn add_layout(&self, layout: Duration) {
        self.layout_us
            .fetch_add(layout.as_micros() as u64, Ordering::Relaxed);
    }

    /// Add agent events applied since the last call.
    pub fn record_events(&self, count: u64) {
        self.events.fetch_add(count, Ordering::Relaxed);
    }

    /// Record one spawned turn task, before it waits for the agent lock.
    pub fn note_turn_spawned(&self) {
        self.turn_spawned.fetch_add(1, Ordering::Relaxed);
    }

    /// Record one turn task that acquired the agent lock after `lock_wait`.
    pub fn record_turn_task(&self, lock_wait: Duration) {
        self.turn_tasks.fetch_add(1, Ordering::Relaxed);
        self.turn_lock_wait_us
            .fetch_add(lock_wait.as_micros() as u64, Ordering::Relaxed);
    }

    /// Read the counters without resetting them.
    pub fn sample(&self) -> PerfSample {
        PerfSample {
            frames: self.frames.load(Ordering::Relaxed),
            render_us: self.render_us.load(Ordering::Relaxed),
            layout_us: self.layout_us.load(Ordering::Relaxed),
            worst_us: self.worst_us.load(Ordering::Relaxed),
            events: self.events.load(Ordering::Relaxed),
            turn_tasks: self.turn_tasks.load(Ordering::Relaxed),
            turn_spawned: self.turn_spawned.load(Ordering::Relaxed),
            turn_lock_wait_us: self.turn_lock_wait_us.load(Ordering::Relaxed),
        }
    }

    /// Read the counters and start a fresh window.
    pub fn take(&self) -> PerfSample {
        let sample = self.sample();
        self.frames.store(0, Ordering::Relaxed);
        self.render_us.store(0, Ordering::Relaxed);
        self.layout_us.store(0, Ordering::Relaxed);
        self.worst_us.store(0, Ordering::Relaxed);
        self.events.store(0, Ordering::Relaxed);
        self.turn_tasks.store(0, Ordering::Relaxed);
        self.turn_spawned.store(0, Ordering::Relaxed);
        self.turn_lock_wait_us.store(0, Ordering::Relaxed);
        sample
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn averages_divide_by_frames_not_windows() {
        let perf = FramePerf::default();
        perf.record_frame(Duration::from_millis(4));
        perf.add_layout(Duration::from_millis(1));
        perf.record_frame(Duration::from_millis(2));
        perf.add_layout(Duration::from_millis(3));
        let sample = perf.take();
        assert_eq!(sample.frames, 2);
        assert_eq!(sample.avg_render(), Duration::from_millis(3));
        assert_eq!(sample.avg_layout(), Duration::from_millis(2));
        assert_eq!(sample.worst_render(), Duration::from_millis(4));
    }

    #[test]
    fn take_resets_the_window_but_sample_does_not() {
        let perf = FramePerf::default();
        perf.record_frame(Duration::from_millis(5));
        perf.record_events(3);
        assert_eq!(perf.sample().frames, 1);
        assert_eq!(perf.sample().events, 3);

        let taken = perf.take();
        assert_eq!(taken.frames, 1);
        assert_eq!(taken.events, 3);
        assert_eq!(perf.sample().frames, 0);
        assert_eq!(perf.sample().events, 0);
        assert_eq!(perf.sample().worst_render(), Duration::ZERO);
    }

    #[test]
    fn worst_tracks_the_slowest_frame_across_a_window() {
        let perf = FramePerf::default();
        for ms in [1, 9, 2] {
            perf.record_frame(Duration::from_millis(ms));
        }
        assert_eq!(perf.take().worst_us, 9_000);
    }

    #[test]
    fn an_empty_window_reports_zero_not_a_division() {
        let perf = FramePerf::default();
        let sample = perf.take();
        assert_eq!(sample.frames, 0);
        assert_eq!(sample.avg_render(), Duration::ZERO);
        assert_eq!(sample.avg_layout(), Duration::ZERO);
    }
}
