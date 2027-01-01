//! Stdout ownership for the non-interactive modes (upstream
//! `core/output-guard.ts`).
//!
//! Print `--mode json` and RPC promise that stdout carries nothing but their
//! own payloads. Upstream enforces that by redirecting `process.stdout.write`
//! to stderr and giving the mode a raw writer that bypasses the redirect.
//! Rust code only reaches stdout through code we own, so the redirect has no
//! counterpart here; what remains is the raw writer and the ownership flag:
//!
//! * [`take_over_stdout`] / [`restore_stdout`] / [`is_stdout_taken_over`]
//!   mark that a mode owns stdout, so a code path that would print a human
//!   line can check [`is_stdout_taken_over`] and use stderr instead.
//! * [`write_raw_stdout`] writes a payload, retrying while the pipe is full
//!   (`WouldBlock`, `ENOBUFS`) instead of failing, as upstream does. Writes
//!   are serialised, so concurrent writers never interleave a line.
//! * [`flush_raw_stdout`] flushes what was written.

use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;

const RAW_STDOUT_RETRY_DELAY: Duration = Duration::from_millis(10);
/// `ENOBUFS` on Linux and macOS.
const ENOBUFS_LINUX: i32 = 105;
const ENOBUFS_MACOS: i32 = 55;

static TAKEN_OVER: AtomicBool = AtomicBool::new(false);
static WRITE_LOCK: Mutex<()> = Mutex::new(());

/// Mark stdout as owned by the running mode.
pub fn take_over_stdout() {
    TAKEN_OVER.store(true, Ordering::SeqCst);
}

/// Release ownership.
pub fn restore_stdout() {
    TAKEN_OVER.store(false, Ordering::SeqCst);
}

/// Whether a mode owns stdout.
pub fn is_stdout_taken_over() -> bool {
    TAKEN_OVER.load(Ordering::SeqCst)
}

fn is_retryable(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::WouldBlock
        || matches!(
            error.raw_os_error(),
            Some(ENOBUFS_LINUX) | Some(ENOBUFS_MACOS)
        )
}

/// Write all of `bytes` to `out`, sleeping and retrying while it reports a
/// full buffer. Any other error is returned.
pub fn write_all_retrying<W: Write>(out: &mut W, mut bytes: &[u8]) -> io::Result<()> {
    while !bytes.is_empty() {
        match out.write(bytes) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(n) => bytes = &bytes[n..],
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) if is_retryable(&error) => std::thread::sleep(RAW_STDOUT_RETRY_DELAY),
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

/// Write `text` to the real stdout, whole and in order with other callers.
/// An empty string writes nothing.
pub fn write_raw_stdout(text: &str) -> io::Result<()> {
    if text.is_empty() {
        return Ok(());
    }
    let _guard = WRITE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut stdout = io::stdout().lock();
    write_all_retrying(&mut stdout, text.as_bytes())?;
    stdout.flush()
}

/// Wait for any in-flight raw write, then flush stdout.
pub fn flush_raw_stdout() -> io::Result<()> {
    let _guard = WRITE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    io::stdout().lock().flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Accepts `limit` bytes per call and reports `WouldBlock` every other call.
    struct Choppy {
        data: Vec<u8>,
        calls: usize,
        limit: usize,
    }

    impl Write for Choppy {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.calls += 1;
            if self.calls % 2 == 1 {
                return Err(io::ErrorKind::WouldBlock.into());
            }
            let n = buf.len().min(self.limit);
            self.data.extend_from_slice(&buf[..n]);
            Ok(n)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn retries_a_full_pipe_until_everything_is_written() {
        let mut out = Choppy {
            data: Vec::new(),
            calls: 0,
            limit: 3,
        };
        write_all_retrying(&mut out, b"hello world").unwrap();
        assert_eq!(out.data, b"hello world");
    }

    #[test]
    fn other_errors_are_returned() {
        struct Broken;
        impl Write for Broken {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(io::ErrorKind::BrokenPipe.into())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let error = write_all_retrying(&mut Broken, b"x").unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
    }

    #[test]
    fn takeover_flag_round_trips() {
        take_over_stdout();
        assert!(is_stdout_taken_over());
        restore_stdout();
        assert!(!is_stdout_taken_over());
        assert!(write_raw_stdout("").is_ok());
    }
}
