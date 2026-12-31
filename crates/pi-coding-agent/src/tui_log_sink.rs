//! A `tracing` writer that respects the TUI's ownership of the screen.
//!
//! Problem
//! ────────
//! `stderr` is the correct sink for `tracing` in print and RPC mode: stdout
//! carries their payloads, stderr carries everything else. In the
//! interactive TUI, though, stderr is *the same tty* the frame writer is
//! using. A formatted log line written while ratatui is flushing a frame
//! interleaves with that flush at syscall granularity, and the damage is
//! not cosmetic:
//!
//! - a write that lands between an escape sequence's `ESC` and its body
//!   leaves the body to be printed literally, so the user sees
//!   `[38;2;102;102;102mLSP Inactive[39m` on screen instead of a dim label;
//! - ratatui diffs each frame against its own buffer of what the screen
//!   shows, so a cell some foreign write overwrote is never repainted —
//!   the corruption outlives the frame that caused it.
//!
//! `pi_tui::terminal::raw_tty` already models the fix for in-process
//! notices: while the TUI owns the screen a notice is queued, and the
//! render loop drains the queue into the transcript. This module applies
//! the same rule to the log stream, which is how an extension's
//! `console.error` (shimmed to `host_log` → `tracing::error!`) reaches
//! the terminal.
//!
//! Shape
//! ─────
//! One writer per event, handed out by `make_writer` / `make_writer_for`.
//! The mode is sampled at that moment, not at construction of the
//! subscriber, because the TUI comes up long after `main` installs the
//! subscriber. The sink buffers the formatted event and hands it to
//! `raw_tty::note` on drop: the `fmt` layer writes an event and then
//! drops the writer, so drop is the one guaranteed end-of-event point
//! (it does not promise to call `flush`).

use std::io::{self, Write};

use crossterm::event::{self as ct_event, DisableBracketedPaste, DisableMouseCapture};
use crossterm::execute;
use crossterm::terminal::{disable_raw_mode, LeaveAlternateScreen};
use pi_tui::terminal::raw_tty;
use tracing::Metadata;
use tracing_subscriber::fmt::MakeWriter;

/// Zero-sized: the mode is read per event, in [`TuiAwareSink::new`].
#[derive(Debug, Clone, Copy, Default)]
pub struct TuiAwareWriter;

impl<'a> MakeWriter<'a> for TuiAwareWriter {
    type Writer = TuiAwareSink;

    fn make_writer(&'a self) -> Self::Writer {
        TuiAwareSink::new()
    }

    fn make_writer_for(&'a self, _metadata: &Metadata<'_>) -> Self::Writer {
        TuiAwareSink::new()
    }
}

/// The per-event sink: either a pass-through to stderr, or a buffer that
/// is handed to the notice queue when the writer is dropped.
#[derive(Debug)]
pub struct TuiAwareSink {
    /// Sampled once, when the event started: raw mode is cleared only
    /// while the tty is handed to a child, and a teardown straddling one
    /// event is not worth a second decision.
    queued: bool,
    buf: Vec<u8>,
}

impl TuiAwareSink {
    fn new() -> Self {
        Self {
            queued: raw_tty::is_raw_mode(),
            buf: Vec::new(),
        }
    }
}

impl Write for TuiAwareSink {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.queued {
            self.buf.extend_from_slice(buf);
            Ok(buf.len())
        } else {
            io::stderr().write(buf)
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.queued {
            Ok(())
        } else {
            io::stderr().flush()
        }
    }
}

impl Drop for TuiAwareSink {
    fn drop(&mut self) {
        if !self.queued || self.buf.is_empty() {
            return;
        }
        // `note` owns the destination: it queues while the TUI is up and
        // writes to stderr once the screen has been handed back, so a
        // teardown that races the drain still loses nothing. A log line
        // that is not valid UTF-8 is replaced rather than dropped — the
        // alternative is a silent hole where the diagnostic was.
        let text = String::from_utf8_lossy(&self.buf);
        let text = text.trim_end_matches(['\r', '\n']);
        if text.trim().is_empty() {
            return;
        }
        // The transcript is text, not a terminal: the SGR the formatter
        // wrote for stderr would be shown to the user as `[2m…[0m`.
        raw_tty::note(&pi_tui::hyperlink::strip_ansi(text));
    }
}

/// Route a panic to the same two places as a log line.
///
/// The default hook writes to stderr, which is the frame writer's tty
/// while a session is up: a panic in a tokio task or a QuickJS callback
/// would print its report over the frame and, like any other foreign
/// write, would not be repaired by the next draw. When the session
/// survives such a panic — tokio reaps the task and the TUI keeps
/// ticking — the report has to land somewhere the next frame
/// repaints, and somewhere that outlives the process, because a panic
/// that does take the session down exits before the queue is drained.
///
/// A panic that *is* the end of the process additionally has to give the
/// terminal back first. Nothing else does: the normal exit path restores
/// it inside `interactive::teardown_terminal`, which an unwinding or
/// aborting panic never reaches, so without this the user is left in raw
/// mode on an alternate screen with no shell. See [`panic_is_fatal`] for
/// which panics those are.
///
/// The previous hook is not called: the default one is the stderr writer
/// this function exists to avoid, and chaining would reintroduce the
/// smear. `RUST_BACKTRACE` is honoured the way the default hook honours
/// it, so nothing a user asked for is lost.
pub fn install_panic_hook() {
    let _ = MAIN_THREAD.set(std::thread::current().id());
    std::panic::set_hook(Box::new(|info| {
        let report = panic_report(info);
        // Only when this panic is the end of the process. Restoring the
        // terminal for a panic that the runtime reaps and the loop renders
        // past would tear down a live TUI on purpose.
        if panic_is_fatal() {
            restore_terminal();
            // Leave a record for the next start and for `/bug`.
            let (message, stack) = match report.split_once("\n\nstack backtrace:\n") {
                Some((message, stack)) => (message, Some(stack.to_string())),
                None => (report.as_str(), None),
            };
            crate::crash_log::record_panic(message, stack);
        }
        crate::startup_log::log_message(&report);
        raw_tty::note(&report);
    }));
}

/// The thread `install_panic_hook` ran on, which is the one whose panic ends
/// the session.
static MAIN_THREAD: std::sync::OnceLock<std::thread::ThreadId> = std::sync::OnceLock::new();

/// Whether the panic being reported is also the end of the process.
///
/// Two profiles, two answers. The release profile builds with `panic =
/// "abort"`, so *every* panic kills the process and the terminal has to go
/// back — including one in a spawned turn task. Under `panic = "unwind"`
/// (dev and test) a panic in a tokio task is reaped by the runtime and the
/// render loop keeps ticking, which is the case this module was written for;
/// only a panic on the main thread unwinds into `main` and ends the run.
fn panic_is_fatal() -> bool {
    if cfg!(panic = "abort") {
        return true;
    }
    match MAIN_THREAD.get() {
        Some(main) => std::thread::current().id() == *main,
        // Never installed: cannot tell, so assume the safe-to-restore case.
        None => true,
    }
}

/// Hand the tty back after a fatal panic.
///
/// The same leaving sequence `interactive::suspend_tui` performs, minus the
/// ratatui `Terminal` handle a panic hook has no way to reach — which is why
/// every step is an escape sequence written straight to stdout. Nothing here
/// can fail meaningfully: the process is already unwinding, and a terminal
/// left in raw mode with the alternate screen up costs the user their shell
/// until they run `reset`.
fn restore_terminal() {
    let mut out = io::stdout();
    let _ = execute!(out, ct_event::PopKeyboardEnhancementFlags);
    let _ = disable_raw_mode();
    let _ = execute!(
        out,
        DisableBracketedPaste,
        DisableMouseCapture,
        LeaveAlternateScreen,
        crossterm::cursor::Show
    );
    let _ = out.flush();
    // Cleared last: while this is set, `raw_tty::note` would queue the report
    // for a render loop that is never going to run.
    raw_tty::set_raw_mode(false);
}

/// The report the hook prints, in the shape the default hook uses: what
/// panicked, where, and (under `RUST_BACKTRACE`) the frames.
fn panic_report(info: &std::panic::PanicHookInfo<'_>) -> String {
    let location = info
        .location()
        .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
        .unwrap_or_else(|| "<unknown location>".to_string());
    let payload = info
        .payload()
        .downcast_ref::<&str>()
        .map(|s| (*s).to_string())
        .or_else(|| info.payload().downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "Box<dyn Any>".to_string());
    let mut report = format!("panic at {location}: {payload}");
    if backtrace_requested() {
        report.push_str("\n\nstack backtrace:\n");
        report.push_str(&format!("{}", std::backtrace::Backtrace::force_capture()));
    }
    report
}

/// The same predicate the default hook uses, so `RUST_BACKTRACE=full`
/// and `=1` keep working.
fn backtrace_requested() -> bool {
    match std::env::var("RUST_BACKTRACE") {
        Ok(value) => !matches!(value.trim(), "" | "0"),
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The state under test is a process-global (the raw-mode flag and the
    /// notice queue), so these run in series behind one lock rather than
    /// racing the rest of the suite.
    static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn reset_state() {
        let _ = raw_tty::drain();
        raw_tty::set_raw_mode(false);
    }

    /// The defect, stated as a test: a fatal panic has to hand the terminal
    /// back, because the normal exit path that does it is never reached.
    ///
    /// The flag is the observable half of that contract — a terminal left in
    /// raw mode is the difference between a user typing `reset` and a user
    /// with a dead shell. The escape sequences themselves are written to
    /// whatever stdout is, which under `cargo test` is a pipe.
    #[test]
    fn a_fatal_panic_hands_the_terminal_back() {
        let _g = TEST_LOCK.lock().unwrap();
        reset_state();

        raw_tty::set_raw_mode(true);
        restore_terminal();

        assert!(
            !raw_tty::is_raw_mode(),
            "a fatal panic must leave raw mode, or the user's shell is unusable"
        );
        // The report that follows has to reach stderr, not a queue nobody
        // will ever drain.
        let _ = raw_tty::drain();
    }

    /// The discriminator itself: under `panic = "unwind"` a panic in a
    /// spawned turn task is reaped by the runtime and the render loop keeps
    /// drawing, so the hook must not tear the terminal down. Only the thread
    /// that installed the hook unwinds into `main`.
    #[test]
    #[cfg(not(panic = "abort"))]
    fn only_a_panic_on_the_main_thread_counts_as_fatal() {
        let _g = TEST_LOCK.lock().unwrap();
        let _ = MAIN_THREAD.set(std::thread::current().id());

        let fatal_on_task = std::thread::spawn(panic_is_fatal)
            .join()
            .expect("task thread");
        assert!(
            !fatal_on_task,
            "a panic the runtime reaps must not tear down a live TUI"
        );
        assert!(
            panic_is_fatal(),
            "a panic on the thread that installed the hook ends the run"
        );
    }

    /// The defect, stated as a test: with the TUI up, an event written to
    /// this sink must not reach the tty. It has to be waiting for the
    /// render loop instead.
    #[test]
    fn a_log_line_during_the_tui_is_queued_not_printed() {
        let _g = TEST_LOCK.lock().unwrap();
        reset_state();

        raw_tty::set_raw_mode(true);
        {
            let mut sink = TuiAwareSink::new();
            let _ = writeln!(sink, "2026-10-10T01:20:31.795745Z ERROR MCP init failed");
        }
        let got = raw_tty::drain();
        raw_tty::set_raw_mode(false);

        assert_eq!(
            got,
            vec!["2026-10-10T01:20:31.795745Z ERROR MCP init failed".to_string()],
            "the event must be waiting for the loop that renders it"
        );
    }

    /// Outside the TUI nothing drains the queue, so the sink stays a plain
    /// stderr writer — print mode and RPC mode must keep their diagnostics.
    #[test]
    fn a_log_line_outside_the_tui_goes_to_stderr() {
        let _g = TEST_LOCK.lock().unwrap();
        reset_state();

        raw_tty::set_raw_mode(false);
        {
            let mut sink = TuiAwareSink::new();
            let _ = writeln!(sink, "a diagnostic nobody is draining");
        }

        assert!(
            raw_tty::drain().is_empty(),
            "outside the TUI the line went to stderr, not the queue"
        );
    }

    /// A writer is reused for several `write` calls inside one event (the
    /// `fmt` layer writes the level, the timestamp and the message
    /// separately), so the sink has to hold the whole event rather than
    /// forward the first chunk.
    #[test]
    fn chunks_of_one_event_are_reassembled() {
        let _g = TEST_LOCK.lock().unwrap();
        reset_state();

        raw_tty::set_raw_mode(true);
        {
            let mut sink = TuiAwareSink::new();
            let _ = sink.write_all(b"ERROR ");
            let _ = sink.write_all(b"two chunks\n");
        }
        let got = raw_tty::drain();
        raw_tty::set_raw_mode(false);

        assert_eq!(got, vec!["ERROR two chunks".to_string()]);
    }

    /// The formatter colours what it writes to stderr, and the transcript
    /// is text: the escapes have to be gone before the line is queued, or
    /// the user reads `[2m2026-…[0m [31mERROR[0m` as the message.
    #[test]
    fn colour_escapes_do_not_reach_the_transcript() {
        let _g = TEST_LOCK.lock().unwrap();
        reset_state();

        raw_tty::set_raw_mode(true);
        {
            let mut sink = TuiAwareSink::new();
            let _ =
                sink.write_all(b"\x1b[2m2026-10-10T01:20:31Z\x1b[0m \x1b[31mERROR\x1b[0m boom\n");
        }
        let got = raw_tty::drain();
        raw_tty::set_raw_mode(false);

        assert_eq!(got, vec!["2026-10-10T01:20:31Z ERROR boom".to_string()]);
    }

    /// `RUST_BACKTRACE=0` is the default and must not be read as a
    /// request: the default hook does not, and a report that grew a
    /// backtrace anyway would print one for every panic in a debug build.
    #[test]
    fn backtrace_is_only_requested_by_the_env_var() {
        // `set_var` is process-global, so this test owns the variable for
        // the duration and restores whatever the runner had.
        let original = std::env::var("RUST_BACKTRACE").ok();
        for (value, expected) in [
            (None, false),
            (Some("0"), false),
            (Some(""), false),
            (Some("1"), true),
            (Some("full"), true),
        ] {
            match value {
                Some(v) => std::env::set_var("RUST_BACKTRACE", v),
                None => std::env::remove_var("RUST_BACKTRACE"),
            }
            assert_eq!(backtrace_requested(), expected, "RUST_BACKTRACE={value:?}");
        }
        match original {
            Some(v) => std::env::set_var("RUST_BACKTRACE", v),
            None => std::env::remove_var("RUST_BACKTRACE"),
        }
    }
}
