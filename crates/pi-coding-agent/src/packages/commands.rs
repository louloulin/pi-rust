//! `pi` package-ecosystem subcommands.
//!
//! Entry point for `pi version`, `pi list-models`, `pi update-models`,
//! `pi install`, `pi remove`, and `pi list`. `main.rs` maps its CLI
//! `Command` variants onto [`PackageCommand`] and calls [`run`], so each
//! `ModeTarget` arm stays a couple of lines.

use std::io;
use std::path::{Path, PathBuf};

use pi_ai::models::Models;
use pi_ai::providers::registry::model_pricing;
use thiserror::Error;

use super::installer::{self, InstallError, RealFetcher};
use super::registry::{Registry, RegistryError};
use super::spec::SpecError;
use crate::exit_codes;
use crate::print_mode::OutputFormat;

/// A resolved package subcommand.
#[derive(Debug, Clone)]
pub enum PackageCommand {
    /// `pi version [--output json]`.
    Version {
        /// Output format (`text` or `json`).
        output: OutputFormat,
    },
    /// `pi list-models [search] [--output json]`.
    ListModels {
        /// Optional fuzzy search over `provider/model` — the same filter
        /// `pi --list-models <search>` applies.
        search: Option<String>,
        /// Output format (`text` or `json`).
        output: OutputFormat,
    },
    /// `pi update-models`.
    UpdateModels,
    /// `pi install <spec> [--dir <root>]`.
    Install {
        /// Package spec.
        spec: String,
        /// Explicit pi root override.
        dir: Option<PathBuf>,
    },
    /// `pi remove <spec> [--dir <root>]`.
    Remove {
        /// Package spec.
        spec: String,
        /// Explicit pi root override.
        dir: Option<PathBuf>,
    },
    /// `pi list [--dir <root>] [--output json]`.
    List {
        /// Explicit pi root override.
        dir: Option<PathBuf>,
        /// Output format (`text` or `json`).
        output: OutputFormat,
    },
}

/// Errors surfaced by package subcommands.
#[derive(Debug, Error)]
pub enum CommandError {
    /// Invalid spec.
    #[error(transparent)]
    Spec(#[from] SpecError),
    /// Install / remove failure.
    #[error(transparent)]
    Install(#[from] InstallError),
    /// Registry read / write failure.
    #[error(transparent)]
    Registry(#[from] RegistryError),
    /// `pi remove` found no matching package.
    #[error("no matching package found for {0}")]
    NotFound(String),
    /// A filesystem operation failed.
    #[error(transparent)]
    Io(#[from] io::Error),
    /// JSON serialization failed.
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    /// Anything else surfaced by a subcommand (e.g. refreshing a remote
    /// catalog). The string is shown verbatim to the user; the exit
    /// code maps to `EX_SOFTWARE` (70) so callers can distinguish
    /// genuine I/O failures from runtime / network ones.
    #[error("{0}")]
    Other(String),
}

impl CommandError {
    /// `sysexits.h`-style exit code for the CLI.
    pub fn exit_code(&self) -> u8 {
        match self {
            CommandError::Spec(_) => exit_codes::flatten(64),
            CommandError::NotFound(_) => exit_codes::flatten(66),
            CommandError::Install(err) => err.exit_code(),
            CommandError::Registry(_) | CommandError::Io(_) => exit_codes::flatten(74),
            CommandError::Json(_) | CommandError::Other(_) => exit_codes::flatten(70),
        }
    }
}

/// Execute a package subcommand, writing results to stdout.
pub fn run(command: PackageCommand, models: &Models) -> Result<(), CommandError> {
    match command {
        PackageCommand::Version { output } => run_version(models, output),
        PackageCommand::ListModels { search, output } => {
            run_list_models(models, search.as_deref(), output)
        }
        PackageCommand::UpdateModels => run_update_models(models),
        PackageCommand::Install { spec, dir } => run_install(&spec, dir.as_deref()),
        PackageCommand::Remove { spec, dir } => run_remove(&spec, dir.as_deref()),
        PackageCommand::List { dir, output } => run_list(dir.as_deref(), output),
    }
}

fn run_version(models: &Models, output: OutputFormat) -> Result<(), CommandError> {
    let version = env!("CARGO_PKG_VERSION");
    let providers = provider_ids(models);
    match output {
        OutputFormat::Json | OutputFormat::JsonEvents => {
            let payload = serde_json::json!({
                "name": "pi",
                "version": version,
                "providers": providers,
            });
            println!("{}", serde_json::to_string(&payload)?);
        }
        OutputFormat::Text => {
            println!("pi {version}");
            println!("providers:");
            for provider in &providers {
                println!("  {provider}");
            }
        }
    }
    Ok(())
}

/// `pi list-models [search]` / `pi --list-models [search]`.
///
/// The optional `search` is a fuzzy query over `provider/model` (upstream's
/// `--list-models [search]`), matched with the same ranker the TUI's
/// completion popovers use. Rows keep the provider-then-id order, which is
/// also the order upstream prints.
fn run_list_models(
    models: &Models,
    search: Option<&str>,
    output: OutputFormat,
) -> Result<(), CommandError> {
    let mut entries = sorted_models(models);
    if let Some(query) = search.map(str::trim).filter(|query| !query.is_empty()) {
        let ranked = pi_tui::fuzzy_rank(&entries, query, |(provider, model)| {
            format!("{provider}/{}", model.id)
        });
        entries = ranked.into_iter().map(|idx| entries[idx].clone()).collect();
    }
    match output {
        OutputFormat::Json | OutputFormat::JsonEvents => {
            let payload = serde_json::json!({
                "models": entries
                    .iter()
                    .map(|(provider, model)| {
                        let pricing = model_pricing(provider, &model.id).map(|p| {
                            serde_json::json!({
                                "inputPer1M": p.input_usd(),
                                "outputPer1M": p.output_usd(),
                                "cacheReadPer1M": p.cache_read_usd(),
                                "cacheWritePer1M": p.cache_write_usd(),
                            })
                        });
                        serde_json::json!({
                            "provider": provider,
                            "id": model.id,
                            "label": model.label,
                            "contextWindow": model.context_window,
                            "maxOutputTokens": model.max_output_tokens,
                            "pricing": pricing,
                        })
                    })
                    .collect::<Vec<_>>(),
            });
            println!("{}", serde_json::to_string(&payload)?);
        }
        OutputFormat::Text => {
            for (provider, model) in &entries {
                let label = model
                    .label
                    .as_deref()
                    .map(|label| format!("  {label}"))
                    .unwrap_or_default();
                let pricing = model_pricing(provider, &model.id)
                    .map(|p| {
                        format!(
                            "  price=$ {:.2}/$ {:.2} per 1M in/out",
                            p.input_usd(),
                            p.output_usd()
                        )
                    })
                    .unwrap_or_default();
                println!(
                    "{}/{}  context={}  max_output_tokens={}{}{}",
                    provider,
                    model.id,
                    model.context_window,
                    model.max_output_tokens,
                    label,
                    pricing
                );
            }
        }
    }
    Ok(())
}

fn run_update_models(models: &Models) -> Result<(), CommandError> {
    // P38: when the user has set `PI_MODELS_CATALOG_URL` to a remote
    // `models.json` (the same envelope shape `pi_ai::Models::load_models_json`
    // parses), refresh it through `pi_ai::ModelsStore` so ETag /
    // `Last-Modified` keep the wire quiet on no-op refreshes. The
    // refreshed body lands in `~/.pi/agent/models-cache.json`; the next
    // process start picks it up via `ModelsStore::cached_models`. Without
    // an env var, the catalog is compiled in (see
    // `main.rs::build_default_models`) and the legacy "0 changes" line
    // tells scripts the command is a no-op.
    if let Ok(url) = std::env::var("PI_MODELS_CATALOG_URL") {
        if let Some(agent_dir) = crate::paths::agent_dir() {
            return run_update_models_via_store(models, &agent_dir.join("models-cache.json"), &url);
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    if !crate::process_env::offline_mode() {
        // Upstream `refreshModelCatalogs`: force every provider's pi.dev catalog.
        let outcome =
            crate::catalog_refresh::refresh_blocking(true).map_err(CommandError::Other)?;
        if !outcome.errors.is_empty() {
            let details: Vec<String> = outcome
                .errors
                .iter()
                .map(|(provider, error)| format!("{provider}: {error}"))
                .collect();
            return Err(CommandError::Other(format!(
                "Could not refresh model catalogs: {}",
                details.join("; ")
            )));
        }
        println!("Model catalogs refreshed");
        return Ok(());
    }
    let count = models.iter().count();
    println!("Model catalogs refreshed: {count} models (0 changes)");
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
fn run_update_models_via_store(
    _models: &Models,
    cache_path: &std::path::Path,
    url: &str,
) -> Result<(), CommandError> {
    // `ModelsStore::refresh_sync` builds its own runtime + client so this
    // module does not need a direct `reqwest` dependency.
    let mut store = pi_ai::ModelsStore::load_or_default(cache_path.to_path_buf());
    let user_agent = concat!("pi-rust/", env!("CARGO_PKG_VERSION"));
    match store.refresh_sync(url, user_agent) {
        Ok(pi_ai::RefreshOutcome::NotModified) => {
            println!(
                "Model catalogs refreshed: 0 changes (etag={:?}, last-modified={:?})",
                store.etag(),
                store.last_modified(),
            );
            Ok(())
        }
        Ok(pi_ai::RefreshOutcome::Updated { provider_count }) => {
            println!(
                "Model catalogs refreshed: {provider_count} providers updated (cache: {})",
                cache_path.display()
            );
            Ok(())
        }
        Err(err) => Err(CommandError::Other(format!("{err}"))),
    }
}

#[cfg(target_arch = "wasm32")]
fn run_update_models_via_store(
    _models: &Models,
    _cache_path: &std::path::Path,
    _url: &str,
) -> Result<(), CommandError> {
    let count = _models.iter().count();
    println!("Model catalogs refreshed: {count} models (0 changes)");
    Ok(())
}

fn run_install(spec: &str, dir: Option<&Path>) -> Result<(), CommandError> {
    let root = installer::resolve_root(dir);
    let cwd = std::env::current_dir()?;
    let entry = installer::install(&root, &cwd, spec, &RealFetcher)?;
    println!("Installed {} ({})", entry.spec, entry.resolved);
    Ok(())
}

fn run_remove(spec: &str, dir: Option<&Path>) -> Result<(), CommandError> {
    let root = installer::resolve_root(dir);
    if installer::remove(&root, spec)? {
        println!("Removed {spec}");
        Ok(())
    } else {
        Err(CommandError::NotFound(spec.to_string()))
    }
}

/// `pi list` — every package the launcher would load, from both places it
/// comes from.
///
/// The registry alone is not an answer to the question a user asks. It
/// records what *this* build's `pi install` put in `<root>/packages.json`,
/// and it is empty on any machine whose packages were installed by the
/// TypeScript binary, which writes `settings.packages[]` and lays the
/// packages out under `<agentDir>/npm/node_modules`. That launcher really
/// does load those extensions — `resolve_declared_packages` is the same
/// function the search path uses — so a `pi list` that reports nothing on
/// such a machine contradicts the next launch. Both sources are resolved
/// through the loader's own resolver, so a package that contributes nothing
/// is named by its [`PackageStatus`] instead of vanishing.
///
/// A package reachable from both is listed once, registry first: the two
/// answers describe the same directory, and the status is the one the
/// launcher computed.
fn run_list(dir: Option<&Path>, output: OutputFormat) -> Result<(), CommandError> {
    let root = installer::resolve_root(dir);
    let registry = Registry::load(&root)?;
    let cwd = std::env::current_dir()?;
    let agent_dir = crate::paths::agent_dir();
    let declared = crate::config::load_packages(&crate::config::ConfigSources::discover(&cwd));
    let resolutions = super::resources::resolve_declared_packages(
        &declared,
        agent_dir.as_deref(),
        &cwd,
        Some(&registry),
    );

    let mut rows: Vec<serde_json::Value> = Vec::new();
    for entry in registry.packages() {
        rows.push(serde_json::json!({
            "name": entry.name,
            "spec": entry.spec,
            "resolved": entry.resolved,
            "origin": "registry",
        }));
    }
    for resolution in &resolutions {
        if rows
            .iter()
            .any(|row| row["name"].as_str() == Some(resolution.name.as_str()))
        {
            continue;
        }
        rows.push(serde_json::json!({
            "name": resolution.name,
            "spec": resolution.source,
            "resolved": resolution.root,
            "origin": "settings",
            "status": resolution.status.reason(),
            "extensions": resolution.extensions,
        }));
    }

    match output {
        OutputFormat::Json | OutputFormat::JsonEvents => {
            let payload = serde_json::json!({ "packages": rows });
            println!("{}", serde_json::to_string(&payload)?);
        }
        OutputFormat::Text => {
            for row in &rows {
                let name = row["name"].as_str().unwrap_or_default();
                let spec = row["spec"].as_str().unwrap_or_default();
                let resolved = row["resolved"].as_str().unwrap_or("-");
                match row["origin"].as_str() {
                    Some("registry") => println!("{name}  {spec}  {resolved}"),
                    // A settings package that loaded nothing is the case
                    // worth explaining: a registry line has no reason
                    // column because nothing can go wrong with it.
                    _ => match row["status"].as_str() {
                        Some(reason) => println!("{name}  {spec}  {reason}"),
                        None => println!("{name}  {spec}  {resolved}"),
                    },
                }
            }
        }
    }
    Ok(())
}

fn provider_ids(models: &Models) -> Vec<String> {
    let mut providers: Vec<String> = models
        .iter()
        .map(|(provider, _)| provider.to_string())
        .collect();
    providers.sort();
    providers.dedup();
    providers
}

fn sorted_models(models: &Models) -> Vec<(String, pi_protocol::Model)> {
    let mut entries: Vec<(String, pi_protocol::Model)> = models
        .iter()
        .map(|(provider, model)| (provider.to_string(), model.clone()))
        .collect();
    entries.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.id.cmp(&b.1.id)));
    entries
}
