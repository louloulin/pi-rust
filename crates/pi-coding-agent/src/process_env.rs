//! Process environment set at startup — upstream `cli/setup.ts` and the
//! `--offline` handling at the top of `main()`.
//!
//! Must run before any thread is spawned (the tokio runtimes are built
//! later), because `std::env::set_var` is not synchronised with concurrent
//! environment reads.

/// Environment variable that disables startup network work.
pub const ENV_OFFLINE: &str = "PI_OFFLINE";
/// Environment variable that disables the version check.
pub const ENV_SKIP_VERSION_CHECK: &str = "PI_SKIP_VERSION_CHECK";

/// Upstream `isTruthyEnvFlag`: `1`, `true` or `yes` (case-insensitive).
pub fn is_truthy_env_flag(value: Option<&str>) -> bool {
    value.is_some_and(|value| {
        value == "1" || value.eq_ignore_ascii_case("true") || value.eq_ignore_ascii_case("yes")
    })
}

/// Whether offline mode is in effect (after [`apply_startup_env`]).
pub fn offline_mode() -> bool {
    is_truthy_env_flag(std::env::var(ENV_OFFLINE).ok().as_deref())
}

/// Mark the process as a pi agent (`PI_CODING_AGENT=true`, `AI_AGENT=pi`)
/// so child processes (bash tool, extensions) can tell, and turn `--offline`
/// / a truthy `PI_OFFLINE` into `PI_OFFLINE=1` + `PI_SKIP_VERSION_CHECK=1`.
pub fn apply_startup_env(offline_flag: bool) {
    std::env::set_var("PI_CODING_AGENT", "true");
    std::env::set_var("AI_AGENT", "pi");
    if offline_flag || offline_mode() {
        std::env::set_var(ENV_OFFLINE, "1");
        std::env::set_var(ENV_SKIP_VERSION_CHECK, "1");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truthy_flags_match_upstream() {
        for value in ["1", "true", "TRUE", "yes", "Yes"] {
            assert!(is_truthy_env_flag(Some(value)), "{value}");
        }
        for value in ["0", "", "no", "on"] {
            assert!(!is_truthy_env_flag(Some(value)), "{value}");
        }
        assert!(!is_truthy_env_flag(None));
    }
}
