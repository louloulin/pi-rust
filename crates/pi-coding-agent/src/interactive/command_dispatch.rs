//! Slash-command dispatcher + helpers used to render its output.
//!
//! Migrated from `interactive.rs` on 2026-09-26 (PR4 of the M1 single-file
//! split; see `docs/API_STABILITY.md` and
//! `scripts/architecture_no_regression.sh`).
//!
//! `run_slash_command` owns the entire `/`-prefixed command surface the
//! driver recognises. Most variants delegate to a more focused helper
//! (`open_*_selector` for pickers, `set_session_name` for `/name`,
//! `run_compact` for `/compact`, ...); the `SlashCommand::Unknown` arm is
//! the extension-command escape hatch — anything that did not match a
//! built-in is forwarded to the extension runtime when one is loaded.
//!
//! The four small helpers (`extension_command_args`, `command_result_text`,
//! `append_prompt_templates`, `help_text_with_extensions`) cluster here
//! because they only matter while answering a slash command.

use std::path::PathBuf;
use std::sync::Arc;

use pi_agent_core::Agent;
use pi_tui::app::App;
use tokio::sync::Mutex as AsyncMutex;

use crate::commands::tree::clone_session;
use crate::commands::{handle_command, SlashCommand};
use crate::prompt_templates::PromptTemplate;

use super::command_actions;
use super::login;
use super::{
    apply_thinking_level, clone_into_new_session, copy_last_assistant_message,
    open_current_session, open_files, open_fork_selector, open_resume_selector,
    open_scoped_models_selector, open_settings, open_thinking_selector, open_tree_selector,
    report_permission_mode, run_compact, session_directory, set_permission_mode, set_session_name,
    settings_sources, start_new_session, InteractiveOptions, PendingCommand,
};

/// Dispatch a `/<cmd>` line to the matching built-in or extension command.
///
/// Mirrors upstream `runSlashCommand` (`interactive-mode.ts:4475`). The
/// `text` is the raw line the user submitted (the leading `/` is part of
/// it); prompt templates are expanded one layer up in `handle_submitted`,
/// so by the time we land here the line is already a built-in or an
/// extension command.
pub(super) async fn run_slash_command(
    app: &mut App,
    agent: &Arc<AsyncMutex<Agent>>,
    options: &mut InteractiveOptions,
    text: &str,
) -> anyhow::Result<()> {
    let parsed = match handle_command(text) {
        Ok(cmd) => cmd,
        Err(err) => {
            app.info(format!("error: {err}"));
            return Ok(());
        }
    };
    match parsed {
        SlashCommand::Help => {
            let empty = [];
            let commands = options
                .extensions
                .as_ref()
                .map(|runtime| runtime.commands())
                .unwrap_or(empty.as_slice());
            let mut commands = commands.to_vec();
            if crate::llama::is_configured() {
                commands.push(pi_extensions::RegisteredCommand {
                    name: crate::llama::COMMAND_NAME.to_string(),
                    description: crate::llama::COMMAND_DESCRIPTION.to_string(),
                });
            }
            let help = append_prompt_templates(
                help_text_with_extensions(&commands),
                &options.prompt_templates,
            );
            // Command-reference output, not user input: the info prefix keeps
            // `/help`'s body from reading as something the user typed
            // (LUM-1238 §15.4).
            app.info_block(help);
        }
        SlashCommand::Clear => {
            app.messages_mut().clear();
        }
        SlashCommand::New => {
            // `/new` reports through the transcript; `ctx.newSession()`
            // needs the outcome, so the shared helper returns it and this
            // caller drops it.
            let _ = start_new_session(app, agent, options).await;
        }
        SlashCommand::Copy => {
            copy_last_assistant_message(app);
        }
        SlashCommand::Name { name } => match name {
            Some(name) => set_session_name(app, options, &name).await,
            None => match options.session_name.as_deref() {
                Some(name) => app.info(format!("Session name: {name}")),
                None => app.info("usage: /name <name>".to_string()),
            },
        },
        SlashCommand::Exit | SlashCommand::Quit => {
            app.request_exit();
        }
        SlashCommand::Model { search } => {
            command_actions::run_model_command(app, agent, options, search).await;
        }
        SlashCommand::ScopedModels => {
            open_scoped_models_selector(app, options);
        }
        SlashCommand::Hotkeys => {
            // Snapshot the live extension-shortcut registry so any
            // chord a JS extension installed via `registerShortcut`
            // shows up in the Extensions table (TS parity:
            // `handleHotkeysCommand` calls `extensionRunner.getShortcuts`
            // before rendering).
            let extension_shortcuts = options
                .extension_shortcut_registry
                .as_deref()
                .map(|registry| registry.snapshot());
            let extension_ref = extension_shortcuts.as_deref();
            app.info_block(crate::commands::slash::hotkeys_text_with(
                &pi_tui::keybindings::get_keybindings(),
                extension_ref,
            ));
        }
        SlashCommand::Extensions => {
            let home = crate::paths::home_dir();
            let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
            app.info(crate::commands::extensions_text(
                &options.extension_report,
                home.as_deref(),
                &cwd,
            ));
        }
        SlashCommand::Mcp { args } => {
            app.info_block(crate::mcp::command::run(&args).await);
        }
        SlashCommand::Reload => {
            // Upstream refuses mid-turn: the resources feed the next turn's
            // system prompt, and swapping the runtime under a running turn
            // would strand its tool calls.
            if app.is_busy() {
                app.info("Wait for the current response to finish before reloading.".to_string());
                return Ok(());
            }
            super::reload_all(app, agent, options).await;
        }
        SlashCommand::Files => {
            open_files(app);
        }
        SlashCommand::Llama => {
            super::llama_command::open_llama(app, options);
        }
        SlashCommand::Session => {
            command_actions::show_session_info(app, agent, options).await;
        }
        SlashCommand::Export { path } => {
            // Upstream `handleExportCommand`: `.jsonl` writes the session
            // branch as JSONL, anything else writes self-contained HTML.
            // The running TUI theme is forwarded so the export matches
            // what the user sees.
            let agent_guard = agent.lock().await;
            let state = agent_guard.state();
            let tools = options.tool_executor.definitions();
            let theme_name = app.theme().name().map(str::to_string);
            let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
            let request = crate::commands::export::ActiveSession {
                session_id: &options.session_id,
                cwd: &cwd,
                messages: &state.messages,
                system_prompt: &state.system_prompt,
                tools: &tools,
            };
            let result = crate::commands::export::run_slash_export(
                request,
                path.as_deref(),
                theme_name.as_deref(),
            );
            drop(agent_guard);
            match result {
                Ok(file_path) => app.info(format!("Session exported to: {}", file_path.display())),
                Err(err) => app.info(format!("Failed to export session: {err}")),
            }
        }
        SlashCommand::Resume => {
            // Stage 5: drive the selector from the SQLite reader via
            // `pi_coding_agent::list_resumable` so the user sees
            // versioned, time-stamped session metadata instead of raw
            // filenames. Stage 65 moved the body into
            // `open_resume_selector` so `app.session.resume` runs the
            // exact same code instead of a second copy.
            open_resume_selector(app, options);
        }
        SlashCommand::Tree => {
            open_tree_selector(app, options);
        }
        SlashCommand::Fork => {
            open_fork_selector(app, options);
        }
        SlashCommand::Clone => {
            let Some(directory) = session_directory(options) else {
                app.info("/clone: session directory not configured".to_string());
                return Ok(());
            };
            let Some((path, _)) = open_current_session(app, options, "/clone") else {
                return Ok(());
            };
            match clone_session(&directory, &path, &options.session_id) {
                Ok(created) => {
                    clone_into_new_session(app, agent, options, created).await;
                }
                Err(err) => app.info(format!("/clone: {err}")),
            }
        }
        SlashCommand::Import { path } => {
            command_actions::start_import(app, path);
        }
        SlashCommand::Share => {
            command_actions::run_share(app, agent, options).await;
        }
        SlashCommand::Changelog => {
            command_actions::show_changelog(app);
        }
        SlashCommand::Bug { hint: _ } => {
            // Upstream `reportBug` uploads a redacted bundle to the Pi
            // developers' service (or writes a zip) after three dialogs and
            // an optional model-written summary; none of that exists here.
            app.info(
                "/bug: bug reports are not supported in the Rust port. Use /export to save the session and open an issue instead."
                    .to_string(),
            );
        }
        SlashCommand::Debug => {
            command_actions::run_debug(app, agent).await;
        }
        SlashCommand::ArminSaysHi => {
            app.messages_mut().push_armin();
        }
        SlashCommand::DementedDelves => {
            let width = crossterm::terminal::size().map_or(80, |(width, _)| width);
            app.messages_mut().push_earendil_announcement(width);
        }
        SlashCommand::Login { provider } => {
            // Configure provider authentication. `/login` with no argument
            // walks the auth-type → provider pickers (upstream
            // `showLoginAuthTypeSelector`, `interactive-mode.ts:5518`);
            // `/login <provider>` skips straight to that provider's flow —
            // the OAuth device-code flow for an OAuth provider, an API-key
            // prompt for the rest. Either path persists the credential and
            // registers the provider, so its models stream without a
            // restart (see `super::login`).
            match provider {
                Some(p) => login::start_login_for_provider(app, options, &p),
                None => login::open_login_auth_selector(app, options),
            }
        }
        SlashCommand::Logout { provider } => {
            // Remove a stored credential and drop the adapter + catalog rows
            // behind it (upstream `modelRuntime.logout`). `/logout` with no
            // argument lists what is stored; `/logout <provider>` removes it
            // directly. Environment variables and `models.json` config are
            // untouched — this only clears what `/login` wrote.
            match provider {
                Some(p) => login::logout_provider(app, agent, options, &p).await,
                None => login::open_logout_selector(app, options),
            }
        }
        SlashCommand::Permission { mode } => {
            // A pi-rust extra: upstream has no permission mode and no
            // approval dialog, so there is nothing to mirror here.
            match mode {
                Some(raw) => set_permission_mode(app, options, &raw),
                None => report_permission_mode(app, options),
            }
        }
        SlashCommand::Trust(action) => match action {
            // `/trust yes|no` answers directly; bare `/trust` opens the
            // selector (upstream `showTrustSelector`).
            Some(decision) => command_actions::apply_trust_decision(app, decision),
            None => command_actions::open_trust_selector(app),
        },
        SlashCommand::Settings => {
            open_settings(app, options, &settings_sources());
        }
        SlashCommand::Thinking { level } => {
            let (supports, available) = {
                let agent_guard = agent.lock().await;
                let supports = crate::thinking::model_supports_thinking(agent_guard.model());
                (
                    supports,
                    crate::thinking::available_thinking_levels(supports),
                )
            };
            match level {
                Some(raw) => {
                    // Upstream matches the argument case-insensitively against
                    // the levels the *model* offers (`handleThinkingCommand`,
                    // `interactive-mode.ts:4789`), so an unsupported level is
                    // reported rather than applied.
                    let requested = crate::thinking::parse_thinking_level(&raw)
                        .filter(|candidate| available.contains(candidate));
                    match requested {
                        Some(level) => {
                            apply_thinking_level(
                                app,
                                agent,
                                level,
                                false,
                                options.extensions.as_ref(),
                            )
                            .await
                        }
                        None => app.info(format!(
                            "Unknown thinking level \"{raw}\". Available levels: {}.",
                            available
                                .iter()
                                .map(|level| level.as_str())
                                .collect::<Vec<_>>()
                                .join(", ")
                        )),
                    }
                }
                None => open_thinking_selector(app, supports),
            }
        }
        SlashCommand::Compact { instructions } => {
            run_compact(app, agent, options, instructions.as_deref()).await;
        }
        SlashCommand::Unknown(name) => {
            // A `/name` that is not a built-in may still belong to an
            // extension (`pi.registerCommand`). Run it when it does.
            let runtime = options.extensions.as_ref();
            if let Some(runtime) = runtime.filter(|r| r.has_command(&name)) {
                let args = extension_command_args(text).to_string();
                // Started, not awaited. A handler may await a model, a shell
                // or the user, and waiting here would freeze the frame loop
                // for that whole stretch — including, for `ctx.newSession()`
                // and the four other session replacements, the loop's own
                // reply. The loop picks the outcome up when it lands
                // (`drain_pending_command`).
                let runtime = runtime.clone();
                let call_name = name.clone();
                let handle =
                    tokio::spawn(async move { runtime.execute_command(&call_name, &args).await });
                if let Some(previous) = options.pending_command.replace(PendingCommand {
                    name: name.clone(),
                    handle,
                }) {
                    // The host serializes JS calls, so a second command would
                    // only queue behind the first; say so rather than letting
                    // the user believe the first one finished.
                    app.flash_status(format!(
                        "/{} is still running; /{name} was queued behind it",
                        previous.name
                    ));
                }
                return Ok(());
            }
            app.info(format!("unknown command /{name} — try /help"));
        }
    }
    Ok(())
}

/// Report the outcome of an extension command that finished off the loop.
///
/// The other half of the spawn in [`run_slash_command`]: the loop starts a
/// command so a handler that awaits a model, a shell or the user cannot
/// freeze the frame, and this turns the finished call back into transcript
/// output. Non-blocking by construction — a command still running is left
/// alone and looked at again next tick.
pub(super) async fn drain_pending_command(app: &mut App, options: &mut InteractiveOptions) {
    let finished = options
        .pending_command
        .as_ref()
        .is_some_and(|pending| pending.handle.is_finished());
    if !finished {
        return;
    }
    let Some(PendingCommand { name, handle }) = options.pending_command.take() else {
        return;
    };
    // The handle is finished, so this resolves without waiting.
    match handle.await {
        Ok(Ok(outcome)) => {
            if let Some(text) = command_result_text(&outcome) {
                if !text.is_empty() {
                    app.info(text);
                }
            }
            if let Some(err) = &outcome.error {
                app.info(format!("/{name}: {err}"));
            }
        }
        Ok(Err(err)) => app.info(format!("/{name}: {err}")),
        // A cancelled task is a process going down, not a command that ran:
        // reporting success here would be reporting something that did not
        // happen.
        Err(err) if err.is_cancelled() => app.info(format!("/{name}: cancelled")),
        Err(err) => app.info(format!("/{name}: command task failed: {err}")),
    }
}

/// Extract the text the user typed after the command name.
pub(super) fn extension_command_args(text: &str) -> &str {
    let rest = text.trim().trim_start_matches('/');
    match rest.find(char::is_whitespace) {
        Some(idx) => rest[idx..].trim(),
        None => "",
    }
}

/// Render a command handler's return value as display text.
pub(super) fn command_result_text(
    outcome: &pi_extensions::CommandExecutionOutcome,
) -> Option<String> {
    match &outcome.result {
        serde_json::Value::Null => None,
        serde_json::Value::String(text) => Some(text.clone()),
        other => Some(other.to_string()),
    }
}

/// Splice the loaded prompt template list into the help text.
pub(super) fn append_prompt_templates(base: String, templates: &[PromptTemplate]) -> String {
    if templates.is_empty() {
        return base;
    }
    let mut section = String::from("prompt templates:\n");
    for template in templates {
        if template.description.is_empty() {
            section.push_str(&format!("  /{}\n", template.name));
        } else {
            section.push_str(&format!(
                "  /{:<16} {}\n",
                template.name, template.description
            ));
        }
    }
    match base.split_once("\nkeys:") {
        Some((head, tail)) => format!("{head}\n\n{section}\nkeys:{tail}"),
        None => format!("{base}\n\n{section}"),
    }
}

/// Splice the extension command list into the built-in help text.
pub(super) fn help_text_with_extensions(commands: &[pi_extensions::RegisteredCommand]) -> String {
    let base = crate::commands::help_text();
    if commands.is_empty() {
        return base;
    }
    let mut section = String::from("extension commands:\n");
    for command in commands {
        if command.description.is_empty() {
            section.push_str(&format!("  /{}\n", command.name));
        } else {
            section.push_str(&format!(
                "  /{:<16} {}\n",
                command.name, command.description
            ));
        }
    }
    match base.split_once("\nkeys:") {
        Some((head, tail)) => format!("{head}\n\n{section}\nkeys:{tail}"),
        None => format!("{base}\n\n{section}"),
    }
}
