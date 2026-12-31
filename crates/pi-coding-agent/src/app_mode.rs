//! Which surface a run uses — upstream `resolveAppMode` (`main.ts`).
//!
//! `--mode rpc` / `--rpc` select RPC, `--mode json` the JSON event stream,
//! and `--print` *or* a non-terminal stdin / stdout select print mode: a
//! piped `pi "msg" | tee out` or `echo ctx | pi "summarise"` must never try
//! to start the TUI.

use std::io::IsTerminal;

use crate::cli::Cli;

/// The run surface for a flag-only invocation (no subcommand).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppMode {
    /// Full-screen TUI.
    Interactive,
    /// One-shot print mode (text, `json` or `json-events` output).
    Print,
    /// JSON-RPC / command envelope over stdio.
    Rpc,
}

/// Resolve the mode from flags and terminal state.
pub fn resolve_app_mode(cli: &Cli, stdin_is_tty: bool, stdout_is_tty: bool) -> AppMode {
    if cli.rpc || cli.mode.as_deref() == Some("rpc") {
        // An explicit `--print` still wins over a bare `--rpc`, as before.
        if cli.print.is_none() {
            return AppMode::Rpc;
        }
    }
    if cli.print_requested() || !stdin_is_tty || !stdout_is_tty {
        return AppMode::Print;
    }
    AppMode::Interactive
}

/// [`resolve_app_mode`] against the real stdin / stdout.
pub fn resolve_app_mode_for_process(cli: &Cli) -> AppMode {
    resolve_app_mode(
        cli,
        std::io::stdin().is_terminal(),
        std::io::stdout().is_terminal(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cli(args: &[&str]) -> Cli {
        let mut full = vec!["pi"];
        full.extend_from_slice(args);
        Cli::try_parse_from_args(full).expect("parses")
    }

    #[test]
    fn non_tty_turns_interactive_into_print() {
        assert_eq!(
            resolve_app_mode(&cli(&[]), true, true),
            AppMode::Interactive
        );
        assert_eq!(resolve_app_mode(&cli(&[]), false, true), AppMode::Print);
        assert_eq!(resolve_app_mode(&cli(&[]), true, false), AppMode::Print);
    }

    #[test]
    fn rpc_ignores_terminal_state() {
        assert_eq!(
            resolve_app_mode(&cli(&["--mode", "rpc"]), false, false),
            AppMode::Rpc
        );
        assert_eq!(
            resolve_app_mode(&cli(&["--rpc"]), false, false),
            AppMode::Rpc
        );
    }

    #[test]
    fn print_and_json_are_print() {
        assert_eq!(
            resolve_app_mode(&cli(&["-p", "x"]), true, true),
            AppMode::Print
        );
        assert_eq!(
            resolve_app_mode(&cli(&["--mode", "json"]), true, true),
            AppMode::Print
        );
    }
}
