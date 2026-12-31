//! Compaction policy shared by every mode.
//!
//! Mirrors `_checkCompaction` / `_runAutoCompaction` in
//! `packages/coding-agent/src/core/agent-session.ts`, adapted to the Rust
//! message model (messages carry no per-message usage, so the finished turn's
//! usage is passed in as a [`TurnOutcome`]).
//!
//! Problem: three modes each decided "should this turn trigger a compaction"
//! and ran the extension veto, summarization and failure events by hand, and
//! the copies disagreed (RPC ignored the provider's overflow error text and
//! the retry settings; print never compacted).
//!
//! Solution: [`check_after_turn`] / [`check_before_prompt`] decide; [`plan`],
//! [`execute`] and [`land`] run one compaction in three steps. The caller
//! brackets `execute` with its own `compaction_start` / `compaction_end`
//! events and persists the [`Landed`] result, because those are the parts that
//! differ per mode (App transcript, JSON-RPC notification, session file).

use std::sync::Arc;

use pi_agent_core::{AgentEvent, RetryPolicy, SummarizationRetrySource};
use pi_ai::stream::SharedStreamFn;
use pi_protocol::{
    AssistantMessage, CompactReason, ExtensionEvent, Message, Model, Role, SessionEntry,
    StopReason, Usage,
};

use crate::compaction::{
    calculate_context_tokens, compact, context_tokens_with_trailing, estimate_context_tokens,
    settings_for_model, should_compact, with_summarization_events, Compaction, CompactionError,
    CompactionSettings, SummarizationEvents,
};
use crate::extensions::lifecycle::{before_compact, BeforeCompact};
use crate::extensions::wiring::ExtensionRuntime;

/// How the last assistant response ended, as `_checkCompaction` reads it.
#[derive(Debug, Clone)]
pub struct TurnOutcome {
    /// How the response ended.
    pub stop_reason: StopReason,
    /// Provider error text (case 1 of `isContextOverflow`).
    pub error_message: Option<String>,
    /// Provider-reported usage of the response.
    pub usage: Usage,
    /// Model that produced the response. When it differs from the active
    /// model the overflow signals are ignored: the old model's window says
    /// nothing about the new one.
    pub model_id: Option<String>,
    /// Messages after the response (its tool results), counted on top of
    /// `usage` for the context size.
    pub trailing: Vec<Message>,
}

impl TurnOutcome {
    /// Outcome of `message`, with `trailing` being the messages after it.
    pub fn from_assistant(message: &AssistantMessage, trailing: Vec<Message>) -> Self {
        Self {
            stop_reason: message.stop_reason,
            error_message: message.error_message.clone(),
            usage: message.usage,
            model_id: Some(message.model.clone()),
            trailing,
        }
    }
}

/// A compaction the policy decided to run.
#[derive(Debug, Clone, Copy)]
pub struct Trigger {
    /// Why the compaction runs.
    pub reason: CompactReason,
    /// The response failed (error / truncated), so after compacting the turn
    /// should be retried once. A completed response is never retried.
    pub will_retry: bool,
    /// Context size that was measured.
    pub context_tokens: u32,
    /// Settings with the active model's `modelOverrides` applied.
    pub settings: CompactionSettings,
}

/// Decide whether the response that just finished needs a compaction.
///
/// `skip_aborted` is `_checkCompaction`'s `skipAbortedCheck`: a user abort
/// never compacts after the turn. `can_retry` says whether the host can
/// continue the turn after compacting; a host that cannot does not treat a
/// plain length stop as worth compacting for, since nothing would use the
/// room it makes.
pub fn check_after_turn(
    turn: &TurnOutcome,
    history: &[Message],
    model: &Model,
    base: CompactionSettings,
    skip_aborted: bool,
    can_retry: bool,
) -> Option<Trigger> {
    let settings = settings_for_model(base, model);
    if !settings.enabled || history.is_empty() {
        return None;
    }
    if skip_aborted && turn.stop_reason == StopReason::Aborted {
        return None;
    }
    let same_model = turn.model_id.as_deref().is_none_or(|id| id == model.id);
    let direct_tokens = calculate_context_tokens(&turn.usage);
    let context_tokens = if direct_tokens > 0 && turn.stop_reason != StopReason::Error {
        context_tokens_with_trailing(&turn.usage, &turn.trailing)
    } else {
        // Error or zero-usage responses fall back to the size estimate so a
        // session stuck on persistent API errors can still compact.
        estimate_context_tokens(history)
    };

    // Cases 1 and 2: provider overflow (error text, silent overflow, or a
    // length stop that filled the window), plus a length stop that ended
    // below the model's own output limit.
    let overflow = same_model
        && pi_ai::is_context_overflow(
            turn.stop_reason,
            turn.error_message.as_deref(),
            &turn.usage,
            Some(model.context_window),
        );
    let recoverable_length = same_model
        && can_retry
        && pi_ai::is_recoverable_length(turn.stop_reason, &turn.usage, model.max_output_tokens);
    if overflow || recoverable_length {
        return Some(Trigger {
            reason: CompactReason::Overflow,
            will_retry: turn.stop_reason != StopReason::Stop,
            context_tokens,
            settings,
        });
    }

    // Case 3: threshold.
    should_compact(context_tokens, model.context_window, settings).then_some(Trigger {
        reason: CompactReason::Threshold,
        will_retry: false,
        context_tokens,
        settings,
    })
}

/// The pre-request check (`_prepareRun`): before sending a new prompt, compact
/// when the context left by earlier turns already crosses the threshold. Only
/// runs when an assistant response exists, and uses the size estimate because
/// no response usage is available yet.
pub fn check_before_prompt(
    history: &[Message],
    model: &Model,
    base: CompactionSettings,
) -> Option<Trigger> {
    let settings = settings_for_model(base, model);
    if !settings.enabled || !history.iter().any(|m| m.role == Role::Assistant) {
        return None;
    }
    let context_tokens = estimate_context_tokens(history);
    should_compact(context_tokens, model.context_window, settings).then_some(Trigger {
        reason: CompactReason::Threshold,
        will_retry: false,
        context_tokens,
        settings,
    })
}

/// Sink for session events emitted while a compaction runs (the
/// `summarization_retry_*` family).
pub type EventSink = Arc<dyn Fn(AgentEvent) + Send + Sync>;

/// What compaction needs from the host.
#[derive(Clone)]
pub struct CompactionEnv {
    /// Loaded extensions, for the compaction hooks and events.
    pub extensions: Option<Arc<ExtensionRuntime>>,
    /// Provider used for the summarization request.
    pub stream_fn: SharedStreamFn,
    /// Retry budget for the summarization request (`settings.retry`).
    pub retry: Option<RetryPolicy>,
}

impl CompactionEnv {
    async fn deliver(&self, event: ExtensionEvent) {
        if let Some(runtime) = self.extensions.as_ref() {
            runtime.deliver_event(&event).await;
        }
    }

    /// Deliver `session_compact_failed` for a compaction that could not run
    /// (or, with `will_retry` false, was given up on).
    pub async fn report_failed(&self, reason: CompactReason, error_message: String) {
        self.deliver(ExtensionEvent::SessionCompactFailed {
            reason,
            error_message: Some(error_message),
            aborted: false,
            will_retry: false,
            from_extension: false,
        })
        .await;
    }
}

/// Result of the `session_before_compact` hook.
pub enum Plan {
    /// A handler vetoed the compaction.
    Cancelled,
    /// Go ahead; `preset` is a handler-supplied result replacing the
    /// built-in summarization.
    Run {
        /// Handler-supplied result, if any.
        preset: Option<Compaction>,
    },
}

/// Run the `session_before_compact` hook.
pub async fn plan(
    env: &CompactionEnv,
    reason: CompactReason,
    will_retry: bool,
    instructions: Option<&str>,
    history: &[Message],
    settings: CompactionSettings,
) -> Plan {
    match before_compact(
        env.extensions.as_ref(),
        reason,
        will_retry,
        instructions,
        history,
        settings,
    )
    .await
    {
        BeforeCompact::Cancel => Plan::Cancelled,
        BeforeCompact::Custom(compaction) => Plan::Run {
            preset: Some(compaction),
        },
        BeforeCompact::Proceed => Plan::Run { preset: None },
    }
}

/// Result of [`execute`].
pub enum Outcome {
    /// The history already fits the retained window.
    NothingToCompact,
    /// Summarization failed; `session_compact_failed` was delivered.
    Failed(String),
    /// The compaction to apply.
    Compacted(Compaction),
}

/// Produce the compaction (the preset, or by summarizing `history`) and, on
/// failure, deliver `session_compact_failed`.
#[allow(clippy::too_many_arguments)]
pub async fn execute(
    env: &CompactionEnv,
    reason: CompactReason,
    will_retry: bool,
    preset: Option<Compaction>,
    history: &[Message],
    model: &Model,
    settings: CompactionSettings,
    instructions: Option<&str>,
    events: Option<EventSink>,
) -> Outcome {
    let result = match preset {
        Some(custom) => Ok(custom),
        None => {
            let summarize = compact(
                history,
                model,
                &env.stream_fn,
                settings,
                instructions,
                env.retry,
            );
            match events {
                Some(emit) => {
                    with_summarization_events(
                        SummarizationEvents {
                            source: SummarizationRetrySource::Compaction(reason.into()),
                            emit,
                        },
                        summarize,
                    )
                    .await
                }
                None => summarize.await,
            }
        }
    };
    match result {
        Ok(compaction) => Outcome::Compacted(compaction),
        Err(CompactionError::NothingToCompact) => Outcome::NothingToCompact,
        Err(err) => {
            env.deliver(ExtensionEvent::SessionCompactFailed {
                reason,
                error_message: Some(err.to_string()),
                aborted: false,
                will_retry,
                from_extension: false,
            })
            .await;
            Outcome::Failed(err.to_string())
        }
    }
}

/// A compaction that is about to take effect, in the numbers hosts report.
pub struct Landed {
    /// The entry to persist and to close the `compaction_end` bracket with.
    pub entry: SessionEntry,
    /// The conversation after compaction: summary plus retained tail.
    pub history: Vec<Message>,
    /// Message count before compaction.
    pub history_len_before: usize,
    /// Messages kept verbatim after the summary.
    pub retained: usize,
    /// Estimated context tokens before.
    pub tokens_before: u32,
    /// Estimated context tokens after.
    pub tokens_after: u32,
    /// Files only read in the summarized span.
    pub read_files: usize,
    /// Files modified in the summarized span.
    pub modified_files: usize,
    /// The summary text.
    pub summary: String,
}

impl Landed {
    /// Number of messages replaced by the summary.
    pub fn summarized(&self) -> usize {
        self.history_len_before.saturating_sub(self.retained)
    }
}

/// Build the entry and the new history, and deliver `session_compact`. Call
/// this from the one place that then actually swaps the history in.
pub async fn land(
    env: &CompactionEnv,
    reason: CompactReason,
    compaction: Compaction,
    history_len_before: usize,
) -> Landed {
    let entry = compaction.to_entry();
    let retained = compaction.retained_tail.len();
    let tokens_before = compaction.tokens_before;
    let read_files = compaction.read_files.len();
    let modified_files = compaction.modified_files.len();
    let summary = compaction.summary.clone();
    let history = compaction.into_history();
    let tokens_after = estimate_context_tokens(&history);
    env.deliver(ExtensionEvent::SessionCompact {
        reason,
        tokens_before,
        tokens_after,
        retained,
    })
    .await;
    Landed {
        entry,
        history,
        history_len_before,
        retained,
        tokens_before,
        tokens_after,
        read_files,
        modified_files,
        summary,
    }
}

/// Drop the failed attempt (the last assistant message and the tool results
/// that follow it) so the turn can be retried after compaction. Returns
/// whether anything was removed. Upstream persists the omission with a
/// `context_edit` entry (`_omitRecoveryAttempt`); here only the in-memory
/// history changes.
pub fn drop_failed_attempt(history: &mut Vec<Message>) -> bool {
    let Some(index) = history.iter().rposition(|m| m.role == Role::Assistant) else {
        return false;
    };
    history.truncate(index);
    true
}
