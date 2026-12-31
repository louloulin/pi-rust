//! Extension UI over the RPC wire (upstream `rpc-mode.ts`
//! `createExtensionUIContext`).
//!
//! An RPC client is the UI. Every `ctx.ui.*` call an extension makes is
//! turned into one `extension_ui_request` line on stdout:
//!
//! * dialogs (`select` / `confirm` / `input` / `editor`) carry a fresh `id`
//!   and suspend the extension until the client answers with an
//!   `extension_ui_response` line naming the same `id`
//!   (`{value}` / `{confirmed}` / `{cancelled: true}`);
//! * `notify` / `setStatus` / `setWidget` / `setTitle` / `set_editor_text`
//!   are fire-and-forget;
//! * everything that needs a terminal (header / footer / custom editor /
//!   custom components / themes / working indicator) is a no-op, exactly
//!   like upstream.
//!
//! [`RpcExtensionUi`] implements the host's two UI ports
//! ([`UiHandler`] for dialogs and [`UiRegionHost`] for the region surface),
//! so nothing in the extension code knows it is talking to RPC. The server
//! only has to [`attach`](RpcExtensionUi::attach) an output channel once the
//! wire dialect is known, route responses to
//! [`resolve`](RpcExtensionUi::resolve), and [`close`](RpcExtensionUi::close)
//! it on shutdown so a dialog nobody can answer resolves with its default.
//!
//! Handler failures reach the client as `extension_error` lines through
//! [`RpcExtensionUi::emit_error`], which the server installs as the
//! extension runtime's error sink.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};

use async_trait::async_trait;
use parking_lot::Mutex;
use pi_extensions::{JsComponent, UiCustomOptions, UiHandler, UiRegionHost, UiWidgetPlacement};
use pi_protocol::{UiLevel, UiPromptKind};
use serde_json::{json, Map, Value};
use tokio::sync::{mpsc, oneshot};

use crate::extensions::lifecycle::UiPromptObserver;

/// Width a `setWidget` component is rendered at before its lines are sent.
///
/// Upstream only forwards `string[]` widgets, whose lines do not depend on
/// the width; 80 columns is the conventional terminal default for the rest.
pub const RPC_WIDGET_RENDER_WIDTH: u16 = 80;

/// The extension UI port of one RPC session.
///
/// Outgoing lines are plain JSON objects (`{"type":"extension_ui_request",…}`
/// or `{"type":"extension_error",…}`); the server decides how to frame them
/// for the session's dialect.
#[derive(Default)]
pub struct RpcExtensionUi {
    state: Mutex<State>,
    prompt_observer: Mutex<Option<Weak<dyn UiPromptObserver>>>,
    /// Handles given to `registerShortcut` calls. RPC mode has no keyboard,
    /// so a shortcut is accepted (upstream's runner records it too) and
    /// never fires.
    shortcut_handles: AtomicU64,
}

#[derive(Default)]
struct State {
    /// Where outgoing lines go. `None` before the server attached and after
    /// it closed.
    sink: Option<mpsc::UnboundedSender<Value>>,
    /// Fire-and-forget lines emitted before the server attached (e.g. a
    /// `setStatus` from a `session_start` handler), flushed on attach.
    backlog: Vec<Value>,
    /// Dialogs waiting for an `extension_ui_response`, keyed by request id.
    pending: HashMap<String, oneshot::Sender<Value>>,
    /// Set by [`RpcExtensionUi::close`]: nothing is buffered any more.
    closed: bool,
    /// Set by [`RpcExtensionUi::cancel_dialogs`]: nobody can answer.
    dialogs_refused: bool,
}

impl std::fmt::Debug for RpcExtensionUi {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let state = self.state.lock();
        f.debug_struct("RpcExtensionUi")
            .field("attached", &state.sink.is_some())
            .field("pending", &state.pending.len())
            .field("closed", &state.closed)
            .finish()
    }
}

impl RpcExtensionUi {
    /// A detached port. Dialogs answer their defaults until
    /// [`attach`](Self::attach) is called.
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Start sending lines to `sink`, flushing anything emitted before.
    pub fn attach(&self, sink: mpsc::UnboundedSender<Value>) {
        let mut state = self.state.lock();
        for line in state.backlog.drain(..) {
            let _ = sink.send(line);
        }
        state.closed = false;
        state.sink = Some(sink);
    }

    /// Stop sending and resolve every open dialog with its default
    /// (upstream resolves a dialog with its default on abort).
    pub fn close(&self) {
        let mut state = self.state.lock();
        state.closed = true;
        state.sink = None;
        state.backlog.clear();
        // Dropping the senders wakes every waiter with `RecvError`, which
        // the dialog methods map to their default answer.
        state.pending.clear();
    }

    /// stdin closed: resolve every open dialog with its default and refuse
    /// new ones, but keep sending fire-and-forget lines while the in-flight
    /// turn drains.
    pub fn cancel_dialogs(&self) {
        let mut state = self.state.lock();
        state.dialogs_refused = true;
        state.pending.clear();
    }

    /// Install the observer told about `ui_prompt_start` / `ui_prompt_end`.
    pub fn set_prompt_observer(&self, observer: Weak<dyn UiPromptObserver>) {
        *self.prompt_observer.lock() = Some(observer);
    }

    /// Route one `extension_ui_response` to the dialog waiting on its id.
    ///
    /// Returns `false` when no dialog is waiting on that id (already
    /// answered, timed out, or never asked) — upstream ignores those too.
    pub fn resolve(&self, response: &Value) -> bool {
        let Some(id) = response.get("id").and_then(Value::as_str) else {
            return false;
        };
        let Some(waiter) = self.state.lock().pending.remove(id) else {
            return false;
        };
        waiter.send(response.clone()).is_ok()
    }

    /// Number of dialogs waiting for an answer.
    pub fn pending_requests(&self) -> usize {
        self.state.lock().pending.len()
    }

    /// Report an extension failure (upstream `onError` →
    /// `{type:"extension_error", extensionPath, event, error}`).
    pub fn emit_error(&self, extension_path: &str, event: &str, error: &str) {
        self.send(json!({
            "type": "extension_error",
            "extensionPath": extension_path,
            "event": event,
            "error": error,
        }));
    }

    fn send(&self, line: Value) {
        let mut state = self.state.lock();
        if let Some(sink) = state.sink.as_ref() {
            let _ = sink.send(line);
        } else if !state.closed {
            state.backlog.push(line);
        }
    }

    /// Emit a fire-and-forget request.
    fn fire(&self, method: &str, fields: Map<String, Value>) {
        self.send(request_line(&new_request_id(), method, fields));
    }

    /// Emit a dialog request and wait for its response.
    ///
    /// `None` means nobody can answer (detached / closed) or the port was
    /// closed while waiting; callers map it to the dialog's default.
    async fn ask(&self, method: &str, fields: Map<String, Value>) -> Option<Value> {
        let id = new_request_id();
        let (tx, rx) = oneshot::channel();
        {
            let mut state = self.state.lock();
            if state.dialogs_refused {
                return None;
            }
            let sink = state.sink.clone()?;
            state.pending.insert(id.clone(), tx);
            if sink.send(request_line(&id, method, fields)).is_err() {
                state.pending.remove(&id);
                return None;
            }
        }
        rx.await.ok()
    }

    async fn bracket<T>(
        &self,
        kind: UiPromptKind,
        title: &str,
        dialog: impl std::future::Future<Output = T>,
    ) -> T {
        let observer = self.prompt_observer.lock().as_ref().and_then(Weak::upgrade);
        if let Some(observer) = observer.as_ref() {
            observer.prompt_started(kind, Some(title)).await;
        }
        let answer = dialog.await;
        if let Some(observer) = observer.as_ref() {
            observer.prompt_finished(kind, Some(title)).await;
        }
        answer
    }
}

fn new_request_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

fn request_line(id: &str, method: &str, fields: Map<String, Value>) -> Value {
    let mut line = Map::new();
    line.insert("type".into(), json!("extension_ui_request"));
    line.insert("id".into(), json!(id));
    line.insert("method".into(), json!(method));
    line.extend(fields);
    Value::Object(line)
}

fn fields(pairs: Vec<(&str, Value)>) -> Map<String, Value> {
    pairs
        .into_iter()
        // `undefined` fields are dropped by upstream's `JSON.stringify`.
        .filter(|(_, value)| !value.is_null())
        .map(|(key, value)| (key.to_string(), value))
        .collect()
}

fn is_cancelled(response: &Value) -> bool {
    response.get("cancelled").and_then(Value::as_bool) == Some(true)
}

/// `select` / `input` / `editor`: `{value}` → `Some`, anything else → `None`.
fn value_answer(response: Option<Value>) -> Option<String> {
    let response = response?;
    if is_cancelled(&response) {
        return None;
    }
    response
        .get("value")
        .and_then(Value::as_str)
        .map(str::to_string)
}

fn level_label(level: UiLevel) -> &'static str {
    match level {
        UiLevel::Warning => "warning",
        UiLevel::Error => "error",
        UiLevel::Info | UiLevel::Success => "info",
    }
}

#[async_trait]
impl UiHandler for RpcExtensionUi {
    async fn confirm(&self, title: &str, body: &str) -> bool {
        self.bracket(UiPromptKind::Confirm, title, async {
            let response = self
                .ask(
                    "confirm",
                    fields(vec![("title", json!(title)), ("message", json!(body))]),
                )
                .await;
            response.is_some_and(|response| {
                !is_cancelled(&response)
                    && response.get("confirmed").and_then(Value::as_bool) == Some(true)
            })
        })
        .await
    }

    async fn input(&self, title: &str, placeholder: Option<&str>) -> Option<String> {
        self.bracket(UiPromptKind::Input, title, async {
            value_answer(
                self.ask(
                    "input",
                    fields(vec![
                        ("title", json!(title)),
                        ("placeholder", json!(placeholder)),
                    ]),
                )
                .await,
            )
        })
        .await
    }

    async fn select(&self, title: &str, options: &[String]) -> Option<String> {
        self.bracket(UiPromptKind::Select, title, async {
            value_answer(
                self.ask(
                    "select",
                    fields(vec![("title", json!(title)), ("options", json!(options))]),
                )
                .await,
            )
        })
        .await
    }

    async fn notify(&self, message: &str, level: UiLevel) {
        self.fire(
            "notify",
            fields(vec![
                ("message", json!(message)),
                ("notifyType", json!(level_label(level))),
            ]),
        );
    }
}

#[async_trait]
impl UiRegionHost for RpcExtensionUi {
    async fn set_widget(
        &self,
        key: String,
        placement: UiWidgetPlacement,
        component: Option<JsComponent>,
    ) {
        // Upstream forwards `string[]` widgets only. The shim hands every
        // widget over as a component, so its lines are rendered once here;
        // a `string[]` widget renders to exactly its lines.
        let lines = match component {
            Some(component) => Some(component.render(RPC_WIDGET_RENDER_WIDTH).await.lines),
            None => None,
        };
        let placement = match placement {
            UiWidgetPlacement::Above => "aboveEditor",
            UiWidgetPlacement::Below => "belowEditor",
        };
        self.fire(
            "setWidget",
            fields(vec![
                ("widgetKey", json!(key)),
                ("widgetLines", json!(lines)),
                ("widgetPlacement", json!(placement)),
            ]),
        );
    }

    async fn set_header(&self, _component: Option<JsComponent>) {}

    async fn set_footer(&self, _component: Option<JsComponent>) {}

    async fn set_editor_component(&self, _component: Option<JsComponent>) {}

    async fn set_status(&self, key: String, text: Option<String>) {
        // `__`-prefixed keys are the host's transport for the working
        // indicator / hidden-thinking label / tool expansion setters, which
        // upstream's RPC mode ignores.
        if key.starts_with("__") {
            return;
        }
        self.fire(
            "setStatus",
            fields(vec![("statusKey", json!(key)), ("statusText", json!(text))]),
        );
    }

    async fn set_title(&self, title: String) {
        self.fire("setTitle", fields(vec![("title", json!(title))]));
    }

    async fn open_custom(&self, _session: u64, _component: JsComponent, _options: UiCustomOptions) {
    }

    async fn close_custom(&self, _session: u64, _result: Option<String>) {}

    async fn set_custom_visible(&self, _session: u64, _visible: bool) {}

    async fn set_theme(&self, _name: String) -> Result<(), String> {
        Err("Theme switching not supported in RPC mode".to_string())
    }

    async fn set_editor_text(&self, text: String) {
        self.fire("set_editor_text", fields(vec![("text", json!(text))]));
    }

    async fn paste_to_editor(&self, text: String) {
        // Upstream: "falls back to setEditorText".
        self.set_editor_text(text).await;
    }

    async fn editor(&self, title: String, prefill: Option<String>) -> Option<String> {
        self.bracket(UiPromptKind::Editor, &title, async {
            value_answer(
                self.ask(
                    "editor",
                    fields(vec![("title", json!(title)), ("prefill", json!(prefill))]),
                )
                .await,
            )
        })
        .await
    }

    fn supports_custom(&self) -> bool {
        false
    }

    fn register_shortcut(
        &self,
        _chord: String,
        _callback: String,
        _description: Option<String>,
        _extension_path: Option<String>,
    ) -> Result<u64, String> {
        Ok(self.shortcut_handles.fetch_add(1, Ordering::Relaxed) + 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn confirm_round_trips_through_the_wire() {
        let ui = RpcExtensionUi::new();
        let (tx, mut rx) = mpsc::unbounded_channel();
        ui.attach(tx);
        let asking = {
            let ui = ui.clone();
            tokio::spawn(async move { ui.confirm("Delete?", "really").await })
        };
        let request = rx.recv().await.expect("request line");
        assert_eq!(request["type"], "extension_ui_request");
        assert_eq!(request["method"], "confirm");
        assert_eq!(request["message"], "really");
        assert!(ui.resolve(&json!({
            "type": "extension_ui_response",
            "id": request["id"],
            "confirmed": true,
        })));
        assert!(asking.await.unwrap());
    }

    #[tokio::test]
    async fn close_resolves_open_dialogs_with_defaults() {
        let ui = RpcExtensionUi::new();
        let (tx, mut rx) = mpsc::unbounded_channel();
        ui.attach(tx);
        let asking = {
            let ui = ui.clone();
            tokio::spawn(async move { ui.select("Pick", &["a".into()]).await })
        };
        let _ = rx.recv().await.expect("request line");
        ui.close();
        assert_eq!(asking.await.unwrap(), None);
    }

    #[tokio::test]
    async fn fire_and_forget_lines_are_buffered_until_attach() {
        let ui = RpcExtensionUi::new();
        ui.notify("hello", UiLevel::Warning).await;
        assert!(!ui.confirm("no client", "yet").await);
        let (tx, mut rx) = mpsc::unbounded_channel();
        ui.attach(tx);
        let line = rx.recv().await.expect("flushed");
        assert_eq!(line["method"], "notify");
        assert_eq!(line["notifyType"], "warning");
    }
}
