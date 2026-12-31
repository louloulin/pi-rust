//! Input-event dispatchers + the helpers they lean on.
//!
//! Migrated from `interactive.rs` on 2026-09-26 (PR3 of the M1 single-file
//! split; see `docs/API_STABILITY.md` and
//! `scripts/architecture_no_regression.sh`).
//!
//! Six functions cluster here because they share one job: take the next
//! thing the user did — a chord, a paste, an editor submission — and turn
//! it into either a driver-level action (`InternalAction::*`) or an
//! in-flight mutation of the [`App`]. They never touch the terminal
//! directly; the render loop owns that.
//!
//! `quote_if_needed` and `write_exit_output` are pure helpers used by the
//! command-dispatch layer (`run_slash_command`, `apply_clipboard_paste`
//! is the image/text paste chip path for `app.clipboard.pasteImage`).
//! `handle_submitted` / `handle_follow_up` / `handle_dequeue` route
//! prompt submissions — the three paths Enter, `app.message.followUp`
//! and `app.message.dequeue` collapse into one (`handle_submitted`).

use std::io::Write;
use std::sync::Arc;

use anyhow::Result as AnyhowResult;
use pi_agent_core::Agent;
use pi_protocol::ExtensionStreamingBehavior;
use pi_tui::app::{App, FollowUpOutcome, Submission};
use tokio::sync::Mutex as AsyncMutex;

use super::{run_slash_command, BashRunner, InputEventOutcome, InteractiveOptions};

/// Upstream `quoteIfNeeded` (`interactive-mode.ts:264-269`): bare when every
/// character is safe for a POSIX shell, otherwise single-quoted with the
/// embedded-quote escape.
pub(super) fn quote_if_needed(value: &str) -> String {
    let safe = !value.is_empty()
        && value.chars().all(|ch| {
            ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.' | '/' | '~' | ':' | '@')
        });
    if safe {
        return value.to_string();
    }
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// Write the composed exit output, best effort.
///
/// Upstream writes it with `process.stdout.write` and does not let an I/O error
/// fail the exit (`interactive-mode.ts:3988`); a closed pipe (`pi | head`) must
/// not turn a quit into a crash.
pub(super) fn write_exit_output(text: &str) {
    if text.is_empty() {
        return;
    }
    let mut out = std::io::stdout();
    let _ = out.write_all(text.as_bytes());
    let _ = out.flush();
}

/// Apply one `app.clipboard.pasteImage` clipboard read to the composer.
///
/// An image becomes a chip; otherwise the paste falls back to plain text
/// (upstream `handleClipboardPaste`, `interactive-mode.ts:2933`: it saves the
/// image to a temp file and pastes the path, and inserts the text otherwise).
pub(super) fn apply_clipboard_paste(app: &mut App, paste: crate::clipboard::ClipboardPaste) {
    match paste {
        crate::clipboard::ClipboardPaste::Image(image) => {
            app.paste_image(image);
        }
        crate::clipboard::ClipboardPaste::Text(text) => app.paste_text(&text),
        // Nothing usable on the clipboard: leave the draft and the status
        // hint alone rather than flashing a spurious failure.
        crate::clipboard::ClipboardPaste::Empty => {}
    }
}

/// Route submitted editor text the same way Enter does: built-in and
/// extension slash commands short-circuit before the agent, skills and
/// prompt templates expand, everything else (an unknown `/x` included)
/// becomes a prompt. Shared by Enter and by an idle `app.message.followUp`
/// (upstream's `handleFollowUp` calls `editor.onSubmit` when no turn is
/// running, so both chords converge on the same handler).
pub(super) async fn handle_submitted(
    app: &mut App,
    agent: &Arc<AsyncMutex<Agent>>,
    options: &mut InteractiveOptions,
    bash: &mut BashRunner,
    submission: Submission,
) -> AnyhowResult<()> {
    let text = submission.text.clone();
    // Local `!cmd` / `!!cmd` commands never reach the model. Upstream parses
    // them before the slash and queue branches
    // (`interactive-mode.ts:3106-3118`); a command with nothing after the
    // prefix falls through to the normal prompt path.
    if let Some(command) = pi_tui::editor::parse_bash_command(&text) {
        if !submission.images.is_empty() {
            // A local command has no image part; keep the typed text in the
            // editor and drop the chips rather than sending them nowhere.
            app.set_editor_text(&text);
            app.flash_status("Local ! commands cannot carry image attachments");
            return Ok(());
        }
        if app.is_busy() || bash.is_running() {
            // Deliberately *not* Stage 61's pending queue: a bash command
            // cannot start while something else runs, so the text goes back
            // to the editor and the user is told (upstream `editor.setText`
            // + `showWarning`).
            app.set_editor_text(&text);
            app.flash_status(format!(
                "A bash command is already running. Press {} to cancel it first.",
                pi_tui::keybindings::key_text_or("app.interrupt", "Esc")
            ));
            return Ok(());
        }
        // Upstream memoises the raw line including its prefix.
        app.prompt_mut().push_history(text);
        // Upstream `user_bash`: a handler may answer with a `{ result }`
        // that replaces the execution (`operations` overrides cannot cross
        // into the Rust executor and run locally, see `user_bash_override`).
        if let Some(runtime) = options.extensions.as_ref() {
            let cwd = std::env::current_dir()
                .map(|cwd| cwd.display().to_string())
                .unwrap_or_default();
            if let Some(result) = crate::extensions::lifecycle::user_bash_override(
                runtime,
                &command.command,
                command.excluded,
                &cwd,
            )
            .await
            {
                bash.start_with_result(command.command, command.excluded, &result);
                return Ok(());
            }
        }
        bash.start(command.command, command.excluded);
        return Ok(());
    }
    // Built-in commands, then extension commands, never reach the model and
    // never fire `input`: upstream's submit handler matches the built-ins
    // first (`interactive-mode.ts:3207-3345`) and `session.prompt` runs an
    // extension command before `_runInputHandlers` (`agent-session.ts:2060`).
    // A built-in therefore wins over a prompt template or extension command
    // of the same name.
    if text.starts_with('/') {
        let routed = match crate::commands::handle_command(&text) {
            Ok(crate::commands::SlashCommand::Unknown(name)) => options
                .extensions
                .as_ref()
                .is_some_and(|runtime| runtime.has_command(&name)),
            Ok(_) => true,
            Err(_) => false,
        };
        if routed {
            if !submission.images.is_empty() {
                // Slash commands take a string, not a message; there is
                // nowhere to hand the attachments, so say so instead of
                // dropping them silently.
                app.flash_status("Images are ignored for slash commands");
            }
            return run_slash_command(app, agent, options, &text).await;
        }
    }
    // The `input` chain runs on the raw text, ahead of skill / template
    // expansion: upstream fires it before `_expandSkillCommand` /
    // `expandPromptTemplate` (`agent-session.ts:2082-2099`), so a handler
    // sees `/template args` verbatim and the text *it* returns is what gets
    // expanded.
    //
    // Busy means the submission becomes a steering message
    // (`App::submit` hands it to the running loop's queue), idle means it
    // starts a turn and `streamingBehavior` is `undefined` upstream.
    let streaming_behavior = app.is_busy().then_some(ExtensionStreamingBehavior::Steer);
    let outcome = super::dispatch_input_event(
        options.extensions.as_ref(),
        &text,
        submission.images.clone(),
        streaming_behavior,
    )
    .await;
    let (text, images) =
        match outcome {
            InputEventOutcome::Continue { text, images } => (text, images),
            InputEventOutcome::Block { reason } => {
                // A handler claimed the prompt. Nothing was submitted, so the
                // editor is untouched and the transcript stays empty — the same
                // state upstream leaves behind when `prompt()` returns early.
                app.flash_status(reason.unwrap_or_else(|| {
                    "Input was handled by an extension and not sent".to_string()
                }));
                return Ok(());
            }
        };
    // `/skill:<name> [args]` and `/<template> [args]` expand; any other
    // `/text` (an unknown command) reaches the model verbatim, like upstream.
    let text = if text.starts_with('/') {
        let text = super::command_actions::expand_skill(app, options, text);
        crate::prompt_templates::expand_prompt_template(&text, &options.prompt_templates)
    } else {
        text
    };
    super::sync_session_environment(options, agent).await;
    // The draft keeps its image chips, which `App::submit` turns into the
    // `UserMessage`'s image blocks.
    app.submit(
        agent.clone(),
        Submission {
            text,
            images,
            draft: submission.draft,
        },
    );
    Ok(())
}

/// Handle `app.message.followUp` (upstream `handleFollowUp`). While a turn
/// is in flight the editor buffer is queued; when the App is idle the chord
/// is exactly Enter, so the text goes through [`handle_submitted`].
pub(super) async fn handle_follow_up(
    app: &mut App,
    agent: &Arc<AsyncMutex<Agent>>,
    options: &mut InteractiveOptions,
    bash: &mut BashRunner,
) -> AnyhowResult<()> {
    match app.follow_up_from_editor() {
        FollowUpOutcome::Empty | FollowUpOutcome::Queued => Ok(()),
        FollowUpOutcome::RefusedImages => {
            app.flash_status("Cannot attach images while a turn is running");
            Ok(())
        }
        FollowUpOutcome::Submitted(submission) => {
            handle_submitted(app, agent, options, bash, submission).await
        }
    }
}

/// Handle `app.message.dequeue` (upstream `restoreQueuedMessagesToEditor`).
/// The restored prompts land in the editor, in delivery order, with any
/// text already there kept at the end. The status line matches upstream's
/// wording verbatim.
pub(super) fn handle_dequeue(app: &mut App) {
    let restored = app.restore_pending_to_editor();
    if restored == 0 {
        app.flash_status("No queued messages to restore");
    } else {
        app.flash_status(format!(
            "Restored {restored} queued message{} to editor",
            if restored > 1 { "s" } else { "" }
        ));
    }
}
