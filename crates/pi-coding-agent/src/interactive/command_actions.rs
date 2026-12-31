//! Driver-side halves of the slash commands that need the live session.
//!
//! [`super::command_dispatch`] routes a parsed command here; the
//! TUI-independent logic (path rules, parsing, rendering text) lives in
//! `crate::commands::*`. Confirmation steps reuse the shared [`Selector`]:
//! their values carry the [`COMMAND_CHOICE_PREFIX`] and come back through
//! [`apply_command_choice`].

use std::path::PathBuf;
use std::sync::Arc;

use pi_agent_core::Agent;
use pi_protocol::{ExtensionEvent, Model, ModelSelectSource, ProviderId};
use pi_tui::app::App;
use pi_tui::selector::{Selector, SelectorItem};
use pi_tui::{SpanStyle, StyledLine, StyledSpan, ThemeColor};
use tokio::sync::Mutex as AsyncMutex;

use crate::commands::completions::{
    composer_commands, CompletionSources, LoginChoice, ModelChoice,
};
use crate::commands::skill::{expand_skill_command, SkillExpansion};

use super::{
    deliver_extension_event, extension_autocomplete_commands, install_extension_autocomplete,
    open_model_selector, resume_session, session_directory, settings_sources,
    sorted_models_available, sync_status_metrics, sync_thinking_for_model, InteractiveOptions,
};

/// Selector values owned by this module start with this prefix.
pub(super) const COMMAND_CHOICE_PREFIX: &str = "cmd:";

const IMPORT_CONFIRM: &str = "import:confirm:";
const IMPORT_CWD: &str = "import:cwd:";
const CANCEL: &str = "cancel:";
const TRUST: &str = "trust:";

/// Route a [`COMMAND_CHOICE_PREFIX`] selector value (prefix stripped).
pub(super) async fn apply_command_choice(
    app: &mut App,
    agent: &Arc<AsyncMutex<Agent>>,
    options: &mut InteractiveOptions,
    value: &str,
) {
    if let Some(path) = value.strip_prefix(IMPORT_CONFIRM) {
        continue_import(app, agent, options, path, false).await;
    } else if let Some(path) = value.strip_prefix(IMPORT_CWD) {
        continue_import(app, agent, options, path, true).await;
    } else if let Some(what) = value.strip_prefix(CANCEL) {
        app.flash_status(format!("{what} cancelled"));
    } else if let Some(answer) = value.strip_prefix(TRUST) {
        apply_trust_decision(app, answer == "yes");
    }
}

/// A two-row yes / no confirmation (upstream `showExtensionConfirm`).
fn open_confirm(app: &mut App, title: &str, body: Vec<String>, yes: &str, what: &str) {
    let selector = Selector::new(
        title,
        vec![
            SelectorItem::new(format!("{COMMAND_CHOICE_PREFIX}{yes}"), "Yes"),
            SelectorItem::new(format!("{COMMAND_CHOICE_PREFIX}{CANCEL}{what}"), "No"),
        ],
    )
    .with_body(body);
    app.open_selector(selector);
}

// ---------------------------------------------------------------------------
// /model <ref>
// ---------------------------------------------------------------------------

/// Upstream `handleModelCommand`: an exact reference switches the model
/// for this session (not persisted); anything else opens the selector
/// pre-filtered with the text.
pub(super) async fn run_model_command(
    app: &mut App,
    agent: &Arc<AsyncMutex<Agent>>,
    options: &mut InteractiveOptions,
    search: Option<String>,
) {
    let Some(search) = search else {
        open_model_selector(app, options);
        return;
    };
    let available = sorted_models_available(&options.models, options.credential_store.as_ref());
    if let Some((_, model)) = crate::commands::model_ref::find_exact_model(&search, &available) {
        switch_model(app, agent, options, model.clone()).await;
        return;
    }
    open_model_selector(app, options);
    if let Some(selector) = app.selector_mut() {
        selector.set_filter(search);
    }
}

/// Make `model` the session model (the `model:` selector path, keyed by
/// provider as well as id).
async fn switch_model(
    app: &mut App,
    agent: &Arc<AsyncMutex<Agent>>,
    options: &mut InteractiveOptions,
    model: Model,
) {
    let id = model.id.clone();
    let previous = {
        let mut guard = agent.lock().await;
        let previous = guard.model().id.clone();
        app.queue_model_switch(&mut guard, model);
        sync_status_metrics(app, options, guard.model());
        sync_thinking_for_model(app, &mut guard);
        previous
    };
    deliver_extension_event(
        options.extensions.as_ref(),
        ExtensionEvent::ModelSelect {
            model: id.clone(),
            previous_model: Some(previous),
            source: ModelSelectSource::Set,
        },
    )
    .await;
    app.info(format!("model → {id}"));
}

// ---------------------------------------------------------------------------
// /session
// ---------------------------------------------------------------------------

/// Upstream `handleSessionCommand`: file, id, name, message counts, tokens
/// and cost over every stored entry.
pub(super) async fn show_session_info(
    app: &mut App,
    agent: &Arc<AsyncMutex<Agent>>,
    options: &InteractiveOptions,
) {
    use crate::commands::session_info::{render_session_info, SessionInfo, SessionStats};
    let stats = match options.session_transcript.as_ref() {
        Some(store) => {
            let store = store.lock();
            SessionStats::from_entries(
                store
                    .entries()
                    .iter()
                    .map(|entry| (entry.type_.as_str(), &entry.payload)),
            )
        }
        // No transcript (in-memory session): count what the agent holds;
        // usage is not kept on the agent's messages.
        None => {
            let guard = agent.lock().await;
            let mut stats = SessionStats::default();
            for message in &guard.state().messages {
                stats.total_messages += 1;
                match message.role {
                    pi_protocol::Role::User => stats.user_messages += 1,
                    pi_protocol::Role::Assistant => stats.assistant_messages += 1,
                    _ => stats.tool_results += 1,
                }
            }
            stats
        }
    };
    let file = options.session_database.as_deref();
    // The warmer status is read before the agent is locked: its "is the
    // request still current" check uses `try_lock` on the same agent.
    let cache = match options.cache_warming.as_ref() {
        Some(warming) => {
            let status = warming.status();
            let selected_model = {
                let guard = agent.lock().await;
                format!("{}/{}", guard.model().provider.0, guard.model().id)
            };
            let (waste, breakdown) = match options.session_transcript.as_ref() {
                Some(store) => {
                    let store = store.lock();
                    let entries = store.entries();
                    (
                        crate::cache_stats::compute_cache_waste(
                            &crate::cache_stats::cache_entries(entries.iter().map(|entry| {
                                (entry.type_.as_str(), &entry.payload, entry.timestamp)
                            })),
                            &crate::cache_stats::CatalogPrices,
                        ),
                        crate::commands::session_info::usage_cost_breakdown(
                            entries
                                .iter()
                                .map(|entry| (entry.type_.as_str(), &entry.payload)),
                        ),
                    )
                }
                None => Default::default(),
            };
            Some(crate::commands::session_info::SessionCacheInfo {
                mode: warming.mode(),
                status: Some(status),
                waste,
                breakdown,
                selected_model: Some(selected_model),
                now_ms: chrono::Utc::now().timestamp_millis(),
            })
        }
        None => None,
    };
    app.info_block(render_session_info(
        &SessionInfo {
            name: options.session_name.as_deref(),
            file,
            id: &options.session_id,
            cache,
        },
        &stats,
    ));
}

// ---------------------------------------------------------------------------
// /changelog
// ---------------------------------------------------------------------------

/// Upstream `handleChangelogCommand`: a "What's New" header and the
/// changelog entries, newest first, rendered as Markdown between borders.
pub(super) fn show_changelog(app: &mut App) {
    let markdown = crate::commands::changelog::changelog_markdown(
        crate::commands::changelog::BUNDLED_CHANGELOG,
    );
    let width = usize::from(match app.viewport().0 {
        0 => 80,
        w => w,
    })
    .saturating_sub(2)
    .max(20);
    let border: StyledLine = vec![StyledSpan::new(
        "─".repeat(width),
        SpanStyle::fg(ThemeColor::Border),
    )];
    let mut lines: Vec<StyledLine> = vec![
        border.clone(),
        vec![StyledSpan::new(
            " What's New",
            SpanStyle::fg(ThemeColor::Accent).bold(),
        )],
        Vec::new(),
    ];
    for line in pi_tui::markdown::render_markdown_with_links(&markdown, width - 1, app.hyperlinks())
    {
        let mut row = vec![StyledSpan::new(" ", SpanStyle::default())];
        row.extend(line);
        lines.push(row);
    }
    lines.push(border);
    app.messages_mut().push_notice(lines);
}

// ---------------------------------------------------------------------------
// /share
// ---------------------------------------------------------------------------

/// Upstream `shareSession`: Radius artifact upload unless
/// `sessionShareDestination` is `gist`, then a secret gist
/// (see [`crate::commands::share`]).
pub(super) async fn run_share(
    app: &mut App,
    agent: &Arc<AsyncMutex<Agent>>,
    options: &InteractiveOptions,
) {
    use crate::commands::share::{share_session, ShareDestination, ShareOutcome};

    let destination = ShareDestination::parse(
        crate::config::load_settings(&settings_sources())
            .merged()
            .get("sessionShareDestination")
            .and_then(serde_json::Value::as_str),
    );
    let (data, jsonl) = {
        let guard = agent.lock().await;
        let state = guard.state();
        let tools = options.tool_executor.definitions();
        let theme_name = app.theme().name().map(str::to_string);
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let data = crate::export::session_data_from_messages(
            &options.session_id,
            &cwd.display().to_string(),
            &state.messages,
            Some(&state.system_prompt),
            &tools,
            theme_name.as_deref(),
        );
        if data.entries.is_empty() {
            app.info(format!(
                "Failed to export session: {}",
                crate::export::ExportError::NothingToExport
            ));
            return;
        }
        let jsonl =
            crate::commands::share::generate_share_jsonl(&data, &state.system_prompt, &tools);
        (data, jsonl)
    };
    let radius_token = if destination == ShareDestination::Gist {
        None
    } else {
        pi_ai::resolve_api_key_for_provider(
            crate::commands::bug::RADIUS_PROVIDER_ID,
            options.credential_store.as_ref(),
            pi_ai::default_provider_auth_context().as_ref(),
            None,
        )
        .await
        .ok()
        .flatten()
        .and_then(|credential| credential.key)
    };
    app.flash_status(if radius_token.is_some() {
        "Uploading to Radius..."
    } else {
        "Creating gist..."
    });
    let temp = std::env::temp_dir().join(format!(
        "pi-share-{}-{}",
        std::process::id(),
        crate::session_store::new_session_id()
    ));
    let theme_name = app.theme().name().map(str::to_string);
    let html_dir = temp.clone();
    let result = share_session(
        destination,
        jsonl.into_bytes(),
        radius_token,
        None,
        move || {
            let html = html_dir.join("session.html");
            std::fs::create_dir_all(&html_dir)
                .map_err(|err| format!("Failed to export session: {err}"))?;
            crate::export::export_active_session_html(&data, Some(&html), theme_name.as_deref())
                .map_err(|err| format!("Failed to export session: {err}"))
        },
    )
    .await;
    let _ = std::fs::remove_dir_all(&temp);
    match result {
        Ok(ShareOutcome::Radius(url)) => app.info(format!("Share URL: {url}")),
        Ok(ShareOutcome::Gist(shared)) => app.info(format!(
            "Share URL: {}\nGist: {}",
            shared.share_url, shared.gist_url
        )),
        Err(message) => app.info(message),
    }
}

// ---------------------------------------------------------------------------
// /import
// ---------------------------------------------------------------------------

/// Upstream `handleImportCommand`, first step: usage check, then the
/// "Replace current session" confirmation.
pub(super) fn start_import(app: &mut App, path: Option<String>) {
    let Some(path) = path.filter(|p| !p.trim().is_empty()) else {
        app.info("Usage: /import <path.jsonl>".to_string());
        return;
    };
    open_confirm(
        app,
        "Import session",
        vec![format!("Replace current session with {path}?")],
        &format!("{IMPORT_CONFIRM}{path}"),
        "Import",
    );
}

/// Second step: copy the file into the session directory and resume it.
/// A session whose recorded cwd is missing asks once more (upstream
/// `promptForMissingSessionCwd`) unless `cwd_confirmed`.
async fn continue_import(
    app: &mut App,
    agent: &Arc<AsyncMutex<Agent>>,
    options: &mut InteractiveOptions,
    path: &str,
    cwd_confirmed: bool,
) {
    let Some(directory) = session_directory(options) else {
        app.info("Failed to import session: session directory not configured".to_string());
        return;
    };
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let source = crate::commands::import::resolve_input(path, &cwd);
    let header = match crate::commands::import::read_header(&source) {
        Ok(header) => header,
        Err(err) => {
            app.info(format!("Failed to import session: {err}"));
            return;
        }
    };
    if !cwd_confirmed && crate::commands::import::cwd_is_missing(&header.cwd) {
        open_confirm(
            app,
            "Session cwd not found",
            vec![
                format!(
                    "The session's working directory does not exist: {}",
                    header.cwd
                ),
                format!("Continue in {}?", cwd.display()),
            ],
            &format!("{IMPORT_CWD}{path}"),
            "Import",
        );
        return;
    }
    let prepared = match crate::commands::import::prepare_import(path, &cwd, &directory) {
        Ok(prepared) => prepared,
        Err(err) => {
            app.info(format!("Failed to import session: {err}"));
            return;
        }
    };
    let before = options.session_id.clone();
    resume_session(app, agent, options, &prepared.session_id).await;
    if options.session_id == prepared.session_id && options.session_id != before {
        app.info(format!("Session imported from: {path}"));
    }
}

// ---------------------------------------------------------------------------
// /debug
// ---------------------------------------------------------------------------

/// Upstream `handleDebugCommand`.
pub(super) async fn run_debug(app: &mut App, agent: &Arc<AsyncMutex<Agent>>) {
    let (width, height) = crossterm::terminal::size().unwrap_or((80, 24));
    let lines = app.messages().render_lines(width);
    let messages = agent.lock().await.state().messages.clone();
    let contents = crate::commands::debug::debug_log_contents(
        &crate::session_store::iso_timestamp_now(),
        width,
        height,
        &lines,
        &messages,
    );
    match crate::commands::debug::write_debug_log(&crate::paths::agent_dir_or_default(), &contents)
    {
        Ok(path) => app.info(format!("✓ Debug log written\n{}", path.display())),
        Err(err) => app.info(format!("/debug: {err}")),
    }
}

// ---------------------------------------------------------------------------
// /trust
// ---------------------------------------------------------------------------

/// Upstream `showTrustSelector`: the saved decision, the current session's
/// state, and a Trust / Do not trust choice. The parent-folder option is not
/// offered — this port's trust records are bound to one directory's digest.
pub(super) fn open_trust_selector(app: &mut App) {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let store = crate::trust::ProjectTrustStore::new(&crate::paths::agent_dir_or_default());
    let saved = match store.get(&cwd) {
        Ok(Some(true)) => "trusted".to_string(),
        Ok(Some(false)) => "untrusted".to_string(),
        Ok(None) => "none".to_string(),
        Err(err) => format!("unreadable ({err})"),
    };
    let current = if crate::config::is_project_trusted(&cwd) {
        "trusted"
    } else {
        "untrusted"
    };
    let surface = match crate::workspace_trust::WorkspaceTrustSurface::scan(&cwd) {
        Ok(Some(surface)) => surface.summary(),
        Ok(None) => "no .pi resources".to_string(),
        Err(err) => format!("unreadable ({err})"),
    };
    let selector = Selector::new(
        "Project trust",
        vec![
            SelectorItem::new(format!("{COMMAND_CHOICE_PREFIX}{TRUST}yes"), "Trust"),
            SelectorItem::new(format!("{COMMAND_CHOICE_PREFIX}{TRUST}no"), "Do not trust"),
        ],
    )
    .with_body(vec![
        cwd.display().to_string(),
        format!("Saved decision: {saved}"),
        format!("Current session: {current}"),
        format!("Executable surface: {surface}"),
    ]);
    app.open_selector(selector);
}

/// Record a trust decision against the current surface digest and apply it
/// to this process (`config::set_project_trusted`), so project settings
/// follow it immediately and `/reload` picks up project resources.
pub(super) fn apply_trust_decision(app: &mut App, decision: bool) {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let store = crate::trust::ProjectTrustStore::new(&crate::paths::agent_dir_or_default());
    let surface = match crate::workspace_trust::WorkspaceTrustSurface::scan(&cwd) {
        Ok(Some(surface)) => surface,
        Ok(None) => {
            app.info(format!(
                "{} declares no .pi resources; there is nothing to trust or distrust.",
                cwd.display()
            ));
            return;
        }
        Err(err) => {
            app.info(format!("/trust: {err}"));
            return;
        }
    };
    if let Err(err) = store.set_digested(&cwd, decision, &surface.digest) {
        app.info(format!("/trust: {err}"));
        return;
    }
    crate::config::set_project_trusted(&cwd, decision);
    app.info(format!(
        "Saved trust decision: {}. Project settings follow it now; run /reload (or restart pi) to load project resources.",
        if decision { "trusted" } else { "untrusted" }
    ));
}

// ---------------------------------------------------------------------------
// /reload: resources + autocomplete
// ---------------------------------------------------------------------------

/// Re-read skills, prompt templates and context files, install the rebuilt
/// system prompt on the agent, and rebuild the composer's `/` table.
pub(super) async fn reload_resources(
    app: &mut App,
    agent: &Arc<AsyncMutex<Agent>>,
    options: &mut InteractiveOptions,
) {
    let (tools, resources) = match options.extensions.as_ref() {
        Some(runtime) => (
            runtime.tool_prompts().to_vec(),
            runtime.resource_paths().clone(),
        ),
        None => (Vec::new(), Default::default()),
    };
    match crate::reload::reload_resources(&tools, &resources) {
        Ok(reloaded) => {
            app.info(crate::reload::resource_summary_line(&reloaded));
            for line in &reloaded.diagnostics {
                app.info(format!("/reload: {line}"));
            }
            agent
                .lock()
                .await
                .set_system_prompt(reloaded.system_prompt.clone());
            options.system_prompt = reloaded.system_prompt;
            options.system_prompt_options = Some(reloaded.system_prompt_options);
            options.prompt_templates = reloaded.prompt_templates;
        }
        Err(message) => app.info(format!("/reload: {message}")),
    }
    reinstall_composer_autocomplete(app, options).await;
}

/// The live data the composer's argument completers and resource rows use.
pub(super) fn completion_sources(options: &InteractiveOptions) -> CompletionSources {
    let models = sorted_models_available(&options.models, options.credential_store.as_ref())
        .into_iter()
        .map(|(provider, model): (ProviderId, Model)| ModelChoice {
            provider: provider.to_string(),
            id: model.id.clone(),
            name: model.label.clone(),
        })
        .collect();
    let thinking_levels = crate::thinking::available_thinking_levels(true)
        .iter()
        .map(|level| crate::thinking::level_label(*level).to_string())
        .collect();
    let mut login_providers: Vec<LoginChoice> = pi_ai::providers::registry::BUILTIN_PROVIDERS
        .iter()
        .filter(|spec| spec.id != "faux" && (spec.oauth.is_some() || !spec.api_key_env.is_empty()))
        .map(|spec| LoginChoice {
            id: spec.id.to_string(),
            name: spec.display_name.to_string(),
        })
        .collect();
    for catalog in &options.discovered {
        if !login_providers.iter().any(|p| p.id == catalog.provider_id) {
            login_providers.push(LoginChoice {
                id: catalog.provider_id.clone(),
                name: catalog.provider_id.clone(),
            });
        }
    }
    let skills = if crate::config::load_settings(&settings_sources()).enable_skill_commands() {
        options
            .system_prompt_options
            .as_ref()
            .map(|o| o.skills.clone())
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    CompletionSources {
        models,
        thinking_levels,
        login_providers,
        prompt_templates: options.prompt_templates.clone(),
        skills,
        llama: crate::llama::is_configured(),
    }
}

/// The built-in commands, prompt templates, extension commands and skills,
/// as one `/` table.
pub(super) fn composer_slash_commands(
    options: &InteractiveOptions,
) -> Vec<pi_tui::autocomplete::SlashCommand> {
    composer_commands(
        &completion_sources(options),
        extension_autocomplete_commands(options),
    )
}

/// Rebuild the composer's base provider from the current options and
/// re-stack the extension chain on it.
async fn reinstall_composer_autocomplete(app: &mut App, options: &mut InteractiveOptions) {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let base = super::install_composer_autocomplete(app, cwd, composer_slash_commands(options));
    options.autocomplete_base = Some(base.clone());
    if let Some(runtime) = options.extensions.clone() {
        install_extension_autocomplete(app, &runtime, base).await;
    }
}

// ---------------------------------------------------------------------------
// /skill:<name>
// ---------------------------------------------------------------------------

/// Expand a `/skill:<name> [args]` prompt, or return it unchanged.
pub(super) fn expand_skill(app: &mut App, options: &InteractiveOptions, text: String) -> String {
    let skills = options
        .system_prompt_options
        .as_ref()
        .map(|o| o.skills.as_slice())
        .unwrap_or_default();
    match expand_skill_command(&text, skills) {
        SkillExpansion::NotASkill => text,
        SkillExpansion::Expanded(expanded) => expanded,
        SkillExpansion::ReadFailed { path, error } => {
            app.info(format!("skill {}: {error}", path.display()));
            text
        }
    }
}
