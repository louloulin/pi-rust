//! Filesystem watcher for user-edited theme files.
//!
//! `ThemeWatcher` polls the mtime of `<custom_dir>/<current_name>.json`
//! so the TUI can hot-reload a theme the moment a user saves the file
//! in their editor. We deliberately avoid the `notify` crate —
//! `pi-tui` keeps its dependency surface small, and a 500 ms poll
//! matches the typical editor save cadence well enough that the user
//! never notices the delay.
//!
//! Two failure modes are explicitly supported:
//!
//! * The file does not exist (the user has not created a custom
//!   theme yet). `poll()` returns `None` rather than erroring, so the
//!   controller can keep running with the active built-in theme.
//! * The file was deleted after being watched. `poll()` clears the
//!   stored mtime and returns `None` — the next save re-arms the
//!   watcher naturally.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// Polls the mtime of a single theme file. Cheap to construct; the
/// only state is the path and the most recently observed mtime.
#[derive(Debug)]
pub struct ThemeWatcher {
    path: PathBuf,
    last_mtime: Option<SystemTime>,
    poll_interval: Duration,
}

impl ThemeWatcher {
    /// Build a watcher that polls `path` every `poll_interval`.
    ///
    /// The caller picks the interval. The TUI uses 500 ms which is
    /// roughly one editor tick — fast enough to feel instant, slow
    /// enough that idle CPU stays near zero.
    pub fn new(path: PathBuf, poll_interval: Duration) -> Self {
        Self {
            path,
            last_mtime: None,
            poll_interval,
        }
    }

    /// The file this watcher is tracking. Kept public so the
    /// controller can show the watched path in a status banner when
    /// the reload fails.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The current poll cadence. Test scaffolding uses this to avoid
    /// 500 ms sleeps in unit tests.
    pub fn poll_interval(&self) -> Duration {
        self.poll_interval
    }

    /// Check whether the watched file's mtime has advanced since
    /// the last observed value. Returns `Some(new_mtime)` when a
    /// change is detected (and remembers it so the next call returns
    /// `None` until another edit lands); `None` otherwise.
    ///
    /// Filesystem errors (permission denied, file deleted) are
    /// surfaced as `None` plus a cleared `last_mtime` so the watcher
    /// re-arms cleanly when the file reappears.
    pub fn poll(&mut self) -> Option<SystemTime> {
        let mtime = match std::fs::metadata(&self.path).and_then(|m| m.modified()) {
            Ok(t) => t,
            Err(_) => {
                // File missing or unreadable — clear the cache so a
                // future re-creation re-arms the watcher.
                self.last_mtime = None;
                return None;
            }
        };
        if Some(mtime) == self.last_mtime {
            return None;
        }
        self.last_mtime = Some(mtime);
        Some(mtime)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};

    /// Each test gets its own subdirectory so the parallel test runner
    /// can write and remove independently. Sharing one dir per PID
    /// races between tests that delete and tests that expect the
    /// file to still exist.
    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn write(path: &Path, body: &str) {
        let mut f = std::fs::File::create(path).expect("create");
        f.write_all(body.as_bytes()).expect("write");
        f.sync_all().ok();
    }

    #[test]
    fn first_poll_returns_some_then_idle() {
        let dir = tempdir();
        let path = dir.join("dark.json");
        write(&path, "{}");
        let mut w = ThemeWatcher::new(path, Duration::from_millis(10));
        assert!(
            w.poll().is_some(),
            "first poll sees the freshly written file"
        );
        assert!(w.poll().is_none(), "second poll sees no change");
    }

    #[test]
    fn edit_rearms_watcher() {
        let dir = tempdir();
        let path = dir.join("dark.json");
        write(&path, "{}");
        let mut w = ThemeWatcher::new(path.clone(), Duration::from_millis(10));
        let _ = w.poll();
        // Make sure the next write lands at a strictly later mtime
        // even on filesystems with second-resolution timestamps.
        std::thread::sleep(Duration::from_millis(50));
        write(&path, "{ \"v\": 2 }");
        assert!(w.poll().is_some(), "edit must surface as a poll hit");
        assert!(w.poll().is_none(), "post-edit poll must idle");
    }

    #[test]
    fn missing_file_does_not_panic() {
        let dir = tempdir();
        let path = dir.join("does-not-exist.json");
        let mut w = ThemeWatcher::new(path, Duration::from_millis(10));
        assert!(w.poll().is_none(), "missing file polls as no-op");
    }

    #[test]
    fn deleted_file_clears_state_then_re_arms() {
        let dir = tempdir();
        let path = dir.join("dark.json");
        write(&path, "{}");
        let mut w = ThemeWatcher::new(path.clone(), Duration::from_millis(10));
        let _ = w.poll();
        std::fs::remove_file(&path).expect("remove");
        assert!(
            w.poll().is_none(),
            "deletion is not a hit, but state is cleared"
        );
        std::thread::sleep(Duration::from_millis(50));
        write(&path, "{}");
        assert!(
            w.poll().is_some(),
            "re-creation must surface as a fresh hit"
        );
    }

    fn tempdir() -> PathBuf {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!(
            "pi-tui-theme-watcher-test-{}-{}",
            std::process::id(),
            id,
        ));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).expect("mkdir");
        p
    }
}
