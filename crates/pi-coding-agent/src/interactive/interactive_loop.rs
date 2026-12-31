//! Main interactive loop + the outcome type it returns.
//!
//! Migrated from `interactive.rs` on 2026-09-26 (PR8 of the M1 single-file
//! split; see `scripts/architecture_no_regression.sh`).
//!
//! Two pieces live here:
//!
//! - [`RunOutcome`] — the value the inner loop hands back to
//!   `run_interactive` so the outer driver can compose the resume hint,
//!   restore the transcript on exit, and report the user-visible exit
//!   reason.
//! - [`run_loop`] — the inner driver loop. One tick per UI frame: drain
//!   the agent event queue, draw the frame, read the next input, dispatch
//!   it to [`super::handle_input_event`] (still in `mod.rs` until the
//!   keymap PR). The loop exits when `app.is_exit_requested()` flips or
//!   `Ctrl+C` arms the shutdown signal.
//!
//! Because this loop is the bridge between every other module
//! (extensions, bash runner, picker, completion, settings, model switcher,
//! session lifecycle), almost every free function it calls has to be
//! re-imported here via `use super::{…}`. The split is intentionally
//! one-way: the loop calls `super::*`; no module calls back into the
//! loop.

use std::io::{Stdout, Write};
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use pi_agent_core::Agent;
use pi_protocol::SessionShutdownReason;
use pi_tui::app::{App, AppConfig};
use pi_tui::input::InputEvent;
use ratatui::backend::CrosstermBackend;
use ratatui::Terminal;
use tokio::sync::Mutex as AsyncMutex;

use super::bash_runner::{BashRunner, ExtensionToolRenderPump};
use super::login;
use super::{
    apply_clipboard_paste, apply_startup_ui_settings, apply_thinking_level,
    available_provider_count, command_dispatch::drain_pending_command, deliver_pending,
    exit_screen_output, flush_terminal_progress, flush_terminal_title, handle_input_event_with_raw,
    install_extension_autocomplete, maybe_auto_compact, persist_extension_side_effects,
    resume_command, run_external_editor, seed_model_scope, settings_sources,
    start_extension_event_pump, suspend_to_background, switch_screen_mode, sync_status_metrics,
    ExtensionLifecycleHooks, FullscreenExitOutput, InteractiveExit, InteractiveOptions,
    InternalAction, StartupUiSettings, UiPromptObserver, EXTENSION_SHUTDOWN_TIMEOUT,
};
use crate::config;
use crate::extensions::session_bridge::{model_info, session_info, with_transcript, SessionOp};
use crate::extensions::ui_bridge::RegionPump;
use crate::extensions::wiring::ExtensionRuntime;
use crate::session_transcript::{TranscriptStore, TranscriptWriter};
use pi_agent_core::ThinkingLevel;
use pi_extensions::session_state::SessionSnapshot;
use pi_extensions::session_state::{
    ContextUsage, ModelInfo, ScopedModelInfo, SlashCommandInfo as CommandInfo,
    SystemPromptContextFile, SystemPromptOptionsInfo, SystemPromptSkill, ToolInfo,
};
use pi_protocol::ProviderId;

/// One thing the reader found in the terminal's byte stream.
#[derive(Debug)]
enum InputAction {
    /// A component-level event, with the bytes it arrived as when the
    /// reader still has them.
    Event {
        event: InputEvent,
        raw: Option<String>,
        /// Whether this was a press, a repeat, or a release. `None` when
        /// the reader could not say — crossterm's path, where a release
        /// never reaches the driver at all.
        kind: Option<pi_tui::KeyKind>,
    },
    /// The terminal is gone: descriptor 0 reached end of file. Distinct
    /// from "nothing arrived", which is most waits.
    Eof,
    /// A bracketed paste. Kept apart from [`InputAction::Event`] because it
    /// is not expressible as one: `InputEvent` is `Copy` and the payload is
    /// owned, and the composer has to take the whole string as a single
    /// insert — which is the entire point of the mode.
    Paste(String),
}

/// Read whatever the terminal has sent, waiting up to `timeout`.
///
/// Unix reads descriptor 0 and decodes it in
/// [`pi_tui::InputDecoder`](pi_tui::InputDecoder), so every event keeps the
/// sequence it came from and an extension component gets upstream's
/// `handleInput(data)` contract intact. Other platforms keep crossterm's
/// reader, which decodes the sequence away before anyone sees it: worse, but
/// unchanged, and strictly better than losing the events altogether.
#[cfg(unix)]
fn read_input(
    timeout: Duration,
    source: &mut pi_tui::InputSource,
) -> anyhow::Result<Vec<InputAction>> {
    let batch = source.wait(timeout)?;
    let mut actions: Vec<InputAction> = batch
        .events
        .into_iter()
        .filter_map(|decoded| match decoded.decoded {
            pi_tui::Decoded::Event(event) => Some(InputAction::Event {
                event,
                raw: Some(decoded.raw),
                kind: decoded.key_kind,
            }),
            pi_tui::Decoded::Paste(text) => Some(InputAction::Paste(text)),
            // Focus reports and device-status reports: nothing models them,
            // and upstream drops them too (`packages/tui/src/stdin-buffer.ts`).
            pi_tui::Decoded::Unknown => None,
        })
        .collect();
    // End of file comes last so the events that arrived before it are still
    // dispatched — a terminal closing mid-burst should not eat the burst.
    if batch.eof {
        actions.push(InputAction::Eof);
    }
    Ok(actions)
}

#[cfg(not(unix))]
fn read_input(timeout: Duration, _source: &mut ()) -> anyhow::Result<Vec<InputAction>> {
    use crossterm::event::{self as ct_event, Event as CtEvent};

    if !ct_event::poll(timeout)? {
        return Ok(Vec::new());
    }
    let mut actions = Vec::new();
    // `drain_ready_events` is test-only on this platform, so the drain lives
    // here: `Event::read` blocks, and may only be called once `poll` has
    // reported something.
    while ct_event::poll(Duration::ZERO)? {
        match ct_event::read()? {
            CtEvent::Paste(text) => actions.push(InputAction::Paste(text)),
            event => {
                if let Some(event) = App::translate_event(event) {
                    actions.push(InputAction::Event {
                        event,
                        raw: None,
                        kind: None,
                    });
                }
            }
        }
    }
    Ok(actions)
}

/// Decide whether a `set_theme_by_name` failure leaves the user with a
/// usable fallback palette or whether they genuinely need a status-bar
/// flash.
///
/// The App is constructed with `dark` as its initial palette, so a
/// failure to load the user-requested theme simply keeps that
/// default in place. The only failures worth surfacing in the status
/// bar are the ones that mean even the default cannot be relied on —
/// missing colour tokens, unparseable hex, broken `vars`, …
///
/// "Theme not found" / "invalid theme name" land here in practice:
/// users frequently port a `theme` field from a TS pi config (e.g.
/// `"upup-dark"`) into a Rust pi `settings.json` and the request fails
/// to resolve because the port does not ship that palette. Showing a
/// panic-y "Theme not applied: …" banner for what is effectively a
/// cosmetic mismatch crowded the first TUI frame; routing the
/// notice to the persistent startup log keeps the audit trail
/// without polluting the screen.
fn is_fallback_sufficient_theme_error(err: &str) -> bool {
    err.starts_with("Theme not found:") || err.starts_with("Invalid theme name:")
}

/// Push an `Update Available` banner if a newer version is reported.
///
/// Upstream `showNewVersionNotification` (`interactive-mode.ts:4285`) runs
/// once at startup and uses the version the bootstrap step recorded. The
/// Rust port has no bootstrap fetch step yet (network access for npm-style
/// updates is out of scope for this batch), so the trigger is a pair of
/// environment variables the host can inject:
///
/// * `PI_PACKAGE_UPDATE_VERSION` — the new version to advertise.
/// * `PI_UPDATE_VERSION` — alias for symmetry with the TS surface.
///
/// The check is gated by `settings.packageUpdateCheck` (default
/// `on-startup`), exactly like upstream's `settings-manager.ts:511-520`.
/// `off` suppresses the banner entirely.
/// Hand one raw input chunk to the `ctx.ui.onTerminalInput` handlers.
///
/// `None` when there is nothing to ask: no extension runtime, no host, or no
/// registered handler. A dispatch failure is logged rather than propagated —
/// a plugin that cannot answer must not stop the user's typing.
async fn deliver_terminal_input(
    extensions: Option<&Arc<ExtensionRuntime>>,
    raw: &str,
) -> Option<pi_extensions::TerminalInputOutcome> {
    let host = extensions?.host()?;
    if host.terminal_input_handler_count() == 0 {
        return None;
    }
    match host.dispatch_terminal_input(raw).await {
        Ok(outcome) => Some(outcome),
        Err(error) => {
            tracing::warn!(%error, "ctx.ui.onTerminalInput dispatch failed");
            None
        }
    }
}

/// `ctx.scopedModels` — the session's configured model scope.
///
/// Empty means *no scope*, the same way upstream spells it (`config.scopedModels
/// ?? []`, `agent-session.ts:384`) and the same way a reader treats it: an
/// empty list is "every model is available", a non-empty one is the whole
/// list. The ids come from the scope panel (seeded from the `enabledModels`
/// setting) and are joined against the catalogue so an entry names a real
/// model rather than a stale id.
pub(super) fn scoped_models(options: &InteractiveOptions) -> Vec<ScopedModelInfo> {
    let Some(panel) = options.pickers.scoped_models.as_ref() else {
        return Vec::new();
    };
    // `None` is the panel's "no restriction", which is an empty scope here.
    let Some(ids) = panel.enabled() else {
        return Vec::new();
    };
    ids.iter()
        .filter_map(|id| {
            let (provider, model_id) = id.split_once('/')?;
            options
                .models
                .iter()
                .find(|(candidate, model)| candidate.0 == provider && model.id == model_id)
                .map(|(_, model)| ScopedModelInfo {
                    model: model_info(model),
                    // Only a `:<level>` suffix pins a level; substituting the
                    // global default would report something the user never
                    // set for this model.
                    thinking_level: options
                        .pickers
                        .scope_thinking
                        .get(id)
                        .map(|level| level.as_str().to_string()),
                })
        })
        .collect()
}

/// `ctx.getSystemPromptOptions()` — the session's own build inputs.
///
/// A direct mapping of the options the prompt was assembled from, so the
/// getter and the prompt the model received cannot disagree.
fn system_prompt_options_info(options: &InteractiveOptions) -> Option<SystemPromptOptionsInfo> {
    let native = options.system_prompt_options.as_ref()?;
    Some(SystemPromptOptionsInfo {
        custom_prompt: native.custom_prompt.clone(),
        selected_tools: native.selected_tools.clone(),
        tool_snippets: native.tool_snippets.clone(),
        prompt_guidelines: native.prompt_guidelines.clone(),
        append_system_prompt: native.append_system_prompt.clone(),
        // The prompt prints the directory with forward slashes, so the
        // getter reports the same spelling rather than a second one.
        cwd: native.cwd.to_string_lossy().replace('\\', "/"),
        context_files: native
            .context_files
            .iter()
            .map(|file| SystemPromptContextFile {
                path: file.path.to_string_lossy().into_owned(),
                content: file.content.clone(),
            })
            .collect(),
        skills: native
            .skills
            .iter()
            .map(|skill| SystemPromptSkill {
                name: skill.name.clone(),
                description: skill.description.clone(),
            })
            .collect(),
    })
}

/// The `ctx.getContextUsage()` triple, read off the footer's own state.
///
/// One source for both the gauge and the extension getter: a second counter
/// would eventually answer a different number than the one on screen, and an
/// extension that compacts on this value would then disagree with the user
/// about how full the context is.
fn context_usage(app: &App) -> Option<ContextUsage> {
    let window = u64::from(app.status_data().context_window);
    if window == 0 {
        return None;
    }
    let tokens = app.status_data().context_used.map(f64::from);
    Some(ContextUsage {
        percent: tokens.map(|tokens| tokens * 100.0 / window as f64),
        tokens,
        context_window: window,
    })
}

fn push_update_notice_if_needed(app: &mut App, options: &super::InteractiveOptions) {
    // `--offline` / `PI_SKIP_VERSION_CHECK`: no version notice at all.
    if crate::process_env::is_truthy_env_flag(
        std::env::var(crate::process_env::ENV_SKIP_VERSION_CHECK)
            .ok()
            .as_deref(),
    ) {
        return;
    }
    let mode = config::load_package_update_check_default();
    if matches!(mode, PackageUpdateCheck::Off) {
        return;
    }
    push_update_notice_with_latest(app, options, latest_update_version());
    let _ = options; // silence unused-locals for the future reload re-check.
}

/// Read the "newer version" advertised by the host, if any.
///
/// `PI_PACKAGE_UPDATE_VERSION` is the primary trigger (matches the TS port's
/// `process.versions.pi`); `PI_UPDATE_VERSION` is a backward-compatible alias
/// used by the legacy `pi update` plumbing. Returns `None` when neither is
/// set or both are blank — both are empty, both should be treated as "no
/// update".
fn latest_update_version() -> Option<String> {
    let raw = std::env::var("PI_PACKAGE_UPDATE_VERSION")
        .ok()
        .or_else(|| std::env::var("PI_UPDATE_VERSION").ok())?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// Internal helper that the test suite drives directly with a synthetic
/// version — splitting the "read env" from the "render notice" makes the
/// tests independent of the process environment, which can race with
/// parallel test bins.
fn push_update_notice_with_latest(
    app: &mut App,
    _options: &super::InteractiveOptions,
    latest: Option<String>,
) {
    let Some(raw) = latest else { return };
    let latest = raw.trim();
    if latest.is_empty() || latest == env!("CARGO_PKG_VERSION") {
        return;
    }
    app.messages_mut().push_update_notice(
        latest,
        None,
        "https://github.com/badlogic/pi-mono/releases",
        "pi",
        // Width is best-effort: the App's snapshot supplies the real
        // terminal width on the next frame; 80 is the conservative fallback.
        80,
    );
}

/// Trigger mode for the `Update Available` banner. Mirrors upstream
/// `settings.packageUpdateCheck`: `Off` disables the check entirely;
/// `OnStartup` runs it once when the driver builds the App.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PackageUpdateCheck {
    Off,
    OnStartup,
}

/// What one interactive run hands back to [`run_interactive`].
pub(super) struct RunOutcome {
    /// Why the loop stopped.
    pub(super) exit: InteractiveExit,
    /// Bytes the driver writes to stdout *after* leaving the alternate screen
    /// — empty when the session asked to leave nothing behind.
    ///
    /// Composed inside the loop because that is the only place holding both the
    /// live `App` (the transcript) and the resolved settings (the mode).
    pub(super) exit_output: String,
}

/// Write every text `copyToClipboard` queued as an OSC 52 sequence.
///
/// Extracted from the frame loop so the two things it decides — encode, or
/// drop — are testable without a terminal. An over-long payload is dropped
/// rather than truncated: a partial copy is not a copy, and a caller that
/// wanted the first 100 KB did not ask for a different string.
///
/// Empties the queue before writing, so a text is attempted once even if the
/// write fails part-way.
/// Apply a `pi.setModel(model)` request — the extension side of the model
/// switch, as opposed to the `/model` selector's.
///
/// The boolean is upstream's `Promise<boolean>` and it is load-bearing
/// (`agent-session.ts:2637-2641`): `false` means "not switched", and the only
/// reason upstream gives is that the target provider has no configured
/// credential. So the credential check comes *first* and answers `false`
/// without touching the session — a rejected switch must not leave the
/// status bar pointing at a model the session is not on.
///
/// The model is resolved against the catalogue rather than deserialised from
/// the extension's JSON. Upstream hands the object straight to
/// `setModel`, but the object is attacker-adjacent data: an extension
/// controls `contextWindow`, `maxTokens` and `api`, and a fabricated
/// `contextWindow` would make the status bar's compaction meter wrong for
/// the rest of the session. Looking the `(provider, id)` pair up means an
/// extension can only ever select a model the user could have selected.
async fn switch_session_model(
    app: &mut App,
    agent: &Arc<AsyncMutex<Agent>>,
    options: &InteractiveOptions,
    model: &serde_json::Value,
) -> Result<bool, String> {
    let provider = model
        .get("provider")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| "setModel: model must carry a string `provider`".to_string())?;
    let id = model
        .get("id")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| "setModel: model must carry a string `id`".to_string())?;
    let target = options
        .models
        .get_model(&ProviderId::new(provider), id)
        .cloned()
        .ok_or_else(|| format!("setModel: unknown model {provider}/{id}"))?;
    // `hasConfiguredAuth` (`model-resolver.ts:679`). `router.require` is the
    // same reachability question the login flow asks, and it distinguishes
    // "no credential" from "no such provider" — both of which upstream
    // reports as `false` rather than as a rejection.
    if let Some(router) = options.router.as_ref() {
        if router.require(&target).is_err() {
            return Ok(false);
        }
    }
    let mut agent_guard = agent.lock().await;
    app.queue_model_switch(&mut agent_guard, target);
    // A switch can change what the model can reason about, so the level is
    // re-derived rather than carried over (`sync_thinking_for_model`).
    super::sync_thinking_for_model(app, &mut agent_guard);
    drop(agent_guard);
    sync_status_metrics(app, options, agent.lock().await.model());
    Ok(true)
}

#[cfg(test)]
fn drain_extension_clipboard<W: Write>(
    out: &mut W,
    outbox: &Mutex<Vec<String>>,
) -> std::io::Result<()> {
    let queued = std::mem::take(&mut *outbox.lock());
    for text in queued {
        if let Some(sequence) = pi_tui::clipboard::try_osc52_sequence(&text) {
            out.write_all(sequence.as_bytes())?;
        }
    }
    Ok(())
}

/// Drain the notice queue to the log file.
///
/// While the TUI owns the screen, `raw_tty::note` — and the `tracing`
/// sink built on it, which is where an extension's `console.error` and
/// the loop's own `pi_perf` rollups land — queue their lines instead of
/// writing them to the tty: a write there would interleave with the frame
/// flush and split its escape sequences, and ratatui's diff would never
/// repaint the cells it overwrote.
///
/// The transcript is not a destination for them. A line appended while a
/// turn is streaming takes a row from the assistant's message and moves
/// the transcript's anchor, so the reply the user is waiting for stops
/// being visible and the session reads as frozen. Diagnostics go to the
/// startup log instead, which is where a report is looked for after the
/// fact and where the terminal is not competing for the same rows.
///
/// Empty is the overwhelmingly common answer, so the fast path is one
/// `drain` of an empty queue.
fn drain_diagnostics() {
    let lines = pi_tui::terminal::drain();
    if lines.is_empty() {
        return;
    }
    for line in lines {
        crate::startup_log::log_message(&line);
    }
}

/// Apply `next` over `previous` (`None` on the first tick) and return what
/// is now in effect.
///
/// A TUI mode change is upstream's `switchTuiMode`: refused while an
/// extension overlay is open (it stays pending and is retried on a later
/// tick, so the returned settings keep the old mode), and otherwise applied
/// live — the screen state is swapped and the next frame is drawn by the new
/// renderer.
fn apply_screen_settings(
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    renderer: &mut pi_tui::terminal::Renderer,
    app: &mut App,
    previous: Option<crate::theme_selection::ScreenSettings>,
    next: crate::theme_selection::ScreenSettings,
) -> crate::theme_selection::ScreenSettings {
    let mut applied = next;
    if renderer.mode() != next.tui_mode {
        let switched = !app.has_custom_overlay()
            && match switch_screen_mode(terminal, renderer, next.tui_mode) {
                Ok(()) => true,
                Err(err) => {
                    app.flash_status(format!("TUI mode: cannot switch: {err}"));
                    false
                }
            };
        if !switched {
            applied.tui_mode = renderer.mode();
        }
    }
    // Knobs are re-applied whenever anything changed, and always after a
    // mode switch (the new renderer starts from its defaults).
    if previous.map(|p| (p.scrollbar, p.wheel_scroll_lines))
        != Some((next.scrollbar, next.wheel_scroll_lines))
    {
        app.set_scrollbar_mode(next.scrollbar);
        app.set_wheel_scroll_lines(next.wheel_scroll_lines);
    }
    renderer.set_clear_on_shrink(next.clear_on_shrink);
    renderer.set_show_hardware_cursor(next.show_hardware_cursor);
    applied
}

pub(super) async fn run_loop(
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    renderer: &mut pi_tui::terminal::Renderer,
    agent: Arc<AsyncMutex<Agent>>,
    mut options: InteractiveOptions,
    config: AppConfig,
) -> anyhow::Result<RunOutcome> {
    // Build the App on the stack first so we can drop it before
    // tearing down the terminal.
    let mut app = App::new(&*agent.lock().await, config.clone());
    // Pre-request compaction, overflow retry and queue continuation, shared
    // with print mode and RPC.
    app.set_prompt_runner(super::build_prompt_runner(&options));
    // The session's entry mirror. It is opened before anything else runs
    // because the loop needs it in three places: the App drains agent
    // events through it (which is what puts the transcript on disk at
    // all), the frame loop projects it into `ctx.sessionManager`, and the
    // exit path commits it. A session with no database — `--no-session`,
    // a test harness — gets `None` and every reader degrades to the
    // "no session" answer rather than to an empty one.
    let transcript = match options.session_database.as_deref() {
        Some(database) => {
            match TranscriptStore::open_with_kind(database, &options.session_id, options.storage) {
                Ok(store) => {
                    let store = Arc::new(Mutex::new(store));
                    // Published so `/reload` can re-attach the mirror to the
                    // rebuilt host; without it a reloaded session would stop
                    // recording entries.
                    options.session_transcript = Some(store.clone());
                    // Before the writer: the cache-miss scan must run on the
                    // session without the message it is checking.
                    if let Some(warming) = options.cache_warming.clone() {
                        app.add_event_handler(Box::new(super::cache_notices::CacheEventHandler::new(
                            warming,
                            store.clone(),
                        )));
                    }
                    app.add_event_handler(Box::new(TranscriptWriter::new(store.clone())));
                    // `pi.setLabel` is the one `ctx.sessionManager`-adjacent
                    // method that is a *write*, so it cannot be answered from
                    // the published snapshot and needs the mirror itself.
                    if let Some(bridge) = options.extension_session.as_ref() {
                        bridge.state.install_transcript(store.clone());
                    }
                    // Published so `/reload` can re-attach the mirror to the
                    // rebuilt host; without it a reloaded session would stop
                    // recording entries.
                    options.session_transcript = Some(store.clone());
                    Some(store)
                }
                Err(error) => {
                    // A session that cannot be opened is not a reason to
                    // refuse to start: the user gets a session with no
                    // history, and the reason is on the status bar.
                    app.flash_status(format!("session: {error}"));
                    None
                }
            }
        }
        None => None,
    };
    // `--resume <id>` seeds the stored session's `/name` so the status bar
    // and `/session` show it before the first command runs.
    app.set_session_name(options.session_name.clone());
    // LUM-1466 — upstream's footer is two rows: `pwd (branch) • name` above
    // the stats row (`components/footer.ts:119-127,230-231`). Only the driver
    // knows the process cwd and the repository it sits in, so it hands both
    // to the App. A session outside a repo — or on a detached HEAD — still
    // gets the `pwd` row, just without the `(branch)` suffix, which is
    // upstream's own `getGitBranch()` contract.
    //
    // LUM-1490 — the branch is no longer resolved once: `HEAD` moves outside
    // this process (`git checkout` in another terminal), so the driver keeps a
    // [`BranchTracker`] and re-reads it every frame. That single tracker feeds
    // both readers of the fact: the built-in footer and — through the
    // `footerData` snapshot pushed below — a custom footer.
    //
    // LUM-1491 — wire the `Update Available` banner into the driver. The
    // builder (`MessageView::push_update_notice`) has been available since
    // P8 but was never called. Upstream's `showNewVersionNotification`
    // (`interactive-mode.ts:4285`) runs once at startup; we mirror that.
    // `PI_PACKAGE_UPDATE_VERSION=<x>` / `PI_UPDATE_VERSION=<x>` inject a fake
    // newer release for testing (matches the PTY rig pattern).
    push_update_notice_if_needed(&mut app, &options);
    // Upstream `getChangelogForDisplay`: "What's New" after an update, never
    // for a session that already has messages.
    let has_messages = !agent.lock().await.state().messages.is_empty()
        || transcript
            .as_ref()
            .is_some_and(|store| !store.lock().entries().is_empty());
    crate::startup::changelog_notice::show_if_needed(&mut app, has_messages);
    crate::crash_log::show_pending_crash(&mut app);
    // Upstream `checkForNewPiVersion`, in the background; polled per tick.
    let mut version_check = crate::startup::version_check::VersionCheck::spawn();
    let mut branch_tracker = crate::footer::BranchTracker::new();
    if let Ok(cwd) = std::env::current_dir() {
        branch_tracker.poll(&cwd);
        app.set_status_git_branch(branch_tracker.branch().map(str::to_string));
        app.set_status_cwd(Some(cwd.display().to_string()));
    }
    // LUM-1467 — the stats row's provider prefix, ` (sub)` suffix, ` (auto)`
    // suffix and `$cost` rates are facts only the driver owns.
    let mut footer_facts = pi_extensions::FooterData {
        git_branch: branch_tracker.branch().map(str::to_string),
        available_provider_count: available_provider_count(&options),
    };
    {
        let agent_guard = agent.lock().await;
        sync_status_metrics(&mut app, &options, agent_guard.model());
        // Mid-run Enter / follow-up go straight into the running loop's
        // queues (delivered at the next turn boundary, like upstream's
        // `streamingBehavior: "steer" | "followUp"`). The handle is taken
        // now because the turn task holds the agent lock for the whole run.
        app.set_agent_queues(Some(agent_guard.queues()));
    }
    // Wire the existing rich tool renderers (`tools/render.rs`) into the
    // interactive transcript. The App cannot name that type (no
    // `pi-tui` → `pi-coding-agent` dependency), so the driver installs the
    // adapter and the App owns the folding (collapsed preview, Ctrl+O,
    // click-to-toggle). Print mode keeps its own session in `text_fallback`.
    let tool_cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
    // The same directory the tool renderer and the `@` completion walk: the
    // per-frame `HEAD` re-read needs one path the loop can keep borrowing after
    // `tool_cwd` is moved into the autocomplete provider below.
    let branch_cwd = tool_cwd.clone();

    app.set_tool_block_renderer(Box::new(crate::tools::InteractiveToolRenderer::new(
        tool_cwd.clone(),
    )));
    // Extension tool renderers (`ToolDefinition.renderCall` / `renderResult`)
    // run as JavaScript, so they cannot run inside the synchronous
    // `ToolBlockRenderer` callback. They run here instead, driven by the frame
    // loop; see [`ExtensionToolRenderPump`].
    let mut tool_render_pump = ExtensionToolRenderPump::new(tool_cwd.clone());
    // Command / path completion for the composer. The engine (`pi-tui`
    // `autocomplete`) and the keyboard map (`tui.input.tab`) have existed
    // since LUM-1122, but nothing ever installed a provider in the binary:
    // typing `/` showed no candidates (LUM-1236). Upstream installs the same
    // `CombinedAutocompleteProvider` on the editor at startup; `tool_cwd` is
    // the base the `@` file completion walks, and the extension-registered
    // commands ride in the same table (Stage 70 / LUM-1238).
    // The table carries the built-ins (with `/model`, `/thinking`, `/login`
    // argument completers), prompt templates, extension commands and — with
    // `enableSkillCommands` — the `/skill:<name>` rows (upstream
    // `createBaseAutocompleteProvider`).
    let composer_provider = super::completion::install_composer_provider(
        &mut app,
        tool_cwd,
        super::command_actions::composer_slash_commands(&options),
    );
    // Published to the options so `/reload` can re-stack the rebuilt
    // runtime's autocomplete wrappers onto the same base provider.
    options.autocomplete_base = Some(composer_provider.clone());
    // LUM-1448 — stack the extension-registered autocomplete wrappers on top
    // of that provider. `ctx.ui.addAutocompleteProvider` is dispatched during
    // the load pass, so by the time the App exists the shim already holds the
    // chain; this publishes the built-in provider it delegates to and installs
    // the composed provider. A wrapper registered *later* bumps the host's
    // generation counter and the loop below re-installs the chain.
    let mut autocomplete_generation = options
        .extensions
        .as_ref()
        .and_then(|runtime| runtime.host().map(|host| host.autocomplete_generation()))
        .unwrap_or(0);
    if let Some(runtime) = options.extensions.as_ref() {
        let base = composer_provider.clone();
        if install_extension_autocomplete(&mut app, runtime, base).await {
            autocomplete_generation = runtime
                .host()
                .map(|host| host.autocomplete_generation())
                .unwrap_or(autocomplete_generation);
        }
        // The extension markdown transformer chain rides into the view the
        // same way a renderer would: the adapter already exists (or does
        // not) by the time the loop starts, because extensions register at
        // load. `None` — no registering extension — leaves the view's
        // render path untouched.
        if let Some(transformer) = runtime.markdown_transformer() {
            app.messages_mut()
                .set_markdown_transformer(Some(transformer.clone()));
        }
        // The grok-mermaid adapter was built at load time but never reached
        // the view, so ```mermaid fences rendered as plain code blocks in
        // the live TUI even though the whole pipeline below it worked.
        // Without this join the adapter is exactly the "loaded but not
        // wired" shape the plan audit flags; the view keeps it across theme
        // changes because `set_theme` only swaps the palette.
        if let Some(renderer) = runtime.mermaid() {
            app.messages_mut().set_mermaid(Some(renderer.clone()));
        }
    }

    // Stage 67 — seed the session thinking level, clamp it to what the active
    // model can honour, and publish it to both the agent (the next provider
    // call) and the App (status bar + editor chrome).
    //
    // The level is looked up per model, the same way a mid-session switch is:
    // upstream resolves the initial model's level through the same
    // `modelThinkingLevels` override (`model-resolver.ts:666-684`), so a user
    // who saved `lumos/deepseek-v4.1-flash: medium` gets it on the first turn
    // too, not only after switching away and back. `--thinking` outranks the
    // lookup, exactly as an explicit level outranks it on a switch.
    {
        let mut agent_guard = agent.lock().await;
        let supports = crate::thinking::model_supports_thinking(agent_guard.model());
        let sources = settings_sources();
        let model = agent_guard.model();
        let requested = options.thinking_level.unwrap_or_else(|| {
            config::thinking_level_for_model_switch(
                &sources,
                &model.provider.0,
                &model.id,
                config::load_default_thinking_level(&sources),
            )
        });
        let level = crate::thinking::clamp_thinking_level(supports, requested);
        agent_guard.set_thinking_level(level);
        app.set_thinking_supported(supports);
        app.set_thinking_level(level);
    }
    super::sync_session_environment(&options, &agent).await;

    // Startup settings (LUM-1307) — the persisted `theme` /
    // `fullscreenCopyOnSelect` are applied to the App that is about to draw
    // its first frame. Upstream reads `settings.json` at session start; this
    // port only read it from `/settings` and `/reload`, so a hand-written
    // `theme: "light"` was invisible until one of those ran. A theme the
    // resolver rejects is reported instead of silently keeping the default.
    {
        let startup_ui = apply_startup_ui_settings(&mut app, &settings_sources());
        // `--use-theme <name>` outranks `settings.json` (upstream
        // `main.ts:662` applies it as a settings *override*). The name was
        // already resolved during CLI parsing, so a failure here means the
        // theme file changed or vanished between the two points; the
        // settings.json error path below already knows how to report it.
        let mut theme_error = startup_ui.theme_error.clone();
        if let Some(selection) = options.theme_selection.as_ref() {
            // The process-wide theme registry already honours
            // `--no-themes` (`theme_selection::install_theme_sources`).
            if let Err(err) = app.set_theme_by_name(&selection.name) {
                theme_error = Some(err.to_string());
            }
        }
        let startup_ui = StartupUiSettings {
            theme_error,
            ..startup_ui
        };
        // `settings.json`'s `enabledModels` bounds the `Ctrl+P` cycle from the
        // first key press, the way upstream resolves it into
        // `session.scopedModels` before the loop starts (`main.ts:448`).
        seed_model_scope(&mut options, &settings_sources());
        if let Some(err) = &startup_ui.theme_error {
            // `set_theme_by_name` leaves the App's *previous* palette in
            // place on failure. The App is built with `dark` as its
            // initial palette (`App::new` in `pi-tui/app/mod.rs`), so a
            // simple "theme not found" — the case that hits users who
            // copied a TS pi `theme: "upup-dark"` into `settings.json`
            // — already has a usable fallback painted; flashing a
            // status bar warning only crowds the first frame.
            //
            // Anything else (missing colour tokens, invalid hex,
            // unresolvable variable, …) means even the fallback path is
            // unhappy, and the user genuinely needs to know.
            if is_fallback_sufficient_theme_error(err) {
                crate::startup_log::log_message(&format!(
                    "pi: theme fallback: {err} (kept built-in palette)"
                ));
            } else {
                app.flash_status(format!("Theme not applied: {err}"));
            }
        }
    }

    // Extension lifecycle fan-out (LUM-1246). Extensions subscribe to the
    // *upstream* event names (`turn_start`, `tool_execution_start`, …) that
    // the JS shim exposes, but until now nothing fed the agent's own event
    // stream into the host — `pi.on(...)` only ever fired for
    // `session_start` / `resources_discover`. A second subscriber to the
    // agent's fan-out (the first belongs to the App) drives every mapped
    // event into the host on its own task, so a slow plugin cannot stall
    // rendering. Skipped entirely when no loaded extension subscribed.
    let extension_event_bus = std::sync::Arc::new(crate::extensions::event_bus::EventBus::new());
    let extension_pump = start_extension_event_pump(
        &agent,
        options.extensions.as_ref(),
        std::sync::Arc::clone(&extension_event_bus),
    )
    .await;
    // The events that fire *inside* a run (`context`, `before_agent_start`, …)
    // need an async answer, so they ride [`LifecycleHooks`] instead of the
    // synchronous fan-out above. Installed before the first prompt, and only
    // when extensions actually loaded.
    if let Some(runtime) = options.extensions.as_ref() {
        let hooks = Arc::new(ExtensionLifecycleHooks::new(runtime.clone()));
        agent.lock().await.hooks_mut().lifecycle = Some(hooks.clone());
        // Upstream `ui_prompt_start` / `ui_prompt_end` bracket every blocking
        // `ctx.ui.*` dialog. The TUI dialog handler forwards those edges; the
        // `Weak` keeps the runtime from being pinned by the handler.
        if let Some(ui) = options.extension_ui.as_ref() {
            let observer: Arc<dyn UiPromptObserver> = hooks.clone();
            ui.bridge().set_prompt_observer(Arc::downgrade(&observer));
        }
    }

    // Local `!` / `!!` commands: one at a time, run off the render loop so
    // `Esc` can cancel them.
    let mut bash = BashRunner::default();

    // Tool-permission prompts: same shape as the extension bridge, so the
    // App drains both on the same tick. Armed last of all, because every
    // earlier step of this function can already have run extension code
    // that fires a tool call — an unarmed bridge refuses those instead of
    // queueing a modal no frame will ever draw.
    let permission_bridge = super::permission_prompt::TuiPermissionBridge::channel();
    app.attach_ui_dialogs(permission_bridge.1);
    options
        .permission_gate
        .set_bridge(Some(super::permission_prompt::as_hook(
            permission_bridge.0.clone(),
        )));
    permission_bridge.0.arm();

    // Extension dialogs: the App drains the bridge every tick, and the
    // gate only opens now that the loop is running (see `ui_bridge`).
    // Region / overlay mutations (`ctx.ui.setHeader` & friends) need the
    // App in hand, so their receiver becomes a `RegionPump` the loop
    // drives below.
    let mut region_pump = None;
    // Where `copyToClipboard` drops text that has to reach the terminal as an
    // escape sequence. Taken from the same host the pump publishes into, and
    // drained on the same beat as the App's own clipboard request below: one
    // write per tick, in order, from the thread that owns the terminal.
    let mut extension_clipboard: Option<Arc<Mutex<Vec<String>>>> = None;
    if let Some(ui) = options.extension_ui.as_mut() {
        if let Some(dialogs) = ui.take_dialogs() {
            app.attach_ui_dialogs(dialogs);
        }
        // Taken before the receiver so the pump can publish the App's
        // palette, geometry and the four `ctx.ui` getter answers into the
        // slots the extension host reads synchronously.
        let region_host = ui.region_host();
        extension_clipboard = Some(region_host.clipboard_outbox());
        region_pump = ui.take_regions().map(|(ops, tx)| {
            RegionPump::with_hosts(
                ops,
                tx,
                region_host.environment_slot(),
                region_host.interactive_slot(),
                region_host.theme_slot(),
            )
        });
        ui.arm();
    }

    // Initial prompt is submitted on launch.
    if let Some(text) = options.initial_prompt.clone() {
        if !text.is_empty() {
            // The launch prompt goes through the same `input` chain as a
            // typed one. It is a real submission with a real handler chain
            // behind it, and an extension that rewrites or claims prompts
            // has no way to tell it apart from any other.
            match super::dispatch_input_event(
                options.extensions.as_ref(),
                &text,
                options.initial_images.clone(),
                None,
            )
            .await
            {
                super::InputEventOutcome::Continue { text, images } => {
                    super::sync_session_environment(&options, &agent).await;
                    app.submit(
                        agent.clone(),
                        pi_tui::app::Submission {
                            text,
                            images,
                            draft: None,
                        },
                    );
                }
                super::InputEventOutcome::Block { reason } => {
                    app.flash_status(reason.unwrap_or_else(|| {
                        "Input was handled by an extension and not sent".to_string()
                    }));
                }
            }
        }
    }

    // Positional messages after the first ride the follow-up queue, so each
    // is delivered as its own turn once the previous one ends.
    for message in options.initial_messages.drain(..) {
        app.queue_pending_prompt(pi_tui::PendingMessageKind::FollowUp, message);
    }
    // `pi --resume` / `-r`: the picker is the first thing the user sees.
    if options.open_resume_picker {
        options.open_resume_picker = false;
        super::session_picker::open_resume_selector(&mut app, &options);
    }

    // `None` until the first frame is on screen: the loop must draw one
    // frame before it starts honouring `render_interval`, otherwise a
    // keystroke already waiting in the tty makes the very first `poll`
    // return instantly and the alternate screen stays blank until a full
    // render interval has elapsed (LUM-1233 measured an entirely empty
    // screen when input was queued at launch).
    let mut last_render: Option<std::time::Instant> = None;
    let render_interval = Duration::from_millis(50);
    // The screen settings the renderer and the App currently run with.
    // `/settings` edits `options.screen`; the difference is applied on the
    // next tick (see `apply_screen_settings`). `None` forces the first
    // application.
    let mut applied_screen: Option<crate::theme_selection::ScreenSettings> = None;
    // Whether the previous tick consumed any input. A tick that just
    // handled a keystroke paints immediately instead of leaving the typed
    // character on the composer for up to one `render_interval` — at 50 ms
    // that wait was the whole difference between a TUI that feels instant
    // and one that feels waterlogged, and it dominated every other term in
    // the measured echo path (build, extensions, render all cost less).
    // Idle frames stay interval-gated: nothing changed, so nothing paints.
    let mut input_seen = false;
    // `pi_perf` rollup: where this loop's wall time actually goes (see
    // `super::perf`). One relaxed add per tick; the report itself is
    // filtered out entirely under the default `warn` env filter.
    let mut loop_perf = super::perf::LoopPerf::new(std::time::Instant::now());
    // The last `(active_tools, model)` pair read off the agent. The turn
    // task holds the agent lock for the whole model call, so the snapshot
    // publish below must never *wait* for it: a tick that awaited would
    // freeze the entire TUI — no repaint, no keys, no spinner — until the
    // turn ended, and then the user row plus the whole reply would appear
    // at once. Neither value can change while a turn is in flight (only
    // this loop's own batch, applied a few lines above, moves them, and
    // that path has to take the lock anyway), so reusing the previous pair
    // during a turn is not a stale answer — it is the only answer there is.
    let mut agent_view: Option<(Vec<String>, ModelInfo)> = None;
    // The tool/command summaries the session snapshot carries, keyed by the
    // host's registration generation. See the read in the tick body.
    let mut registration_cache: Option<(u64, Vec<ToolInfo>, Vec<CommandInfo>)> = None;
    // The projected session half of the snapshot, keyed by the mirror's
    // revision and the session name. See the read in the tick body.
    let mut session_cache: Option<(
        u64,
        Option<String>,
        pi_extensions::session_state::SessionInfo,
    )> = None;

    // The terminal's byte stream, read once the loop starts.
    //
    // Owning descriptor 0 outright is the point: crossterm's reader pulls
    // from the same descriptor and hands back events with the sequence
    // already decoded away, so exactly one of the two may be live. The unix
    // build therefore stops calling `crossterm::event::read` from here on,
    // and the resize it used to deliver as an event is answered from
    // `TIOCGWINSZ` inside the same reader (see `pi_tui::InputSource`).
    #[cfg(unix)]
    let mut input = pi_tui::InputSource::new();
    #[cfg(not(unix))]
    let mut input = ();

    // `app.clipboard.pasteImage` reader: the driver owns the terminal, so it
    // owns the clipboard too (injectable for tests).
    let clipboard: Arc<dyn crate::clipboard::ClipboardReader> = options
        .clipboard
        .clone()
        .unwrap_or_else(|| Arc::new(crate::clipboard::SystemClipboard::new()));

    // Seed the `footerData` snapshot before the first frame. A custom footer
    // installed from `session_start` reads `getGitBranch()` during its very
    // first render, and [`ExtensionRuntime::sync_footer_data`] does not report
    // the initial value as a branch transition (upstream's `onBranchChange`
    // fires on a change, never on the initial value).
    if let Some(runtime) = options.extensions.as_ref() {
        runtime.sync_footer_data(footer_facts.clone()).await;
    }

    loop {
        let tick_start = std::time::Instant::now();
        // The `pi.getAllTools()` / `pi.getCommands()` half of the snapshot.
        // Both are pure reads of the host's registration log, so they are
        // taken once per frame here rather than inside the publish below —
        // the publish runs every frame, and re-entering the host's lock twice
        // per frame to answer a getter most extensions call once a turn is
        // not worth it.
        let (tool_infos, command_infos) = match options
            .extensions
            .as_ref()
            .and_then(|runtime| runtime.host())
        {
            Some(host) => {
                // Rebuilt only when the host says its registration lists
                // moved. They change when an extension registers — once per
                // session in practice, and on `/reload` — so rebuilding them
                // every frame was a lock and two walks into the registry, 20
                // times a second, for two lists that cannot have changed.
                let generation = host.registration_generation();
                let stale = registration_cache
                    .as_ref()
                    .is_none_or(|(cached, _, _)| *cached != generation);
                if stale {
                    registration_cache = Some((
                        generation,
                        host.registered_tool_infos(),
                        host.registered_command_infos(),
                    ));
                }
                let (_, tools, commands) = registration_cache.as_ref().expect("filled just above");
                (tools.clone(), commands.clone())
            }
            None => (Vec::new(), Vec::new()),
        };

        // fresh state on every tick.
        app.drain_agent_events();
        // `ctx.isIdle()` reads this, and a command handler dispatched
        // later in this very tick branches on it. Pushed first so the
        // value a handler sees is the one this tick measured, not the
        // one the previous tick left behind.
        if let Some(runtime) = options.extensions.as_ref() {
            runtime.set_agent_busy(app.is_busy());
        }
        // The turn-control half of `ctx`: `abort()` cancels the turn this
        // very tick sees, `waitForIdle()` sleeps on the same handle, and
        // `hasPendingMessages()` reads the queue depth measured alongside the
        // busy flag above — so a `context` handler comparing the two is not
        // comparing two frames. The handle is installed on the first tick and
        // is a `OnceLock` branch after that: the loop has no one-time hook
        // between `App::new` and the first frame.
        if let Some(bridge) = options.extension_session.as_ref() {
            bridge.state.install_turn(app.turn_state());
            bridge.state.set_pending(app.pending_len());
        }
        // Surface a provider / agent error that the App captured during the
        // last drain — without this the user sees nothing when the model
        // call fails, which looks like the prompt was never sent. A flash
        // (not a permanent info block) so the message disappears once the
        // reader has had a chance to see it, matching the rest of the
        // transient-status policy (`App::flash_status`).
        if let Some(err) = app.take_error() {
            app.flash_status(format!("Agent error: {err}"));
        }
        // A local `!` command may have finished since the last tick; fold it
        // into the transcript (the task owns the process, the loop owns the
        // App). A no-op when no command is running.
        if bash.is_running() {
            let width = terminal.size().map(|area| area.width).unwrap_or(80);
            bash.poll(&mut app, width);
        }
        // Record finished runs in the session once the agent is idle.
        let recordable = bash.take_recordable(app.is_busy());
        if !recordable.is_empty() {
            super::bash_runner::record_bash_messages(&options, &agent, recordable).await;
        }
        // LUM-1490 — `HEAD` moves outside this process (`git checkout` in
        // another terminal), so the branch both footers read is re-read every
        // tick; upstream watches the file and repaints on change
        // (`footer-data-provider.ts:139-196`). The tracker reports a
        // *transition* only, so an idle frame costs one small read, and a real
        // move updates both readers: the built-in footer through the App and a
        // custom footer through the `footerData` query channel (whose
        // `onBranchChange` subscribers are told from inside
        // `sync_footer_data`).
        if branch_tracker.poll(&branch_cwd) {
            let branch = branch_tracker.branch().map(str::to_string);
            app.set_status_git_branch(branch.clone());
            footer_facts.git_branch = branch;
            if let Some(runtime) = options.extensions.as_ref() {
                runtime.sync_footer_data(footer_facts.clone()).await;
            }
        }
        // Apply queued `ctx.ui` region mutations and re-render the JS
        // components before the frame is drawn, so a `setHeader` that
        // just arrived shows up in this tick. The width mirrors what the
        // App is about to render into; a failed size query falls back to
        // the 80-column default.
        // One size query per tick, shared by the region pump and the
        // extension tool-render pump; a failed query falls back to the
        // 80-column default both of them already document.
        let (frame_width, frame_height) = terminal
            .size()
            .map(|area| (area.width, area.height))
            .unwrap_or((80, 24));
        let pump_start = std::time::Instant::now();
        if let Some(pump) = region_pump.as_mut() {
            pump.pump(&mut app, frame_width, frame_height).await;
        }
        // Extension tool rows (`renderCall` / `renderResult`) run as
        // JavaScript, so they cannot run inside the synchronous
        // `ToolBlockRenderer` the App calls. They run here instead, on the
        // beat that owns the QuickJS context and the App.
        tool_render_pump
            .pump(
                &mut app,
                options
                    .extensions
                    .as_ref()
                    .and_then(|runtime| runtime.host()),
                frame_width,
            )
            .await;
        loop_perf.pump(pump_start.elapsed());
        // The session-level `pi.*` writes (`setActiveTools`,
        // `setThinkingLevel`, `setModel`) are queued on their own channel and
        // applied here, next to the `ctx.ui` region mutations and for the same
        // reason: only this loop owns the session, and applying between frames
        // is what keeps a turn from reading a half-narrowed tool list. Reads
        // are answered from the snapshot this republishes at the end.
        // The batch is taken in its own borrow scope: applying it needs
        // `&options` (for the model catalogue and the router), which cannot
        // be borrowed while `options.extension_session` is held mutably.
        let session_batch = options
            .extension_session
            .as_mut()
            .map(|bridge| bridge.take_batch())
            .unwrap_or_default();
        for op in session_batch {
            match op {
                SessionOp::SetActiveTools(names) => {
                    agent.lock().await.set_active_tools(names);
                }
                SessionOp::SetThinkingLevel(level) => {
                    // The shim already validated the spelling against the
                    // closed set, so an unparsable level here is a host bug
                    // rather than an extension's: report it and leave the
                    // session's level alone rather than guessing.
                    match level.parse::<ThinkingLevel>() {
                        Ok(parsed) => {
                            apply_thinking_level(
                                &mut app,
                                &agent,
                                parsed,
                                false,
                                options.extensions.as_ref(),
                            )
                            .await;
                        }
                        Err(error) => {
                            app.flash_status(format!("pi.setThinkingLevel: {error}"));
                        }
                    }
                }
                SessionOp::SetModel { model, reply } => {
                    let outcome = switch_session_model(&mut app, &agent, &options, &model).await;
                    // A dropped receiver means the extension's promise went
                    // away; there is nothing left to answer, so the result is
                    // discarded rather than logged.
                    drop(reply.send(outcome));
                }
                SessionOp::Compact {
                    custom_instructions,
                    reply,
                } => {
                    // `ctx.compact()` fires from an event handler, which runs
                    // on the agent's task — so awaiting the loop here is not
                    // a circular wait: the loop is the one running this batch.
                    let outcome = super::compact_now(
                        &mut app,
                        &agent,
                        &options,
                        custom_instructions.as_deref(),
                    )
                    .await;
                    if let Ok(report) = &outcome {
                        app.info(format!(
                            "compact: summarized {} message(s) → kept {} ({} → {} est. tokens)",
                            report.summarized(),
                            report.retained,
                            report.tokens_before,
                            report.tokens_after,
                        ));
                    }
                    // A dropped receiver means the extension's promise went
                    // away; the compaction still ran, so there is nothing
                    // left to answer and nothing worth reporting.
                    drop(reply.send(outcome.map(|_| ())));
                }
                SessionOp::SessionAction { op, payload, reply } => {
                    let answer =
                        super::apply_session_action(&mut app, &agent, &mut options, &op, &payload)
                            .await;
                    // A dropped receiver means the extension's promise went
                    // away; the session still moved, so there is nothing left
                    // to answer.
                    drop(reply.send(answer));
                }
            }
        }
        if let Some(bridge) = options.extension_session.as_ref() {
            // Read the session *after* the batch, so a narrowing the session
            // refused replaces the optimistic write the bridge already
            // published rather than lingering until something else moves.
            // Both values come off the agent in one guard, and the guard is
            // taken only when it is free: see `agent_view` above.
            let agent_view = match agent.try_lock() {
                Ok(guard) => {
                    let view = (guard.active_tool_names(), model_info(guard.model()));
                    agent_view = Some(view.clone());
                    Some(view)
                }
                // A turn is running: its own task holds the lock for the
                // whole provider call, and blocking here is exactly what
                // made a long turn look like a frozen application. The pair
                // it would have read cannot have changed, so the previous
                // one answers.
                Err(_) => agent_view.clone(),
            };
            // Nothing cached yet (reachable only if a turn started before
            // the loop's first tick): skip this publish rather than wait
            // for the lock the turn is holding.
            if let Some((active_tools, model)) = agent_view {
                bridge.publish(SessionSnapshot {
                    session_name: app.status_data().session_name.clone(),
                    thinking_level: app.thinking_level().as_str().to_string(),
                    active_tools,
                    all_tools: tool_infos,
                    commands: command_infos,
                    model: Some(model),
                    // The footer's own numbers, so `ctx.getContextUsage()`
                    // and the gauge cannot disagree. `None` until the first
                    // turn reports usage, which is upstream's "unknown yet"
                    // (`types.ts:291`) rather than a zero.
                    context_usage: context_usage(&app),
                    scoped_models: scoped_models(&options),
                    system_prompt_options: system_prompt_options_info(&options),
                    session: Some(match &transcript {
                        // The scalars come from the driver, the entry tree from
                        // the mirror. One `session_info` call with the tree
                        // folded in, so the snapshot can never carry a leaf id
                        // without the entries that justify it.
                        //
                        // Cached on the mirror's revision and the session
                        // name: the tree is a deep copy of every entry, and a
                        // resumed session makes that hundreds of entries,
                        // twenty times a second, for data that only moves
                        // when the transcript moves or the session is
                        // renamed.
                        Some(store) => {
                            let store = store.lock();
                            let revision = store.revision();
                            let name = app.status_data().session_name.clone();
                            let stale = session_cache.as_ref().is_none_or(
                                |(cached_revision, cached_name, _)| {
                                    *cached_revision != revision || *cached_name != name
                                },
                            );
                            if stale {
                                let info = with_transcript(
                                    session_info(
                                        &options.session_id,
                                        options.session_database.as_deref(),
                                        name.as_deref(),
                                        app.status_data().cwd.as_deref(),
                                    ),
                                    &store.project(),
                                );
                                session_cache = Some((revision, name, info));
                            }
                            session_cache
                                .as_ref()
                                .map(|(_, _, info)| info.clone())
                                .expect("the cache was filled just above")
                        }
                        None => session_info(
                            &options.session_id,
                            options.session_database.as_deref(),
                            app.status_data().session_name.as_deref(),
                            app.status_data().cwd.as_deref(),
                        ),
                    }),
                });
            }
            // Rows are staged by the event handler and flushed here, on
            // the frame path, so a turn's transcript reaches the file
            // without a write per message. `commit` is a no-op when
            // nothing was staged, which is most frames.
            if let Some(store) = transcript.as_ref() {
                // Every model / thinking change (`/model`, Ctrl+P, the
                // settings panel, extensions, `/new`) funnels through here:
                // the session file records the selection the agent is on.
                super::session_lifecycle::record_session_selection(&app, &agent, store);
                if let Err(error) = store.lock().commit() {
                    app.flash_status(format!("session: {error}"));
                }
            }
        }
        // LUM-1485 — the terminal title (`ctx.ui.setTitle` or the automatic
        // `pi - <session> - <cwd>`). The App only queues it: the OSC 0
        // sequence has to go to the tty *outside* the frame buffer, or the
        // cell grid would count it as text. Written before the draw so a
        // `setTitle` that just arrived lands in this tick.
        flush_terminal_title(&mut app, terminal.backend_mut());
        flush_terminal_progress(&mut app, terminal.backend_mut());
        // A late `ctx.ui.addAutocompleteProvider` (from a command handler or
        // any event after startup) bumps the host's generation counter; pick
        // the chain up again so its trigger characters reach the editor.
        if let Some(runtime) = options.extensions.as_ref() {
            let generation = runtime
                .host()
                .map(|host| host.autocomplete_generation())
                .unwrap_or(autocomplete_generation);
            if generation != autocomplete_generation {
                autocomplete_generation = generation;
                let base = composer_provider.clone();
                install_extension_autocomplete(&mut app, runtime, base).await;
            }
        }
        // Turn queued `ctx.ui.*` requests into modals (and notifications
        // into transcript lines) before rendering them.
        app.poll_ui_dialogs();
        // Custom theme files reload when edited (upstream `startThemeWatcher`).
        app.poll_theme_changes();
        // Diagnostics that were produced while the TUI owned the screen:
        // they go to the log file, never to the transcript. See
        // `drain_diagnostics`.
        drain_diagnostics();
        if let Some(warming) = options.cache_warming.as_ref() {
            super::cache_notices::drain(&mut app, warming, transcript.as_ref());
        }
        if let Some(release) = version_check.take_ready() {
            crate::startup::version_check::push_notice(&mut app, &release);
        }
        // A `/login` OAuth flow runs on its own task and pushes lines over a
        // channel; forward whatever arrived this tick and finish the login
        // (register the provider) when the flow reports its outcome.
        login::drain_pending_login(&mut app, &agent, &mut options).await;
        // Extensions write session entries / custom messages from
        // event handlers; fold them into the log + transcript each
        // tick so nothing is lost between turns. This also queues the
        // prompts a `pi.sendUserMessage` produced, which the
        // `deliver_pending` call below turns into a real turn.
        drain_pending_command(&mut app, &mut options).await;
        super::llama_command::drain_llama(&mut app, &mut options);
        persist_extension_side_effects(&mut app, &mut options, transcript.as_ref()).await;
        // Stage 27: once a prompt finishes, check whether the turn that
        // just ended pushed the context past the compaction threshold.
        maybe_auto_compact(&mut app, &agent, &options).await;
        // A finished turn releases anything the user queued while it ran;
        // each queued prompt becomes its own turn so none is dropped.
        deliver_pending(&mut app, &agent, &mut options, &mut bash).await?;

        if app.is_exit_requested() {
            break;
        }

        // Redraw. The App's buffer path carries the theme *and* the
        // chat-log selection highlight, so draw the App straight into the
        // frame instead of round-tripping through plain snapshot lines.
        //
        // The App renders into an owned buffer first and the frame is only
        // handed to the terminal when that buffer differs from the one
        // already on screen. An idle tick renders to the same cells, and
        // handing *that* to ratatui still emits `CSI m` three times, `CSI
        // 0m` and `CSI ?25l` — 1862 bytes per 5 s of standing idle, against
        // 0 for the TypeScript build (`docs/parity/tui-idle-traffic.json`).
        // The comparison needs no separate invalidation: a resize changes
        // the area, and the first frame has no previous to match.
        let render_due = input_seen
            || last_render
                .map(|at| at.elapsed() >= render_interval)
                .unwrap_or(true);
        input_seen = false;
        let mut painted = false;
        // Screen settings changed by `/settings` (or not yet applied): the
        // TUI mode switch and the renderer / transcript knobs.
        if applied_screen != Some(options.screen) {
            applied_screen = Some(apply_screen_settings(
                terminal,
                renderer,
                &mut app,
                applied_screen,
                options.screen,
            ));
        }
        if render_due {
            // The renderer decides how the App's buffer reaches the terminal:
            // the fullscreen renderer diffs a terminal-sized frame on the
            // alternate screen (skipping the write when nothing changed); the
            // regular renderer commits finished document rows to scrollback
            // and redraws only the live tail. See `pi_tui::terminal::renderer`.
            painted = renderer.render(terminal, &mut app)?;
            last_render = Some(std::time::Instant::now());
        }

        // Wait for the terminal's bytes with a short timeout so the render
        // loop continues to tick, then drain everything already buffered
        // without blocking. On Unix the bytes come from descriptor 0 through
        // `pi_tui::InputSource`, so each event keeps its original sequence;
        // elsewhere this is crossterm's reader, which decodes the sequence
        // away. Either way the App sees the same `InputEvent`.
        //
        // While a paste burst is accumulating (LUM-1461) the timeout is
        // shortened to land just after it goes quiet: the classifier flushes
        // on a time boundary, and a 50 ms poll would leave the pasted text
        // invisible for a beat after the terminal stopped sending it.
        let poll_interval = app
            .paste_burst_deadline()
            .map(|deadline| {
                deadline
                    .saturating_duration_since(std::time::Instant::now())
                    .max(Duration::from_millis(1))
                    .min(config.event_poll_interval)
            })
            .unwrap_or(config.event_poll_interval);
        let io_start = std::time::Instant::now();
        let input_batch = read_input(poll_interval, &mut input)?;
        // Tell the App how paste-like this read was, before any of its keys
        // are stepped: the paste-burst classifier must not fold keystrokes
        // that a slow tick batched into one read, because inside a read the
        // inter-arrival times lie. A batch with a paste-sized run of plain
        // characters is the only one allowed to feed the classifier.
        let batch_plain_chars = input_batch
            .iter()
            .filter(|action| {
                matches!(
                    action,
                    InputAction::Event {
                        event: InputEvent::Key(key),
                        kind: None | Some(pi_tui::KeyKind::Press | pi_tui::KeyKind::Repeat),
                        ..
                    } if !key.modifiers.control
                        && !key.modifiers.alt
                        && !key.modifiers.meta
                        && matches!(key.code, pi_tui::input::KeyCode::Char(_))
                )
            })
            .count();
        app.note_input_batch(batch_plain_chars);
        for action in input_batch {
            let (event, raw, kind) = match action {
                // Bracketed paste is not expressible as an `InputEvent` (that
                // enum is `Copy` and the payload is owned), so the driver
                // routes it straight to the composer. Without this branch the
                // payload was translated to `Ignored` and the paste was
                // dropped entirely; with bracketed paste disabled, the same
                // bytes used to arrive as keystrokes and every newline in a
                // pasted block submitted the draft.
                InputAction::Paste(text) => {
                    input_seen = true;
                    app.step_paste(&text);
                    continue;
                }
                // The terminal went away mid-session. Break out rather than
                // spinning on a descriptor that will never be readable again.
                InputAction::Eof => break,
                InputAction::Event { event, raw, kind } => (event, raw, kind),
            };
            // A key *release* carries no input for any layer this driver owns:
            // upstream filters them centrally unless a component sets
            // `wantsKeyRelease` (`packages/tui/src/tui.ts:124`). Delivering one
            // to anything else would type every character a second time on the
            // way back up; see the release branch below.
            // `ctx.ui.onTerminalInput` (`types.ts:147`) sees the chunk the
            // terminal sent — the raw sequence, not the decoded key — because
            // that is what upstream's input chain hands its listeners
            // (`interactive-mode.ts:2382`) and what a handler matching an
            // escape sequence needs. The count is checked first: with no
            // handlers registered the round trip would be pure cost, once per
            // keystroke.
            if let Some(text) = raw.as_deref() {
                if let Some(outcome) =
                    deliver_terminal_input(options.extensions.as_ref(), text).await
                {
                    if let Some(rewritten) = outcome.data.as_deref() {
                        // Upstream lets a handler replace the input; this
                        // driver already has a decoded event in hand and the
                        // reader exposes no way to re-decode a string, so the
                        // rewrite is reported rather than silently dropped.
                        tracing::warn!(
                            requested = %rewritten.escape_debug(),
                            "ctx.ui.onTerminalInput rewrote input; this driver cannot apply it"
                        );
                    }
                    if outcome.consume {
                        // Claimed: the App must not also act on it, or a
                        // plugin's Escape would both cancel and be handled.
                        input_seen = true;
                        continue;
                    }
                }
            }
            if kind == Some(pi_tui::KeyKind::Release) {
                // A release only reaches a component that set
                // `wantsKeyRelease` (the terminal reports releases when the
                // kitty "event types" flag is on); everything else never
                // sees one, or each key would act twice.
                if let InputEvent::Key(key) = event {
                    if app.wants_key_release() && app.step_key_release(key, raw.as_deref()) {
                        input_seen = true;
                    }
                }
                continue;
            }
            // A press the layers below will at least consider counts as
            // input for the paint gate above, even if a handler ends up
            // consuming it without a visible effect.
            input_seen = true;
            if let Some(action) = handle_input_event_with_raw(
                &mut app,
                &agent,
                &mut options,
                &mut bash,
                event,
                raw.as_deref(),
            )
            .await?
            {
                match action {
                    InternalAction::Exit => break,
                    InternalAction::ExternalEditor { command } => {
                        run_external_editor(terminal, renderer, &mut app, &command);
                    }
                    InternalAction::Suspend => {
                        suspend_to_background(terminal, renderer, &mut app);
                    }
                    // A global chord consumed the event without
                    // producing a side-effect the driver has to run
                    // (`keymap::dispatch_global_chord_table` returns
                    // this when `app.model.cycleForward`,
                    // `app.thinking.cycle`, etc. fire); the inner
                    // loop's redraw handles the visual update.
                    InternalAction::None => {}
                }
            }
        }
        // A burst that has gone quiet is handed to the composer here, on
        // every beat, whether or not an event arrived.
        app.tick_paste_burst(std::time::Instant::now());

        // Copy-on-select: the App hands over the finished selection, the
        // driver performs the terminal write (upstream's default is an
        // OSC 52 sequence — `packages/tui/src/tui-alt-screen.ts:1459`).
        if let Some(text) = app.take_clipboard_request() {
            write!(
                terminal.backend_mut(),
                "{}",
                pi_tui::clipboard::osc52_sequence(&text)
            )?;
            terminal.backend_mut().flush()?;
        }

        // `copyToClipboard`'s escape-sequence fallback, drained from the same
        // place and on the same beat. The toolkit appends *text*, not a
        // finished sequence, so the encoding happens here — on the thread
        // that writes the terminal and next to the code that already does
        // exactly this for a mouse selection. An over-long payload is
        // dropped here rather than truncated: the toolkit already refused it
        // before queueing, and a second, differently-worded limit would be
        // one more thing to keep in sync.
        if let Some(outbox) = extension_clipboard.as_ref() {
            let queued: Vec<String> = std::mem::take(&mut *outbox.lock());
            for text in queued {
                if let Some(sequence) = pi_tui::clipboard::try_osc52_sequence(&text) {
                    write!(terminal.backend_mut(), "{sequence}")?;
                }
            }
            terminal.backend_mut().flush()?;
        }

        // `app.clipboard.pasteImage` (`Alt+V`): the App recorded the chord;
        // read the system clipboard off the render loop (the backends are
        // blocking) and hand the result back — image chip, or the plain-text
        // paste fallback.
        if app.take_image_paste_request() {
            let reader = clipboard.clone();
            let paste = tokio::task::spawn_blocking(move || reader.read())
                .await
                .unwrap_or(crate::clipboard::ClipboardPaste::Empty);
            apply_clipboard_paste(&mut app, paste);
        }

        // `pi_perf` accounting for this tick. `input` is the read/dispatch
        // span (blocking poll plus whatever handling ran inside it), so the
        // rollup can separate loop work from the wait that paces the loop.
        let io_span = io_start.elapsed();
        loop_perf.input(io_span);
        loop_perf.tick(tick_start.elapsed().saturating_sub(io_span), painted);
        loop_perf.report(&app, std::time::Instant::now());
    }

    // Nothing is pumping dialogs any more: deny instead of queueing. The
    // permission bridge disarms unconditionally — a session that loaded no
    // extensions still has a gate, and a turn still in flight must be told
    // "no" rather than wait on a modal nobody will draw.
    if let Some(ui) = options.extension_ui.as_ref() {
        ui.disarm();
    }
    permission_bridge.0.disarm();
    // Stop the fan-out, then let extensions observe the teardown. Upstream
    // emits `session_shutdown` on quit / reload / session replacement; a
    // plugin that flushes state there must not be able to hold the exit open,
    // so the delivery is bounded independently of the host's (much longer)
    // interactive timeout.
    if let Some(pump) = extension_pump {
        pump.abort();
    }
    if let Some(runtime) = options.extensions.as_ref() {
        let _ = tokio::time::timeout(
            EXTENSION_SHUTDOWN_TIMEOUT,
            runtime.deliver_shutdown(SessionShutdownReason::Quit),
        )
        .await;
    }

    // Exit output (`fullscreenExitOutput`): the driver prints this after it has
    // left the alternate screen, so the transcript stays in the terminal's
    // scrollback. Composed here because the App (the transcript) and the
    // settings (the mode) are both still in scope.
    //
    // The width mirrors the last frame's; a failed size query falls back to the
    // 80-column default the rest of the loop uses.
    // Clear a still-shown OSC 9;4 progress indicator before leaving.
    if let Some(sequence) = app.finish_terminal_progress() {
        use std::io::Write as _;
        let _ = terminal.backend_mut().write_all(sequence.as_bytes());
        let _ = terminal.backend_mut().flush();
    }
    let width = terminal.size().map(|area| area.width).unwrap_or(80);
    // Regular mode leaves the transcript in the scrollback already
    // (upstream only switches renderers for a *fullscreen* exit,
    // `stopInteractiveTui`), so only the resume hint follows it.
    let transcript = match (renderer.mode(), options.exit_output) {
        (pi_tui::terminal::ScreenMode::Regular, _) => String::new(),
        (_, FullscreenExitOutput::Transcript) => app.transcript_text(width),
        (_, FullscreenExitOutput::ResumeHint) => String::new(),
    };
    let resume = resume_command(&options);
    let exit_output = exit_screen_output(
        options.exit_output,
        (!transcript.is_empty()).then_some(transcript.as_str()),
        resume.as_deref(),
    );

    Ok(RunOutcome {
        exit: InteractiveExit::UserExit,
        exit_output,
    })
}

#[cfg(test)]
mod tests {
    use super::{
        drain_extension_clipboard, is_fallback_sufficient_theme_error,
        push_update_notice_with_latest, PackageUpdateCheck,
    };
    use crate::interactive::InteractiveOptions;
    use parking_lot::Mutex;
    use pi_agent_core::{Agent, AgentOptions};
    use pi_ai::providers::faux::FauxProvider;
    use pi_protocol::{Api, Model, ProviderId};
    use std::sync::Arc;

    #[test]
    fn theme_not_found_is_silent() {
        assert!(is_fallback_sufficient_theme_error(
            "Theme not found: upup-dark"
        ));
    }

    #[test]
    fn invalid_theme_name_is_silent() {
        assert!(is_fallback_sufficient_theme_error(
            "Invalid theme name: \"/etc/passwd\""
        ));
    }

    #[test]
    fn structural_theme_errors_still_flash() {
        // Missing colour tokens mean even the fallback palette is at risk;
        // the user genuinely needs to know.
        assert!(!is_fallback_sufficient_theme_error(
            "Invalid theme \"dark\": missing color token \"toolPendingBg\""
        ));
        assert!(!is_fallback_sufficient_theme_error(
            "Invalid hex color: #xyz"
        ));
        assert!(!is_fallback_sufficient_theme_error(
            "Variable reference not found: undefined-token"
        ));
    }

    fn faux_app() -> pi_tui::app::App {
        let model = Model {
            provider: ProviderId::new("faux"),
            id: "faux".into(),
            api: Api::Faux,
            label: None,
            context_window: 1024,
            max_output_tokens: 256,
        };
        let agent = Agent::new(AgentOptions::new(
            model,
            Arc::new(FauxProvider::default()),
            "sys",
        ));
        pi_tui::app::App::new(&agent, pi_tui::app::AppConfig::default())
    }

    #[test]
    fn missing_version_does_not_push_anything() {
        let mut app = faux_app();
        let before = app.messages().items().len();
        push_update_notice_with_latest(&mut app, &InteractiveOptions::default(), None);
        assert_eq!(
            app.messages().items().len(),
            before,
            "no version → no notice"
        );
    }

    #[test]
    fn newer_version_pushes_a_notice() {
        let mut app = faux_app();
        let before = app.messages().items().len();
        push_update_notice_with_latest(
            &mut app,
            &InteractiveOptions::default(),
            Some("99.99.99-test".to_string()),
        );
        assert_eq!(
            app.messages().items().len(),
            before + 1,
            "newer version → one notice"
        );
        let rendered = app
            .messages()
            .items()
            .last()
            .unwrap()
            .notice_lines
            .as_ref()
            .expect("notice_lines present");
        let joined = rendered
            .iter()
            .map(|line| line.iter().map(|s| s.text.as_str()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            joined.contains("99.99.99-test"),
            "notice mentions the version: {joined:?}"
        );
        assert!(
            joined.contains("Update Available"),
            "notice has the upstream header: {joined:?}"
        );
    }

    #[test]
    fn identical_version_does_not_push() {
        let mut app = faux_app();
        let before = app.messages().items().len();
        push_update_notice_with_latest(
            &mut app,
            &InteractiveOptions::default(),
            Some(env!("CARGO_PKG_VERSION").to_string()),
        );
        assert_eq!(
            app.messages().items().len(),
            before,
            "same version → no notice"
        );
    }

    #[test]
    fn blank_version_does_not_push() {
        let mut app = faux_app();
        let before = app.messages().items().len();
        push_update_notice_with_latest(
            &mut app,
            &InteractiveOptions::default(),
            Some("   ".to_string()),
        );
        assert_eq!(
            app.messages().items().len(),
            before,
            "blank version → no notice"
        );
    }

    #[test]
    fn package_update_check_off_distinguishes_from_on_startup() {
        assert_eq!(PackageUpdateCheck::Off, PackageUpdateCheck::Off);
        assert_ne!(PackageUpdateCheck::Off, PackageUpdateCheck::OnStartup);
    }

    #[test]
    fn the_extension_clipboard_drain_writes_every_queued_text_once() {
        let outbox = Mutex::new(vec!["first".to_string(), "second".to_string()]);
        let mut out: Vec<u8> = Vec::new();
        drain_extension_clipboard(&mut out, &outbox).expect("drain writes");

        // Each payload is the sequence upstream's `emitOsc52` builds.
        let expected: String = ["first", "second"]
            .iter()
            .map(|text| pi_tui::clipboard::osc52_sequence(text))
            .collect();
        assert_eq!(String::from_utf8(out).expect("utf8"), expected);
        // Draining twice must not replay: the queue was emptied before the
        // write, so a text survives at most one beat.
        let mut again: Vec<u8> = Vec::new();
        drain_extension_clipboard(&mut again, &outbox).expect("second drain");
        assert!(again.is_empty());
        assert!(outbox.lock().is_empty());
    }

    #[test]
    fn the_extension_clipboard_drain_drops_an_over_long_payload() {
        let too_long = "a".repeat(pi_tui::MAX_OSC52_ENCODED_LENGTH);
        let outbox = Mutex::new(vec![too_long.clone(), "kept".to_string()]);
        let mut out: Vec<u8> = Vec::new();
        drain_extension_clipboard(&mut out, &outbox).expect("drain writes");

        // The refused one is gone entirely rather than truncated: a partial
        // copy is not a copy, and the next entry still got through.
        let written = String::from_utf8(out).expect("utf8");
        assert!(!written.contains(&too_long));
        assert!(written.contains(&pi_tui::clipboard::osc52_sequence("kept")));
        assert!(outbox.lock().is_empty());
    }
}
