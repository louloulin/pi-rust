//! `pi` binary entry point.

use std::process::ExitCode;
use std::sync::Arc;

use pi_ai::models::Models;
use pi_ai::providers::{load_discovered_catalogs, DiscoveredCatalog};
use pi_ai::stream::SharedStreamFn;
use pi_ai::{default_provider_auth_context, Credential, CredentialStore, FileCredentialStore};
use pi_coding_agent::app_mode::AppMode;
use pi_coding_agent::cli::{Cli, Command};
use pi_coding_agent::commands::session::new_session_id;
use pi_coding_agent::config::{
    load_agent_retry_policy_default, load_compaction_settings_default,
    load_fullscreen_exit_output_default, load_permission_mode_default,
    load_provider_retry_policy_default, load_quiet_startup_default,
};
use pi_coding_agent::extensions::js_loader::ExtensionSource;
use pi_coding_agent::extensions::ui_bridge::TuiUi;
use pi_coding_agent::extensions::wiring::{self, ExtensionLoadOptions};
use pi_coding_agent::interactive::{run_interactive, InteractiveOptions};
use pi_coding_agent::model_select;
use pi_coding_agent::packages::{commands as package_commands, PackageCommand};
use pi_coding_agent::paths;
use pi_coding_agent::print_mode::OutputFormat;
use pi_coding_agent::print_mode::{run_print_mode_with, PrintInputs, PrintModeOptions};
use pi_coding_agent::provider::{ProviderRouter, RouterAuth};
use pi_coding_agent::resource_loader::{
    build_cli_prompt_templates_with_extensions, build_cli_system_prompt_with_extensions,
    resolve_cli_project_trust,
};
use pi_coding_agent::startup_log;
use pi_coding_agent::startup_session::SessionPlan;
use pi_coding_agent::tool_permission::PermissionMode;
use pi_coding_agent::tui_log_sink::TuiAwareWriter;
use pi_extensions::DiscoveredResources;
use pi_protocol::{Model, ProviderId};

/// The print-mode output format `--output-format` / `--mode` ask for.
///
/// `--mode json` is upstream's NDJSON event stream, which is the surface this
/// port calls `json-events`; the spelling difference is documented in
/// `docs/PARITY_VERIFICATION_2026-10-12.md` rather than papered over, because
/// the per-event field names still differ between the two.
fn print_output_format(cli: &Cli) -> OutputFormat {
    match cli.mode.as_deref() {
        Some("json") => OutputFormat::JsonEvents,
        _ => cli.output_format,
    }
}

fn detect_mode_target(cli: &Cli) -> ModeTarget {
    match cli.command.as_ref() {
        Some(Command::Print { .. }) => ModeTarget::Print,
        Some(Command::Rpc) => ModeTarget::Rpc,
        Some(Command::Session { .. }) => ModeTarget::Session,
        Some(Command::Version { .. })
        | Some(Command::Mcp { .. })
        | Some(Command::UpdateModels)
        | Some(Command::ListModels { .. }) => ModeTarget::Packages,
        Some(Command::Interactive) => ModeTarget::Interactive,
        // Upstream `resolveAppMode`: `--mode` / `--print` / `--rpc`, and a
        // non-terminal stdin or stdout turns interactive into print.
        None => match pi_coding_agent::app_mode::resolve_app_mode_for_process(cli) {
            AppMode::Interactive => ModeTarget::Interactive,
            AppMode::Print => ModeTarget::Print,
            AppMode::Rpc => ModeTarget::Rpc,
        },
    }
}

/// Build the process router.
///
/// Credentials come from `~/.pi/agent/auth.json` first (a stored credential
/// owns its provider), then from the process environment — the same precedence
/// the TypeScript build gets from `AuthStorage`. `--api-key`, when given,
/// outranks both for `resolved_model`'s provider. `from_env*` keeps its
/// store-free behaviour for embedders and tests.
///
/// `resolved_model` is optional because the caller may not know the model yet:
/// when `--model`/`--provider` named none, the router is built first and then
/// asked which catalogue entry it can actually reach ([`default_model`]),
/// exactly as upstream builds its `ModelRuntime` before `findInitialModel`.
fn build_router(cli: &Cli, resolved_model: Option<&Model>) -> ProviderRouter {
    let explicit_api_key = cli
        .api_key
        .as_ref()
        .filter(|key| !key.is_empty())
        .zip(resolved_model)
        .map(|(key, model)| (model.provider.0.clone(), key.clone()));
    ProviderRouter::from_env_with_auth(
        |name| std::env::var(name).ok(),
        load_provider_retry_policy_default(),
        RouterAuth {
            credentials: Arc::new(FileCredentialStore::new(paths::auth_json_path())),
            auth_context: default_provider_auth_context(),
            explicit_api_key,
        },
    )
}

/// Merge the model catalogs the TypeScript build discovered into `models`.
///
/// `~/.pi/agent/models-store.json` is where a provider the user invented
/// (`lumos`, `sub`, `opencode-go`, …) records its `api` family and `baseUrl`.
/// Nothing else in this build knows them, so without this merge
/// `--model lumos/deepseek-v4.1-flash` does not resolve at all and print mode
/// silently runs the catalogue default instead.
///
/// A provider the catalogue already knows keeps its curated built-in entry
/// unless the stored catalog is newer than the built-in model data
/// (`BUILTIN_MODEL_DATA_GENERATED_AT_MS`, upstream `withRemoteCatalog`): then
/// its models override the built-ins by id and add new ones, and OpenRouter's
/// personalized entry replaces the list (see
/// [`pi_coding_agent::catalog_refresh::apply_store_catalog`]).
///
/// Returns the catalogs that were merged, so the caller can register their
/// adapters on the router (see [`register_discovered_providers`]).
fn merge_discovered_catalogs(models: &mut Models) -> Vec<DiscoveredCatalog> {
    let Some(agent_dir) = paths::agent_dir() else {
        return Vec::new();
    };
    let path = agent_dir.join("models-store.json");
    let discovered = match load_discovered_catalogs(&path) {
        Ok(discovered) => discovered,
        Err(error) => {
            startup_log::log_message(&format!("pi: {}: {error}", path.display()));
            return Vec::new();
        }
    };
    for skipped in &discovered.skipped {
        startup_log::log_message(&format!(
            "pi: models-store.json: skipped provider `{}`: {}",
            skipped.provider_id, skipped.reason
        ));
    }

    let mut merged = Vec::new();
    for catalog in discovered.catalogs {
        let provider = ProviderId::new(&catalog.provider_id);
        let existing: Vec<Model> = models
            .iter()
            .filter(|(id, _)| *id == &provider)
            .map(|(_, model)| model.clone())
            .collect();
        if !existing.is_empty() {
            if let Some(updated) = pi_coding_agent::catalog_refresh::apply_store_catalog(
                &existing,
                &provider,
                &catalog,
                pi_ai::BUILTIN_MODEL_DATA_GENERATED_AT_MS,
            ) {
                models.set_provider(provider, updated);
            }
            continue;
        }
        // Entries that carry no `api`/`baseUrl` at all leave not even one
        // adapter to register. Merging them would only move the failure to
        // `require` with a message that names nothing useful. A catalog whose
        // entries *do* disagree is fine: each pair gets its own adapter, so
        // all of its models stay streamable.
        if catalog.transports().is_empty() {
            startup_log::log_message(&format!(
                "pi: models-store.json: skipped provider `{}`: no usable api/baseUrl",
                catalog.provider_id
            ));
            continue;
        }
        let entries = catalog.to_models(&provider);
        if !entries.is_empty() {
            models.set_provider(provider, entries);
            merged.push(catalog);
        }
    }
    // `Model` has no `reasoning` field, so the flag is parked in a
    // process-wide overlay that `thinking::model_supports_thinking` reads.
    pi_ai::providers::record_discovered_reasoning(&merged);
    merged
}

/// Register a streaming adapter for each discovered provider the router does
/// not already cover.
///
/// The credential is read once per provider: an api-key credential lends its
/// `key`, an OAuth credential its `access` token — this build reads stored
/// tokens but never refreshes them. A provider with no stored credential is
/// left unregistered so `require` reports it, rather than streaming with an
/// empty bearer and failing server-side.
/// Register streaming adapters for providers declared in `~/.pi/agent/models.json`.
///
/// Unlike [`register_discovered_providers`], an explicit declaration wins over
/// an existing registration with the same id: `models.json` is an overlay (a
/// user pointing `openai` at their own mirror expects that mirror to carry the
/// traffic), so the `has_provider` guard is deliberately absent.
fn register_models_json_providers(
    router: &mut ProviderRouter,
    specs: &[pi_ai::CustomProviderSpec],
) {
    for spec in specs {
        // auth.json wins; the file's own `apiKey` (literal, `$VAR` or
        // `!command`) is the fallback, as in upstream `composeApiKeyAuth`.
        let configured_key = spec
            .api_key
            .as_deref()
            .and_then(|raw| pi_ai::auth::config_value::resolve_config_value(raw, None))
            .map(|key| key.trim().to_string())
            .filter(|key| !key.is_empty());
        let token = stored_credential_token(router.credential_store().as_ref(), &spec.id)
            .or(configured_key);
        // A provider that only carries `headers` needs no key.
        let token = match token {
            Some(token) => token,
            None if spec.headers.is_some() && !spec.auth_header => String::new(),
            None => {
                startup_log::log_message(&format!(
                    "pi: models.json provider `{}` has no credential; add `apiKey` to \
                     models.json or {{\"type\": \"api_key\", \"key\": \"…\"}} under its \
                     id in auth.json to use it",
                    spec.id
                ));
                continue;
            }
        };
        for api in std::iter::once(spec.api).chain(spec.extra_apis.iter().copied()) {
            if let Err(error) =
                router.register_provider(&spec.id, api, spec.base_url.clone(), Some(token.clone()))
            {
                startup_log::log_message(&format!(
                    "pi: models.json provider `{}` not registered: {error}",
                    spec.id
                ));
            }
        }
        if spec.headers.is_some() || spec.auth_header {
            let headers = spec.headers.clone();
            let auth_key = spec
                .auth_header
                .then(|| spec.api_key.clone().unwrap_or_else(|| token.clone()));
            router.wrap_provider_adapters(&spec.id, |adapter| {
                pi_ai::model_config::ConfigHeadersStreamFn::shared(
                    adapter,
                    headers.clone(),
                    auth_key.clone(),
                    None,
                )
            });
        }
    }
}

fn register_discovered_providers(router: &mut ProviderRouter, catalogs: &[DiscoveredCatalog]) {
    for catalog in catalogs {
        if router.has_provider(&catalog.provider_id) {
            continue;
        }
        // One provider can serve several protocols, so register an adapter
        // per `(api, baseUrl)` pair rather than picking one and leaving the
        // rest of the catalog unstreamable.
        let transports = catalog.transports();
        if transports.is_empty() {
            continue;
        }
        let Some(token) =
            stored_credential_token(router.credential_store().as_ref(), &catalog.provider_id)
        else {
            startup_log::log_message(&format!(
                "pi: provider `{}` is configured but has no stored credential; \
                 run `/login {}` to use it",
                catalog.provider_id, catalog.provider_id
            ));
            continue;
        };
        for (api, base_url) in transports {
            if let Err(error) = router.register_provider(
                &catalog.provider_id,
                api,
                Some(base_url),
                Some(token.clone()),
            ) {
                startup_log::log_message(&format!(
                    "pi: provider `{}`: {error}",
                    catalog.provider_id
                ));
            }
        }
    }
}

/// The bearer token a stored credential lends `provider_id`, if any.
///
/// `block_on` mirrors `provider.rs`: every store read is synchronous
/// underneath, so the bridge never waits on a reactor.
fn stored_credential_token(store: &dyn CredentialStore, provider_id: &str) -> Option<String> {
    let credential = futures::executor::block_on(store.read(provider_id, None))
        .ok()
        .flatten()?;
    let token = match credential {
        Credential::ApiKey(api_key) => api_key.key,
        Credential::OAuth(oauth) => Some(oauth.access),
    };
    token
        .map(|token| token.trim().to_string())
        .filter(|token| !token.is_empty())
}

/// Resolve `--model` / `--provider` the way upstream `resolveCliModel` does
/// (see [`pi_coding_agent::model_resolver`]). `Ok(None)` means only "no
/// `--model` was requested"; an unresolvable one is an error, never a silent
/// fallback to the default provider.
fn resolve_requested_model(
    models: &Models,
    cli: &Cli,
) -> Result<Option<pi_coding_agent::model_resolver::CliModel>, String> {
    let provider = cli
        .provider
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty());
    let Some(raw) = cli
        .model
        .as_deref()
        .map(str::trim)
        .filter(|raw| !raw.is_empty())
    else {
        return match provider {
            Some(provider) => Err(format!(
                "--provider requires --model (for example: --provider {provider} --model <pattern>)"
            )),
            None => Ok(None),
        };
    };
    // Credentials only break ties between providers serving the same id; an
    // inline `--api-key` goes to whichever provider is selected, so stored
    // credentials must not choose it. A provider counts as credentialed when
    // `auth.json` holds an entry for it or one of its API-key env vars is set
    // (upstream `hasConfiguredAuth`).
    let store = FileCredentialStore::new(paths::auth_json_path());
    let inline_key = cli.api_key.is_some();
    let usable = |provider: &str| {
        !inline_key
            && pi_coding_agent::cli_cmds::auth::provider_has_configured_auth(&store, provider)
    };
    pi_coding_agent::model_resolver::resolve_cli_model(
        models,
        provider,
        raw,
        cli.thinking.is_some(),
        &usable,
    )
    .map(Some)
}

/// A subcommand's `i32` exit status as a process [`ExitCode`].
fn exit_code(code: i32) -> ExitCode {
    ExitCode::from(u8::try_from(code).unwrap_or(1))
}

/// The catalog the raw-argv commands (`pi auth`, `pi update --models`)
/// resolve against: built-ins, `models.json` and `models-store.json`.
fn build_catalog_for_commands() -> Models {
    let (mut models, _) = build_default_models();
    merge_discovered_catalogs(&mut models);
    models
}

/// What [`choose_model`] decided for the session.
struct ModelChoice {
    /// The model the flags (`--model`, or the `--models` / `enabledModels`
    /// scope) asked for; `None` lets interactive mode pick its default.
    requested: Option<Model>,
    /// The model the run starts on.
    resolved: Model,
    /// The thinking level the session starts on.
    thinking_level: pi_agent_core::ThinkingLevel,
    /// `--models`: the ordered `provider/id` scope for the Ctrl+P cycle.
    scope: Option<Vec<String>>,
}

/// Resolve the session model once extensions have registered their
/// providers — upstream `buildSessionOptions` + `findInitialModel`.
///
/// Order: `--model` (with the custom-id fallback), else the first
/// `--models` / `enabledModels` scope entry (the saved default when it is in
/// scope) for a fresh session, else the saved / catalog default. A
/// non-interactive run with nothing reachable exits 1; an unreachable
/// selection reports the missing credential.
fn choose_model(
    cli: &Cli,
    models: &Models,
    router: &ProviderRouter,
    target_mode: ModeTarget,
    session_plan: &SessionPlan,
) -> Result<ModelChoice, ExitCode> {
    let cli_model = resolve_requested_model(models, cli).map_err(|message| {
        eprintln!("pi: {message}");
        ExitCode::from(pi_coding_agent::exit_codes::flatten(78))
    })?;
    // Upstream announces the custom-id fallback on stderr so a mistyped id is
    // visible even when the provider happens to accept it.
    if let Some(warning) = cli_model.as_ref().and_then(|m| m.warning.as_deref()) {
        eprintln!("Warning: {warning}");
    }
    let mut model_thinking = cli_model.as_ref().and_then(|m| m.thinking);
    let mut requested = cli_model.map(|m| m.model);

    // `--models <patterns>` (else the `enabledModels` setting) resolves
    // against the models that have credentials (upstream `getAvailable`).
    let reachable = |model: &Model| model.provider.0 != "faux" && router.require(model).is_ok();
    let patterns = match cli.models.as_deref() {
        Some(raw) => Some(pi_coding_agent::model_resolver::split_model_patterns(raw)),
        None => pi_coding_agent::config::load_enabled_models(
            &pi_coding_agent::config::ConfigSources::discover(
                &std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from(".")),
            ),
        ),
    };
    let mut scope = None;
    if let Some(patterns) = patterns.filter(|patterns| !patterns.is_empty()) {
        let available: Vec<Model> = models
            .iter()
            .map(|(_, model)| model.clone())
            .filter(|model| reachable(model))
            .collect();
        let (scoped, warnings) =
            pi_coding_agent::model_resolver::resolve_model_scope(&patterns, &available);
        for warning in warnings {
            eprintln!("Warning: {warning}");
        }
        let fresh_session = !matches!(session_plan, SessionPlan::Existing(_));
        if requested.is_none() && fresh_session && !scoped.is_empty() {
            let saved = model_select::saved_default_model(models);
            let pick = saved
                .and_then(|saved| {
                    scoped.iter().find(|entry| {
                        entry.model.provider == saved.provider && entry.model.id == saved.id
                    })
                })
                .unwrap_or(&scoped[0]);
            requested = Some(pick.model.clone());
            if cli.thinking.is_none() {
                model_thinking = pick.thinking;
            }
        }
        if cli.models.is_some() && !scoped.is_empty() {
            scope = Some(
                scoped
                    .iter()
                    .map(|entry| format!("{}/{}", entry.model.provider, entry.model.id))
                    .collect(),
            );
        }
    }

    // `--api-key` is a runtime key for one provider, so it is meaningless
    // without a model to attach it to (upstream: an error, exit 1).
    if let Some(key) = cli.api_key.as_deref().filter(|key| !key.is_empty()) {
        let Some(model) = requested.as_ref() else {
            eprintln!(
                "Error: --api-key requires a model to be specified via --model, --provider/--model, or --models"
            );
            return Err(ExitCode::from(1));
        };
        // The router bound the key to the model it could resolve before
        // extensions loaded; a model only an extension (or the scope)
        // supplied gets its adapter re-registered with the key here.
        if router.require(model).is_err() {
            let base_url = pi_ai::providers::registry::BUILTIN_PROVIDERS
                .iter()
                .find(|spec| spec.id == model.provider.0)
                .map(|spec| spec.default_base_url.to_string());
            if let Err(error) = router.register_provider(
                &model.provider.0,
                model.api,
                base_url,
                Some(key.to_string()),
            ) {
                startup_log::log_message(&format!(
                    "pi: --api-key for {}: {error}",
                    model.provider.0
                ));
            }
        }
    } else if cli.api_key.is_some() && requested.is_none() {
        eprintln!(
            "Error: --api-key requires a model to be specified via --model, --provider/--model, or --models"
        );
        return Err(ExitCode::from(1));
    }

    // A resumed session continues in the model and thinking level it was
    // left in (upstream `createAgentSession`). `--model` / `--thinking` win;
    // a saved model that is gone or has no credentials falls back to the
    // normal choice with a warning.
    let mut restored_model = None;
    let mut restored_thinking = None;
    let mut restore_failed = None;
    if let SessionPlan::Existing(reference) = session_plan {
        if let Some(saved) =
            pi_coding_agent::session_store::read_session_settings(&reference.database)
        {
            if requested.is_none() {
                if let Some((provider, model_id)) = saved.model {
                    match models
                        .get_model(&pi_protocol::ProviderId::new(provider.as_str()), &model_id)
                        .filter(|model| router.require(model).is_ok())
                    {
                        Some(model) => restored_model = Some(model.clone()),
                        None => restore_failed = Some(format!("{provider}/{model_id}")),
                    }
                }
            }
            restored_thinking = saved
                .thinking_level
                .as_deref()
                .and_then(pi_coding_agent::thinking::parse_thinking_level);
        }
    }

    let resolved = match requested.clone().or(restored_model) {
        Some(model) => model,
        // Upstream exits when a non-interactive run has no usable model;
        // answering from the `faux` test double instead would look like a
        // real reply.
        None if matches!(target_mode, ModeTarget::Print | ModeTarget::Rpc) => {
            match model_select::try_select_default_model(
                models,
                model_select::saved_default_model(models),
                &reachable,
            ) {
                Some(model) => model,
                None => {
                    eprintln!("{}", no_models_available_message());
                    return Err(ExitCode::from(1));
                }
            }
        }
        None => default_model(models, router),
    };
    if let Err(err) = router.require(&resolved) {
        eprintln!("pi: {err}");
        return Err(ExitCode::from(err.exit_code()));
    }
    if let Some(saved) = restore_failed {
        eprintln!(
            "Warning: Could not restore model {saved}. Using {}/{}",
            resolved.provider.0, resolved.id
        );
    }

    // The level the session starts on. `--thinking` outranks the
    // `:<level>` shorthand (of `--model` or the picked scope entry), which
    // outranks the saved `modelThinkingLevels["provider/modelId"]` entry,
    // which outranks the global `defaultThinkingLevel` — the ladder
    // upstream's `_getThinkingLevelForModelSwitch` walks. Each mode clamps
    // it to what the model can honour before it reaches a provider.
    let thinking_level = match cli.thinking.as_deref() {
        Some(raw) => match pi_coding_agent::thinking::parse_thinking_level(raw) {
            Some(level) => Some(level),
            None => {
                eprintln!(
                    "pi: --thinking {raw:?} must be one of {}; using the configured level",
                    pi_coding_agent::thinking::available_levels_list()
                );
                None
            }
        },
        None => None,
    }
    .or(model_thinking)
    .or(restored_thinking)
    .unwrap_or_else(|| {
        pi_coding_agent::config::thinking_level_for_model_default(
            &resolved.provider.0,
            &resolved.id,
        )
    });

    Ok(ModelChoice {
        requested,
        resolved,
        thinking_level,
        scope,
    })
}

/// The flags loaded extensions registered with `pi.registerFlag`.
fn registered_extension_flags(
    runtime: &tokio::runtime::Runtime,
    loaded: &wiring::ExtensionLoadOutcome,
) -> Vec<pi_extensions::cli_flags::RegisteredFlag> {
    loaded
        .runtime
        .host()
        .map(|host| runtime.block_on(host.registered_flags()))
        .unwrap_or_default()
}

/// Upstream `applyExtensionFlagValues`: every unknown `--flag` must name a
/// flag a loaded extension registered, and a string flag needs a value.
/// Errors are printed in upstream's `Error: ...` shape and exit 1.
fn validate_extension_flags(
    runtime: &tokio::runtime::Runtime,
    loaded: &wiring::ExtensionLoadOutcome,
    cli: &Cli,
) -> Result<(), ExitCode> {
    if cli.extension_flags.is_empty() {
        return Ok(());
    }
    let registered = registered_extension_flags(runtime, loaded);
    let mut errors = Vec::new();
    let mut unknown = Vec::new();
    for (name, value) in &cli.extension_flags {
        match registered.iter().find(|flag| &flag.name == name) {
            None => unknown.push(format!("--{name}")),
            Some(flag) if flag.kind == "string" && value.is_none() => {
                errors.push(format!("Extension flag \"--{name}\" requires a value"))
            }
            Some(_) => {}
        }
    }
    if !unknown.is_empty() {
        errors.push(format!(
            "Unknown option{}: {}",
            if unknown.len() == 1 { "" } else { "s" },
            unknown.join(", ")
        ));
    }
    if errors.is_empty() {
        return Ok(());
    }
    for error in errors {
        eprintln!("Error: {error}");
    }
    Err(ExitCode::from(1))
}

/// `pi --help` / `pi --list-models [search]`: load extensions headlessly
/// (their flags and providers belong in the answer), print, exit.
fn run_metadata_command(
    cli: &Cli,
    mut models: Models,
    mut router: ProviderRouter,
    model_registry_host: Arc<dyn pi_extensions::model_registry::ModelRegistryHost>,
) -> ExitCode {
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(err) => {
            eprintln!("pi: failed to build tokio runtime: {err}");
            return ExitCode::from(pi_coding_agent::exit_codes::flatten(70));
        }
    };
    let loaded = load_extensions(
        &runtime,
        cli,
        "print",
        false,
        UiBridges {
            reload: false,
            ui: None,
            ui_region_host: None,
            session_state: None,
            model_registry: Some(model_registry_host),
            session_environment: Default::default(),
        },
    );
    if cli.help {
        let flags: Vec<pi_coding_agent::cli_cmds::help::ExtensionFlagHelp> =
            registered_extension_flags(&runtime, &loaded)
                .into_iter()
                .map(|flag| pi_coding_agent::cli_cmds::help::ExtensionFlagHelp {
                    name: flag.name,
                    kind: flag.kind,
                    description: flag.description,
                })
                .collect();
        print!("{}", pi_coding_agent::cli_cmds::help::help_text(&flags));
        return ExitCode::SUCCESS;
    }
    wiring::apply_registered_providers(&mut router, &mut models, loaded.runtime.providers());
    let search = cli
        .list_models
        .as_deref()
        .filter(|search| !search.is_empty());
    pi_coding_agent::cli_cmds::list_models::list_models(
        &models,
        search,
        &|model| model.provider.0 != "faux" && router.require(model).is_ok(),
        &no_models_available_message(),
    );
    ExitCode::SUCCESS
}

/// Upstream `formatNoModelsAvailableMessage`.
fn no_models_available_message() -> String {
    let docs = pi_coding_agent::system_prompt::pi_docs_paths()
        .map(|paths| paths.docs)
        .unwrap_or_else(|| std::path::PathBuf::from("docs"));
    format!(
        "No models available. Use /login to log into a provider via OAuth or API key. See:\n  {}\n  {}",
        docs.join("providers.md").display(),
        docs.join("models.md").display()
    )
}

fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .with_target(false)
        // Logs must never land on stdout: print mode's `json-events`
        // feed and RPC mode both promise that stdout carries nothing
        // but their own payloads. Stderr is the right sink for both —
        // EXCEPT while the interactive TUI owns the screen, where stderr
        // is the same tty the frame writer is using (see `TuiAwareWriter`).
        .with_writer(TuiAwareWriter)
        .init();

    // A panic report is a diagnostic like any other, and the default
    // hook's stderr is the TUI's tty. Installed after the subscriber so
    // the two agree on where a diagnostic goes.
    pi_coding_agent::tui_log_sink::install_panic_hook();

    // Upstream `setupCli` + `--offline` (`args.includes("--offline")`):
    // before any runtime thread exists and before the raw-argv commands.
    let raw_args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    pi_coding_agent::process_env::apply_startup_env(raw_args.iter().any(|a| a == "--offline"));

    // `pi auth` / `install` / `remove` / `uninstall` / `update` / `list` /
    // `config` / `mcp` run on the raw argv before anything else, in
    // upstream's order (`main.ts`): no catalog / router / session setup.
    if let Some(code) =
        pi_coding_agent::cli_cmds::run_raw_subcommand(&raw_args, &build_catalog_for_commands)
    {
        return exit_code(code);
    }

    let cli = match Cli::try_parse_with_aliases() {
        Ok(cli) => cli,
        Err(err) => {
            // `clap`'s error type already prints to stdout/stderr as
            // appropriate; just propagate the suggested exit code.
            err.exit();
        }
    };
    // `--version` prints and stops before anything that could fail (a bad
    // `--model`, an unreadable catalog), as upstream checks it right after
    // `parseArgs`.
    if cli.version {
        println!("{}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }
    if let Some(Command::Mcp { args }) = cli.command.as_ref() {
        return exit_code(pi_coding_agent::cli_cmds::run_mcp(args.clone()));
    }
    // Unknown `--flag[=value]` options are extension flags: every extension
    // host this process boots (including `/reload`) reads them through
    // `pi.getFlag`. Names no extension registers are rejected after load.
    pi_extensions::cli_flags::set_cli_flag_values(cli.extension_flags.clone());

    // A malformed `--tools` list (names mixed with `+name` / `-name`
    // modifiers) is rejected before any mode runs, so print / rpc /
    // interactive all agree. Unknown names are not: they may name an
    // extension tool that registers later.
    if let Err(message) = validate_tool_selection(&cli) {
        eprintln!("pi: {message}");
        return ExitCode::from(pi_coding_agent::exit_codes::flatten(64));
    }

    // `--mode` is a closed set. Upstream rejects the unknown value before any
    // provider work with this exact wording and exit 1; accepting it silently
    // would run an interactive session for a script that asked for JSON.
    if let Some(mode) = cli.mode.as_deref() {
        if !matches!(mode, "text" | "json" | "rpc") {
            eprintln!("Error: Invalid mode \"{mode}\". Valid values: text, json, rpc");
            return ExitCode::from(1);
        }
    }

    // `--tui-mode` / `--use-theme` / `--no-themes` used to be parsed and
    // ignored. Both are interactive-only, so they are resolved here — before
    // the TUI takes the screen — and a bad value is reported in upstream's
    // `Error: <message>` shape with exit 1 rather than silently ignored.
    // An absent `--tui-mode` stays `None` so the `tuiMode` setting decides.
    let tui_mode_flag =
        match pi_coding_agent::theme_selection::parse_tui_mode_flag(cli.tui_mode.as_deref()) {
            Ok(flag) => flag,
            Err(message) => {
                eprintln!("Error: {message}");
                return ExitCode::from(1);
            }
        };
    // `--storage` names the session backend. JSONL is the default because
    // it is the only layout the TypeScript build can read; `sqlite` selects
    // the `pi-session` database. A bad value is rejected before any mode
    // runs, in the same shape as `--mode`.
    let storage = match pi_coding_agent::session_store::parse_storage(&cli.storage) {
        Ok(storage) => storage,
        Err(message) => {
            eprintln!("Error: {message}");
            return ExitCode::from(1);
        }
    };

    pi_coding_agent::theme_selection::install_theme_sources(cli.theme.as_deref(), cli.no_themes);
    let theme_selection = match pi_coding_agent::theme_selection::resolve_theme(
        cli.use_theme.as_deref(),
        cli.no_themes,
    ) {
        Ok(selection) => selection,
        Err(message) => {
            eprintln!("Error: {message}");
            return ExitCode::from(1);
        }
    };

    // `pi --export <session.jsonl> [output.html]` is a pure file
    // transform: handle it before the provider router so it works with no
    // API key configured (upstream `main.ts` does the same, printing
    // `Exported to: <path>` / `Error: <message>`).
    if let Some(export) = cli.export.as_ref() {
        let input = &export[0];
        let output = export.get(1).map(std::path::PathBuf::as_path);
        return run_export_cli(input, output);
    }

    // `pi --clear-history` is the explicit cleanup entry point for the
    // cross-session prompt history (LUM-1319): it deletes the file and exits,
    // before the provider router, so it works with no credentials configured.
    if cli.clear_history {
        return clear_prompt_history_cli();
    }

    // Decide the run target *before* any startup-notice-emitting code
    // runs. The interactive target silences stderr for the
    // startup_log::log_message channel so extension-load noise does not
    // race the TUI's first alt-screen frame; non-interactive targets
    // keep the historical behaviour of mirroring each notice to stderr.
    let target_mode = detect_mode_target(&cli);
    startup_log::set_mirror_to_stderr(target_mode != ModeTarget::Interactive);

    // Extension flags only mean something to a run that loads extensions;
    // the session / catalog subcommands never do, so an unknown option there
    // is reported the way upstream reports one no extension claimed.
    if matches!(target_mode, ModeTarget::Session | ModeTarget::Packages)
        && !cli.extension_flags.is_empty()
    {
        let names: Vec<String> = cli
            .extension_flags
            .iter()
            .map(|(name, _)| format!("--{name}"))
            .collect();
        eprintln!(
            "Error: Unknown option{}: {}",
            if names.len() == 1 { "" } else { "s" },
            names.join(", ")
        );
        return ExitCode::from(1);
    }
    if target_mode == ModeTarget::Rpc && !cli.file_args.is_empty() {
        eprintln!("Error: @file arguments are not supported in RPC mode");
        return ExitCode::from(1);
    }
    if let Err(message) = pi_coding_agent::startup_session::validate_session_flags(&cli) {
        eprintln!("Error: {message}");
        return ExitCode::from(1);
    }

    // Upstream `runMigrations(cwd)`, then pin project trust for this cwd so
    // every settings read skips an untrusted `.pi/settings.json`
    // (`config::ConfigSources::discover`).
    pi_coding_agent::migrations::run_migrations_default().emit();
    // The Rust-only `~/.pi/packages.json` registry is folded into
    // `settings.packages[]` once, so the packages it lists keep loading.
    for migrated in
        pi_coding_agent::packages::manager::migrate_legacy_registry(&paths::agent_dir_or_default())
    {
        startup_log::log_message(&format!(
            "pi: migrated {migrated} from ~/.pi/packages.json into settings.packages[]"
        ));
    }
    // Interactive startup prompts (first-time setup, "Trust project folder?").
    let startup_prompts = target_mode == ModeTarget::Interactive && cli.list_models.is_none();
    pi_coding_agent::startup::first_time_setup::run_if_needed(startup_prompts);
    if let Ok(cwd) = std::env::current_dir() {
        let trusted = pi_coding_agent::startup::trust_prompt::resolve_startup_trust(
            &cli,
            &cwd,
            startup_prompts,
        );
        pi_coding_agent::config::set_project_trusted(&cwd, trusted);
    }

    // Record `httpProxy` before anything can issue a request. Upstream applies
    // it at the same point in startup (`main.ts:583`); the client itself is
    // built lazily on first use, so this only has to come first.
    pi_ai::http::set_settings_proxy(pi_coding_agent::config::load_http_proxy_default());
    pi_ai::http::set_idle_timeout_ms(pi_coding_agent::config::load_http_idle_timeout_ms_default());
    pi_ai::http::set_install_telemetry_enabled(
        pi_coding_agent::config::load_enable_install_telemetry_default(),
    );
    pi_ai::reasoning::set_default_thinking_budgets(
        pi_coding_agent::config::load_thinking_budgets_default(),
    );

    // Upstream refreshes the pi.dev catalogs in the background for RPC and, after the TUI is up,
    // interactive mode (the 4 hour gate applies).
    #[cfg(not(target_arch = "wasm32"))]
    if matches!(target_mode, ModeTarget::Rpc | ModeTarget::Interactive) {
        pi_coding_agent::catalog_refresh::spawn_startup_refresh();
    }
    let (mut models, models_json_specs) = build_default_models();
    // Fold the TS-discovered catalogs in *before* resolving `--model`: a
    // provider that only exists in `models-store.json` (`lumos`, `sub`) is
    // otherwise unknown, and the request would silently run the default.
    let discovered = merge_discovered_catalogs(&mut models);
    // `--model` is resolved after extensions load (each mode arm calls
    // [`choose_model`]), so a provider an extension registers can be named.
    // `--api-key` is the exception that needs the model earlier: the router
    // binds the key while it builds the adapters, so a model resolvable from
    // the built-in catalog is looked up here for that purpose only.
    let api_key_model = cli
        .api_key
        .as_ref()
        .and_then(|_| resolve_requested_model(&models, &cli).ok().flatten())
        .map(|resolved| resolved.model);
    // One router per process: it dispatches on `model.provider` at stream
    // time, so print / RPC / interactive mode all reach the real OpenAI /
    // Anthropic / Google adapters and `/model` + `setModel` can switch
    // providers mid-session.
    //
    // Credentials come from `~/.pi/agent/auth.json` first, then the process
    // environment; `--api-key` outranks both for the selected model's
    // provider.
    //
    // `settings.retry.provider` wraps every adapter in the provider-request
    // retry loop (429/5xx/transport failures, `Retry-After` aware). The
    // default policy retries nothing, matching upstream.
    let mut router = build_router(&cli, api_key_model.as_ref());
    // Discovered providers are registered here rather than inside
    // `build_router` because their endpoint rides on the catalog, not on a
    // registry entry — and before `require`, so a `--model lumos/…` resolves
    // the same way a built-in one does (and so `lumos` can be the default).
    register_discovered_providers(&mut router, &discovered);
    // The models.json overlay registers last so an explicit declaration
    // wins over both the built-ins and a same-id discovered catalog.
    register_models_json_providers(&mut router, &models_json_specs);

    // `ctx.modelRegistry` reads the same catalogue the CLI resolved and the
    // same credential store the router uses, so an extension that asks for a
    // model or an API key sees exactly what a turn would use. Built here,
    // after the discovered providers were merged, because a user-invented
    // gateway has to be visible to `getAll()`/`find()` too.
    let model_registry_host: Arc<dyn pi_extensions::model_registry::ModelRegistryHost> = Arc::new(
        pi_coding_agent::extensions::model_registry_bridge::RuntimeModelRegistry::new(
            models.clone(),
            pi_coding_agent::extensions::model_catalog::builtin_model_catalog(),
            Arc::new(FileCredentialStore::new(paths::auth_json_path())),
            default_provider_auth_context(),
            |name| std::env::var(name).ok(),
        ),
    );

    // `--permission <mode>` / `--yolo` overrides the `permission` key in
    // settings.json. CLI wins; missing both → settings.json → default.
    // This one value gates every mode: interactive turns it into a prompt,
    // `--print` and `--rpc` into a refusal (neither can render a modal).
    let permission_mode = if cli.yolo {
        PermissionMode::Yolo
    } else if let Some(raw) = cli.permission.as_deref() {
        let mode = PermissionMode::parse(raw);
        if matches!(mode, PermissionMode::Default) && !raw.eq_ignore_ascii_case("default") {
            eprintln!("pi: --permission {raw:?} must be one of {{default, yolo}}; using default");
        }
        mode
    } else {
        load_permission_mode_default()
    };
    // The gate every mode installs, shared so calls a codemode script makes go through the same
    // approval as direct ones (interactive installs its prompt bridge on this gate).
    let permission_gate = pi_coding_agent::tool_permission::PermissionGate::new(permission_mode);
    pi_coding_agent::codemode_tool::set_permission_gate(permission_gate.clone().into_arc());

    // `--help` and `--list-models` are print-and-stop surfaces that, as
    // upstream, answer after extensions load: the help lists their flags and
    // the model list includes the providers they register.
    if cli.help || cli.list_models.is_some() {
        return run_metadata_command(&cli, models, router, model_registry_host);
    }

    // `--session-dir` > `$PI_CODING_AGENT_SESSION_DIR` > `sessionDir`.
    let session_dir = paths::resolve_session_dir(cli.session_dir.as_deref());
    let session_plan = if matches!(
        target_mode,
        ModeTarget::Interactive | ModeTarget::Print | ModeTarget::Rpc
    ) {
        match pi_coding_agent::startup_session::plan_session(&cli, &session_dir) {
            Ok(plan) => plan,
            Err(message) => {
                eprintln!("Error: {message}");
                return ExitCode::from(1);
            }
        }
    } else {
        SessionPlan::InMemory {
            session_id: new_session_id(),
        }
    };
    if matches!(session_plan, SessionPlan::Picker) && target_mode != ModeTarget::Interactive {
        eprintln!(
            "Error: --resume opens a session picker and needs an interactive terminal; use --session <id> or --continue"
        );
        return ExitCode::from(1);
    }
    // The stored session's cwd is gone: ask (interactive) or fail.
    if let Some(code) = pi_coding_agent::startup::cwd_check::check_session_plan(
        &session_plan,
        target_mode == ModeTarget::Interactive,
    ) {
        return code;
    }
    let session_id = session_plan
        .session_id()
        .map(str::to_string)
        .unwrap_or_else(new_session_id);
    // Providers behind opencode.ai route (and authenticate) by session id, so
    // the id has to be visible to the HTTP layer before the first request.
    // Print mode resolves its own session and records that one instead.
    pi_ai::http::set_session_id(session_id.clone());

    match target_mode {
        ModeTarget::Interactive => {
            let runtime = match tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(err) => {
                    eprintln!("pi: failed to build tokio runtime: {err}");
                    return ExitCode::from(pi_coding_agent::exit_codes::flatten(70));
                }
            };
            // Extensions load on the same runtime that drives the agent:
            // the QuickJS host spawns its promise driver + UI worker there.
            // Extensions load on the same runtime that drives the agent:
            // the QuickJS host spawns its promise driver + UI worker there.
            //
            // The dialog bridge only exists when *both* stdin and stdout
            // are real terminals: a piped run (`pi | tee`, a test harness)
            // can never answer a modal, so `ctx.hasUI` has to stay false
            // there instead of promising a UI that cannot render.
            let mut extension_ui = interactive_ui_available().then(TuiUi::new);
            let ui_bridge = extension_ui.as_ref().map(|ui| ui.bridge().clone());
            let ui_region_host = extension_ui.as_ref().map(|ui| ui.region_host());
            let has_ui = ui_bridge.is_some();
            // `load_extensions` consumes the host; keep a clone for the
            // interactive options so the driver can consult the
            // extension shortcut registry later (P0-3).
            let ui_region_host_for_options = ui_region_host.clone();
            // `/reload` rebuilds the host from the same inputs, so the
            // factory below needs its own handle on each bridge: the first
            // load consumes these.
            let ui_bridge_for_reload = ui_bridge.clone();
            let ui_region_host_for_reload = ui_region_host.clone();
            // The session-level `pi.*` surface (`getActiveTools`,
            // `setModel`, …) is a bridge with two halves: the state half
            // goes into the extension host here, the mutation half into the
            // driver below, because only the driver owns the session. Same
            // split the `ctx.ui` region host makes.
            let extension_session =
                pi_coding_agent::extensions::session_bridge::SessionBridge::new();
            // One slot for the whole run: `/reload` builds a new executor but
            // hands it this same slot, and the driver keeps it current.
            let session_environment =
                pi_coding_agent::tool_executor::SessionEnvironmentSlot::default();
            let loaded_extensions = load_extensions(
                &runtime,
                &cli,
                "tui",
                has_ui,
                UiBridges {
                    reload: false,
                    ui: ui_bridge,
                    ui_region_host,
                    session_state: Some(extension_session.state.clone()),
                    // Cloned: the `/reload` factory below holds its own handle.
                    model_registry: Some(model_registry_host.clone()),
                    session_environment: session_environment.clone(),
                },
            );
            // The UI-facing projection of the load pass: the startup header's
            // extension row and `/extensions` read this, never stderr.
            let extension_report = loaded_extensions.report(cli.no_extensions);
            // Fold `pi.registerProvider` registrations into the router +
            // catalog before any turn streams. Extension providers are
            // additive: a bad key or unknown family warns and is skipped.
            let applied = wiring::apply_registered_providers(
                &mut router,
                &mut models,
                loaded_extensions.runtime.providers(),
            );
            if !applied.is_empty() {
                tracing::debug!(providers = ?applied, "registered extension providers");
            }
            if let Err(code) = validate_extension_flags(&runtime, &loaded_extensions, &cli) {
                return code;
            }
            let choice = match choose_model(&cli, &models, &router, target_mode, &session_plan) {
                Ok(choice) => choice,
                Err(code) => return code,
            };
            let stream_fn: SharedStreamFn = Arc::new(router.clone());
            let extension_resources = loaded_extensions.runtime.resource_paths().clone();
            let BuiltSystemPrompt {
                prompt: system_prompt,
                options: system_prompt_options,
            } = build_system_prompt_for(
                &cli,
                loaded_extensions.runtime.tool_prompts(),
                &extension_resources,
            );
            let prompt_templates = load_prompt_templates_for(&cli, &extension_resources);
            let tool_executor = loaded_extensions.executor.clone();
            let extension_runtime = Arc::new(loaded_extensions.runtime.clone());
            // Interactive mode is the only path that still uses the
            // legacy JSONL writer (for the `/resume` directory hint).
            // Print mode owns its SQLite session through `pi-session`,
            // so opening the JSONL log eagerly would leave empty
            // `<id>.jsonl` files behind in `--session-dir`.
            //
            // `--no-session` mirrors upstream's `SessionManager.inMemory`:
            // the conversation stays in memory and the run leaves nothing in
            // `--session-dir`. The flag was parsed and then ignored, so a user
            // who asked for an ephemeral run still got a `<id>.jsonl` and, from
            // the first turn, a `<id>.sqlite`.
            // `--no-session` is the only thing that turns persistence off,
            // and it does so by clearing the directory rather than by
            // declining to open a writer: there is no writer left to decline.
            let session_directory = if matches!(session_plan, SessionPlan::InMemory { .. }) {
                None
            } else {
                Some(session_dir.clone())
            };
            // The session the flags selected (`--continue`, `--session`,
            // `--resume[=<id>]`, `--fork`, `--session-id`). A stored session
            // brings its own name and backend, which win over `--storage`
            // (that only says what a *new* session would use). A fresh run
            // gets a session file too, exactly as `/new` creates one, so
            // `ctx.sessionManager` and a later `/resume` see the transcript;
            // the store stamps the header itself (`TranscriptStore::open`).
            let mut resumed_storage: Option<pi_coding_agent::session_store::StorageKind> = None;
            let (session_name, session_database) = match &session_plan {
                SessionPlan::InMemory { .. } => (None, None),
                SessionPlan::Existing(reference) => {
                    resumed_storage = Some(reference.kind);
                    (reference.name.clone(), Some(reference.database.clone()))
                }
                SessionPlan::New { .. } | SessionPlan::Picker => {
                    if let Err(err) = std::fs::create_dir_all(&session_dir) {
                        eprintln!("pi: session directory unavailable: {err}");
                        (None, None)
                    } else {
                        (
                            None,
                            Some(new_session_path(&session_dir, &session_id, storage)),
                        )
                    }
                }
            };
            // Upstream `prepareInitialMessage`: `@file` text + the first
            // message (stdin is never a pipe here — that selects print mode).
            let initial = match pi_coding_agent::initial_message::prepare_initial_messages(
                &cli.messages,
                &cli.file_args,
                None,
            ) {
                Ok(initial) => initial,
                Err(err) => {
                    eprintln!("Error: {err}");
                    return ExitCode::from(err.exit_code());
                }
            };
            // `/reload` re-runs the load from the same inputs this launch
            // used — that is why the closure is built here, where the CLI,
            // the UI bridges and the runtime live. The driver calls it
            // inside `spawn_blocking`, because a load blocks on its own
            // runtime and the frame loop is already inside one.
            let reload_runtime = Arc::new(runtime);
            let reload_runtime_for_factory = reload_runtime.clone();
            let reload_cli = cli.clone();
            let reload_has_ui = has_ui;
            let reload_session_state = extension_session.state.clone();
            let session_environment_for_reload = session_environment.clone();
            let extension_reload: Arc<dyn Fn() -> wiring::ExtensionLoadOutcome + Send + Sync> =
                Arc::new(move || {
                    load_extensions(
                        &reload_runtime_for_factory,
                        &reload_cli,
                        "tui",
                        reload_has_ui,
                        UiBridges {
                            reload: true,
                            ui: ui_bridge_for_reload.clone(),
                            ui_region_host: ui_region_host_for_reload.clone(),
                            session_state: Some(reload_session_state.clone()),
                            model_registry: Some(model_registry_host.clone()),
                            session_environment: session_environment_for_reload.clone(),
                        },
                    )
                });
            // A resumed session's own backend beats `--storage`, which only
            // says what a *new* session would use.
            let storage = resumed_storage.unwrap_or(storage);
            let mut options = InteractiveOptions {
                system_prompt,
                // `--append-system-prompt`, `~/.pi/agent/SYSTEM.md` and
                // `APPEND_SYSTEM.md` are already baked into the prompt by
                // `build_cli_system_prompt`, in the position the TS port
                // uses (before the project context).
                append_system_prompt: Vec::new(),
                model: choice.requested.clone(),
                models,
                session_dir: session_directory,
                session_id: session_id.clone(),
                session_name,
                session_database,
                storage,
                session_leaf: None,
                compaction: load_compaction_settings_default(),
                // `settings.retry` drives the agent-level retry loop: a
                // transient provider failure restarts the assistant call
                // with exponential backoff instead of ending the turn.
                retry: load_agent_retry_policy_default(),
                permission_gate: permission_gate.clone(),
                // `--use-theme` / `--no-themes`, already validated above:
                // applied over `settings.json` so the flag wins, exactly as
                // upstream's `applyOverrides({ theme })` does.
                theme_selection: theme_selection.clone(),
                pending_command: None,
                extension_reload: Some(extension_reload),
                session_environment,
                // Both are published by the driver once it owns them: the
                // transcript store after it opens the database, the
                // autocomplete base after it builds the composer provider.
                session_transcript: None,
                autocomplete_base: None,
                system_prompt_options: Some(system_prompt_options),
                cache_warming: None,
                initial_prompt: initial.initial,
                initial_images: initial.images,
                initial_messages: initial.rest,
                open_resume_picker: matches!(session_plan, SessionPlan::Picker),
                prompt_templates,
                stream_fn: stream_fn.clone(),
                tool_executor,
                extensions: Some(extension_runtime),
                extension_report,
                extension_ui: extension_ui.take(),
                // P0-3: the TuiRegionHost owns the extension shortcut
                // registry; share its Arc with the interactive driver so
                // `dispatch_global_chord_table` can claim chords that
                // `ctx.ui.registerShortcut` installed.
                extension_shortcut_registry: ui_region_host_for_options
                    .as_ref()
                    .map(|h| h.extension_shortcuts()),
                // The driver half of the session-level `pi.*` bridge. The
                // state half went into the extension host above.
                extension_session: Some(extension_session),
                // `app.clipboard.pasteImage` reads the real system clipboard
                // (`wl-paste` / `xclip` / `pngpaste` / PowerShell).
                clipboard: None,
                // Picker view state (`/resume`, `/tree`) starts at its
                // defaults; the driver keeps it across selector opens.
                pickers: Default::default(),
                // Credential store: the router owns the live store so
                // `/login` writes land in the same place the resolution
                // path reads from (`ProviderRouter::resolve_provider_auth`).
                credential_store: router.credential_store(),
                // The router itself, so `/login` can register a provider the
                // user just authenticated. The TUI already holds a clone as
                // its `stream_fn`, and the adapter table sits behind a shared
                // `Arc<RwLock>` — registering through this handle is what
                // makes the new provider's models stream without a restart.
                router: Some(router.clone()),
                // `models-store.json` catalogs, so the login picker can list
                // providers the registry does not know (`lumos`, `sub`) and
                // `/login` knows which `(api, baseUrl)` to build them from.
                discovered: discovered.clone(),
                // `--no-header`: the startup key-hint screen. Upstream's
                // equivalent is the `quietStartup` setting, which it reads
                // while constructing the session (`interactive-mode.ts:859`).
                // LUM-1310: the setting is honoured here too, not only by
                // `/settings` — the header is a layout decision taken before
                // the first frame, so it has to be resolved at this point.
                // `--verbose` overrides `quietStartup` (upstream `verbose`).
                quiet_startup: !cli.verbose && (cli.no_header || load_quiet_startup_default()),
                // `fullscreenExitOutput` (`settings.json`) decides what the
                // session leaves on the terminal when it exits; read here, at
                // construction, like the rest of the UI slice.
                exit_output: load_fullscreen_exit_output_default(),
                // `--tui-mode` › `tuiMode` › `fullscreen`, plus the screen
                // settings the renderer reads.
                screen: pi_coding_agent::theme_selection::ScreenSettings::load_default(
                    tui_mode_flag,
                ),
                thinking_level: Some(choice.thinking_level),
            };
            // `--name`: persist the display name before the loop starts, so
            // the status bar shows it and a later `--resume` restores it.
            // `--no-session` leaves nothing to write into, and the helper
            // returns `None` in that case just as `/name` refuses.
            if let Some(raw) = cli.name.as_deref() {
                pi_coding_agent::interactive::session_lifecycle::apply_cli_session_name(
                    &mut options,
                    raw,
                );
            }
            // `--models`: the Ctrl+P cycle walks the resolved scope (upstream
            // `session.scopedModels`) instead of the `enabledModels` setting.
            if let Some(scope) = choice.scope.as_deref() {
                pi_coding_agent::interactive::seed_cli_model_scope(&mut options, scope);
            }
            match reload_runtime.block_on(run_interactive(options)) {
                Ok(_) => ExitCode::SUCCESS,
                Err(err) => {
                    eprintln!("pi: interactive session error: {err:?}");
                    ExitCode::FAILURE
                }
            }
        }
        ModeTarget::Print => {
            pi_coding_agent::output_guard::take_over_stdout();
            // Which reader stdin gets depends on whether a prompt already
            // arrived another way. With none, stdin *is* the prompt and must be
            // read to EOF. With one, blocking on a pipe the parent merely
            // inherited is an indefinite hang — measured reproducing 4/4 under
            // `sleep 60 | pi -p "x"` — so take only the bytes that are already
            // there. `PI_STDIN_BLOCK=1` restores the blocking read for a
            // producer that writes late.
            let has_inline_input = !cli.messages.is_empty() || !cli.file_args.is_empty();
            let stdin = if !has_inline_input || stdin_read_blocks() {
                pi_coding_agent::read_stdin_if_piped()
            } else {
                pi_coding_agent::read_stdin_if_piped_available()
            };
            let stdin = match stdin {
                Ok(value) => value,
                Err(err) => {
                    eprintln!("pi: failed to read stdin: {err}");
                    return ExitCode::from(pi_coding_agent::exit_codes::flatten(74));
                }
            };
            // Upstream `prepareInitialMessage`: stdin + `@file` text + the
            // first message form the first prompt (images attached); the
            // remaining messages follow one after another.
            let initial = match pi_coding_agent::initial_message::prepare_initial_messages(
                &cli.messages,
                &cli.file_args,
                stdin.as_deref(),
            ) {
                Ok(initial) => initial,
                Err(err) => {
                    eprintln!("Error: {err}");
                    return ExitCode::from(err.exit_code());
                }
            };
            // The session the flags selected. `--no-session` attaches
            // nothing; everything else persists, as upstream does for a plain
            // `--print` run (that file is what a later `--continue` recalls).
            let session_target = match &session_plan {
                SessionPlan::InMemory { .. } => None,
                SessionPlan::Existing(reference) => {
                    Some(Some(reference.database.to_string_lossy().into_owned()))
                }
                SessionPlan::New { session_id } => Some(Some(session_id.clone())),
                SessionPlan::Picker => None,
            };
            let runtime = match tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(err) => {
                    eprintln!("pi: failed to build tokio runtime: {err}");
                    return ExitCode::from(pi_coding_agent::exit_codes::flatten(70));
                }
            };
            // One turn flag for the whole invocation, shared by the
            // extension host and the driver below: `ctx.abort()` fires the
            // token `run_print_mode` stores before prompting, and
            // `ctx.waitForIdle()` watches the flag it clears afterwards.
            let print_session = pi_coding_agent::print_mode::PrintSessionState::new();
            let loaded_extensions = load_extensions(
                &runtime,
                &cli,
                "print",
                false,
                UiBridges {
                    reload: false,
                    ui: None,
                    ui_region_host: None,
                    session_state: Some(print_session.clone()),
                    model_registry: Some(model_registry_host),
                    session_environment: print_session.environment(),
                },
            );
            let applied = wiring::apply_registered_providers(
                &mut router,
                &mut models,
                loaded_extensions.runtime.providers(),
            );
            if !applied.is_empty() {
                tracing::debug!(providers = ?applied, "registered extension providers");
            }
            if let Err(code) = validate_extension_flags(&runtime, &loaded_extensions, &cli) {
                return code;
            }
            let choice = match choose_model(&cli, &models, &router, target_mode, &session_plan) {
                Ok(choice) => choice,
                Err(code) => return code,
            };
            let stream_fn: SharedStreamFn = Arc::new(router.clone());
            let extension_resources = loaded_extensions.runtime.resource_paths().clone();
            let BuiltSystemPrompt {
                prompt: system_prompt,
                ..
            } = build_system_prompt_for(
                &cli,
                loaded_extensions.runtime.tool_prompts(),
                &extension_resources,
            );
            let prompt_templates = load_prompt_templates_for(&cli, &extension_resources);
            // Template expansion runs here, not before the extension load:
            // `/name` must be able to resolve to a template a plugin
            // contributed through `resources_discover`.
            let prompt_text = pi_coding_agent::expand_prompt_template(
                initial.initial.as_deref().unwrap_or_default(),
                &prompt_templates,
            );
            let inputs = PrintInputs {
                images: initial.images,
                follow_ups: initial
                    .rest
                    .iter()
                    .map(|message| {
                        pi_coding_agent::expand_prompt_template(message, &prompt_templates)
                    })
                    .collect(),
            };
            let tool_executor = loaded_extensions.executor.clone();
            let options = PrintModeOptions {
                prompt: prompt_text,
                model: choice.resolved.clone(),
                stream_fn,
                system_prompt,
                session: session_target,
                session_dir,
                max_turns: cli.max_turns,
                output_format: print_output_format(&cli),
                storage,
                tool_executor,
                extensions: Arc::new(loaded_extensions.runtime.clone()),
                retry: load_agent_retry_policy_default(),
                thinking_level: Some(choice.thinking_level),
                session_state: print_session,
                session_name: cli
                    .name
                    .as_deref()
                    .map(pi_coding_agent::interactive::session_lifecycle::normalize_session_name),
                permission_mode,
            };
            match runtime.block_on(run_print_mode_with(options, inputs)) {
                Ok(result) => ExitCode::from(result.exit_code()),
                Err(err) => ExitCode::from(err.exit_code()),
            }
        }
        ModeTarget::Rpc => {
            pi_coding_agent::output_guard::take_over_stdout();
            // Headless JSON-RPC 2.0 over stdio. No TUI / crossterm here:
            // stdin and stdout are the transport.
            let runtime = match tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(err) => {
                    eprintln!("pi: failed to build tokio runtime: {err}");
                    return ExitCode::from(pi_coding_agent::exit_codes::flatten(70));
                }
            };
            // The RPC client is the extension UI (upstream `rpc-mode.ts`:
            // `ctx.hasUI` is true and dialogs travel as
            // `extension_ui_request` / `extension_ui_response` lines).
            let extension_ui = pi_coding_agent::rpc::RpcExtensionUi::new();
            let session_environment =
                pi_coding_agent::tool_executor::SessionEnvironmentSlot::default();
            let mut loaded_extensions = load_extensions_with(
                &runtime,
                &cli,
                "rpc",
                true,
                UiBridges {
                    reload: false,
                    ui: None,
                    ui_region_host: None,
                    session_state: None,
                    model_registry: Some(model_registry_host),
                    session_environment: session_environment.clone(),
                },
                Some(wiring::HeadlessUi {
                    handler: extension_ui.clone(),
                    region_host: extension_ui.clone(),
                }),
            );
            // Handler failures become `extension_error` lines.
            {
                let extension_ui = extension_ui.clone();
                loaded_extensions
                    .runtime
                    .set_error_sink(Some(std::sync::Arc::new(move |path, event, error| {
                        extension_ui.emit_error(path, event, error)
                    })));
            }
            let applied = wiring::apply_registered_providers(
                &mut router,
                &mut models,
                loaded_extensions.runtime.providers(),
            );
            if !applied.is_empty() {
                tracing::debug!(providers = ?applied, "registered extension providers");
            }
            if let Err(code) = validate_extension_flags(&runtime, &loaded_extensions, &cli) {
                return code;
            }
            let choice = match choose_model(&cli, &models, &router, target_mode, &session_plan) {
                Ok(choice) => choice,
                Err(code) => return code,
            };
            let stream_fn: SharedStreamFn = Arc::new(router.clone());
            let extension_resources = loaded_extensions.runtime.resource_paths().clone();
            let BuiltSystemPrompt {
                prompt: system_prompt,
                options: system_prompt_options,
            } = build_system_prompt_for(
                &cli,
                loaded_extensions.runtime.tool_prompts(),
                &extension_resources,
            );
            let prompt_templates = load_prompt_templates_for(&cli, &extension_resources);
            let tool_executor = loaded_extensions.executor.clone();
            // Read before the two fields below move them.
            let export_system_prompt = system_prompt.clone();
            let tool_definitions = tool_executor.definitions();
            let options = pi_coding_agent::rpc::RpcServerOptions {
                model: choice.resolved.clone(),
                models,
                stream_fn,
                system_prompt,
                session_id,
                prompt_templates,
                tool_executor,
                thinking_level: Some(choice.thinking_level),
                permission_mode,
                // `new_session` / `switch_session` / `export_html` need
                // somewhere to put a file. The directory the run already
                // resolved is that place; only a caller that never named
                // one gets the "no session directory" answer.
                // `--no-session` keeps the RPC session in memory.
                session_dir: (!matches!(session_plan, SessionPlan::InMemory { .. }))
                    .then(|| session_dir.clone()),
                storage,
                cwd: std::env::current_dir()
                    .unwrap_or_else(|_| std::path::PathBuf::from("."))
                    .to_string_lossy()
                    .into_owned(),
                system_prompt_for_export: Some(export_system_prompt),
                // The executor owns the tool schemas, so they come from
                // there rather than from the prompt-snippet registry,
                // which carries prose for the system prompt and no
                // parameters.
                tool_definitions,
                extensions: Arc::new(loaded_extensions.runtime.clone()),
                extension_ui: Some(extension_ui),
                session_environment,
                skills: system_prompt_options.skills,
                router: Some(router.clone()),
            };
            // `--continue` / `--session` / `--fork` attach a stored session;
            // `--name` names whichever session the server starts on.
            let startup = pi_coding_agent::rpc::RpcStartupSession {
                attach: match &session_plan {
                    SessionPlan::Existing(reference) => Some(reference.database.clone()),
                    _ => None,
                },
                name: cli
                    .name
                    .as_deref()
                    .map(pi_coding_agent::interactive::session_lifecycle::normalize_session_name)
                    .filter(|name| !name.is_empty()),
            };
            match runtime.block_on(pi_coding_agent::rpc::run_rpc_server_with_session(
                options, startup,
            )) {
                Ok(_) => ExitCode::SUCCESS,
                Err(err) => {
                    eprintln!("pi: rpc error: {err}");
                    ExitCode::from(pi_coding_agent::exit_codes::flatten(70))
                }
            }
        }
        ModeTarget::Session => {
            let Some(Command::Session { action }) = cli.command else {
                unreachable!("ModeTarget::Session only set when command is Session");
            };
            match pi_coding_agent::run_session_command(action) {
                Ok(_) => ExitCode::SUCCESS,
                Err(err) => {
                    eprintln!("pi: session command failed: {err:?}");
                    ExitCode::FAILURE
                }
            }
        }
        ModeTarget::Packages => {
            if let Some(Command::ListModels { search, output }) = cli.command.as_ref() {
                if *output == OutputFormat::Text {
                    if let Some(search) = search.as_deref().filter(|search| !search.is_empty()) {
                        pi_coding_agent::cli_cmds::list_models::list_models(
                            &models,
                            Some(search),
                            &|model| model.provider.0 != "faux" && router.require(model).is_ok(),
                            &no_models_available_message(),
                        );
                        return ExitCode::SUCCESS;
                    }
                }
            }
            let package_command = match cli.command.as_ref() {
                Some(Command::Version { output }) => PackageCommand::Version { output: *output },
                Some(Command::UpdateModels) => PackageCommand::UpdateModels,
                Some(Command::ListModels { search, output }) => PackageCommand::ListModels {
                    search: search.clone(),
                    output: *output,
                },
                _ => unreachable!("ModeTarget::Packages only set for package subcommands"),
            };
            match package_commands::run(package_command, &models) {
                Ok(()) => ExitCode::SUCCESS,
                Err(err) => {
                    eprintln!("pi: {err}");
                    ExitCode::from(err.exit_code())
                }
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ModeTarget {
    Interactive,
    Print,
    Rpc,
    Session,
    Packages,
}

/// Run `pi --clear-history` and exit.
///
/// Deletes `<agent dir>/history.jsonl` — the composer's cross-session prompt
/// history — and prints the path it cleared. A missing file is a success ("no
/// history" is what the caller asked for), a permission error exits 74
/// (`EX_IOERR`) with the path on stderr.
fn clear_prompt_history_cli() -> ExitCode {
    let path = pi_coding_agent::paths::history_file_path();
    let store = pi_tui::history_store::HistoryStore::new(&path);
    match store.clear() {
        Ok(()) => {
            println!("Cleared prompt history: {}", path.display());
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("pi: could not clear {}: {err}", path.display());
            ExitCode::from(pi_coding_agent::exit_codes::flatten(74))
        }
    }
}

/// Run `pi --export <session.jsonl> [output.html]` and exit.
///
/// Output strings match upstream `main.ts`: `Exported to: <path>` on
/// stdout with exit 0, `Error: <message>` on stderr with exit 1.
fn run_export_cli(input: &std::path::Path, output: Option<&std::path::Path>) -> ExitCode {
    match pi_coding_agent::commands::export::run_cli_export(input, output) {
        Ok(path) => {
            println!("Exported to: {}", path.display());
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("Error: {err}");
            ExitCode::from(1)
        }
    }
}

/// What [`build_system_prompt_for`] produced, and the inputs it used.
///
/// The options travel with the prompt because
/// `ctx.getSystemPromptOptions()` answers with the very inputs the running
/// session built its prompt from; rebuilding them in the driver would be a
/// second assembly that can disagree with the first.
struct BuiltSystemPrompt {
    prompt: String,
    options: pi_coding_agent::system_prompt::SystemPromptOptions,
}

/// Build the system prompt for one agent mode, folding in the prompt
/// contributions declared by the mode's extension tools and the skills
/// its extensions advertised through `resources_discover`, and reporting
/// any skill diagnostics on stderr.
fn build_system_prompt_for(
    cli: &Cli,
    extension_tools: &[pi_extensions::RegisteredToolPrompt],
    extension_resources: &DiscoveredResources,
) -> BuiltSystemPrompt {
    // Resolved here rather than inside the loader so the notice can name
    // the directory and what it found there; the loader takes the decision
    // as a flag.
    // The condition is the state, not `has_trust_requiring_project_resources`:
    // the surface scan is a strict superset of what that predicate looks for
    // (it also covers the seven project-local MCP config paths), and using
    // the narrower predicate as the gate means a repository holding only
    // `.cursor/mcp.json` is silently untrusted with no notice at all.
    let state = pi_coding_agent::resource_loader::cli_workspace_trust(cli);
    let refusing = state.scan_error.is_some() || (!state.trusted && state.surface.is_some());
    if refusing {
        let cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
        // Two different "no": the surface could not be read at all, or it
        // was read and the user has not answered for this content. Saying
        // "not trusted" for a filesystem error sends the user looking for a
        // setting that is not the problem.
        if let Some(error) = state.scan_error {
            eprintln!(
                "pi: cannot read the project trust surface of {}: {error}\n    Project .pi resources are ignored.",
                cwd.display()
            );
        } else {
            let found = state
                .surface
                .as_ref()
                .map(|surface| surface.summary())
                .unwrap_or_else(|| "project .pi resources".to_string());
            eprintln!(
                "pi: {} is not trusted — project .pi resources are ignored.\n    Found: {found}\n    Use `pi --approve` for this run, or /trust inside an interactive session.",
                cwd.display()
            );
        }
    }
    let (prompt, diagnostics, options) =
        build_cli_system_prompt_with_extensions(cli, extension_tools, extension_resources);
    for diagnostic in &diagnostics {
        match diagnostic.path.as_deref() {
            Some(path) => eprintln!("pi: skill {} ({})", diagnostic.message, path.display()),
            None => eprintln!("pi: skill {}", diagnostic.message),
        }
    }
    BuiltSystemPrompt { prompt, options }
}

/// Load the prompt templates for one agent mode, folding in what the
/// loaded extensions advertised, and report diagnostics on stderr.
fn load_prompt_templates_for(
    cli: &Cli,
    extension_resources: &DiscoveredResources,
) -> Vec<pi_coding_agent::prompt_templates::PromptTemplate> {
    let loaded = build_cli_prompt_templates_with_extensions(cli, extension_resources);
    for diagnostic in &loaded.diagnostics {
        match diagnostic.path.as_deref() {
            Some(path) => eprintln!(
                "pi: prompt template {} ({})",
                diagnostic.message,
                path.display()
            ),
            None => eprintln!("pi: prompt template {}", diagnostic.message),
        }
    }
    loaded.templates
}

/// Name a brand-new interactive session file the way its backend spells it.
///
/// Upstream names a JSONL session `<ISO>_<id>.jsonl` so `--continue` can pick
/// the newest by sorting file names without opening any of them; the SQLite
/// mirror keeps the `<id>.sqlite` name it has always used. Picking the wrong
/// one writes a file the other backend's reader cannot see.
fn new_session_path(
    directory: &std::path::Path,
    session_id: &str,
    storage: pi_coding_agent::session_store::StorageKind,
) -> std::path::PathBuf {
    directory.join(pi_coding_agent::session_store::session_file_name(
        storage,
        &pi_coding_agent::session_store::iso_timestamp_now(),
        session_id,
    ))
}

fn home_dir() -> Option<std::path::PathBuf> {
    pi_coding_agent::paths::home_dir()
}

/// The extension files contributed by packages: `settings.packages[]`
/// (honoring per-package `extensions` filters and the `pi` manifest), the
/// `extensions` settings arrays, and `-e <package>` sources installed for
/// this run only. A package that cannot be installed is logged and skipped.
///
/// Auto-discovered `extensions/` directories are not returned: the search
/// walk in `ExtensionSearchPaths` already covers them.
fn package_extension_paths(
    agent_dir: Option<&std::path::Path>,
    cwd: &std::path::Path,
    project_trusted: bool,
    temporary_sources: &[String],
) -> Vec<ExtensionSource> {
    let agent_dir = agent_dir
        .map(std::path::Path::to_path_buf)
        .unwrap_or_else(pi_coding_agent::paths::agent_dir_or_default);
    let manager = pi_coding_agent::packages::manager::PackageManager::new(
        cwd.to_path_buf(),
        agent_dir,
        project_trusted,
    );

    let mut resolved_sets = Vec::new();
    if !temporary_sources.is_empty() {
        match manager.resolve_extension_sources(temporary_sources, false, true) {
            Ok(set) => resolved_sets.push(set),
            Err(error) => startup_log::log_message(&format!("pi: {error}")),
        }
    }
    match manager.resolve(None) {
        Ok(set) => resolved_sets.push(set),
        Err(error) => startup_log::log_message(&format!("pi: {error}")),
    }

    let mut files: Vec<ExtensionSource> = Vec::new();
    for set in &resolved_sets {
        for error in &set.errors {
            startup_log::log_message(&format!("pi: {error}"));
        }
        for resource in &set.extensions {
            // The package root rides along with each file so the host can
            // bound a relative import to the package.
            if !resource.enabled || resource.metadata.source == "auto" {
                continue;
            }
            if files.iter().any(|known| known.path == resource.path) {
                continue;
            }
            files.push(ExtensionSource {
                path: resource.path.clone(),
                package_root: resource.metadata.package_root.clone(),
            });
        }
    }
    files
}

/// Whether this process can render an interactive dialog: both ends of
/// the terminal have to be a TTY (stdin to receive keys, stdout to draw).
fn interactive_ui_available() -> bool {
    use std::io::IsTerminal;
    std::io::stdin().is_terminal() && std::io::stdout().is_terminal()
}

/// Opt back into blocking on piped stdin even when an inline prompt was
/// supplied, for a producer that writes after pi has already started
/// (`sleep 5; echo ctx | pi print "summarise:"`). Off by default because the
/// common case is a parent that inherits the pipe and never writes, and
/// waiting on that has no end.
fn stdin_read_blocks() -> bool {
    std::env::var("PI_STDIN_BLOCK").is_ok_and(|value| value != "0" && !value.is_empty())
}

/// The UI / session / model-registry halves that only some modes have.
/// `load_extensions` forwards them into
/// [`ExtensionLoadOptions`](pi_coding_agent::extensions::wiring::ExtensionLoadOptions).
struct UiBridges {
    ui: Option<pi_coding_agent::extensions::ui_bridge::TuiUiBridge>,
    ui_region_host: Option<std::sync::Arc<pi_coding_agent::extensions::ui_bridge::TuiRegionHost>>,
    session_state: Option<std::sync::Arc<dyn pi_extensions::session_state::SessionStateHost>>,
    model_registry: Option<std::sync::Arc<dyn pi_extensions::model_registry::ModelRegistryHost>>,
    /// Slot the mode keeps current for the built-in tools (see
    /// `pi_coding_agent::session_env`).
    session_environment: pi_coding_agent::tool_executor::SessionEnvironmentSlot,
    /// The load replaces a running runtime (`/reload`): see
    /// `ExtensionLoadOptions::reload`.
    reload: bool,
}

/// Load JS / TypeScript extensions for one mode and return the whole
/// load outcome: the executor the agent loop should use plus the
/// [`ExtensionRuntime`](pi_coding_agent::extensions::wiring::ExtensionRuntime)
/// the mode uses to dispatch extension commands and persist their
/// session side effects. Failures are reported on stderr and never
/// abort the process: a broken extension leaves the built-in bundle
/// intact.
/// The tool selection this run asked for, parsed from the four CLI flags.
fn tool_selection_from_cli(cli: &Cli) -> pi_coding_agent::tools::ToolSelection {
    // The `defaultTools` setting decides the default active set when the
    // flags leave it open (upstream `settingsManager.getDefaultTools()`).
    let cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
    pi_coding_agent::tools::ToolSelection::from_lists(
        cli.tools.as_deref(),
        cli.exclude_tools.as_deref(),
        cli.no_tools,
        cli.no_builtin_tools,
    )
    .with_settings_defaults(&cwd)
}

/// Reject a malformed `--tools` list (upstream `getToolListError`): plain
/// names / `*` patterns mixed with `+name` / `-name` entries, or a pattern in
/// a modifier.
///
/// Unknown names are not an error, as upstream: an entry may name an
/// extension tool that only registers once extensions load, and a name that
/// matches nothing simply selects nothing.
fn validate_tool_selection(cli: &Cli) -> Result<(), String> {
    match tool_selection_from_cli(cli).list_error() {
        Some(error) => Err(format!("--tools: {error}")),
        None => Ok(()),
    }
}

fn load_extensions(
    runtime: &tokio::runtime::Runtime,
    cli: &Cli,
    mode: &str,
    has_ui: bool,
    bridges: UiBridges,
) -> wiring::ExtensionLoadOutcome {
    load_extensions_with(runtime, cli, mode, has_ui, bridges, None)
}

/// [`load_extensions`] with a non-TUI extension UI (RPC's wire UI).
fn load_extensions_with(
    runtime: &tokio::runtime::Runtime,
    cli: &Cli,
    mode: &str,
    has_ui: bool,
    bridges: UiBridges,
    headless_ui: Option<wiring::HeadlessUi>,
) -> wiring::ExtensionLoadOutcome {
    let cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
    // Resolve trust *before* discovery so an untrusted project's
    // `.pi/extensions` is never evaluated. This is the one-pass
    // counterpart of upstream's `loadProjectTrustExtensions` bootstrap:
    // the Rust `resolve_project_trusted` does not consume an extension
    // result, so there is nothing a pre-trust load pass would feed back.
    let (project_trusted, _) = resolve_cli_project_trust(cli);
    // `-e npm:pkg` / `-e git:...` name packages (installed for this run);
    // every other `-e` value is a local extension file or directory.
    let temporary_sources =
        pi_coding_agent::resource_loader::temporary_package_sources(&cli.extension);
    let local_extensions: Vec<std::path::PathBuf> = cli
        .extension
        .iter()
        .filter(|path| {
            path.to_str()
                .is_none_or(|text| !temporary_sources.iter().any(|source| source == text))
        })
        .cloned()
        .collect();
    let mut explicit = wiring::explicit_paths(&local_extensions, &cli.extensions_dir);
    explicit.extend(package_extension_paths(
        pi_coding_agent::paths::agent_dir().as_deref(),
        &cwd,
        project_trusted,
        &temporary_sources,
    ));
    let options = ExtensionLoadOptions {
        home: home_dir(),
        cwd,
        explicit,
        mode: mode.to_string(),
        has_ui,
        ui: bridges.ui,
        ui_region_host: bridges.ui_region_host,
        session_state: bridges.session_state,
        model_registry: bridges.model_registry,
        headless_ui,
        disabled: cli.no_extensions,
        project_trusted,
        tool_selection: tool_selection_from_cli(cli),
        session_environment: bridges.session_environment,
        reload: bridges.reload,
    };
    pi_coding_agent::mcp::set_disabled(cli.no_mcp);
    let outcome = wiring::load(runtime, &options);
    for (path, reason) in &outcome.errors {
        startup_log::log_message(&format!(
            "pi: extension load failed for {}: {reason}",
            path.display()
        ));
    }
    for name in &outcome.overrides {
        startup_log::log_message(&format!(
            "pi: extension tool `{name}` replaces the built-in tool of the same name"
        ));
    }
    if !outcome.loaded.is_empty() {
        startup_log::log_message(&format!(
            "pi: loaded {} extension(s) [{}]",
            outcome.loaded.len(),
            outcome
                .loaded
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    if !outcome.runtime.commands().is_empty() {
        startup_log::log_message(&format!(
            "pi: extension commands: {}",
            outcome
                .runtime
                .commands()
                .iter()
                .map(|c| format!("/{}", c.name))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    outcome
}

/// The startup catalog plus the provider-level declarations a `models.json`
/// overlay carried (empty when no file or only the cache is present). The
/// host registers streaming adapters from the specs right after the router
/// is built — see [`register_models_json_providers`].
fn build_default_models() -> (Models, Vec<pi_ai::CustomProviderSpec>) {
    // The catalog is data, not code: every entry comes from
    // `pi_ai::providers::registry::BUILTIN_PROVIDERS`, the same table the
    // `ProviderRouter` uses to build streaming adapters. Adding a provider
    // therefore means one registry entry, not an edit here.
    //
    // P38: if `~/.pi/agent/models-cache.json` exists from a previous
    // `pi --update-models` (driven by `ModelsStore::refresh`), prefer it
    // — it's the catalog the user pulled last, with a validated schema.
    // The static user override `models.json` still wins when present.
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(agent_dir) = pi_coding_agent::paths::agent_dir() {
        let cache_path = agent_dir.join("models-cache.json");
        let store = pi_ai::ModelsStore::load_or_default(cache_path);
        if let Some(cached) = store.cached_models() {
            return (cached, Vec::new());
        }
    }
    let mut models = Models::new();
    for spec in pi_ai::providers::registry::BUILTIN_PROVIDERS {
        let entries: Vec<Model> = spec
            .models
            .iter()
            .map(|m| Model {
                provider: ProviderId::new(spec.id),
                id: m.id.to_string(),
                // A row's own `api` wins over the provider default, which is
                // how a multi-api provider (openrouter, opencode, …) routes
                // each model to the right wire family.
                api: m.api.unwrap_or(spec.api),
                label: Some(m.label.to_string()),
                context_window: m.context_window,
                max_output_tokens: m.max_output_tokens,
            })
            .collect();
        if !entries.is_empty() {
            models.set_provider(ProviderId::new(spec.id), entries);
        }
    }
    // P35: if the user has dropped a `models.json` at `~/.pi/agent/`,
    // parse + validate it through [`Models::load_models_json`] and merge
    // it *onto* the registry — the file is an overlay, not a replacement.
    // Returning it alone (the pre-P2.3 behaviour) dropped every built-in
    // the file did not repeat, so a `models.json` holding only one
    // provider's tweaks emptied the catalogue. Missing file is silent.
    // A provider id the registry does not know is a warning, not an
    // error: rejecting the file would discard every *other* provider in
    // it, and a self-named mirror (`lumos`, `sub`) is a normal entry.
    let mut provider_specs = Vec::new();
    if let Some(agent_dir) = pi_coding_agent::paths::agent_dir() {
        let path = agent_dir.join("models.json");
        match Models::load_models_json_with_warnings(&path) {
            Ok(loaded) => {
                for warning in &loaded.warnings {
                    startup_log::log_message(&format!("pi: models.json: {warning}"));
                }
                for error in &loaded.provider_errors {
                    startup_log::log_message(&format!("pi: models.json: {error}"));
                }
                models.upsert_from(&loaded.models);
                models.apply_overrides(&loaded.model_overrides);
                loaded.register_model_meta();
                provider_specs = loaded.provider_specs;
            }
            Err(pi_ai::LoadModelsError::Io { .. }) => {}
            Err(err) => {
                startup_log::log_message(&format!("pi: {err}"));
            }
        }
    }
    (models, provider_specs)
}

/// The model to run when `--model` / `--provider` named none.
///
/// The ladder itself is shared with the TUI driver
/// ([`model_select::select_default_model`]); the only thing this wrapper adds
/// is the binary's notion of reachability — the router, which is what will
/// actually carry the request and therefore knows about `--api-key` and about
/// providers discovered from `models-store.json`.
fn default_model(models: &Models, router: &ProviderRouter) -> Model {
    model_select::select_default_model(
        models,
        model_select::saved_default_model(models),
        &|model| router.require(model).is_ok(),
    )
}

#[cfg(test)]
mod models_json_registration_tests {
    use super::*;
    use pi_ai::CustomProviderSpec;
    use pi_protocol::Api;

    fn router_with_auth_json(auth_json: &str) -> (ProviderRouter, tempfile::TempDir) {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("auth.json"), auth_json).expect("write auth.json");
        let router = ProviderRouter::from_env_with_auth(
            |_: &str| None,
            load_provider_retry_policy_default(),
            RouterAuth {
                credentials: Arc::new(FileCredentialStore::new(dir.path().join("auth.json"))),
                auth_context: default_provider_auth_context(),
                explicit_api_key: None,
            },
        );
        (router, dir)
    }

    fn spec(id: &str, api: Api, base_url: Option<&str>) -> CustomProviderSpec {
        CustomProviderSpec {
            id: id.to_string(),
            api,
            extra_apis: Vec::new(),
            base_url: base_url.map(str::to_string),
            name: None,
            api_key: None,
            headers: None,
            auth_header: false,
        }
    }

    fn model_for(spec: &CustomProviderSpec) -> pi_protocol::Model {
        pi_protocol::Model {
            provider: pi_protocol::ProviderId::new(spec.id.clone()),
            id: "m".to_string(),
            api: spec.api,
            label: None,
            context_window: 1000,
            max_output_tokens: 100,
        }
    }

    #[test]
    fn registers_custom_provider_from_models_json() {
        let (mut router, _dir) =
            router_with_auth_json(r#"{"custom-gw": {"type": "api_key", "key": "sk-test"}}"#);
        let specs = vec![spec(
            "custom-gw",
            Api::OpenAiChatCompletions,
            Some("https://gw.example/v1"),
        )];
        register_models_json_providers(&mut router, &specs);
        assert!(
            router.require(&model_for(&specs[0])).is_ok(),
            "custom provider must be streamable after registration"
        );
    }

    #[test]
    fn models_json_overlays_builtin_same_id() {
        // With a stored credential the builtin `openai` registers during
        // from_env_with_auth; the overlay must re-register it (upsert) with
        // the mirror baseUrl without breaking streamability. The baseUrl
        // override itself is exercised end-to-end against a real gateway.
        let (mut router, _dir) =
            router_with_auth_json(r#"{"openai": {"type": "api_key", "key": "sk-mirror"}}"#);
        let model = pi_protocol::Model {
            provider: pi_protocol::ProviderId::new("openai"),
            id: "gpt-5.4".to_string(),
            api: Api::OpenAiResponses,
            label: None,
            context_window: 1000,
            max_output_tokens: 100,
        };
        assert!(
            router.require(&model).is_ok(),
            "stored credential registers the builtin"
        );
        let specs = vec![spec(
            "openai",
            Api::OpenAiResponses,
            Some("https://mirror.example/v1"),
        )];
        register_models_json_providers(&mut router, &specs);
        assert!(
            router.require(&model).is_ok(),
            "overlay re-registration keeps it streamable"
        );
    }

    #[test]
    fn missing_auth_key_warns_and_skips() {
        let (mut router, _dir) = router_with_auth_json("{}");
        let specs = vec![spec(
            "keyless-gw",
            Api::OpenAiChatCompletions,
            Some("https://gw.example/v1"),
        )];
        // Must not panic; the provider simply stays unregistered.
        register_models_json_providers(&mut router, &specs);
        assert!(router.require(&model_for(&specs[0])).is_err());
    }
}
