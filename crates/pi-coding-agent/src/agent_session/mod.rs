//! Behaviour shared by every run mode (interactive, RPC, print).
//!
//! Upstream owns these in one class, `AgentSession`
//! (`packages/coding-agent/src/core/agent-session.ts`). The Rust modes used to
//! carry their own copies, which had drifted apart: print mode never compacted,
//! the RPC pump ignored retry settings and the overflow error text, and each
//! mode wired extension events by hand.
//!
//! The pieces here do not own a session object; they are the policy each mode
//! calls into, so a mode only supplies what genuinely differs (where events go,
//! how the session file is written):
//!
//! * [`compaction`]: when to compact (`_checkCompaction`) and how to run one
//!   compaction (`_runAutoCompaction`): extension veto/override, summarization,
//!   failure events, and what lands afterwards.
//! * [`run`]: the headless driver (print, RPC): pre-request check, the prompt,
//!   overflow recovery (drop the failed attempt, compact, continue once) and
//!   continuing queued steering / follow-up messages.
//! * [`extension_events`]: the pump that turns agent events into extension
//!   events.
//!
//! * [`cache_warming`]: prompt-cache warming (`start` per request,
//!   `on_agent_settled`, `on_mode_changed`, `cancel`) and cache-miss notices.
//!
//! Retry with backoff and the steer / follow-up queues already live in
//! `pi-agent-core` and are shared by construction.

pub mod cache_warming;
pub mod compaction;
pub mod extension_events;
pub mod run;
