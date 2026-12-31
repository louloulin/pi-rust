//! `pi-evals` command line.
//!
//! ```text
//! pi-evals [docs] [--provider P --model M] [--runs-per-variant N] [-t PATTERN] [FILE.docs.eval.ts ...]
//! pi-evals host  [--suite S] [--case C] [--repetitions N] [--live] [--out DIR] [--json] [--no-artifacts]
//! ```
//!
//! `docs` (the default) is the TS `eval:docs` paired documentation
//! comparison through Docker; `host` runs the offline suites.

use std::path::PathBuf;
use std::process::ExitCode;

use pi_evals::cli::{artifact_run_id, parse_eval_cli, run_docs_comparison, DocsRunConfig};
use pi_evals::docker::{current_owner, SystemProcessRunner};
use pi_evals::host_cli::run_host_cli;

fn docs(args: &[String]) -> Result<bool, String> {
    let environment = |name: &str| std::env::var(name).ok();
    let cli = parse_eval_cli(args, &environment).map_err(|error| error.0)?;
    let package_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let repository_root = package_root
        .parent()
        .and_then(|crates| crates.parent())
        .and_then(|workspace| workspace.parent())
        .map_or_else(|| package_root.clone(), PathBuf::from);
    let config = DocsRunConfig {
        package_root,
        repository_root,
        agent_dir: std::env::var_os("PI_CODING_AGENT_DIR").map(PathBuf::from),
        home: std::env::var_os("HOME").map(PathBuf::from),
        artifact_owner: current_owner(),
        run_id: artifact_run_id(),
    };
    let outcome =
        run_docs_comparison(&SystemProcessRunner, &cli, &config).map_err(|error| error.0)?;
    Ok(outcome.report.blocked_pairs.is_empty())
}

#[tokio::main]
async fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("host") => run_host_cli(args[1..].to_vec()).await,
        Some("docs") => docs(&args[1..]),
        _ => docs(&args),
    };
    match result {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(message) => {
            eprintln!("error: {message}");
            ExitCode::FAILURE
        }
    }
}
