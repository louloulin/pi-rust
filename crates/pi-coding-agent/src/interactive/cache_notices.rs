//! Cache-warming and cache-miss output for the interactive mode.
//!
//! Upstream's `maybeShowCacheMissNotice` runs at `message_end` (before the
//! message is persisted) and `addCacheWarmingUsage` when the warmer records a
//! refresh. Both are gated by `showCacheMissNotices`. The pieces that are not
//! UI live in [`crate::agent_session::cache_warming`]; this file connects
//! them to the App and the session mirror.

use std::sync::Arc;

use parking_lot::Mutex;
use pi_protocol::{AssistantMessage, Message, StopReason};
use pi_tui::app::{AgentEventHandler, App};
use pi_tui::{SpanStyle, StyledLine, StyledSpan, ThemeColor};

use crate::agent_session::cache_warming::CacheWarming;
use crate::session_transcript::TranscriptStore;

/// Feeds finished assistant messages and run ends to [`CacheWarming`].
///
/// Register it **before** the `TranscriptWriter`: the miss scan must see the
/// session without the message that is being checked.
pub(super) struct CacheEventHandler {
    warming: Arc<CacheWarming>,
    store: Arc<Mutex<TranscriptStore>>,
}

impl CacheEventHandler {
    pub(super) fn new(warming: Arc<CacheWarming>, store: Arc<Mutex<TranscriptStore>>) -> Self {
        Self { warming, store }
    }
}

impl AgentEventHandler for CacheEventHandler {
    fn on_assistant_message(&mut self, message: &AssistantMessage) {
        // An errored or aborted response carries no prompt accounting.
        if matches!(message.stop_reason, StopReason::Error | StopReason::Aborted) {
            return;
        }
        let store = self.store.lock();
        self.warming.on_assistant_message(
            message,
            store
                .entries()
                .iter()
                .map(|entry| (entry.type_.as_str(), &entry.payload, entry.timestamp)),
        );
    }

    fn on_agent_end(&mut self, _messages: &[Message]) {
        self.warming.on_agent_settled();
    }
}

/// Append the refreshes the warmer recorded to the session and show the
/// queued notices. Called once per frame; does nothing when nothing is
/// pending.
pub(super) fn drain(
    app: &mut App,
    warming: &CacheWarming,
    store: Option<&Arc<Mutex<TranscriptStore>>>,
) {
    for entry in warming.take_recorded() {
        if let Some(store) = store {
            store
                .lock()
                .append_checked(entry.to_entry(), "failed to append cache warming usage");
        }
    }
    for text in warming.take_notices() {
        // Misses are warnings; a successful refresh is only a dim status line.
        let color = if text.starts_with("Cache warmed") {
            ThemeColor::Dim
        } else {
            ThemeColor::Warning
        };
        let lines: Vec<StyledLine> = vec![
            Vec::new(),
            vec![StyledSpan::new(text, SpanStyle::fg(color))],
        ];
        app.messages_mut().push_notice(lines);
    }
}
