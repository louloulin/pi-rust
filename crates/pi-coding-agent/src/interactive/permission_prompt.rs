//! Tool-permission prompts on real TUI dialogs.
//!
//! [`TuiPermissionBridge`] is the answering half of
//! [`crate::tool_permission::PermissionGate`]: when the agent asks to run a
//! gated tool, this sends a `Select` modal to the App and awaits the key
//! press that resolves it. It is the same channel the extension UI bridge
//! uses (`App::attach_ui_dialogs` takes both), so a permission prompt
//! renders on the same frame loop that draws the conversation.
//!
//! ## Why the gate starts closed
//!
//! The bridge carries a `ready` flag that mirrors the extension bridge's.
//! `run_interactive` only arms it once the render loop is about to start: a
//! tool call
//! can fire during extension `session_start`, before any frame is drawn, and
//! a modal queued at that moment would sit unanswered until the host gave
//! up. Unarmed means [`PermissionAnswer::Deny`] — the same answer a user
//! pressing `Esc` gives, which is the safe direction to fail.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use pi_protocol::{ToolCall, UiRequest, UiResponse};
use pi_tui::dialog::Dialog;
use tokio::sync::{mpsc, oneshot};

use crate::tool_permission::{prompt_options, PermissionAnswer, PermissionBridge, DENY_CURSOR};

/// Receiver half of the bridge — the App drains it every tick.
pub type TuiPermissionReceiver = mpsc::UnboundedReceiver<Dialog>;

/// Sender half: cheap to clone, and the piece the gate holds.
#[derive(Clone)]
pub struct TuiPermissionBridge {
    tx: mpsc::UnboundedSender<Dialog>,
    ready: Arc<AtomicBool>,
}

impl std::fmt::Debug for TuiPermissionBridge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TuiPermissionBridge")
            .field("armed", &self.is_armed())
            .field("closed", &self.tx.is_closed())
            .finish()
    }
}

impl TuiPermissionBridge {
    /// Create a bridge and the receiver its dialogs travel on.
    pub fn channel() -> (Self, TuiPermissionReceiver) {
        let (tx, rx) = mpsc::unbounded_channel();
        (
            Self {
                tx,
                ready: Arc::new(AtomicBool::new(false)),
            },
            rx,
        )
    }

    /// Allow prompts. Called by the interactive loop just before it starts
    /// pumping frames.
    pub fn arm(&self) {
        self.ready.store(true, Ordering::SeqCst);
    }

    /// Stop prompting. A turn still in flight when the loop exits gets a
    /// refusal instead of waiting for a modal nobody will draw.
    pub fn disarm(&self) {
        self.ready.store(false, Ordering::SeqCst);
    }

    /// Whether prompts are currently allowed.
    pub fn is_armed(&self) -> bool {
        self.ready.load(Ordering::SeqCst)
    }

    /// The `Select` request for `call`, exposed so the wording is testable
    /// without a terminal.
    pub fn request_for(call: &ToolCall) -> UiRequest {
        UiRequest::Select {
            title: format!("Allow `{}`?", call.name),
            options: prompt_options()
                .iter()
                .map(|option| (*option).to_string())
                .collect(),
        }
    }
}

#[async_trait]
impl PermissionBridge for TuiPermissionBridge {
    async fn confirm(&self, call: &ToolCall) -> PermissionAnswer {
        if !self.is_armed() {
            return PermissionAnswer::Deny;
        }
        let (tx, rx) = oneshot::channel();
        let mut dialog = Dialog::new(TuiPermissionBridge::request_for(call), tx);
        // Open on `Deny`: a stray `Enter` must refuse, never approve.
        dialog.set_select_cursor(DENY_CURSOR);
        if self.tx.send(dialog).is_err() {
            return PermissionAnswer::Deny;
        }
        match rx.await {
            // `Select` answers carry the chosen option's label. `None` is a
            // cancel (`Esc`) or a dialog the App refused to open because
            // another modal was already up — both mean "no".
            Ok(Some(UiResponse::Select { value })) => PermissionAnswer::from_label(&value),
            _ => PermissionAnswer::Deny,
        }
    }
}

/// Wrap `bridge` in the `Arc<dyn PermissionBridge>` the gate stores.
pub fn as_hook(bridge: TuiPermissionBridge) -> Arc<dyn PermissionBridge> {
    Arc::new(bridge)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tool_permission::{LABEL_ALLOW_ONCE, LABEL_ALLOW_SESSION, LABEL_DENY};
    use serde_json::json;
    use tokio::sync::mpsc::{self, UnboundedReceiver};

    fn call(name: &str) -> ToolCall {
        ToolCall {
            id: "call-1".into(),
            name: name.into(),
            arguments: json!({"command": "ls"}),
        }
    }

    /// Wait for the next dialog the bridge queues.
    async fn next_dialog(rx: &mut UnboundedReceiver<Dialog>) -> Dialog {
        loop {
            match rx.try_recv() {
                Ok(dialog) => return dialog,
                Err(mpsc::error::TryRecvError::Empty) => tokio::task::yield_now().await,
                Err(mpsc::error::TryRecvError::Disconnected) => panic!("bridge closed"),
            }
        }
    }

    /// Stand in for the render loop: drain the channel, answer the dialog,
    /// and hand the reply back the way `App::step_dialog` would.
    ///
    /// Yields until the dialog lands, because the asking task runs on its
    /// own — a bare `try_recv` would race it and fail spuriously.
    async fn answer_next(rx: &mut UnboundedReceiver<Dialog>, answer: Option<&str>) {
        let mut dialog = loop {
            match rx.try_recv() {
                Ok(dialog) => break dialog,
                Err(mpsc::error::TryRecvError::Empty) => tokio::task::yield_now().await,
                Err(mpsc::error::TryRecvError::Disconnected) => panic!("bridge closed"),
            }
        };
        let _ = match answer {
            Some(label) => dialog.resolve(Some(UiResponse::Select {
                value: label.to_string(),
            })),
            None => dialog.cancel(),
        };
    }

    #[tokio::test]
    async fn an_unarmed_bridge_refuses_without_queueing_anything() {
        let (bridge, mut rx) = TuiPermissionBridge::channel();
        assert_eq!(bridge.confirm(&call("bash")).await, PermissionAnswer::Deny);
        assert!(rx.try_recv().is_err(), "no dialog should have been sent");
    }

    #[tokio::test]
    async fn an_armed_bridge_asks_and_honours_allow_once() {
        let (bridge, mut rx) = TuiPermissionBridge::channel();
        bridge.arm();
        let hook = as_hook(bridge.clone());
        let ask = tokio::spawn(async move { hook.confirm(&call("write")).await });

        // The question is a `Select` with the three labels, opened on Deny.
        let dialog = next_dialog(&mut rx).await;
        assert_eq!(dialog.kind(), pi_tui::dialog::DialogKind::Select);
        assert_eq!(dialog.select_cursor(), DENY_CURSOR);
        let UiRequest::Select { options, .. } = dialog.request() else {
            panic!("expected a select request, got {:?}", dialog.request());
        };
        assert_eq!(
            options.as_slice(),
            [
                LABEL_ALLOW_ONCE.to_string(),
                LABEL_ALLOW_SESSION.to_string(),
                LABEL_DENY.to_string(),
            ]
        );

        let mut dialog = dialog;
        let _ = dialog.resolve(Some(UiResponse::Select {
            value: LABEL_ALLOW_ONCE.to_string(),
        }));
        assert_eq!(ask.await.expect("task joined"), PermissionAnswer::AllowOnce);
    }

    #[tokio::test]
    async fn cancelling_the_dialog_is_a_denial() {
        let (bridge, mut rx) = TuiPermissionBridge::channel();
        bridge.arm();
        let hook = as_hook(bridge.clone());
        let ask = tokio::spawn(async move { hook.confirm(&call("bash")).await });
        answer_next(&mut rx, None).await;
        assert_eq!(ask.await.expect("task joined"), PermissionAnswer::Deny);
    }

    #[tokio::test]
    async fn a_dropped_receiver_does_not_hang_the_caller() {
        let (bridge, rx) = TuiPermissionBridge::channel();
        bridge.arm();
        drop(rx);
        // The render loop is gone: the ask must fail fast to a refusal
        // instead of waiting on a modal nobody can answer.
        assert_eq!(bridge.confirm(&call("edit")).await, PermissionAnswer::Deny);
    }

    #[tokio::test]
    async fn disarming_mid_session_refuses_the_next_call() {
        let (bridge, mut rx) = TuiPermissionBridge::channel();
        bridge.arm();
        assert!(bridge.is_armed());
        bridge.disarm();
        assert!(!bridge.is_armed());
        assert_eq!(bridge.confirm(&call("bash")).await, PermissionAnswer::Deny);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn the_title_names_the_tool_under_approval() {
        let UiRequest::Select { title, .. } = TuiPermissionBridge::request_for(&call("powershell"))
        else {
            panic!("expected a select request");
        };
        assert!(title.contains("powershell"), "{title}");
    }
}
