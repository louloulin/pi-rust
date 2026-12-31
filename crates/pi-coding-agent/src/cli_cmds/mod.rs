//! CLI subcommands that upstream dispatches on the raw argv before
//! `parseArgs` (`main.ts`: auth → package commands → config → mcp), plus the
//! print-and-exit surfaces (`--help`, `--list-models`).
//!
//! One module per subcommand; `main.rs` only dispatches. Every entry point
//! returns a process exit code instead of exiting, so the caller owns the
//! process lifecycle.

pub mod auth;
pub mod config;
pub mod config_selector;
pub mod help;
pub mod list_models;
pub mod package;

use pi_ai::models::Models;

/// Run a raw-argv subcommand when `args[0]` names one (`auth`, `install`,
/// `remove`, `uninstall`, `update`, `list`, `config`, `mcp`), in upstream's
/// order. `args` excludes the program name. `models` builds the catalog for
/// the commands that need it. Returns `None` when `args[0]` is something
/// else, so normal parsing proceeds.
pub fn run_raw_subcommand(args: &[String], models: &dyn Fn() -> Models) -> Option<i32> {
    let first = args.first()?.as_str();
    match first {
        "auth" => Some(auth::run(args, models)),
        word if package::is_package_command(word) => package::run(args, models),
        "config" => Some(config::run(args)),
        "mcp" => Some(run_mcp(args[1..].to_vec())),
        _ => None,
    }
}

/// `pi mcp <args>` — hands the arguments to the MCP module.
pub fn run_mcp(args: Vec<String>) -> i32 {
    match crate::mcp::cli::run(args) {
        Ok(code) => code,
        Err(err) => {
            eprintln!("Error: {err:#}");
            1
        }
    }
}
