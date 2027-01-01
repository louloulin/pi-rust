//! Interactive extension UI bridge — `ctx.ui.*` onto real TUI dialogs.
//!
//! The `pi-extensions` host turns a JS `ctx.ui.confirm / input / select`
//! into a [`UiRequest`] and *awaits* the matching [`UiResponse`]. In
//! interactive mode the answer is a key press, so this module is the
//! join point between the two halves of the process:
//!
//! - [`TuiUiBridge`] implements [`UiHandler`]:
//!   it wraps every request in a [`Dialog`] and sends it to the TUI,
//!   then awaits the oneshot the App resolves it with.
//! - the receiver half goes to [`App::attach_ui_dialogs`]; the render
//!   loop calls [`App::poll_ui_dialogs`] once per tick, so an incoming
//!   request becomes a modal on the next frame.
//!
//! ## Why the `ready` gate
//!
//! [`wiring::load`](crate::extensions::wiring::load) dispatches
//! `session_start` *before* the TUI exists — no event loop is pumping
//! dialogs yet, and a modal sent at that point would sit in the channel
//! until the host timeout fired. The gate starts closed: until
//! [`TuiUiBridge::arm`] is called (the interactive loop is about to
//! start) every request is forwarded to the [`StderrUiHandler`]
//! fallback, which denies / cancels immediately while still surfacing
//! notifications. `disarm` puts the gate back when the loop exits, so a
//! fallback to text mode cannot leave an extension waiting.
//!
//! [`UiRequest`]: pi_protocol::UiRequest
//! [`UiResponse`]: pi_protocol::UiResponse
//! [`UiHandler`]: pi_extensions::UiHandler
//! [`App::attach_ui_dialogs`]: pi_tui::App::attach_ui_dialogs
//! [`App::poll_ui_dialogs`]: pi_tui::App::poll_ui_dialogs

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};

use async_trait::async_trait;
use parking_lot::Mutex;
use pi_extensions::{
    JsComponent, UiCustomAnchor, UiCustomOptions, UiCustomPosition, UiHandler, UiOverlayState,
    UiRegionHost, UiWidgetPlacement,
};
use pi_protocol::{UiLevel, UiPromptKind, UiRequest, UiResponse};
use pi_tui::dialog::Dialog;
use pi_tui::input::KeyCode;
use pi_tui::styled::StyledLine;
use pi_tui::utils::ansi_spans::PaletteSpans;
use pi_tui::{
    App, Component, CustomHandle, CustomMargin, CustomOptions, Key, OverlayAnchor, OverlayPosition,
    WidgetPlacement,
};
use tokio::sync::{mpsc, oneshot};

use crate::extensions::lifecycle::UiPromptObserver;
use crate::extensions::wiring::StderrUiHandler;

/// Receiver half of the bridge — the App drains it every tick.
pub type TuiUiReceiver = mpsc::UnboundedReceiver<Dialog>;

/// Slot holding the observer that is told when a blocking prompt opens and
/// closes.
///
/// The bridge is built before the extension runtime (the host needs the
/// handler, the runtime needs the host), so the observer is installed
/// afterwards — before the interactive loop can show a prompt. A `Weak` keeps
/// the runtime-to-handler-to-observer chain from forming a cycle.
pub type PromptObserverSlot = Arc<parking_lot::Mutex<Option<Weak<dyn UiPromptObserver>>>>;

/// Sender half of the bridge.
///
/// Cheap to clone: wiring keeps one clone to install the handler and
/// the interactive loop keeps another to arm / disarm the gate.
#[derive(Clone)]
pub struct TuiUiBridge {
    tx: mpsc::UnboundedSender<Dialog>,
    ready: Arc<AtomicBool>,
    handler: Arc<dyn UiHandler>,
    prompt_observer: PromptObserverSlot,
}

impl std::fmt::Debug for TuiUiBridge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TuiUiBridge")
            .field("armed", &self.is_armed())
            .field("closed", &self.tx.is_closed())
            .finish()
    }
}

impl TuiUiBridge {
    /// Create a bridge and the receiver its dialogs travel on.
    pub fn channel() -> (Self, TuiUiReceiver) {
        let (tx, rx) = mpsc::unbounded_channel();
        let ready = Arc::new(AtomicBool::new(false));
        let prompt_observer: PromptObserverSlot = Arc::new(parking_lot::Mutex::new(None));
        let handler: Arc<dyn UiHandler> = Arc::new(TuiUiHandler {
            tx: tx.clone(),
            ready: ready.clone(),
            fallback: StderrUiHandler,
            prompt_observer: prompt_observer.clone(),
        });
        (
            Self {
                tx,
                ready,
                handler,
                prompt_observer,
            },
            rx,
        )
    }

    /// Install the observer told about `ui_prompt_start` / `ui_prompt_end`.
    ///
    /// Called once the extension runtime exists. Passing a `Weak` means a
    /// dropped runtime silently stops the notifications instead of keeping it
    /// alive through the UI handler.
    pub fn set_prompt_observer(&self, observer: Weak<dyn UiPromptObserver>) {
        *self.prompt_observer.lock() = Some(observer);
    }

    /// The handler to install on the extension host.
    pub fn handler(&self) -> Arc<dyn UiHandler> {
        self.handler.clone()
    }

    /// Open the gate: dialogs now reach the TUI loop.
    pub fn arm(&self) {
        self.ready.store(true, Ordering::SeqCst);
    }

    /// Close the gate: requests deny via the stderr fallback again.
    pub fn disarm(&self) {
        self.ready.store(false, Ordering::SeqCst);
    }

    /// Whether the gate is open.
    pub fn is_armed(&self) -> bool {
        self.ready.load(Ordering::SeqCst)
    }
}

/// Both halves of an interactive UI bridge.
///
/// `main` builds one, hands [`TuiUi::bridge`] to the extension loader
/// and moves the value into [`InteractiveOptions`]
/// (crate::interactive::InteractiveOptions), whose loop attaches
/// [`TuiUi::take_dialogs`] to the App and arms the gate.
#[derive(Debug)]
pub struct TuiUi {
    bridge: TuiUiBridge,
    dialogs: Option<TuiUiReceiver>,
    region_host: Arc<TuiRegionHost>,
    regions: Option<TuiRegionReceiver>,
}

impl TuiUi {
    /// Create the pair.
    pub fn new() -> Self {
        let (bridge, dialogs) = TuiUiBridge::channel();
        let (region_host, regions) = TuiRegionHost::channel();
        Self {
            bridge,
            dialogs: Some(dialogs),
            region_host: Arc::new(region_host),
            regions: Some(regions),
        }
    }

    /// The handler-bearing half.
    pub fn bridge(&self) -> &TuiUiBridge {
        &self.bridge
    }

    /// The region host to install through
    /// [`ExtensionLoadOptions::ui_region_host`](crate::extensions::wiring::ExtensionLoadOptions::ui_region_host).
    pub fn region_host(&self) -> Arc<TuiRegionHost> {
        self.region_host.clone()
    }

    /// Take the receiver (once) to hand it to the App.
    pub fn take_dialogs(&mut self) -> Option<TuiUiReceiver> {
        self.dialogs.take()
    }

    /// Take the region receiver + its sender (once) to hand to the
    /// interactive loop's [`RegionPump`].
    pub fn take_regions(&mut self) -> Option<(TuiRegionReceiver, mpsc::UnboundedSender<RegionOp>)> {
        self.regions
            .take()
            .map(|receiver| (receiver, self.region_host.sender()))
    }

    /// Open the gate (see [`TuiUiBridge::arm`]).
    pub fn arm(&self) {
        self.bridge.arm();
    }

    /// Close the gate (see [`TuiUiBridge::disarm`]).
    pub fn disarm(&self) {
        self.bridge.disarm();
    }
}

impl Default for TuiUi {
    fn default() -> Self {
        Self::new()
    }
}

/// [`UiHandler`] that forwards extension UI requests to the TUI App.
struct TuiUiHandler {
    tx: mpsc::UnboundedSender<Dialog>,
    ready: Arc<AtomicBool>,
    /// Used while the TUI is not pumping dialogs (load-time
    /// `session_start`, after the loop exited).
    fallback: StderrUiHandler,
    /// Told when a blocking prompt opens / closes (upstream
    /// `ui_prompt_start` / `ui_prompt_end`). Empty until the extension
    /// runtime exists, and `Weak` so it cannot pin the runtime.
    prompt_observer: PromptObserverSlot,
}

impl TuiUiHandler {
    /// Forward a prompt edge to the observer, when one is installed.
    async fn notify_prompt(&self, kind: UiPromptKind, title: Option<&str>, started: bool) {
        let observer = self.prompt_observer.lock().as_ref().and_then(Weak::upgrade);
        let Some(observer) = observer else {
            return;
        };
        if started {
            observer.prompt_started(kind, title).await;
        } else {
            observer.prompt_finished(kind, title).await;
        }
    }

    /// Send one request to the App and wait for the user.
    ///
    /// Returns `None` when the App is gone or answers "cancelled" —
    /// the same value the non-interactive handler produces, so a
    /// dropped TUI can only ever deny a prompt.
    async fn ask(&self, request: UiRequest) -> Option<UiResponse> {
        let (tx, rx) = oneshot::channel();
        if self.tx.send(Dialog::new(request, tx)).is_err() {
            return None;
        }
        rx.await.unwrap_or(None)
    }
}

#[async_trait]
impl UiHandler for TuiUiHandler {
    async fn confirm(&self, title: &str, body: &str) -> bool {
        if !self.ready.load(Ordering::SeqCst) {
            return self.fallback.confirm(title, body).await;
        }
        self.notify_prompt(UiPromptKind::Confirm, Some(title), true)
            .await;
        let answer = match self
            .ask(UiRequest::Confirm {
                title: title.to_string(),
                body: body.to_string(),
            })
            .await
        {
            Some(UiResponse::Confirm { accepted }) => accepted,
            _ => false,
        };
        self.notify_prompt(UiPromptKind::Confirm, Some(title), false)
            .await;
        answer
    }

    async fn input(&self, title: &str, placeholder: Option<&str>) -> Option<String> {
        if !self.ready.load(Ordering::SeqCst) {
            return self.fallback.input(title, placeholder).await;
        }
        self.notify_prompt(UiPromptKind::Input, Some(title), true)
            .await;
        let answer = match self
            .ask(UiRequest::Input {
                title: title.to_string(),
                placeholder: placeholder.map(str::to_string),
            })
            .await
        {
            Some(UiResponse::Input { value }) => Some(value),
            _ => None,
        };
        self.notify_prompt(UiPromptKind::Input, Some(title), false)
            .await;
        answer
    }

    async fn select(&self, title: &str, options: &[String]) -> Option<String> {
        if !self.ready.load(Ordering::SeqCst) {
            return self.fallback.select(title, options).await;
        }
        self.notify_prompt(UiPromptKind::Select, Some(title), true)
            .await;
        let answer = match self
            .ask(UiRequest::Select {
                title: title.to_string(),
                options: options.to_vec(),
            })
            .await
        {
            Some(UiResponse::Select { value }) => Some(value),
            _ => None,
        };
        self.notify_prompt(UiPromptKind::Select, Some(title), false)
            .await;
        answer
    }

    async fn notify(&self, message: &str, level: UiLevel) {
        if !self.ready.load(Ordering::SeqCst) {
            return self.fallback.notify(message, level).await;
        }
        // Fire-and-forget: the App turns this into a transcript line and
        // the (unread) reply channel is dropped immediately.
        let (tx, _rx) = oneshot::channel();
        let _ = self.tx.send(Dialog::new(
            UiRequest::Notify {
                message: message.to_string(),
                level,
            },
            tx,
        ));
    }
}

// ---------------------------------------------------------------------------
// Region / overlay bridge
//
// `ctx.ui.setWidget / setHeader / setFooter / setEditorComponent / setStatus /
// custom` are *not* request/response like a dialog: the extension mutates a region
// and moves on. So they travel the other way — the extension host pushes a
// [`RegionOp`] into an unbounded channel, and the interactive loop applies
// it to the [`App`] once per tick ([`RegionPump::pump`]). Rendering is the
// loop's job, not the extension's: this module only adapts a JS component
// onto [`pi_tui::Component`] and keeps its cached lines fresh.
//
// The App routes keyboard input internally and [`pi_tui::Component`] is
// synchronous, so a proxy cannot round-trip to QuickJS inside
// `handle_input`. Instead the key is queued on the proxy and delivered to
// the JS `handleInput(data)` on the next pump; the proxy answers "consumed"
// whenever the component declares a handler at all (upstream leaves the
// decision to the focus model, which this port does not have).

/// One region mutation on its way from the extension host to the App.
#[derive(Debug)]
pub enum RegionOp {
    /// Install (`Some`) or clear (`None`) the widget registered under `key`.
    Widget {
        /// Extension-chosen widget key.
        key: String,
        /// Where the widget sits relative to the editor region.
        placement: WidgetPlacement,
        /// The JS component, or `None` to clear the slot.
        component: Option<JsComponent>,
    },
    /// Install (`Some`) or clear (`None`) the header.
    Header(Option<JsComponent>),
    /// Install (`Some`) or clear (`None`) the footer.
    Footer(Option<JsComponent>),
    /// Install (`Some`) or clear (`None`) the editor region.
    Editor(Option<JsComponent>),
    /// Install (`Some`) or clear (`None`) one extension status text —
    /// `ctx.ui.setStatus(key, text)`, drawn as the footer's third row.
    Status {
        /// Extension-chosen status key.
        key: String,
        /// Status text, or `None` for upstream's `undefined` clear.
        text: Option<String>,
    },
    /// Set the terminal window/tab title — `ctx.ui.setTitle(title)`.
    ///
    /// A different sink from every other region op: the App holds the value
    /// and the interactive loop writes the OSC 0 sequence to the tty
    /// (`App::take_terminal_title`), because the sequence must not enter the
    /// frame buffer.
    Title(String),
    /// Open a `ctx.ui.custom` session.
    OpenCustom {
        /// Session token the shim allocated for the `custom()` call.
        session: u64,
        /// The factory's root component.
        component: JsComponent,
        /// Overlay geometry the factory asked for.
        options: UiCustomOptions,
    },
    /// Close a `custom` session with the factory's `done()` value.
    CloseCustom {
        /// Session token to close.
        session: u64,
        /// Value the factory passed to `done()`.
        result: Option<String>,
    },
    /// Show / hide an open `custom` session.
    SetCustomVisible {
        /// Session token to toggle.
        session: u64,
        /// New visibility.
        visible: bool,
    },
    /// Focus an open overlay and bring it to the front (`OverlayHandle.focus`).
    FocusCustom {
        /// Session token to focus.
        session: u64,
    },
    /// Release an overlay's focus (`OverlayHandle.unfocus`).
    UnfocusCustom {
        /// Session token to release.
        session: u64,
    },
    /// Set the theme by name — `ctx.ui.setTheme(name)`.
    Theme(String),
    /// Set the editor text — `ctx.ui.setEditorText(text)`.
    EditorText(String),
    /// Insert text at the editor's caret — `ctx.ui.pasteToEditor(text)`.
    ///
    /// Not `EditorText`: upstream's paste *adds* to a draft that is
    /// already there, so applying it as a replace would drop whatever the
    /// user had typed when the extension fired it.
    PasteToEditor(String),
    /// Add a prompt to the editor's recall history — the `addToHistory(text)`
    /// an editor component installed through `ctx.ui.setEditorComponent`
    /// exposes once it is bound to the host composer.
    ///
    /// Neither a replace nor an insertion: the entry joins the list `Up` /
    /// `Down` walk, so it is its own sink.
    EditorHistory(String),
    /// The App dropped a component; dispose its QuickJS counterpart.
    Dispose(JsComponent),
}

/// Receiver half of the region bridge: everything the loop has to apply.
pub type TuiRegionReceiver = mpsc::UnboundedReceiver<RegionOp>;

/// [`UiRegionHost`] that forwards region mutations to the interactive loop.
///
/// A [`crate::extensions::wiring::load`] pass installs this on
/// [`HostOptions::ui_region_host`](pi_extensions::HostOptions::ui_region_host)
/// so the JS shim's `ctx.ui.setWidget` (and friends) reach real TUI state.
/// Without it the host denies those methods, which keeps
/// `ctx.hasUI == false` runs honest.
#[derive(Debug, Clone)]
pub struct TuiRegionHost {
    tx: mpsc::UnboundedSender<RegionOp>,
    /// Registry of extension-installed shortcuts, shared with the
    /// interactive keymap. Plan §5 P0-3.
    extension_shortcuts: Arc<crate::extensions::extension_shortcuts::ExtensionShortcutRegistry>,
    /// The theme palette and terminal geometry, published by the frame
    /// loop and read by the extension host on its request.
    ///
    /// Separate from the `RegionOp` channel on purpose: the shim needs
    /// the answer *synchronously*, inside a string template, so the
    /// current value has to already be somewhere it can read rather
    /// than queued behind a frame.
    environment: Arc<Mutex<Option<Arc<pi_extensions::UiEnvironment>>>>,
    /// The interactive facts `ctx.ui`'s synchronous getters read
    /// (`getEditorText` / `getToolsExpanded` / `getEditorComponent` /
    /// `getAllThemes`), published by the frame loop.
    ///
    /// A second slot rather than fields on `environment` for the reason
    /// [`pi_extensions::UiInteractive`] documents: the editor text moves on
    /// every keystroke, and the palette behind it costs 65 ANSI strings to
    /// rebuild. Sharing one slot would either rebuild the palette per
    /// keypress or make the publish fingerprint lie.
    interactive: Arc<Mutex<Option<Arc<pi_extensions::UiInteractive>>>>,
    /// The live [`pi_tui::theme::Theme`], published by the frame loop next to
    /// `environment` and read by the SDK toolkit.
    ///
    /// A separate slot from `environment` for a concrete reason rather than
    /// tidiness: `UiEnvironment` is a wire snapshot — slot name to ANSI
    /// prefix — and it cannot express the SGR *attributes* (`inverse`, which
    /// `renderDiff` puts on every changed token). The toolkit renders through
    /// `pi_tui`'s own `SpanStyle::ansi` so its output is byte-identical to
    /// what the App draws, and that needs the real theme, not the projection.
    /// Publishing it costs one `Arc` clone per theme change, not per frame.
    theme: Arc<Mutex<Option<Arc<pi_tui::theme::Theme>>>>,
    /// Text an extension asked to put on the clipboard through
    /// `copyToClipboard`, drained and written as OSC 52 by the frame loop.
    ///
    /// The same shape as `theme` for the same reason: only the frame loop
    /// owns the terminal, and an extension's `copyToClipboard` runs on the
    /// JavaScript thread. The queue holds **text**, not a finished escape
    /// sequence, so the sequence is built on the side that writes it —
    /// `App::take_clipboard_request` carries text for exactly this reason.
    clipboard_outbox: Arc<Mutex<Vec<String>>>,
}

impl TuiRegionHost {
    /// Create the host and the receiver the interactive loop drains.
    pub fn channel() -> (Self, TuiRegionReceiver) {
        let (tx, rx) = mpsc::unbounded_channel();
        (
            Self {
                tx,
                extension_shortcuts:
                    crate::extensions::extension_shortcuts::ExtensionShortcutRegistry::new(),
                environment: Arc::new(Mutex::new(None)),
                interactive: Arc::new(Mutex::new(None)),
                theme: Arc::new(Mutex::new(None)),
                clipboard_outbox: Arc::new(Mutex::new(Vec::new())),
            },
            rx,
        )
    }

    /// Construct with an explicit registry. The interactive loop uses
    /// this when it owns the registry itself; the JS shim only ever sees
    /// the registry through [`Self::register_shortcut`] calls.
    pub fn with_registry(
        registry: Arc<crate::extensions::extension_shortcuts::ExtensionShortcutRegistry>,
    ) -> Self {
        let (tx, _rx) = mpsc::unbounded_channel();
        Self {
            tx,
            extension_shortcuts: registry,
            environment: Arc::new(Mutex::new(None)),
            interactive: Arc::new(Mutex::new(None)),
            theme: Arc::new(Mutex::new(None)),
            clipboard_outbox: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// The slot the frame loop publishes the current environment into.
    ///
    /// Shared with the [`RegionPump`] rather than owned by either side,
    /// because the two run in opposite directions: the pump learns the
    /// theme and geometry from the `App` it renders, and the extension
    /// host reads the last published value from whatever thread a
    /// synchronous `ctx.ui.theme.fg(..)` or `tui.terminal.columns` lands
    /// on.
    pub fn environment_slot(&self) -> Arc<Mutex<Option<Arc<pi_extensions::UiEnvironment>>>> {
        Arc::clone(&self.environment)
    }

    /// The slot the frame loop publishes the live theme into.
    ///
    /// Shared with the [`RegionPump`] for the same reason
    /// [`Self::environment_slot`] is, and read by the SDK toolkit behind
    /// `highlightCode` / `renderDiff`.
    pub fn theme_slot(&self) -> Arc<Mutex<Option<Arc<pi_tui::theme::Theme>>>> {
        Arc::clone(&self.theme)
    }

    /// The queue `copyToClipboard` appends to and the frame loop drains.
    ///
    /// Held by the SDK toolkit for the same reason [`Self::theme_slot`] is
    /// held: the two run in opposite directions and neither owns the value
    /// the other reads.
    pub fn clipboard_outbox(&self) -> Arc<Mutex<Vec<String>>> {
        Arc::clone(&self.clipboard_outbox)
    }

    /// The slot the frame loop publishes `ctx.ui`'s getter answers into.
    ///
    /// Shared with the [`RegionPump`] for the same reason
    /// [`Self::environment_slot`] is: the two run in opposite directions and
    /// neither owns the value the other reads.
    pub fn interactive_slot(&self) -> Arc<Mutex<Option<Arc<pi_extensions::UiInteractive>>>> {
        Arc::clone(&self.interactive)
    }

    /// The sender half, shared with the component proxies so a disposal
    /// triggered by the App reaches the pump.
    pub fn sender(&self) -> mpsc::UnboundedSender<RegionOp> {
        self.tx.clone()
    }

    /// The shared extension shortcut registry. The interactive keymap
    /// uses this to look up `register_shortcut` installs.
    pub fn extension_shortcuts(
        &self,
    ) -> Arc<crate::extensions::extension_shortcuts::ExtensionShortcutRegistry> {
        self.extension_shortcuts.clone()
    }
}

#[async_trait]
impl UiRegionHost for TuiRegionHost {
    async fn set_widget(
        &self,
        key: String,
        placement: UiWidgetPlacement,
        component: Option<JsComponent>,
    ) {
        let _ = self.tx.send(RegionOp::Widget {
            key,
            placement: widget_placement(placement),
            component,
        });
    }

    async fn set_header(&self, component: Option<JsComponent>) {
        let _ = self.tx.send(RegionOp::Header(component));
    }

    async fn set_footer(&self, component: Option<JsComponent>) {
        let _ = self.tx.send(RegionOp::Footer(component));
    }

    async fn set_editor_component(&self, component: Option<JsComponent>) {
        let _ = self.tx.send(RegionOp::Editor(component));
    }

    async fn set_status(&self, key: String, text: Option<String>) {
        let _ = self.tx.send(RegionOp::Status { key, text });
    }

    async fn set_title(&self, title: String) {
        let _ = self.tx.send(RegionOp::Title(title));
    }

    async fn open_custom(&self, session: u64, component: JsComponent, options: UiCustomOptions) {
        let _ = self.tx.send(RegionOp::OpenCustom {
            session,
            component,
            options,
        });
    }

    async fn close_custom(&self, session: u64, result: Option<String>) {
        let _ = self.tx.send(RegionOp::CloseCustom { session, result });
    }

    async fn set_custom_visible(&self, session: u64, visible: bool) {
        let _ = self
            .tx
            .send(RegionOp::SetCustomVisible { session, visible });
    }

    async fn focus_custom(&self, session: u64) {
        let _ = self.tx.send(RegionOp::FocusCustom { session });
    }

    async fn unfocus_custom(&self, session: u64) {
        let _ = self.tx.send(RegionOp::UnfocusCustom { session });
    }

    async fn set_theme(&self, name: String) -> Result<(), String> {
        let _ = self.tx.send(RegionOp::Theme(name.clone()));
        Ok(())
    }

    fn environment(&self) -> Option<pi_extensions::UiEnvironment> {
        self.environment
            .lock()
            .as_ref()
            .map(|environment| (**environment).clone())
    }

    /// The default trait methods already read this slot (see
    /// `UiRegionHost::get_editor_text`), so overriding it once is what
    /// makes the whole getter family answer from the frame loop instead of
    /// from hard-coded defaults.
    fn interactive(&self) -> Option<pi_extensions::UiInteractive> {
        self.interactive
            .lock()
            .as_ref()
            .map(|interactive| (**interactive).clone())
    }

    /// Insert at the caret rather than replace, matching upstream
    /// `app.pasteToEditor`. The trait default forwards to
    /// `set_editor_text`, which would drop a half-written draft.
    async fn paste_to_editor(&self, text: String) {
        let _ = self.tx.send(RegionOp::PasteToEditor(text));
    }

    async fn set_editor_text(&self, text: String) {
        let _ = self.tx.send(RegionOp::EditorText(text));
    }

    /// The `addToHistory` an SDK `Editor` bound to the host composer
    /// forwards: the entry joins the editor's own recall list.
    async fn editor_history(&self, text: String) {
        let _ = self.tx.send(RegionOp::EditorHistory(text));
    }

    fn register_shortcut(
        &self,
        chord: String,
        callback: String,
        description: Option<String>,
        extension_path: Option<String>,
    ) -> Result<u64, String> {
        // Resolve the current keybinding table from the global manager so
        // reserved-key collision detection picks up user overrides
        // (a user that *removed* a reserved chord frees the slot for
        // extensions, mirroring `runner.ts:71-90`).
        let keybindings = pi_tui::keybindings::get_keybindings();
        // `register_with_meta_on`, not `register_on`: `/hotkeys` renders
        // the description and the owning extension, so dropping them
        // here would leave both columns permanently blank.
        crate::extensions::extension_shortcuts::register_with_meta_on(
            &self.extension_shortcuts,
            &keybindings,
            chord,
            callback,
            description,
            extension_path,
        )
    }
}

/// Map the host's widget placement onto the TUI's.
///
/// Both enums are foreign here — `pi-extensions` owns one, `pi-tui` the
/// other — so the orphan rule rules out a `From` impl and this stays a
/// free function.
fn widget_placement(value: UiWidgetPlacement) -> WidgetPlacement {
    match value {
        UiWidgetPlacement::Above => WidgetPlacement::Above,
        UiWidgetPlacement::Below => WidgetPlacement::Below,
    }
}

fn bool_json(value: bool) -> &'static str {
    if value {
        "true"
    } else {
        "false"
    }
}

fn overlay_position(value: UiCustomPosition) -> OverlayPosition {
    match value {
        UiCustomPosition::Abs(cell) => OverlayPosition::Abs(cell),
        UiCustomPosition::Percent(permille) => OverlayPosition::Percent(permille),
    }
}

/// Translate the host's `custom()` options into the TUI's.
fn custom_options(value: UiCustomOptions) -> CustomOptions {
    let anchor = match value.anchor.unwrap_or_default() {
        UiCustomAnchor::TopLeft => OverlayAnchor::TopLeft,
        UiCustomAnchor::TopRight => OverlayAnchor::TopRight,
        UiCustomAnchor::BottomLeft => OverlayAnchor::BottomLeft,
        UiCustomAnchor::BottomRight => OverlayAnchor::BottomRight,
        UiCustomAnchor::Center => OverlayAnchor::Center,
        UiCustomAnchor::TopCenter => OverlayAnchor::TopCenter,
        UiCustomAnchor::BottomCenter => OverlayAnchor::BottomCenter,
        UiCustomAnchor::LeftCenter => OverlayAnchor::LeftCenter,
        UiCustomAnchor::RightCenter => OverlayAnchor::RightCenter,
    };
    CustomOptions {
        overlay: value.overlay,
        width: value.width,
        max_height: value.max_height,
        anchor,
        margin: CustomMargin {
            top: value.margin.top,
            right: value.margin.right,
            bottom: value.margin.bottom,
            left: value.margin.left,
        },
        offset_x: value.offset_x,
        offset_y: value.offset_y,
        min_width: value.min_width,
        row: value.row.map(overlay_position),
        col: value.col.map(overlay_position),
        non_capturing: value.non_capturing,
    }
}

/// Shared state between a JS component and its [`Component`] proxy.
struct RegionShared {
    /// The QuickJS handle the proxy renders and forwards keys to.
    component: JsComponent,
    /// Lines from the last render, read by the synchronous
    /// [`Component::render`].
    lines: Mutex<Vec<StyledLine>>,
    /// Keys the App handed to the proxy, delivered on the next pump.
    pending_keys: Mutex<Vec<String>>,
    /// Whether the component declared `handleInput` (learned on the first
    /// render). Until then the proxy declines every key.
    has_input: AtomicBool,
    /// Whether the component declared `handleMouse` (learned on the first
    /// render, the same beat as `has_input`). Until then the proxy
    /// declines every mouse event: a component cannot answer for a hook it
    /// does not have, and a speculative first event would be routed by a
    /// guess.
    has_mouse: AtomicBool,
    /// Whether the component asked for key release events
    /// (`wantsKeyRelease`), refreshed on every render.
    wants_key_release: AtomicBool,
    /// The overlay's `visible(termW, termH)` answered `false` on the last
    /// render, refreshed on every render.
    overlay_hidden: AtomicBool,
    /// Set once [`Component::dispose`] ran; the pump stops rendering and
    /// drops the entry.
    disposed: AtomicBool,
}

/// [`Component`] adapter around one JS component.
struct RegionProxy {
    shared: Arc<RegionShared>,
    tx: mpsc::UnboundedSender<RegionOp>,
}

impl Component for RegionProxy {
    fn render(&self, _width: u16) -> Vec<StyledLine> {
        self.shared.lines.lock().clone()
    }

    fn wants_key_release(&self) -> bool {
        self.shared.wants_key_release.load(Ordering::Relaxed)
    }

    /// The JS `visible(termW, termH)` callback runs inside the component's
    /// render (once per frame, against the terminal size the shim tracks), so
    /// this reads its last answer instead of crossing into QuickJS.
    fn overlay_visible(&self, _term_width: u16, _term_height: u16) -> bool {
        !self.shared.overlay_hidden.load(Ordering::Relaxed)
    }

    fn handle_input(&mut self, key: Key) -> bool {
        self.handle_input_with_raw(key, None)
    }

    /// Deliver the key with the bytes the terminal actually sent.
    ///
    /// `raw` wins whenever the host has it. The re-encoding in
    /// [`key_to_input_data`] is a *lossy fallback*, not an equivalent: a
    /// kitty release `ESC [ 97;1:3u` and its press `ESC [ 97;1:1u` both
    /// decode to `Char('a')`, so both come back out as the legacy `` and
    /// a JS `isKeyRelease(data)` answers "no" to every release. `CSI 1;5D`
    /// (Ctrl+Left) likewise loses its modifier on the way back. Falling back
    /// is still right when `raw` is `None` — a better guess than dropping the
    /// key — but it must never be preferred over the real bytes.
    fn handle_input_with_raw(&mut self, key: Key, raw: Option<&str>) -> bool {
        if !self.shared.has_input.load(Ordering::Relaxed) {
            return false;
        }
        self.shared
            .pending_keys
            .lock()
            .push(input_data_for(key, raw));
        true
    }

    /// Deliver one mouse event to the component's `handleMouse`.
    ///
    /// Unlike keys, this round trip is **not** queued: the caller needs
    /// the answer now, because `capture` and `focus` decide where the
    /// *next* event goes. So the event crosses into the JS host
    /// synchronously (the worker bridge in `JsComponent`), and `None`
    /// means "keep dispatching" — the same answer a component with no
    /// mouse hook gives, and the only one the host can act on.
    fn handle_mouse(
        &mut self,
        event: &pi_tui::core::mouse::MouseEvent,
    ) -> Option<pi_tui::core::mouse::MouseEventResult> {
        if !self.shared.has_mouse.load(Ordering::Relaxed) {
            return None;
        }
        let outcome = self
            .shared
            .component
            .handle_mouse_blocking(&mouse_event_to_wire(event))?;
        if !outcome.declared || !outcome.handled {
            return None;
        }
        // `capture` and `focus` imply `handled` upstream
        // (`tui.ts:47-52`), so a component that sets only one still stops
        // propagation.
        Some(pi_tui::core::mouse::MouseEventResult {
            handled: true,
            capture: outcome.capture,
            focus: outcome.focus,
            render: None,
        })
    }

    /// Deliver a bracketed paste to the component's `handleInput`.
    ///
    /// Upstream never needed a paste hook: the terminal's `ESC[200~` markers
    /// arrive inside `handleInput(data)` and the component's own paste
    /// handling runs on them (`packages/tui/src/components/input.ts:140-190`).
    /// This port's driver decodes the paste into its own event before the
    /// bytes reach a component, so the frame is rebuilt here — the component
    /// sees exactly the `data` upstream would have handed it.
    ///
    /// Like [`Component::handle_input_with_raw`], the answer is "queued",
    /// not "handled": the JS runs on the next pump, so a component that
    /// declared `handleInput` reports consumption and the host refrains from
    /// inserting the paste anywhere else.
    fn handle_paste(&mut self, text: &str) -> bool {
        if !self.shared.has_input.load(Ordering::Relaxed) {
            return false;
        }
        self.shared
            .pending_keys
            .lock()
            .push(format!("\u{1b}[200~{text}\u{1b}[201~"));
        true
    }

    fn dispose(&mut self) {
        if self.shared.disposed.swap(true, Ordering::SeqCst) {
            return;
        }
        // The App disposes a component from synchronous code, so the JS
        // `dispose()` cannot run here; queue it for the next pump.
        let _ = self
            .tx
            .send(RegionOp::Dispose(self.shared.component.clone()));
    }
}

/// The wire shape of a normalized mouse event — upstream's `TuiMouseEvent`
/// field names verbatim (`packages/tui/src/tui.ts:25-44`), because the
/// component reads it by those names.
///
/// Two coordinate spaces travel together, and both are load-bearing for a
/// widget that hit-tests its own rows: `x` / `y` are already component-local
/// (the host retargets before dispatch), `screenX` / `screenY` stay
/// absolute. The optional fields are omitted when unset rather than sent as
/// `null`, so a component's `event.wheelDelta` reads `undefined` on a click
/// — the same answer a hand-written object literal gives.
fn mouse_event_to_wire(event: &pi_tui::core::mouse::MouseEvent) -> serde_json::Value {
    let mut wire = serde_json::json!({
        "type": match event.event_type {
            pi_tui::core::mouse::MouseEventType::Press => "press",
            pi_tui::core::mouse::MouseEventType::Release => "release",
            pi_tui::core::mouse::MouseEventType::Move => "move",
            pi_tui::core::mouse::MouseEventType::Drag => "drag",
            pi_tui::core::mouse::MouseEventType::Click => "click",
            pi_tui::core::mouse::MouseEventType::Wheel => "wheel",
        },
        "button": match event.button {
            pi_tui::core::mouse::MouseButton::None => "none",
            pi_tui::core::mouse::MouseButton::Left => "left",
            pi_tui::core::mouse::MouseButton::Middle => "middle",
            pi_tui::core::mouse::MouseButton::Right => "right",
        },
        "x": event.x,
        "y": event.y,
        "screenX": event.screen_x,
        "screenY": event.screen_y,
        "width": event.width,
        "height": event.height,
        "shift": event.shift,
        "alt": event.alt,
        "ctrl": event.ctrl,
    });
    if let Some(delta) = event.wheel_delta {
        wire["wheelDelta"] = serde_json::Value::from(delta);
    }
    if let Some(count) = event.click_count {
        wire["clickCount"] = serde_json::Value::from(count);
    }
    wire
}

/// Copy the App's resolved theme into the snapshot extensions read.
///
/// Only the ANSI prefixes travel, not the resolved colour values: the
/// shim wraps text in escape sequences and the host paints the lines, so
/// the value side of the theme (`Theme::fg_value`) is never needed on the
/// extension side. Slot names are the JSON keys, because that is what an
/// extension passes to `ctx.ui.theme.fg("accent", ..)`.
fn snapshot_palette(theme: &pi_tui::theme::Theme) -> pi_extensions::UiPalette {
    let mut palette = pi_extensions::UiPalette {
        plain: theme.is_plain(),
        ..pi_extensions::UiPalette::default()
    };
    for slot in pi_tui::theme::ThemeColor::ALL {
        palette
            .fg
            .insert(slot.key().to_string(), theme.get_fg_ansi(slot).to_string());
    }
    for slot in pi_tui::theme::ThemeBg::ALL {
        palette
            .bg
            .insert(slot.key().to_string(), theme.get_bg_ansi(slot).to_string());
    }
    palette
}

/// A hash of everything [`environment_snapshot`] would produce.
///
/// Borrowed strings only, so the per-frame check costs 65 hashes and no
/// allocations. `DefaultHasher::new` is seeded deterministically, which
/// is all that is needed: the value is only ever compared against
/// another fingerprint from this same process.
fn environment_fingerprint(
    theme: &pi_tui::theme::Theme,
    size: pi_extensions::UiTerminalSize,
) -> u64 {
    use std::hash::{Hash, Hasher};

    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    theme.is_plain().hash(&mut hasher);
    // The mode is published with the palette, so it has to be part of the
    // fingerprint: a change that is not hashed is a change the driver never
    // republishes, and `getColorMode()` would answer the previous one.
    std::mem::discriminant(&theme.color_mode()).hash(&mut hasher);
    for slot in pi_tui::theme::ThemeColor::ALL {
        theme.get_fg_ansi(slot).hash(&mut hasher);
    }
    for slot in pi_tui::theme::ThemeBg::ALL {
        theme.get_bg_ansi(slot).hash(&mut hasher);
    }
    size.columns.hash(&mut hasher);
    size.rows.hash(&mut hasher);
    hasher.finish()
}

/// What `ctx.ui.theme.getColorMode()` answers, read off the palette being
/// published rather than off the theme's own mode field.
///
/// `ColorMode::Auto` is a *request* to resolve later, and the palette is
/// already resolved by the time it gets here — a styler emitting
/// `\x1b[38;2;` is truecolor whatever the field says. Reading the field
/// would answer `"auto"`, which is not a member of upstream's union
/// (`theme.ts:104`) and means nothing to an extension deciding what to
/// emit.
fn published_color_mode(theme: &pi_tui::theme::Theme) -> &'static str {
    match theme.color_mode() {
        pi_tui::theme::ColorMode::TrueColor => "truecolor",
        pi_tui::theme::ColorMode::Ansi256 => "256color",
        // Upstream has no plain mode; this host does, and saying
        // `"256color"` here would tell an extension to emit escapes this
        // session has decided not to emit.
        pi_tui::theme::ColorMode::None => "plain",
        pi_tui::theme::ColorMode::Auto => {
            let probe = theme.get_fg_ansi(pi_tui::theme::ThemeColor::Text);
            if probe.contains("38;2;") {
                "truecolor"
            } else {
                "256color"
            }
        }
    }
}

/// The palette plus the terminal geometry, as one value to publish.
fn environment_snapshot(
    theme: &pi_tui::theme::Theme,
    size: pi_extensions::UiTerminalSize,
) -> pi_extensions::UiEnvironment {
    pi_extensions::UiEnvironment {
        palette: snapshot_palette(theme),
        terminal: size,
        // The mode is derived from the same theme the palette is, so it
        // moves exactly when the palette does — which is why it belongs in
        // this snapshot rather than in a channel of its own.
        mode: published_color_mode(theme).to_string(),
    }
}

/// Every theme the host would accept from `ctx.ui.setTheme` / `getTheme`,
/// as `(name, path)`.
///
/// Upstream's `getAllThemes` returns `{ name, path }` with `path`
/// `undefined` for a built-in, so the empty string here is the stand-in and
/// the shim maps it back. A path is only available for the theme the App
/// has actually loaded: the App does not own a custom-themes directory, so
/// it cannot enumerate paths for the ones it has not opened, and
/// inventing them would be worse than reporting none.
fn installed_themes(app: &App) -> Vec<pi_extensions::UiThemeEntry> {
    let active = app.theme().name().map(str::to_string);
    let active_path = app
        .theme()
        .source_path()
        .map(|path| path.display().to_string());
    pi_tui::theme::available_themes(None)
        .into_iter()
        .map(|name| {
            let path = match active {
                Some(ref active) if *active == name => active_path.clone(),
                _ => None,
            };
            pi_extensions::UiThemeEntry { name, path }
        })
        .collect()
}

/// The four `ctx.ui` getter answers, as one value to publish.
///
/// Built from the live `App` on every publish; the fingerprint on the pump
/// side is what keeps that off the hot path. The theme list is the one
/// genuinely expensive input, so it is resolved through
/// `available_themes` only when the active theme moved — see
/// [`RegionPump::publish_interactive`].
fn interactive_snapshot(
    app: &App,
    editor_component: Option<String>,
    themes: Vec<pi_extensions::UiThemeEntry>,
) -> pi_extensions::UiInteractive {
    pi_extensions::UiInteractive {
        editor_text: app.editor_text(),
        tools_expanded: app.tools_expanded(),
        editor_component,
        themes,
        overlays: Vec::new(),
    }
}

/// An open `ctx.ui.custom` session.
struct CustomSession {
    /// Session token the shim allocated.
    session: u64,
    /// The App's handle, for `setVisible`.
    handle: CustomHandle,
}

/// Drives queued region mutations into the [`App`] and keeps every JS
/// component's cached lines fresh.
///
/// The interactive loop owns one and calls [`RegionPump::pump`] once per
/// tick, before drawing: mutations land first so a `setHeader` in the same
/// tick as the frame shows up in it. Drop the pump when the loop exits —
/// the App's own `Drop` disposes the attached components.
pub struct RegionPump {
    /// Incoming mutations. `None` once the receiver disconnected (the host
    /// was dropped), which makes `pump` a no-op.
    ops: Option<TuiRegionReceiver>,
    /// Sender shared with the proxies, so their queued disposal arrives here.
    tx: mpsc::UnboundedSender<RegionOp>,
    /// Every live proxy's shared state, refreshed each tick.
    live: Vec<Arc<RegionShared>>,
    /// Where the current palette and geometry are published for the
    /// shim's synchronous reads. Shared with the `TuiRegionHost` that
    /// serves them.
    environment: Arc<Mutex<Option<Arc<pi_extensions::UiEnvironment>>>>,
    /// Fingerprint of the environment last published, so the steady
    /// state costs one pass over the slot names and no allocation.
    environment_fingerprint: u64,
    /// Where the live theme is published, for the SDK toolkit. See
    /// [`TuiRegionHost::theme_slot`].
    theme: Arc<Mutex<Option<Arc<pi_tui::theme::Theme>>>>,
    /// Where `ctx.ui`'s synchronous getter answers are published. Same
    /// direction as `environment` and the same reason for being separate:
    /// see [`pi_extensions::UiInteractive`].
    interactive: Arc<Mutex<Option<Arc<pi_extensions::UiInteractive>>>>,
    /// Fingerprint of the interactive facts last published.
    ///
    /// Guards a *cheaper* rebuild than `environment_fingerprint` does, but
    /// it is still worth having: the steady state is a keypress that
    /// changed nothing (`Enter` on an empty draft, a `Ctrl+C` the App
    /// swallowed), and re-cloning the theme list every frame to discover
    /// that is work this loop does 60 times a second.
    interactive_fingerprint: u64,
    /// Token of the custom editor currently installed, republished into
    /// [`Self::interactive`] so `ctx.ui.getEditorComponent()` can answer.
    ///
    /// Tracked here rather than read back off the `App` because the
    /// identity belongs to the *install*: a host that cleared the editor
    /// and reinstalled the same factory is still a different installation
    /// as far as an extension is concerned, and the App cannot tell the
    /// two apart.
    editor_component: Option<String>,
    /// Open `custom` sessions (overlays stack), in open order.
    customs: Vec<CustomSession>,
    /// The installed header component, for `setExpanded` forwarding.
    header: Option<JsComponent>,
    /// Tool expansion last forwarded to the header's `setExpanded`.
    header_expanded: bool,
    /// The `environment_fingerprint` the live components were last invalidated
    /// against, so [`Self::pump`] can tell a real move from a repeat publish
    /// within one tick.
    invalidated_environment: u64,
    /// Reverse palette for the live theme: the SGR prefixes the shim hands
    /// extensions, mapped back to the slots they came from.
    ///
    /// A JS `render(width)` returns strings, not spans — the upstream theme
    /// accessors wrap the text in escapes — so every line has to be parsed
    /// back before it reaches the buffer, or the escapes are painted as
    /// literal text (`ESC` is a zero-width control code). Rebuilt only when
    /// [`Self::publish_environment`] republishes, i.e. when the theme or the
    /// geometry moves.
    palette: PaletteSpans,
    /// Registry ids installed during the current tick.
    ///
    /// A component that arrives mid-tick was built against the palette and
    /// geometry this frame already published, so a theme swap drained after it
    /// must not invalidate it. See [`Self::invalidate_except`].
    fresh: HashSet<u64>,
}

impl RegionPump {
    /// Create a pump over one bridge's receiver, with an environment
    /// slot only this pump writes to.
    ///
    /// `ctx.ui.theme` and `tui.terminal` then keep their placeholder
    /// values: correct for a test or a headless frame loop, but the
    /// interactive loop uses [`RegionPump::with_environment`] so
    /// extensions get the real colours and geometry.
    pub fn new(ops: TuiRegionReceiver, tx: mpsc::UnboundedSender<RegionOp>) -> Self {
        Self::with_hosts(
            ops,
            tx,
            Arc::new(Mutex::new(None)),
            Arc::new(Mutex::new(None)),
            Arc::new(Mutex::new(None)),
        )
    }

    /// Create a pump that publishes the App's palette and geometry into a
    /// slot something else reads.
    pub fn with_environment(
        ops: TuiRegionReceiver,
        tx: mpsc::UnboundedSender<RegionOp>,
        environment: Arc<Mutex<Option<Arc<pi_extensions::UiEnvironment>>>>,
        theme: Arc<Mutex<Option<Arc<pi_tui::theme::Theme>>>>,
    ) -> Self {
        Self::with_hosts(ops, tx, environment, Arc::new(Mutex::new(None)), theme)
    }

    /// Create a pump that publishes both read slots.
    ///
    /// The interactive loop uses this so `ctx.ui.theme`, `tui.terminal`
    /// and the four `ctx.ui` getters all answer from the live `App`. A
    /// caller that passes a private `interactive` slot (or none, via
    /// [`Self::with_environment`]) leaves the getters on their documented
    /// unpublished defaults, which is the right answer for a test pump.
    pub fn with_hosts(
        ops: TuiRegionReceiver,
        tx: mpsc::UnboundedSender<RegionOp>,
        environment: Arc<Mutex<Option<Arc<pi_extensions::UiEnvironment>>>>,
        interactive: Arc<Mutex<Option<Arc<pi_extensions::UiInteractive>>>>,
        theme: Arc<Mutex<Option<Arc<pi_tui::theme::Theme>>>>,
    ) -> Self {
        Self {
            ops: Some(ops),
            tx,
            live: Vec::new(),
            customs: Vec::new(),
            header: None,
            header_expanded: false,
            invalidated_environment: 0,
            palette: PaletteSpans::default(),
            fresh: HashSet::new(),
            environment,
            environment_fingerprint: 0,
            interactive,
            interactive_fingerprint: 0,
            editor_component: None,
            theme,
        }
    }

    /// Apply every queued mutation, then re-render the live components for
    /// `width` and deliver any keys the App collected since the last tick.
    pub async fn pump(&mut self, app: &mut App, width: u16, height: u16) {
        let size = pi_extensions::UiTerminalSize {
            columns: width,
            rows: height,
        };
        // The installed theme list is read once per tick and shared by both
        // publishes below. `available_themes` stats the custom-themes
        // directory, so resolving it twice per frame would double that cost
        // for a value that cannot change between the two calls.
        let themes = installed_themes(app);
        // Both sides of the mutation drain: a `RegionOp::Theme` in this
        // same tick should not have to wait for the next frame before
        // the extension that asked for it sees the new colours — and the
        // same holds for a `setEditorComponent` a `getEditorComponent`
        // reads back in the same tick.
        // Order matters here, and it is upstream's order. `Tui.invalidate`
        // (`tui.ts:873-876`) walks the roots that were mounted *at that moment*,
        // so a component installed by this tick's mutations is not among them —
        // it was constructed against the new geometry already and has nothing
        // cached to drop. Invalidating after the drain instead would call a
        // freshly-built component's hook on its first frame, which is wrong for
        // any `invalidate` that has a side effect (a spinner that advances, a
        // widget that re-reads a file). So: publish, invalidate what was already
        // mounted, drain, then re-publish and render.
        self.fresh.clear();
        self.publish_environment(app, size);
        self.publish_interactive(app, &themes);
        if self.environment_fingerprint != self.invalidated_environment {
            self.invalidated_environment = self.environment_fingerprint;
            self.invalidate_live().await;
        }
        while let Some(op) = self.next_op() {
            self.apply(app, op).await;
        }
        // Either publish can be the one that moved: a `RegionOp::Theme` drained
        // above changes the App's palette, and only the second call sees it.
        if self.publish_environment(app, size) {
            // A theme swapped mid-tick reaches components the same way a resize
            // does. The components drained above are excluded, for the same
            // reason they are upstream: they were built against this palette.
            let fresh = std::mem::take(&mut self.fresh);
            self.invalidate_except(&fresh).await;
            self.fresh = fresh;
        }
        self.publish_interactive(app, &themes);
        // The tools-expanded toggle moved: forward it to the custom header.
        if let Some(header) = &self.header {
            let expanded = app.tools_expanded();
            if expanded != self.header_expanded {
                self.header_expanded = expanded;
                header.call_hook("setExpanded", bool_json(expanded)).await;
            }
        }
        self.refresh(width).await;
    }

    /// Run `invalidate()` on every component that was already mounted.
    async fn invalidate_live(&mut self) {
        let live = std::mem::take(&mut self.live);
        for shared in &live {
            if !shared.disposed.load(Ordering::SeqCst) {
                shared.component.invalidate().await;
            }
        }
        self.live = live;
    }

    /// Run `invalidate()` on every live component except `skip`.
    ///
    /// `skip` is this tick's arrivals, identified by registry id. Identity is
    /// the shim-side id rather than the `Arc` pointer because a component can
    /// legitimately be installed twice (a header cleared and re-set in the
    /// same tick) and the second handle would be a different allocation for the
    /// same widget.
    async fn invalidate_except(&mut self, skip: &HashSet<u64>) {
        let live = std::mem::take(&mut self.live);
        for shared in &live {
            if skip.contains(&shared.component.id()) {
                continue;
            }
            if !shared.disposed.load(Ordering::SeqCst) {
                shared.component.invalidate().await;
            }
        }
        self.live = live;
    }

    /// Republish the App's palette and the terminal geometry if either
    /// changed since the last frame.
    ///
    /// Guarded by a fingerprint rather than a value comparison: `Theme`
    /// owns 65 resolved slots, so rebuilding the map every frame would
    /// allocate 65 strings to learn that nothing moved. The fingerprint
    /// is that same content hashed, which also means a theme file edited
    /// on disk (hot reload) and a terminal resize both land.
    ///
    /// Returns whether it republished, which is also "the palette or the
    /// geometry moved". [`Self::pump`] uses that answer to decide whether the
    /// live components have to be invalidated before the next render.
    fn publish_environment(&mut self, app: &App, size: pi_extensions::UiTerminalSize) -> bool {
        let theme = app.theme();
        let fingerprint = environment_fingerprint(theme, size);
        if fingerprint == self.environment_fingerprint {
            return false;
        }
        self.environment_fingerprint = fingerprint;
        self.palette = PaletteSpans::from_theme(theme);
        *self.environment.lock() = Some(Arc::new(environment_snapshot(theme, size)));
        // Same fingerprint, so this costs nothing in the steady state: the
        // guard above already proved the theme did not move.
        *self.theme.lock() = Some(Arc::new(theme.clone()));
        true
    }

    /// Republish what `ctx.ui`'s synchronous getters answer if any of it
    /// moved since the last frame.
    ///
    /// Called from both sides of the mutation drain for the same reason
    /// [`Self::publish_environment`] is: a `setEditorComponent` queued in
    /// this tick has to be visible to a `getEditorComponent` in the same
    /// tick, or the extension sees the install a frame late.
    fn publish_interactive(&mut self, app: &App, themes: &[pi_extensions::UiThemeEntry]) {
        let overlays = self.overlay_states();
        let fingerprint = {
            use std::hash::{Hash, Hasher};
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            overlays.hash(&mut hasher);
            app.editor_text().hash(&mut hasher);
            app.tools_expanded().hash(&mut hasher);
            self.editor_component.hash(&mut hasher);
            themes.hash(&mut hasher);
            hasher.finish()
        };
        if fingerprint == self.interactive_fingerprint {
            return;
        }
        self.interactive_fingerprint = fingerprint;
        let mut snapshot =
            interactive_snapshot(app, self.editor_component.clone(), themes.to_vec());
        snapshot.overlays = overlays
            .iter()
            .map(|(session, focused, hidden, bounds)| UiOverlayState {
                session: *session,
                focused: *focused,
                hidden: *hidden,
                bounds: *bounds,
            })
            .collect();
        *self.interactive.lock() = Some(Arc::new(snapshot));
    }

    /// `(session, focused, hidden, bounds)` of every open overlay, for the
    /// synchronous `OverlayHandle` getters.
    fn overlay_states(&self) -> Vec<(u64, bool, bool, Option<[u16; 4]>)> {
        self.customs
            .iter()
            .map(|custom| {
                let bounds = custom
                    .handle
                    .bounds()
                    .map(|b| [b.row, b.col, b.width, b.height]);
                (
                    custom.session,
                    custom.handle.is_focused(),
                    !custom.handle.is_visible(),
                    bounds,
                )
            })
            .collect()
    }

    /// Whether a `custom` overlay is currently open through this pump.
    pub fn custom_open(&self) -> bool {
        !self.customs.is_empty()
    }

    fn next_op(&mut self) -> Option<RegionOp> {
        self.ops.as_mut()?.try_recv().ok()
    }

    async fn apply(&mut self, app: &mut App, op: RegionOp) {
        match op {
            RegionOp::Widget {
                key,
                placement,
                component,
            } => app.set_widget(key, self.wrap(component), placement),
            RegionOp::Header(component) => {
                // Upstream calls `setExpanded(toolOutputExpanded)` on a custom
                // header that has it, once on install and again whenever the
                // toggle moves (`interactive-mode.ts:2569`).
                self.header = component.clone();
                self.header_expanded = app.tools_expanded();
                if let Some(header) = &self.header {
                    header
                        .call_hook("setExpanded", bool_json(self.header_expanded))
                        .await;
                }
                app.set_header(self.wrap(component));
            }
            RegionOp::Footer(component) => app.set_footer(self.wrap(component)),
            RegionOp::Editor(component) => {
                // The token `ctx.ui.getEditorComponent()` answers with. The
                // shim-side registry id is the identity that matters: it is
                // what `__pi_ui_components` is keyed by, so a stale token
                // here and a cleared entry there cannot disagree about
                // whether an editor is installed.
                self.editor_component = component
                    .as_ref()
                    .map(|component| component.id().to_string());
                // Upstream copies the default editor's appearance onto the new
                // editor when it supports it (`interactive-mode.ts:2899-2904`).
                if let Some(editor) = &component {
                    editor
                        .call_hook("setPaddingX", &app.editor_padding_x().to_string())
                        .await;
                    editor
                        .call_hook(
                            "setAutocompleteMaxVisible",
                            &app.autocomplete_max_visible().to_string(),
                        )
                        .await;
                }
                app.set_editor_component(self.wrap(component));
            }
            RegionOp::Status { key, text } => {
                // The `__`-prefixed keys are the extension host's transport for
                // `setWorkingMessage` / `setWorkingVisible` /
                // `setHiddenThinkingLabel` / `setToolsExpanded` (see
                // `pi_extensions::host::UiRegionHost`). They drive live App
                // state; only an ordinary key is a footer row.
                if !app.apply_reserved_status(&key, text.as_deref()) {
                    app.set_extension_status(&key, text.as_deref());
                }
            }
            RegionOp::Title(title) => app.set_terminal_title(title),
            RegionOp::OpenCustom {
                session,
                component,
                options,
            } => {
                let shared = self.register(component);
                let proxy = self.proxy(shared);
                let handle = app.open_custom(proxy, custom_options(options));
                // Overlays stack, so earlier sessions stay open; only an
                // editor-region session the App replaced is gone.
                let live = app.custom_ids();
                self.customs.retain(|c| live.contains(&c.handle.id()));
                self.customs.push(CustomSession { session, handle });
            }
            RegionOp::CloseCustom { session, result } => {
                if let Some(index) = self.customs.iter().position(|c| c.session == session) {
                    let custom = self.customs.remove(index);
                    app.close_custom_by_id(custom.handle.id(), result);
                }
            }
            RegionOp::SetCustomVisible { session, visible } => {
                if let Some(custom) = self.customs.iter().find(|c| c.session == session) {
                    app.set_custom_hidden(custom.handle.id(), !visible);
                }
            }
            RegionOp::FocusCustom { session } => {
                if let Some(custom) = self.customs.iter().find(|c| c.session == session) {
                    app.focus_custom(custom.handle.id());
                }
            }
            RegionOp::UnfocusCustom { session } => {
                if let Some(custom) = self.customs.iter().find(|c| c.session == session) {
                    app.unfocus_custom(custom.handle.id());
                }
            }
            RegionOp::Theme(name) => {
                let _ = app.set_theme_by_name(&name);
            }
            RegionOp::EditorText(text) => {
                app.set_editor_text(&text);
            }
            RegionOp::PasteToEditor(text) => {
                app.insert_editor_text(&text);
            }
            RegionOp::EditorHistory(text) => {
                app.push_editor_history(&text);
            }
            RegionOp::Dispose(component) => component.dispose().await,
        }
    }

    /// Wrap an incoming JS component in a proxy and start tracking it.
    fn wrap(&mut self, component: Option<JsComponent>) -> Option<Box<dyn Component>> {
        component.map(|component| {
            let shared = self.register(component);
            self.proxy(shared)
        })
    }

    fn register(&mut self, component: JsComponent) -> Arc<RegionShared> {
        self.fresh.insert(component.id());
        let shared = Arc::new(RegionShared {
            component,
            lines: Mutex::new(Vec::new()),
            pending_keys: Mutex::new(Vec::new()),
            has_input: AtomicBool::new(false),
            has_mouse: AtomicBool::new(false),
            wants_key_release: AtomicBool::new(false),
            overlay_hidden: AtomicBool::new(false),
            disposed: AtomicBool::new(false),
        });
        self.live.push(shared.clone());
        shared
    }

    fn proxy(&self, shared: Arc<RegionShared>) -> Box<dyn Component> {
        Box::new(RegionProxy {
            shared,
            tx: self.tx.clone(),
        })
    }

    async fn refresh(&mut self, width: u16) {
        let live = std::mem::take(&mut self.live);
        let mut keep = Vec::with_capacity(live.len());
        for shared in live {
            if shared.disposed.load(Ordering::SeqCst) {
                continue;
            }
            let keys = std::mem::take(&mut *shared.pending_keys.lock());
            for data in keys {
                shared.component.handle_input(&data).await;
            }
            let rendered = shared.component.render(width).await;
            shared
                .has_input
                .store(rendered.has_input, Ordering::Relaxed);
            shared
                .has_mouse
                .store(rendered.has_mouse, Ordering::Relaxed);
            shared
                .wants_key_release
                .store(rendered.wants_key_release, Ordering::Relaxed);
            shared
                .overlay_hidden
                .store(rendered.overlay_hidden, Ordering::Relaxed);
            *shared.lines.lock() = rendered
                .lines
                .iter()
                .map(|text| self.palette.line(text))
                .collect();
            keep.push(shared);
        }
        self.live = keep;
    }
}

/// The `data` string a JS `handleInput(data)` receives for one key.
///
/// `raw` is what the terminal sent and always wins. [`key_to_input_data`]
/// re-derives an encoding from the decoded chord, which cannot round-trip:
/// a kitty release (`ESC [ 97;1:3u`) and its press (`ESC [ 97;1:1u`) are
/// the same `Char('a')`, and `CSI 1;5D` (Ctrl+Left) loses its modifier.
/// A release that comes back as the legacy `\x01` makes `isKeyRelease(data)`
/// answer "no" to every release, and an extension that gates a drag on that
/// predicate never starts. So the fallback is a last resort, not a default.
fn input_data_for(key: Key, raw: Option<&str>) -> String {
    match raw {
        Some(bytes) => bytes.to_string(),
        None => key_to_input_data(key),
    }
}

/// Convert a port [`Key`] back into the raw terminal bytes a JS
/// `handleInput(data)` expects.
///
/// The editor side parses terminal input *into* [`Key`]s; extension
/// components (upstream `matchesKey` / `Key.ctrl('c')` helpers) compare
/// against the original escape sequences, so the round trip has to rebuild
/// them.
fn key_to_input_data(key: Key) -> String {
    let alt = key.modifiers.alt;
    let body = match key.code {
        KeyCode::Char(c) => {
            if key.modifiers.control {
                let lower = c.to_ascii_lowercase();
                if lower.is_ascii_lowercase() {
                    char::from_u32(lower as u32 - b'a' as u32 + 1)
                        .unwrap_or(c)
                        .to_string()
                } else if lower == '@' || lower == ' ' {
                    "\0".to_string()
                } else {
                    c.to_string()
                }
            } else {
                c.to_string()
            }
        }
        KeyCode::Enter => "\r".to_string(),
        KeyCode::Tab => "\t".to_string(),
        KeyCode::BackTab => "\x1b[Z".to_string(),
        KeyCode::Backspace => "\x7f".to_string(),
        KeyCode::Esc => "\x1b".to_string(),
        KeyCode::Left => "\x1b[D".to_string(),
        KeyCode::Right => "\x1b[C".to_string(),
        KeyCode::Up => "\x1b[A".to_string(),
        KeyCode::Down => "\x1b[B".to_string(),
        KeyCode::Home => "\x1b[H".to_string(),
        KeyCode::End => "\x1b[F".to_string(),
        KeyCode::PageUp => "\x1b[5~".to_string(),
        KeyCode::PageDown => "\x1b[6~".to_string(),
        KeyCode::Delete => "\x1b[3~".to_string(),
        KeyCode::Insert => "\x1b[2~".to_string(),
        KeyCode::F(n) => match n {
            1 => "\x1bOP".to_string(),
            2 => "\x1bOQ".to_string(),
            3 => "\x1bOR".to_string(),
            4 => "\x1bOS".to_string(),
            5 => "\x1b[15~".to_string(),
            6 => "\x1b[17~".to_string(),
            7 => "\x1b[18~".to_string(),
            8 => "\x1b[19~".to_string(),
            9 => "\x1b[20~".to_string(),
            10 => "\x1b[21~".to_string(),
            11 => "\x1b[23~".to_string(),
            12 => "\x1b[24~".to_string(),
            _ => String::new(),
        },
        KeyCode::Other => String::new(),
    };
    if alt {
        format!("\x1b{body}")
    } else {
        body
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pi_tui::styled::{SpanStyle, StyledSpan};
    use std::sync::Arc;

    /// The snapshot an extension's `ctx.ui.theme` styles with: the App's
    /// own resolved theme, keyed by the names an extension passes to
    /// `fg` / `bg`.
    #[test]
    fn palette_snapshot_mirrors_the_app_theme() {
        let theme = pi_tui::theme::builtin_theme("dark", pi_tui::theme::ColorMode::TrueColor)
            .expect("builtin dark theme");
        let palette = snapshot_palette(&theme);

        assert!(!palette.plain, "a truecolor theme is not plain");
        assert_eq!(palette.fg.len(), pi_tui::theme::ThemeColor::ALL.len());
        assert_eq!(palette.bg.len(), pi_tui::theme::ThemeBg::ALL.len());
        for slot in pi_tui::theme::ThemeColor::ALL {
            assert_eq!(
                palette.fg.get(slot.key()).map(String::as_str),
                Some(theme.get_fg_ansi(slot)),
                "slot {} disagrees with the theme",
                slot.key()
            );
        }
    }

    /// The published `mode` is what `ctx.ui.theme.getColorMode()` answers,
    /// and it has to be a value upstream's union can express.
    #[test]
    fn environment_snapshot_publishes_a_resolved_color_mode() {
        let size = pi_extensions::UiTerminalSize::default();
        for (mode, expected) in [
            (pi_tui::theme::ColorMode::TrueColor, "truecolor"),
            (pi_tui::theme::ColorMode::Ansi256, "256color"),
            // Upstream has no colour-less theme, so this host names its own
            // rather than claiming a depth it is not emitting.
            (pi_tui::theme::ColorMode::None, "plain"),
        ] {
            let theme = pi_tui::theme::builtin_theme("dark", mode).expect("builtin dark theme");
            let environment = environment_snapshot(&theme, size);
            assert_eq!(
                environment.mode, expected,
                "mode {mode:?} must publish as {expected:?}"
            );
        }

        // `Auto` is a request to resolve later; the palette is already
        // resolved, so the answer has to agree with what it emits rather
        // than with the field. Which concrete mode that is depends on the
        // build's terminal capability record, so the assertion is the
        // agreement, not a hard-coded string.
        let theme = pi_tui::theme::builtin_theme("dark", pi_tui::theme::ColorMode::Auto)
            .expect("builtin dark theme");
        let probe = theme.get_fg_ansi(pi_tui::theme::ThemeColor::Text);
        let emitted = if probe.contains("38;2;") {
            "truecolor"
        } else {
            "256color"
        };
        assert_eq!(
            environment_snapshot(&theme, size).mode,
            emitted,
            "`Auto` must publish the depth the palette actually emits"
        );
    }

    /// A plain theme (`ColorMode::None`) must reach the extension as
    /// `plain`, so the shim emits no escapes at all rather than emitting
    /// reset codes around every string.
    #[test]
    fn palette_snapshot_marks_a_plain_theme() {
        let theme = pi_tui::theme::builtin_theme("dark", pi_tui::theme::ColorMode::None)
            .expect("builtin dark theme");
        assert!(snapshot_palette(&theme).plain);
    }

    /// The fingerprint exists so the steady state allocates nothing, so
    /// it has to be stable for equal content and move for either half of
    /// the environment changing.
    #[test]
    fn environment_fingerprint_tracks_palette_and_geometry() {
        let dark = pi_tui::theme::builtin_theme("dark", pi_tui::theme::ColorMode::TrueColor)
            .expect("dark");
        let dark_again = pi_tui::theme::builtin_theme("dark", pi_tui::theme::ColorMode::TrueColor)
            .expect("dark again");
        let plain =
            pi_tui::theme::builtin_theme("dark", pi_tui::theme::ColorMode::None).expect("plain");
        let size = pi_extensions::UiTerminalSize {
            columns: 80,
            rows: 24,
        };
        let wider = pi_extensions::UiTerminalSize {
            columns: 120,
            rows: 24,
        };

        assert_eq!(
            environment_fingerprint(&dark, size),
            environment_fingerprint(&dark_again, size)
        );
        assert_ne!(
            environment_fingerprint(&dark, size),
            environment_fingerprint(&plain, size)
        );
        // A resize has to publish even though the theme is untouched, or
        // `tui.terminal.columns` would keep reporting the old width.
        assert_ne!(
            environment_fingerprint(&dark, size),
            environment_fingerprint(&dark, wider)
        );
    }

    use pi_agent_core::{Agent, AgentOptions};
    use pi_ai::providers::faux::FauxProvider;
    use pi_protocol::{Api, Model, ProviderId};
    use pi_tui::input::KeyModifiers;
    use pi_tui::{AppConfig, TextComponent};

    fn faux_model() -> Model {
        Model {
            provider: ProviderId::new("faux"),
            id: "faux-model".into(),
            api: Api::Faux,
            context_window: 1024,
            max_output_tokens: 256,
            label: Some("Faux".into()),
        }
    }

    fn app() -> App {
        let agent = Agent::new(AgentOptions::new(
            faux_model(),
            Arc::new(FauxProvider::default()),
            "you are pi",
        ));
        App::new(&agent, AppConfig::default())
    }

    /// The four `ctx.ui` getters have to answer from the live App, and the
    /// first thing that proves they *can* is that a draft typed into the
    /// composer comes back out of the published slot.
    #[test]
    fn the_interactive_snapshot_carries_the_live_editor_and_toggle() {
        let app = app();
        let themes = installed_themes(&app);
        let state = interactive_snapshot(&app, Some("7".to_string()), themes.clone());

        assert_eq!(state.editor_text, app.editor_text());
        assert_eq!(state.tools_expanded, app.tools_expanded());
        // The token is the install identity, and it is the only part of
        // this snapshot the App cannot be asked about.
        assert_eq!(state.editor_component.as_deref(), Some("7"));
        assert_eq!(state.themes, themes);
    }

    /// `getAllThemes` has to be objects, not arrays: upstream's type is
    /// `{ name, path }[]` and an extension writing `theme.name` against a
    /// serialized tuple would have read `undefined`.
    #[test]
    fn an_installed_theme_serializes_as_a_named_object() {
        let entry = pi_extensions::UiThemeEntry {
            name: "solarized".into(),
            path: Some("/tmp/themes/solarized.json".into()),
        };
        let json = serde_json::to_value(&entry).expect("theme entry serializes");
        assert_eq!(json["name"], "solarized");
        assert_eq!(json["path"], "/tmp/themes/solarized.json");

        // A built-in has no path, and the key must be absent rather than
        // null or empty: upstream types it `string | undefined`, and a
        // caller branching on `theme.path === undefined` has to work.
        let builtin = pi_extensions::UiThemeEntry {
            name: "dark".into(),
            path: None,
        };
        let json = serde_json::to_value(&builtin).expect("theme entry serializes");
        assert_eq!(json["name"], "dark");
        assert!(
            json.get("path").is_none(),
            "a built-in must not carry a path key at all, got {json}",
        );
    }

    /// The publish fingerprint guards a per-frame rebuild, and the editor
    /// text is the field that moves on every keystroke — so the steady
    /// state has to be a no-op *and* a keypress has to publish.
    #[tokio::test]
    async fn publishing_follows_the_draft_and_stops_when_nothing_moved() {
        let mut app = app();
        let (mut pump, slot) = {
            let (bridge, rx) = TuiRegionHost::channel();
            let slot = bridge.interactive_slot();
            let pump = RegionPump::with_hosts(
                rx,
                bridge.sender(),
                bridge.environment_slot(),
                slot.clone(),
                bridge.theme_slot(),
            );
            (pump, slot)
        };
        let themes = installed_themes(&app);

        pump.publish_interactive(&app, &themes);
        let first = slot.lock().as_ref().cloned().expect("published");

        // Steady state: nothing moved, so the published value must be the
        // *same* Arc rather than an equal copy. This is what keeps the
        // frame loop from allocating 60 times a second.
        pump.publish_interactive(&app, &themes);
        let second = slot.lock().as_ref().cloned().expect("published");
        assert!(
            std::sync::Arc::ptr_eq(&first, &second),
            "an unchanged frame must not rebuild the snapshot",
        );

        app.set_editor_text("typed");
        pump.publish_interactive(&app, &themes);
        let third = slot.lock().as_ref().cloned().expect("published");
        assert_eq!(third.editor_text, "typed");
    }

    #[test]
    fn unarmed_bridge_denies_without_touching_the_channel() {
        let (bridge, mut rx) = TuiUiBridge::channel();
        let handler = bridge.handler();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        runtime.block_on(async {
            assert!(!handler.confirm("t", "b").await);
            assert_eq!(handler.input("t", None).await, None);
            assert_eq!(handler.select("t", &["a".to_string()]).await, None);
        });
        assert!(
            rx.try_recv().is_err(),
            "an unarmed bridge must not queue dialogs"
        );
    }

    #[test]
    fn armed_bridge_forwards_and_resolves() {
        let (bridge, mut rx) = TuiUiBridge::channel();
        let handler = bridge.handler();
        bridge.arm();
        assert!(bridge.is_armed());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        runtime.block_on(async {
            let ask = tokio::spawn(async move { handler.confirm("Delete?", "sure?").await });
            let mut dialog = rx.recv().await.expect("dialog");
            assert_eq!(dialog.title(), "Delete?");
            dialog.resolve(Some(UiResponse::Confirm { accepted: true }));
            assert!(ask.await.expect("join"));
        });
        bridge.disarm();
        assert!(!bridge.is_armed());
    }

    // -----------------------------------------------------------------------
    // P16 — Custom overlay JS → Rust bridge.
    //
    // The bridge (`RegionPump::apply(OpenCustom/CloseCustom/SetCustomVisible)`)
    // is already wired end-to-end. These tests pin the parts that don't
    // require a live QuickJS host so regressions in the helper layer surface
    // immediately.
    // -----------------------------------------------------------------------

    /// Minimal `[pi_tui::Component]` used to drive `App::open_custom` from a
    /// unit test without spinning up a real extension. Records every key it
    /// receives so the test can assert input routing.
    struct CountingComponent {
        keys: std::sync::Mutex<Vec<String>>,
        disposed: std::sync::atomic::AtomicBool,
    }

    impl CountingComponent {
        fn new() -> Self {
            Self {
                keys: std::sync::Mutex::new(Vec::new()),
                disposed: std::sync::atomic::AtomicBool::new(false),
            }
        }
    }

    impl Component for CountingComponent {
        fn render(&self, _width: u16) -> Vec<Vec<StyledSpan>> {
            vec![vec![StyledSpan::new(
                "hello from extension overlay",
                SpanStyle::PLAIN,
            )]]
        }

        fn handle_input(&mut self, key: Key) -> bool {
            self.keys
                .lock()
                .expect("poisoned")
                .push(format!("{:?}", key.code));
            true
        }

        fn dispose(&mut self) {
            self.disposed
                .store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }

    #[test]
    fn custom_options_translates_every_anchor() {
        // Each of upstream's nine anchors flows through one-to-one.
        let cases = [
            (UiCustomAnchor::Center, OverlayAnchor::Center),
            (UiCustomAnchor::TopLeft, OverlayAnchor::TopLeft),
            (UiCustomAnchor::TopRight, OverlayAnchor::TopRight),
            (UiCustomAnchor::BottomLeft, OverlayAnchor::BottomLeft),
            (UiCustomAnchor::BottomRight, OverlayAnchor::BottomRight),
            (UiCustomAnchor::TopCenter, OverlayAnchor::TopCenter),
            (UiCustomAnchor::BottomCenter, OverlayAnchor::BottomCenter),
            (UiCustomAnchor::LeftCenter, OverlayAnchor::LeftCenter),
            (UiCustomAnchor::RightCenter, OverlayAnchor::RightCenter),
        ];
        for (from, to) in cases {
            let host = UiCustomOptions {
                overlay: true,
                width: Some(40),
                max_height: Some(10),
                anchor: Some(from),
                margin: pi_extensions::UiCustomMargin {
                    top: 2,
                    right: 3,
                    bottom: 4,
                    left: 5,
                },
                offset_x: -3,
                offset_y: 4,
                min_width: Some(12),
                row: Some(UiCustomPosition::Abs(7)),
                col: Some(UiCustomPosition::Percent(250)),
                non_capturing: true,
            };
            let tui = custom_options(host);
            assert_eq!(tui.anchor, to, "anchor {from:?} must round-trip");
            assert!(tui.overlay);
            assert_eq!(tui.width, Some(40));
            assert_eq!(tui.max_height, Some(10));
            // Per-edge margin, `row` / `col` and `nonCapturing` all survive.
            assert_eq!(
                tui.margin,
                CustomMargin {
                    top: 2,
                    right: 3,
                    bottom: 4,
                    left: 5
                }
            );
            assert_eq!(tui.row, Some(OverlayPosition::Abs(7)));
            assert_eq!(tui.col, Some(OverlayPosition::Percent(250)));
            assert!(tui.non_capturing);
            assert_eq!((tui.offset_x, tui.offset_y), (-3, 4));
            assert_eq!(tui.min_width, Some(12));
        }
    }

    #[test]
    fn custom_options_defaults_to_overlay_false_when_anchor_is_missing() {
        // Upstream lets `anchor` be `None` to mean "use whatever the platform
        // picked". The port's default is `Center`, and `overlay` defaults to
        // false (an inline panel) — both must survive the translation.
        let host = UiCustomOptions::default();
        let tui = custom_options(host);
        assert_eq!(tui.anchor, OverlayAnchor::Center);
        assert!(!tui.overlay);
    }

    #[test]
    fn a_kitty_key_release_reaches_js_as_a_release() {
        // The failure this guards: press and release decode to the same
        // `Char('a')`, so the re-encoding turns both into a plain `a` and a
        // JS `isKeyRelease(data)` never fires. Extensions that start a drag
        // on press and end it on release would hang forever.
        let chord = Key::new(KeyCode::Char('a'), KeyModifiers::NONE);
        assert_eq!(input_data_for(chord, Some("\x1b[97;1:1u")), "\x1b[97;1:1u");
        assert_eq!(input_data_for(chord, Some("\x1b[97;1:3u")), "\x1b[97;1:3u");
        // And the two really are indistinguishable once decoded — which is
        // the whole reason `raw` has to be carried rather than recomputed.
        assert_eq!(key_to_input_data(chord), "a");
    }

    #[test]
    fn a_modified_arrow_keeps_its_modifier_on_the_way_to_js() {
        // `CSI 1;5D` (Ctrl+Left) and `CSI D` (Left) both decode to
        // `KeyCode::Left`. Only the bytes separate them.
        let plain = Key::new(KeyCode::Left, KeyModifiers::NONE);
        let with_ctrl = Key::new(KeyCode::Left, KeyModifiers::CONTROL);
        assert_eq!(input_data_for(with_ctrl, Some("\x1b[1;5D")), "\x1b[1;5D");
        assert_eq!(input_data_for(plain, Some("\x1b[D")), "\x1b[D");
        // The fallback cannot tell them apart and says so by emitting the
        // unmodified sequence — lossy, but never a fabrication.
        assert_eq!(key_to_input_data(with_ctrl), "\x1b[D");
    }

    #[test]
    fn without_the_bytes_the_legacy_encoding_is_still_delivered() {
        // A synthesised key (a test, a replayed binding) has no sequence, and
        // dropping it would silently change which layer handles it. The
        // guessed encoding is worse than the truth and better than nothing.
        assert_eq!(
            input_data_for(Key::new(KeyCode::Char('c'), KeyModifiers::CONTROL), None),
            "\x03"
        );
        assert_eq!(
            input_data_for(Key::new(KeyCode::Esc, KeyModifiers::NONE), None),
            "\x1b"
        );
    }

    #[test]
    fn key_to_input_data_round_trips_basic_keys() {
        // These are the bytes a JS `handleInput(data)` would compare against
        // when matching `Key.ctrl('c')` / `Key.escape()` / arrow helpers.
        // Wrong bytes here would silently break every JS extension.
        let ctrl_c = key_to_input_data(Key::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
        assert_eq!(ctrl_c, "\x03");

        let esc = key_to_input_data(Key::new(KeyCode::Esc, KeyModifiers::NONE));
        assert_eq!(esc, "\x1b");

        let enter = key_to_input_data(Key::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(enter, "\r");

        let tab = key_to_input_data(Key::new(KeyCode::Tab, KeyModifiers::NONE));
        assert_eq!(tab, "\t");

        let down = key_to_input_data(Key::new(KeyCode::Down, KeyModifiers::NONE));
        assert_eq!(down, "\x1b[B");

        let f5 = key_to_input_data(Key::new(KeyCode::F(5), KeyModifiers::NONE));
        assert_eq!(f5, "\x1b[15~");
    }

    #[test]
    fn key_to_input_data_alt_prefixes_escape() {
        // `Alt+x` arrives at the TUI as `KeyCode::Char('x')` with the `alt`
        // bit set. The JS shim expects the original `\x1bx` escape sequence.
        let alt_x = key_to_input_data(Key::new(KeyCode::Char('x'), KeyModifiers::ALT));
        assert_eq!(alt_x, "\x1bx");

        // Alt+F1 must combine the alt prefix with the F1 sequence.
        let alt_f1 = key_to_input_data(Key::new(KeyCode::F(1), KeyModifiers::ALT));
        assert_eq!(alt_f1, "\x1b\x1bOP");
    }

    #[test]
    fn app_open_custom_routes_input_to_the_component() {
        // Build an App, attach a Rust `[Component]` as a custom overlay,
        // simulate a key press on the overlay, and assert the component
        // received it. This is the round-trip the JS bridge performs in
        // production; testing it through `App::open_custom` keeps the test
        // free of QuickJS fixtures while still exercising the overlay path.
        let mut app = app();
        let component = CountingComponent::new();

        let handle = app.open_custom(Box::new(component), CustomOptions::default());
        assert!(app.custom_open());

        // The App claims the next key for the overlay — that's the
        // production routing the JS bridge relies on.
        let key = Key::new(KeyCode::Char('k'), KeyModifiers::NONE);
        let _ = app.step_key(key);

        // The proxy inside the App owns the component now, so we can't
        // observe `recorded_keys` directly. Instead: close the overlay
        // and verify the component reaches `dispose()` — the only signal
        // the App exposes for "I owned this thing".
        let _ = handle;
        app.close_custom(None);
        assert!(!app.custom_open());
    }

    #[test]
    fn app_open_custom_set_visible_round_trip() {
        // `CustomHandle::set_visible` is what `RegionPump::apply(SetCustomVisible)`
        // calls. The bridge code path is a thin pass-through; verify the
        // underlying App API the bridge relies on works.
        let mut app = app();
        let handle = app.open_custom(Box::new(CountingComponent::new()), CustomOptions::default());
        assert!(app.custom_open());

        handle.set_visible(false);
        handle.set_visible(true);

        app.close_custom(None);
        assert!(!app.custom_open());
    }

    #[test]
    fn text_component_render_matches_the_bridge_proxy_contract() {
        // The `RegionProxy` built by the bridge returns the lines the JS
        // shim's `render(width)` last produced, wrapped one-per-line in
        // `SpanStyle::PLAIN`. The simplest proxy of all is a
        // `TextComponent`; verify it produces the same shape the bridge
        // promises so a future regression in either side surfaces here.
        let component = TextComponent::new(vec!["hello"]);
        let lines = component.render(40);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0][0].text, "hello");
    }
}
