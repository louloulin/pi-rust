//! `before_tool_call` hook for tool-call permission gating.
//!
//! Upstream's `applyBeforeToolDecision`
//! (`packages/agent/src/harness/runtime/drive/tools.ts:452`) is what blocks a
//! tool call before it reaches the executor. The Rust port wires
//! [`BeforeToolCall`] inside `pi-agent-core` (`agent_loop.rs`) and this
//! module is the concrete gate that lives in `pi-coding-agent`.
//!
//! ## This gate is a pi-rust addition, not an upstream feature
//!
//! Upstream pi 1.1.0 ships **no** `--permission`, `--yolo` or
//! `permissionMode` setting, and no approval dialog: every tool call runs.
//! The gate below (and the `--permission` / `--yolo` flags that configure it)
//! is a Rust-port safety net that upstream does not have. Anything written
//! against upstream therefore runs **more** restricted under pi-rust unless
//! `permission: "yolo"` is set. See the divergence table in
//! `pi-rust/README.md`.
//!
//! ## Modes
//!
//! * [`PermissionMode::Default`] — every built-in tool with side effects
//!   (`write` / `edit` / `bash` / `powershell` / `delete` / `move` / `copy`)
//!   needs approval. Read-only tools pass straight through.
//! * [`PermissionMode::Yolo`] — every call is allowed.
//!
//! ## Where the approval comes from
//!
//! `Default` mode asks a [`PermissionBridge`] when there is one, and blocks
//! with an explanation when there is not. The bridge is what turns "deny and
//! tell the model to give up" into "ask the human", and only the interactive
//! TUI can supply one:
//!
//! * interactive mode installs [`TuiPermissionBridge`], which pops a
//!   `Select` modal and awaits the key press
//!   (`interactive/permission_prompt.rs`).
//! * `--print` and `--rpc` have no event loop to render a modal, so they get
//!   `None` and a block message that names the two ways out.
//!
//! Answering `AllowSession` records the tool name in a process-local set, so
//! "allow every `bash` for this session" costs one key press rather than one
//! per call. The set is deliberately not persisted: approving a whole class
//! of tool is a decision about the conversation, not about the project.

use std::collections::HashSet;
use std::sync::Arc;

use async_trait::async_trait;
use pi_agent_core::hooks::{BeforeToolCall, BeforeToolCallDecision};
use pi_protocol::ToolCall;

/// Permission profile applied to every tool call before it executes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PermissionMode {
    /// Read-only tools (`read`, `find`, `grep`, `ls`) pass through; every
    /// tool with filesystem / shell side effects needs approval.
    #[default]
    Default,
    /// Every tool call is allowed.
    Yolo,
}

impl PermissionMode {
    /// Parse the settings spelling. Unknown values resolve to
    /// [`PermissionMode::Default`] (a warning is logged by the caller).
    pub fn parse(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "yolo" | "always" | "allow-all" => PermissionMode::Yolo,
            // "default" + every other literal falls through. Rather than
            // refuse an unknown value, we treat it as "no escalation" so a
            // stale settings.json never opens a tool it shouldn't.
            _ => PermissionMode::Default,
        }
    }

    /// The spelling `settings.json` stores for this mode.
    pub fn as_str(self) -> &'static str {
        match self {
            PermissionMode::Default => "default",
            PermissionMode::Yolo => "yolo",
        }
    }
}

/// What the human decided when a [`PermissionBridge`] was asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionAnswer {
    /// Run this one call, ask again for the next one.
    AllowOnce,
    /// Run this call and every later call to the same tool without asking.
    AllowSession,
    /// Refuse. The tool never reaches the executor and the model is told why.
    Deny,
}

impl PermissionAnswer {
    /// Map a bridge's `Select` answer back to a decision.
    ///
    /// Anything that is not one of the three labels — including a cancelled
    /// dialog, which arrives as `None` and never gets here — is a denial.
    pub fn from_label(label: &str) -> Self {
        // The labels are display strings ("Allow once"), so the match is
        // case-insensitive rather than a literal comparison.
        match label.trim().to_ascii_lowercase().as_str() {
            l if l.eq_ignore_ascii_case(LABEL_ALLOW_ONCE) => PermissionAnswer::AllowOnce,
            l if l.eq_ignore_ascii_case(LABEL_ALLOW_SESSION) => PermissionAnswer::AllowSession,
            _ => PermissionAnswer::Deny,
        }
    }
}

/// `Select` option that runs the call and asks again next time.
pub const LABEL_ALLOW_ONCE: &str = "Allow once";
/// `Select` option that runs this and every later call to the same tool.
pub const LABEL_ALLOW_SESSION: &str = "Allow for this session";
/// `Select` option that refuses the call. Also the initial cursor.
pub const LABEL_DENY: &str = "Deny";

/// Index of [`LABEL_DENY`] in the prompt's option list, so the dialog opens
/// with the safe choice highlighted and a stray `Enter` refuses.
pub const DENY_CURSOR: usize = 2;

/// The `Select` options a bridge shows, in cursor order.
pub fn prompt_options() -> [&'static str; 3] {
    [LABEL_ALLOW_ONCE, LABEL_ALLOW_SESSION, LABEL_DENY]
}

/// Asks the human whether a gated tool call may run.
///
/// The trait is object-safe and `Send + Sync` because the gate is shared
/// across every agent task in the session while the bridge is driven by the
/// render loop's thread.
#[async_trait]
pub trait PermissionBridge: Send + Sync {
    /// Show `call` and wait for an answer.
    ///
    /// Implementations must never block the calling thread: the agent loop is
    /// awaiting this future, and in the TUI the user can only answer once the
    /// render loop is running again. Implementations that cannot ask (no
    /// render loop, channel closed) answer [`PermissionAnswer::Deny`].
    async fn confirm(&self, call: &ToolCall) -> PermissionAnswer;
}

/// Mutable state the gate needs behind its `Arc`, so `/permission` and the
/// bridge can be attached after the gate is constructed.
#[derive(Default)]
struct GateState {
    mode: parking_lot::Mutex<PermissionMode>,
    /// Tool names the user allowed for the rest of the session.
    session_allows: parking_lot::Mutex<HashSet<String>>,
    bridge: parking_lot::Mutex<Option<Arc<dyn PermissionBridge>>>,
}

/// `BeforeToolCall` implementation backed by a [`PermissionMode`] and an
/// optional [`PermissionBridge`].
///
/// Clone-friendly and cheap: every clone shares one [`GateState`], so the
/// gate handed to `AgentOptions::with_before_tool_call` and the one the
/// `/permission` command mutates are the same object.
#[derive(Clone, Default)]
pub struct PermissionGate {
    state: Arc<GateState>,
}

impl std::fmt::Debug for PermissionGate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PermissionGate")
            .field("mode", &self.mode())
            .field("bridge", &self.has_bridge())
            .field("session_allows", &self.session_allows())
            .finish()
    }
}

impl PermissionGate {
    /// Build a gate for `mode` with no way to ask the user.
    ///
    /// This is the headless shape (`--print`, `--rpc`): gated calls are
    /// refused with an explanation instead of a prompt.
    pub fn new(mode: PermissionMode) -> Self {
        Self {
            state: Arc::new(GateState {
                mode: parking_lot::Mutex::new(mode),
                ..GateState::default()
            }),
        }
    }

    /// Attach (or replace) the bridge the gate asks for approval.
    ///
    /// Called by the interactive driver once the render loop exists. Passing
    /// `None` puts the gate back into its headless behaviour.
    pub fn set_bridge(&self, bridge: Option<Arc<dyn PermissionBridge>>) {
        *self.state.bridge.lock() = bridge;
    }

    /// Whether a bridge is currently installed.
    pub fn has_bridge(&self) -> bool {
        self.state.bridge.lock().is_some()
    }

    /// Switch the mode at runtime (`/permission yolo` / `/permission default`).
    pub fn set_mode(&self, mode: PermissionMode) {
        *self.state.mode.lock() = mode;
    }

    /// Current mode.
    pub fn mode(&self) -> PermissionMode {
        *self.state.mode.lock()
    }

    /// Tool names currently allowed for the rest of the session.
    pub fn session_allows(&self) -> Vec<String> {
        let mut names: Vec<String> = self.state.session_allows.lock().iter().cloned().collect();
        names.sort();
        names
    }

    /// Forget every `AllowSession` grant.
    ///
    /// `/permission default` calls this so returning to the gated mode also
    /// returns to asking for each call.
    pub fn clear_session_allows(&self) {
        self.state.session_allows.lock().clear();
    }

    /// Wrap the gate in an `Arc<dyn BeforeToolCall>` so it can be passed to
    /// `AgentOptions::with_before_tool_call`.
    pub fn into_arc(self) -> Arc<dyn BeforeToolCall> {
        Arc::new(self)
    }
}

#[async_trait]
impl BeforeToolCall for PermissionGate {
    async fn before_tool_call(&self, call: &ToolCall) -> BeforeToolCallDecision {
        if self.mode() == PermissionMode::Yolo {
            return BeforeToolCallDecision::allow();
        }
        if !is_destructive(call.name.as_str()) {
            return BeforeToolCallDecision::allow();
        }
        if self
            .state
            .session_allows
            .lock()
            .contains(call.name.as_str())
        {
            return BeforeToolCallDecision::allow();
        }
        let bridge = self.state.bridge.lock().clone();
        let Some(bridge) = bridge else {
            return BeforeToolCallDecision::block(headless_refusal(call));
        };
        match bridge.confirm(call).await {
            PermissionAnswer::AllowOnce => BeforeToolCallDecision::allow(),
            PermissionAnswer::AllowSession => {
                self.state.session_allows.lock().insert(call.name.clone());
                BeforeToolCallDecision::allow()
            }
            PermissionAnswer::Deny => {
                BeforeToolCallDecision::block(format!("the user denied `{name}`", name = call.name))
            }
        }
    }
}

/// What the model is told when a gated call is refused because nothing can
/// ask the human.
///
/// The two escapes are named because the two headless modes are exactly the
/// two cases where the user has to choose up front.
fn headless_refusal(call: &ToolCall) -> String {
    format!(
        "tool `{name}` needs approval and this run cannot ask for one \
         (headless mode); rerun with `--yolo` or set `permission: \"yolo\"` \
         in settings.json",
        name = call.name
    )
}

/// Tools with filesystem / shell side effects.
///
/// Only tools whose execution changes state outside the model need explicit
/// approval. Read-only navigation / inspection tools (`read`, `find`, `grep`,
/// `ls`, and extension-declared equivalents) are not on it.
fn is_destructive(name: &str) -> bool {
    matches!(
        name,
        "write" | "edit" | "bash" | "powershell" | "delete" | "move" | "copy"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A bridge that replays a fixed script of answers, so each branch of
    /// `before_tool_call` is reachable without a terminal.
    struct ScriptedBridge {
        answers: parking_lot::Mutex<Vec<PermissionAnswer>>,
        seen: parking_lot::Mutex<Vec<String>>,
    }

    impl ScriptedBridge {
        fn new(answers: Vec<PermissionAnswer>) -> Arc<Self> {
            Arc::new(Self {
                answers: parking_lot::Mutex::new(answers),
                seen: parking_lot::Mutex::new(Vec::new()),
            })
        }

        fn asked(&self) -> Vec<String> {
            self.seen.lock().clone()
        }
    }

    #[async_trait]
    impl PermissionBridge for ScriptedBridge {
        async fn confirm(&self, call: &ToolCall) -> PermissionAnswer {
            self.seen.lock().push(call.name.clone());
            let mut answers = self.answers.lock();
            if answers.is_empty() {
                return PermissionAnswer::Deny;
            }
            answers.remove(0)
        }
    }

    fn call(name: &str) -> ToolCall {
        ToolCall {
            id: "call-1".into(),
            name: name.into(),
            arguments: json!({}),
        }
    }

    #[tokio::test]
    async fn default_mode_blocks_write_and_bash_without_a_bridge() {
        let gate = PermissionGate::new(PermissionMode::Default);
        for name in ["write", "edit", "bash", "powershell"] {
            let decision = gate.before_tool_call(&call(name)).await;
            assert!(decision.block, "{name} must be blocked under default mode");
            let reason = decision.reason.as_deref().unwrap_or("");
            assert!(
                reason.contains(name),
                "{name} block reason must name the tool: {decision:?}"
            );
            // The headless message has to name both escapes, otherwise the
            // model is told "no" with no route to "yes".
            assert!(reason.contains("--yolo"), "{name}: {reason}");
            assert!(reason.contains("headless"), "{name}: {reason}");
        }
    }

    #[tokio::test]
    async fn default_mode_lets_read_only_tools_through() {
        let gate = PermissionGate::new(PermissionMode::Default);
        for name in ["read", "find", "grep", "ls"] {
            let decision = gate.before_tool_call(&call(name)).await;
            assert!(
                !decision.block,
                "{name} must be allowed under default mode: {decision:?}"
            );
        }
    }

    #[tokio::test]
    async fn yolo_mode_allows_every_built_in() {
        let gate = PermissionGate::new(PermissionMode::Yolo);
        for name in ["write", "edit", "bash", "powershell", "read", "find"] {
            let decision = gate.before_tool_call(&call(name)).await;
            assert!(
                !decision.block,
                "{name} must be allowed under yolo: {decision:?}"
            );
        }
    }

    #[test]
    fn parse_accepts_the_known_modes_and_falls_back_to_default() {
        assert_eq!(PermissionMode::parse("yolo"), PermissionMode::Yolo);
        assert_eq!(PermissionMode::parse("YOLO"), PermissionMode::Yolo);
        assert_eq!(PermissionMode::parse("default"), PermissionMode::Default);
        // Unknown literals fall back to default rather than reject — a stale
        // settings.json never opens a tool it shouldn't.
        assert_eq!(
            PermissionMode::parse("something-newer"),
            PermissionMode::Default
        );
    }

    #[tokio::test]
    async fn set_mode_switches_between_default_and_yolo() {
        let gate = PermissionGate::new(PermissionMode::Default);
        assert!(gate.before_tool_call(&call("write")).await.block);
        gate.set_mode(PermissionMode::Yolo);
        assert!(!gate.before_tool_call(&call("write")).await.block);
        gate.set_mode(PermissionMode::Default);
        assert!(gate.before_tool_call(&call("write")).await.block);
    }

    #[tokio::test]
    async fn a_cloned_gate_shares_one_mode() {
        let gate = PermissionGate::new(PermissionMode::Default);
        let clone = gate.clone();
        clone.set_mode(PermissionMode::Yolo);
        assert_eq!(gate.mode(), PermissionMode::Yolo);
    }

    #[tokio::test]
    async fn allow_once_runs_the_call_and_asks_again() {
        let bridge = ScriptedBridge::new(vec![
            PermissionAnswer::AllowOnce,
            PermissionAnswer::AllowOnce,
        ]);
        let gate = PermissionGate::new(PermissionMode::Default);
        gate.set_bridge(Some(bridge.clone()));

        assert!(!gate.before_tool_call(&call("bash")).await.block);
        assert!(!gate.before_tool_call(&call("bash")).await.block);
        // Two approvals for two calls: `AllowSession` is the only answer
        // that suppresses the second prompt.
        assert_eq!(bridge.asked(), vec!["bash", "bash"]);
        assert!(gate.session_allows().is_empty());
    }

    #[tokio::test]
    async fn allow_session_stops_asking_for_the_same_tool() {
        let bridge =
            ScriptedBridge::new(vec![PermissionAnswer::AllowSession, PermissionAnswer::Deny]);
        let gate = PermissionGate::new(PermissionMode::Default);
        gate.set_bridge(Some(bridge.clone()));

        assert!(!gate.before_tool_call(&call("bash")).await.block);
        // Granted for the session: never asked again, even though the script
        // only had one answer left to give.
        assert!(!gate.before_tool_call(&call("bash")).await.block);
        assert_eq!(bridge.asked(), vec!["bash"]);
        assert_eq!(gate.session_allows(), vec!["bash".to_string()]);

        // The grant is per tool, not global.
        let decision = gate.before_tool_call(&call("write")).await;
        assert!(decision.block);
        assert_eq!(bridge.asked(), vec!["bash", "write"]);
    }

    #[tokio::test]
    async fn switching_back_to_default_forgets_the_session_grants() {
        let bridge = ScriptedBridge::new(vec![PermissionAnswer::AllowSession]);
        let gate = PermissionGate::new(PermissionMode::Default);
        gate.set_bridge(Some(bridge.clone()));
        assert!(!gate.before_tool_call(&call("edit")).await.block);
        assert_eq!(gate.session_allows(), vec!["edit".to_string()]);

        gate.set_mode(PermissionMode::Yolo);
        gate.set_mode(PermissionMode::Default);
        gate.clear_session_allows();

        // The script is exhausted, so a further question would be denied —
        // which proves the bridge was consulted again.
        let decision = gate.before_tool_call(&call("edit")).await;
        assert!(decision.block);
        assert_eq!(bridge.asked(), vec!["edit", "edit"]);
    }

    #[tokio::test]
    async fn deny_blocks_and_says_who_denied_it() {
        let bridge = ScriptedBridge::new(vec![PermissionAnswer::Deny]);
        let gate = PermissionGate::new(PermissionMode::Default);
        gate.set_bridge(Some(bridge));
        let decision = gate.before_tool_call(&call("write")).await;
        assert!(decision.block);
        let reason = decision.reason.as_deref().unwrap_or("");
        assert!(reason.contains("denied"), "{reason}");
        assert!(reason.contains("write"), "{reason}");
        // A refusal must not leave a grant behind.
        assert!(gate.session_allows().is_empty());
    }

    #[tokio::test]
    async fn yolo_never_consults_the_bridge() {
        let bridge = ScriptedBridge::new(Vec::new());
        let gate = PermissionGate::new(PermissionMode::Yolo);
        gate.set_bridge(Some(bridge.clone()));
        assert!(!gate.before_tool_call(&call("bash")).await.block);
        assert!(bridge.asked().is_empty());
    }

    #[test]
    fn labels_map_back_to_the_answers_and_anything_else_denies() {
        assert_eq!(
            PermissionAnswer::from_label(LABEL_ALLOW_ONCE),
            PermissionAnswer::AllowOnce
        );
        assert_eq!(
            PermissionAnswer::from_label(LABEL_ALLOW_SESSION),
            PermissionAnswer::AllowSession
        );
        assert_eq!(
            PermissionAnswer::from_label(LABEL_DENY),
            PermissionAnswer::Deny
        );
        // An unrecognised label is a refusal, not a silent approval.
        assert_eq!(
            PermissionAnswer::from_label("Allow Everything"),
            PermissionAnswer::Deny
        );
        assert_eq!(PermissionAnswer::from_label(""), PermissionAnswer::Deny);
    }

    #[test]
    fn the_dialog_opens_on_the_deny_row() {
        let options = prompt_options();
        assert_eq!(options[DENY_CURSOR], LABEL_DENY);
        // `set_select_cursor` clamps, so the cursor must be a real row.
        assert!(DENY_CURSOR < options.len());
    }

    #[test]
    fn modes_round_trip_through_their_settings_spelling() {
        for mode in [PermissionMode::Default, PermissionMode::Yolo] {
            assert_eq!(PermissionMode::parse(mode.as_str()), mode);
        }
    }
}
