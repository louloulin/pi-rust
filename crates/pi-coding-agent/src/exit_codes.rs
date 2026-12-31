//! Process exit codes.
//!
//! Upstream pi 1.1.0 exits with `1` for every ordinary failure and keeps
//! only the shell's signal convention (`128 + signal`) for the signal
//! cases. This port historically followed `sysexits.h`, so a malformed
//! `--file` argument exited `64` and a provider misconfiguration exited
//! `78`. That made pi-rust scripts non-portable: a caller written against
//! upstream only checks for "non-zero", while a caller written against
//! pi-rust checked for `64`/`78` and then broke against upstream.
//!
//! Every non-signal failure is therefore flattened to `1`, matching
//! upstream. Signal exits keep their conventional values (`130` for
//! SIGINT, `143` for SIGTERM) because both implementations use them.
//!
//! Scripts still depending on the old numbers can set
//! `PI_LEGACY_SYSEXITS=1` to get the sysexits mapping back; the value is
//! read once per process and cached, so it cannot change mid-run.

use std::sync::OnceLock;

/// Environment variable that restores the pre-flattening sysexits codes.
pub const ENV_LEGACY_SYSEXITS: &str = "PI_LEGACY_SYSEXITS";

/// The process exit code for an ordinary failure.
pub const FAILURE: u8 = 1;

/// `128 + SIGINT`, the shell convention for an interrupt.
pub const SIGINT: u8 = 130;

/// `128 + SIGTERM`, the shell convention for a termination.
pub const SIGTERM: u8 = 143;

/// Whether `PI_LEGACY_SYSEXITS` asked for the old sysexits mapping.
///
/// Parsed once on first use: the flag is a launch-time decision, and
/// caching keeps every later `exit_code()` call free of a `getenv`.
fn legacy_requested() -> bool {
    static LEGACY: OnceLock<bool> = OnceLock::new();
    *LEGACY.get_or_init(|| {
        matches!(
            std::env::var(ENV_LEGACY_SYSEXITS).as_deref(),
            Ok("1" | "true" | "yes" | "on")
        )
    })
}

/// Flatten a sysexits code to the portable failure code, unless
/// `PI_LEGACY_SYSEXITS` asks for the old mapping.
///
/// `legacy` is the code the port used before the flattening; it is
/// returned verbatim when the escape hatch is set.
pub fn flatten(legacy: u8) -> u8 {
    flatten_with(legacy_requested(), legacy)
}

/// [`flatten`] with the escape hatch passed in explicitly.
///
/// Every error type's `exit_code()` goes through [`flatten`], which reads
/// the environment once. This variant exists so a test can assert both
/// branches without mutating the environment (and racing the cached
/// read); the end-to-end `PI_LEGACY_SYSEXITS` behaviour is covered by the
/// `exit_codes.rs` integration test, which spawns the binary.
pub fn flatten_with(legacy_enabled: bool, legacy: u8) -> u8 {
    if legacy_enabled {
        legacy
    } else {
        FAILURE
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // `legacy_requested` caches on first use, so the tests below assert
    // both branches through `flatten_with`, which takes the flag
    // directly. The end-to-end `PI_LEGACY_SYSEXITS` behaviour is proven
    // by `tests/exit_codes.rs`, which spawns the real binary.

    #[test]
    fn flatten_defaults_to_one() {
        assert_eq!(flatten_with(false, 64), 1);
        assert_eq!(flatten_with(false, 78), 1);
        assert_eq!(flatten_with(false, 74), 1);
    }

    #[test]
    fn flatten_keeps_the_legacy_code_when_asked() {
        assert_eq!(flatten_with(true, 64), 64);
        assert_eq!(flatten_with(true, 78), 78);
    }

    #[test]
    fn signal_codes_are_not_flattened() {
        // The port and upstream agree on `128 + signal`, so these are
        // deliberately outside the `flatten` path.
        assert_eq!(SIGINT, 128 + 2);
        assert_eq!(SIGTERM, 128 + 15);
    }
}
