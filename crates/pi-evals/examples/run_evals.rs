//! `run_evals` — the Rust analogue of the upstream `npm run eval:host`.
//!
//! Equivalent to `pi-evals host`; see `pi_evals::host_cli` for the flags.
//!
//! ```text
//! cargo run -p pi-evals --example run_evals -- [OPTIONS]
//! ```
//!
//! Exits non-zero when any case failed, so CI can gate on it.

use std::process::ExitCode;

#[tokio::main]
async fn main() -> ExitCode {
    match pi_evals::host_cli::run_host_cli(std::env::args().skip(1).collect()).await {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(message) => {
            eprintln!("error: {message}");
            ExitCode::FAILURE
        }
    }
}
