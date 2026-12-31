//! Extension session replay.
//!
//! Mirrors `pi_agent_rust::extension_replay`. Captures the sequence
//! of hostcall invocations an extension makes during one session and
//! lets the host re-execute them against a fresh extension instance
//! to reproduce a user-reported bug.
//!
//! Recordings are deliberately tiny and JSON-shaped so a support
//! engineer can inspect one by hand:
//!
//! ```json
//! {
//!   "extension_id": "demo",
//!   "events": [
//!     { "kind": "tool_call",   "name": "echo",     "input": "hi" },
//!     { "kind": "tool_result", "name": "echo",     "output": "hi" },
//!     { "kind": "slash",       "name": "/commit",  "input": "" }
//!   ]
//! }
//! ```
//!
//! ## What this is NOT
//!
//! - Not a deterministic test fixture (timestamps are recorded; the
//!   replay runs against the current clock).
//! - Not a security primitive — there is no signature; a tampered
//!   recording is just a different sequence.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
/// What a recorded entry represents.
pub enum ReplayEventKind {
    /// A tool was invoked.
    ToolCall,
    /// A tool returned a result.
    ToolResult,
    /// A slash command ran.
    Slash,
    /// A host event was dispatched.
    Event,
    /// The extension was initialised.
    Init,
    /// The extension was torn down.
    Shutdown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
/// One recorded interaction with the extension.
pub struct ReplayEvent {
    /// What the extension was doing when the interaction happened.
    pub kind: ReplayEventKind,
    /// Hostcall or lifecycle hook name.
    pub name: String,
    /// JSON arguments the extension passed.
    pub input: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    /// JSON result the host returned; absent for fire-and-forget calls.
    pub output: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
/// An ordered log of one extension's interactions.
pub struct ReplayRecording {
    /// Extension whose interactions these are.
    pub extension_id: String,
    /// Interactions in the order they occurred.
    pub events: Vec<ReplayEvent>,
}

impl ReplayRecording {
    /// An empty recording for `extension_id`.
    pub fn new(extension_id: impl Into<String>) -> Self {
        Self {
            extension_id: extension_id.into(),
            events: Vec::new(),
        }
    }

    /// Append a tool-call entry.
    pub fn record_tool_call(&mut self, name: impl Into<String>, input: impl Into<String>) {
        self.events.push(ReplayEvent {
            kind: ReplayEventKind::ToolCall,
            name: name.into(),
            input: input.into(),
            output: String::new(),
        });
    }

    /// Append a tool-result entry.
    pub fn record_tool_result(&mut self, name: impl Into<String>, output: impl Into<String>) {
        self.events.push(ReplayEvent {
            kind: ReplayEventKind::ToolResult,
            name: name.into(),
            input: String::new(),
            output: output.into(),
        });
    }

    /// Append a slash-command entry.
    pub fn record_slash(&mut self, name: impl Into<String>, input: impl Into<String>) {
        self.events.push(ReplayEvent {
            kind: ReplayEventKind::Slash,
            name: name.into(),
            input: input.into(),
            output: String::new(),
        });
    }

    /// Append a host-event entry.
    pub fn record_event(&mut self, name: impl Into<String>, input: impl Into<String>) {
        self.events.push(ReplayEvent {
            kind: ReplayEventKind::Event,
            name: name.into(),
            input: input.into(),
            output: String::new(),
        });
    }

    /// Number of recorded entries.
    pub fn len(&self) -> usize {
        self.events.len()
    }

    /// Whether anything was recorded.
    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
/// The outcome of comparing a recording against a live run.
pub struct ReplayResult {
    /// Events present in both recordings with equal payloads.
    pub matched: usize,
    /// Events present in both recordings with differing payloads.
    pub mismatched: usize,
    /// Events the live run produced that the recording lacks.
    pub extra: usize,
    /// Events the recording has that the live run never produced.
    pub missing: usize,
}

impl ReplayResult {
    /// True when the live run matched the recording exactly.
    pub fn is_clean(&self) -> bool {
        self.mismatched == 0 && self.extra == 0 && self.missing == 0
    }
}

/// Compare a recorded sequence to the live sequence produced during
/// replay. Position-matched events must agree on (kind, name); input
/// is checked for tool_call/slash/event, output for tool_result.
/// Compare a live event stream against a recording, position by position.
pub fn compare_recording(recording: &ReplayRecording, live: &[ReplayEvent]) -> ReplayResult {
    let mut matched = 0;
    let mut mismatched = 0;
    let limit = recording.events.len().min(live.len());
    for (r, l) in recording.events[..limit].iter().zip(&live[..limit]) {
        if r.kind != l.kind || r.name != l.name {
            mismatched += 1;
            continue;
        }
        let input_matches = match r.kind {
            ReplayEventKind::ToolResult => r.output == l.output,
            _ => r.input == l.input,
        };
        if input_matches {
            matched += 1;
        } else {
            mismatched += 1;
        }
    }
    let extra = live.len().saturating_sub(recording.events.len());
    let missing = recording.events.len().saturating_sub(live.len());
    ReplayResult {
        matched,
        mismatched,
        extra,
        missing,
    }
}

/// Walk a recording and emit [`ReplayEvent`]s to `sink` in order.
/// The default sink is a `Vec<ReplayEvent>` clone — useful when you
/// need the same sequence twice (e.g. compare against itself).
/// The recorded events, ready to be fed back through the extension.
pub fn replay(recording: &ReplayRecording) -> Vec<ReplayEvent> {
    recording.events.clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recording_round_trip_json() {
        let mut r = ReplayRecording::new("demo");
        r.record_tool_call("echo", "hi");
        r.record_tool_result("echo", "hi");
        let json = serde_json::to_string(&r).unwrap();
        let back: ReplayRecording = serde_json::from_str(&json).unwrap();
        assert_eq!(back, r);
    }

    #[test]
    fn compare_matching_recording_is_clean() {
        let mut r = ReplayRecording::new("demo");
        r.record_tool_call("echo", "hi");
        r.record_tool_result("echo", "hi");
        let live = replay(&r);
        let result = compare_recording(&r, &live);
        assert!(result.is_clean());
        assert_eq!(result.matched, 2);
    }

    #[test]
    fn compare_detects_mismatched_name() {
        let mut r = ReplayRecording::new("demo");
        r.record_tool_call("echo", "hi");
        let mut live = replay(&r);
        live[0].name = "wrong".into();
        let result = compare_recording(&r, &live);
        assert_eq!(result.mismatched, 1);
        assert!(!result.is_clean());
    }

    #[test]
    fn compare_counts_extra_and_missing() {
        let mut r = ReplayRecording::new("demo");
        r.record_tool_call("a", "");
        r.record_tool_call("b", "");
        let live = vec![ReplayEvent {
            kind: ReplayEventKind::ToolCall,
            name: "a".into(),
            input: String::new(),
            output: String::new(),
        }];
        let result = compare_recording(&r, &live);
        assert_eq!(result.matched, 1);
        assert_eq!(result.missing, 1);
        assert_eq!(result.extra, 0);
    }
}
