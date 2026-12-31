//! Keeps the [`SessionEnvironmentSlot`] the built-in tools read in step with
//! the session that owns them.
//!
//! The slot feeds the `PI_SESSION_ID` / `PI_SESSION_FILE` / `PI_PROVIDER` /
//! `PI_MODEL` / `PI_REASONING_LEVEL` variables the shell tools export and the
//! non-vision note `read` adds for image files. Each mode (print, RPC,
//! interactive) owns its session, so each calls [`refresh`] when the session,
//! model or thinking level changes.

use std::path::Path;

use pi_agent_core::Agent;
use pi_protocol::ThinkingLevel;

use crate::tool_executor::SessionEnvironmentSlot;
use crate::tools::SessionEnvironment;

/// Replace the slot's contents with the given session metadata.
pub fn refresh(
    slot: &SessionEnvironmentSlot,
    session_id: &str,
    session_file: Option<&Path>,
    provider: Option<&str>,
    model: Option<&str>,
    reasoning: Option<ThinkingLevel>,
) {
    *slot.write() = Some(SessionEnvironment {
        session_id: session_id.to_string(),
        session_file: session_file.map(Path::to_path_buf),
        provider: provider.map(str::to_string),
        model: model.map(str::to_string),
        reasoning_level: reasoning.map(|level| level.as_str().to_string()),
    });
}

/// [`refresh`] with the model and thinking level read from `agent`.
pub fn refresh_from_agent(
    slot: &SessionEnvironmentSlot,
    session_id: &str,
    session_file: Option<&Path>,
    agent: &Agent,
) {
    let model = agent.model();
    refresh(
        slot,
        session_id,
        session_file,
        Some(&model.provider.0),
        Some(&model.id),
        agent.thinking_level(),
    );
}
