//! Headless run driver (print mode and RPC).
//!
//! Mirrors the post-run loop of `AgentSession._startRun`
//! (`agent-session.ts:1875`): compact before the request when the context is
//! already over the threshold, run the prompt, then keep going while
//! something needs a follow-up run:
//!
//! * overflow recovery: a response that failed on context overflow (or was
//!   truncated) is dropped, the history compacted and the turn retried, once;
//! * queued steering / follow-up messages left after the run, including
//!   after a threshold compaction.
//!
//! Compaction events go out through [`Agent::emit`], so each mode sees them
//! on the same channel as every other agent event and persists the
//! `compaction_end` entry where it persists the rest.
//!
//! Retry with backoff (`settings.retry`) is inside the agent loop itself and
//! needs nothing here.

use pi_agent_core::{Agent, AgentError, AgentEvent};
use pi_protocol::{CompactReason, Content, Message, Role};
use tokio::sync::mpsc::UnboundedReceiver;
use tracing::warn;

use super::compaction::{
    check_after_turn, check_before_prompt, drop_failed_attempt, execute, land, plan, CompactionEnv,
    Outcome, Plan, Trigger, TurnOutcome,
};
use crate::compaction::CompactionSettings;

/// Per-run inputs. Built fresh for each call so settings that change while
/// the process runs (`set_auto_compaction`) are picked up.
pub struct RunConfig {
    /// Hooks, provider and retry budget for compaction.
    pub env: CompactionEnv,
    /// Compaction thresholds and the `enabled` toggle.
    pub settings: CompactionSettings,
}

/// Safety bound on follow-up runs in one call.
const MAX_FOLLOW_UP_RUNS: usize = 16;

/// Run `content` as a prompt with pre-request compaction, overflow recovery
/// and queue continuation. The error is the one the final run returned.
pub async fn run_prompt(
    agent: &mut Agent,
    cfg: &RunConfig,
    content: Vec<Content>,
) -> Result<(), AgentError> {
    let history = agent.state().messages.clone();
    let model = agent.model().clone();
    if let Some(trigger) = check_before_prompt(&history, &model, cfg.settings) {
        compact_in_place(agent, cfg, trigger, &history).await;
    }

    let mut events = agent.subscribe();
    let mut result = agent.prompt_content(content).await;
    let mut recovery_attempted = false;
    for _ in 0..MAX_FOLLOW_UP_RUNS {
        if agent.cancellation_token().is_cancelled() {
            break;
        }
        let turn = last_turn(agent, &mut events);
        if !after_run(agent, cfg, turn, &mut recovery_attempted).await {
            break;
        }
        result = agent.continue_run().await;
    }
    result
}

/// The last assistant response of the run that just ended, read from the
/// agent events seen since the previous call.
fn last_turn(agent: &Agent, events: &mut UnboundedReceiver<AgentEvent>) -> Option<TurnOutcome> {
    let mut last = None;
    while let Ok(event) = events.try_recv() {
        if let AgentEvent::MessageEnd { message } = event {
            last = Some(message);
        }
    }
    let message = last?;
    let history = &agent.state().messages;
    let trailing = history
        .iter()
        .rposition(|m| m.role == Role::Assistant)
        .map(|index| history[index + 1..].to_vec())
        .unwrap_or_default();
    Some(TurnOutcome::from_assistant(&message, trailing))
}

/// `_handlePostAgentRun`: returns whether the caller should continue the
/// agent (overflow retry or queued messages).
async fn after_run(
    agent: &mut Agent,
    cfg: &RunConfig,
    turn: Option<TurnOutcome>,
    recovery_attempted: &mut bool,
) -> bool {
    let Some(turn) = turn else {
        return agent.has_queued_messages();
    };
    let history = agent.state().messages.clone();
    let model = agent.model().clone();
    let Some(trigger) = check_after_turn(&turn, &history, &model, cfg.settings, true, true) else {
        return agent.has_queued_messages();
    };

    let mut working = history;
    if trigger.will_retry {
        if *recovery_attempted {
            // One compact-and-retry attempt per run; a second failure is final.
            let message = if trigger.reason == CompactReason::Overflow
                && turn.error_message.is_some()
            {
                "Context overflow recovery failed after one compact-and-retry attempt. Try reducing context or switching to a larger-context model."
            } else {
                "Truncated response recovery failed after one compact-and-retry attempt."
            };
            warn!("{message}");
            cfg.env
                .report_failed(trigger.reason, message.to_string())
                .await;
            agent.emit(AgentEvent::CompactionEnd {
                reason: trigger.reason.into(),
                result: None,
                aborted: false,
            });
            return false;
        }
        *recovery_attempted = true;
        drop_failed_attempt(&mut working);
    }

    let compacted = compact_in_place(agent, cfg, trigger, &working).await;
    (compacted && trigger.will_retry) || agent.has_queued_messages()
}

/// Run one compaction over `history` and, on success, make it the agent's
/// history. Brackets the work with `compaction_start` / `compaction_end`.
/// Returns whether a compaction landed.
async fn compact_in_place(
    agent: &mut Agent,
    cfg: &RunConfig,
    trigger: Trigger,
    history: &[Message],
) -> bool {
    let preset = match plan(
        &cfg.env,
        trigger.reason,
        trigger.will_retry,
        None,
        history,
        trigger.settings,
    )
    .await
    {
        Plan::Cancelled => return false,
        Plan::Run { preset } => preset,
    };
    let reason = trigger.reason.into();
    agent.emit(AgentEvent::CompactionStart { reason });
    let model = agent.model().clone();
    match execute(
        &cfg.env,
        trigger.reason,
        trigger.will_retry,
        preset,
        history,
        &model,
        trigger.settings,
        None,
        Some(agent.event_sink()),
    )
    .await
    {
        Outcome::Compacted(compaction) => {
            let landed = land(&cfg.env, trigger.reason, compaction, history.len()).await;
            agent.state_mut().messages = landed.history;
            agent.emit(AgentEvent::CompactionEnd {
                reason,
                result: Some(landed.entry),
                aborted: false,
            });
            true
        }
        Outcome::NothingToCompact => {
            agent.emit(AgentEvent::CompactionEnd {
                reason,
                result: None,
                aborted: false,
            });
            false
        }
        Outcome::Failed(error) => {
            warn!("auto-compaction failed: {error}");
            agent.emit(AgentEvent::CompactionEnd {
                reason,
                result: None,
                aborted: false,
            });
            false
        }
    }
}
