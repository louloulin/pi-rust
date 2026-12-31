//! CLI wiring for the JS extension host.
//!
//! The loader in [`js_loader`](crate::extensions::js_loader) knows how to
//! evaluate extension files; this module turns the CLI's extension flags
//! into a search request, drives one load pass, and hands the agent a
//! [`ToolExecutor`](pi_agent_core::tools::ToolExecutor) that serves both
//! the built-in bundle and every tool the extensions registered.
//!
//! Both halves of the pipeline have to live on the same tokio runtime:
//! [`JsExtensionHost`] spawns its promise driver and UI worker on the
//! runtime it is created in, so [`load`] takes the runtime the mode is
//! about to run on rather than creating one of its own.

use parking_lot::Mutex;
use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use futures::executor::block_on;
use pi_agent_core::tools::ToolExecutor;
use pi_ai::models::Models;
use pi_ai::providers::registry::BUILTIN_PROVIDERS;
use pi_ai::{AssistantMessageEventStream, SimpleStreamOptions, StreamError, StreamFn};
use pi_extensions::{
    canonical_event_name, CommandExecutionOutcome, DiscoveredResources, DispatchOutcome,
    ExtensionBridge, ExtensionError, ExtensionSearchPaths, ExtensionSideEffects, FooterData,
    HostOptions, JsExtensionHost, RegisteredCommand, RegisteredProviderConfig, RegisteredProviders,
    RegisteredToolPrompt, ToolContext, UiHandler,
};
use pi_protocol::{
    Api, AssistantMessageEvent, Content, Context, ExtensionEvent, Message, Model, ProviderId,
    ResourcesDiscoverReason, Role, SessionShutdownReason, StopReason, UiLevel, Usage,
};

use crate::extensions::autocomplete::SessionAutocompleteBase;
use crate::extensions::js_loader::{self, ExtensionLoadRequest, ExtensionSource};
use crate::extensions::nested_tools::NestedToolSlot;
use crate::extensions::pi_ai_runner::BuiltinPiAiStreamRunner;
use crate::extensions::sdk_toolkit;
use crate::extensions::ui_bridge::{TuiRegionHost, TuiUiBridge};
use crate::provider::{api_wire_name, resolve_extension_api_key, ProviderRouter};
use crate::tool_executor::{
    is_script_only, BuiltinToolBridge, BuiltinToolExecutor, ExtensionToolExecutor,
    SessionEnvironmentSlot,
};

/// Timeout used for interactive extension calls.
///
/// The default [`pi_extensions::DEFAULT_TIMEOUT`] is 5s, which is right
/// for a headless host but far too short for a human: the extension is
/// *awaiting a key press* for as long as the user takes to read the
/// prompt. Interactive mode therefore raises the ceiling to five
/// minutes — long enough for any dialog, short enough that a wedged
/// extension cannot hold a turn open forever.
///
pub const INTERACTIVE_UI_TIMEOUT: Duration = Duration::from_secs(300);

/// Everything [`load`] needs to resolve and evaluate extensions.
#[derive(Debug, Clone)]
pub struct ExtensionLoadOptions {
    /// Home directory used for `~/.pi/agent/extensions/`. `None` disables
    /// the global search path.
    pub home: Option<PathBuf>,
    /// Working directory; `.pi/extensions/` is resolved relative to it.
    pub cwd: PathBuf,
    /// Files / directories named via `-e` / `--extensions-dir`, plus the
    /// extension files installed packages contribute.
    pub explicit: Vec<ExtensionSource>,
    /// Mode string handed to the JS `ctx.mode` field (`tui`, `print`, `rpc`).
    pub mode: String,
    /// Whether `ctx.hasUI` is `true` for this mode.
    pub has_ui: bool,
    /// Interactive UI bridge. Setting it installs the TUI dialog
    /// handler *and* makes `ctx.hasUI` reflect that handler (see
    /// [`load`]). Leave it `None` for print / RPC / no-TTY runs, where
    /// the stderr handler is the honest answer.
    pub ui: Option<TuiUiBridge>,
    /// Region / overlay host behind `ctx.ui.setWidget` / `setHeader` /
    /// `setFooter` / `setEditorComponent` / `custom`.
    ///
    /// Region mutations are not request/response, so they cannot ride the
    /// [`TuiUiBridge`] dialog channel: the interactive loop owns the
    /// receiver and applies each queued mutation to the `App` (see
    /// [`ui_bridge::RegionPump`]). Only set alongside [`Self::ui`].
    pub ui_region_host: Option<Arc<TuiRegionHost>>,
    /// Session-state host behind `pi.getActiveTools` / `setActiveTools` /
    /// `getAllTools` / `getCommands` / `getSessionName` /
    /// `getThinkingLevel` / `setThinkingLevel` / `setModel`.
    ///
    /// Same shape of injection as [`Self::ui_region_host`]: the values live in
    /// the session, whoever drives it owns them. Unlike the region host this
    /// one is *not* limited to the interactive arm — a print-mode run has the
    /// same eight `pi.*` getters plus the turn-control members, and answers
    /// them from a different driver.
    ///
    /// `None` is a real state rather than a missing feature. The shim
    /// always defines these eight methods, so a headless run answers the
    /// empty view instead of turning every call into a `TypeError` — the
    /// failure the installed corpus shows in fifteen packages.
    ///
    /// Held as the port rather than the TUI adapter: each mode has a
    /// different honest answer for the turn-control members (the TUI bridge
    /// drives a frame loop, [`crate::print_mode::PrintSessionState`] a
    /// one-shot turn), and this layer has no reason to know which.
    pub session_state: Option<Arc<dyn pi_extensions::session_state::SessionStateHost>>,
    /// Host behind `ctx.modelRegistry` — the catalogue and credential half of
    /// upstream's `ModelRegistry` facade.
    ///
    /// Same shape of injection as [`Self::session_state`]: the values live in
    /// a `pi_ai::Models` plus the session's credential store, which the CLI
    /// owns, and the port is declared in `pi-extensions`. `None` is a real
    /// state (a caller with no catalogue), not a degraded one: the shim
    /// answers the same empty view a print-mode host has.
    pub model_registry: Option<Arc<dyn pi_extensions::model_registry::ModelRegistryHost>>,
    /// A UI that is not the TUI — the RPC client, which answers dialogs
    /// and receives region updates over the wire.
    ///
    /// Mutually exclusive with [`Self::ui`] in practice: the TUI bridge wins
    /// when both are set. Setting it makes `ctx.hasUI` true (when
    /// [`Self::has_ui`] is) and installs its handler / region host in place
    /// of the stderr fallback.
    pub headless_ui: Option<HeadlessUi>,
    /// Set by `--no-extensions`: skip discovery and ship built-ins only.
    pub disabled: bool,
    /// Which built-in tools this run exposes, from `--tools` /
    /// `--exclude-tools` / `--no-tools` / `--no-builtin-tools`.
    ///
    /// Applied where the bundle is built, which is also where the system
    /// prompt learns which tools to describe — so the prompt and the tool
    /// list cannot disagree about what the model can call.
    pub tool_selection: crate::tools::ToolSelection,
    /// Whether the project directory is trusted.
    ///
    /// When `false`, `<cwd>/.pi/extensions` is dropped from the search
    /// roots: a cloned repository must not be able to execute code just
    /// because `pi` was started inside it. Global
    /// (`~/.pi/agent/extensions`) and explicit CLI paths (`-e` /
    /// `--extensions-dir`) are unaffected — upstream's
    /// `loadProjectTrustExtensions` bootstrap pass keeps user-level and
    /// temporary CLI extensions while the project-local set is gated.
    ///
    /// The CLI resolves this from the trust store via
    /// [`crate::resource_loader::resolve_cli_project_trust`];
    /// [`ExtensionLoadOptions::for_mode`] defaults to `false` (deny by
    /// default) so a caller that forgets it cannot accidentally load a
    /// checked-in project extension.
    pub project_trusted: bool,
    /// Session metadata the built-in tools read (`PI_*` shell variables,
    /// the non-vision image note). The caller owns the slot and keeps it
    /// current through [`crate::session_env`]; a reload passes the same slot
    /// so the new executor sees the same session.
    pub session_environment: SessionEnvironmentSlot,
    /// This load replaces a running runtime (`/reload`, `ctx.reload()`).
    ///
    /// Upstream tears the old runtime down with `session_shutdown(reload)`
    /// and starts the new one with `session_start(reload)` plus
    /// `resources_discover(reload)`. The load itself therefore delivers
    /// neither `session_start(startup)` nor `resources_discover(startup)`:
    /// it discovers resources with reason `reload`, and the caller that owns
    /// the swap delivers `session_start(reload)` once the new runtime is
    /// installed.
    pub reload: bool,
}

impl ExtensionLoadOptions {
    /// Options for one mode, with no explicit paths.
    pub fn for_mode(
        home: Option<PathBuf>,
        cwd: PathBuf,
        mode: impl Into<String>,
        has_ui: bool,
    ) -> Self {
        Self {
            home,
            cwd,
            explicit: Vec::new(),
            mode: mode.into(),
            has_ui,
            ui: None,
            ui_region_host: None,
            // No session to report: a caller that wants the eight
            // session-level `pi.*` methods answers real values sets this.
            session_state: None,
            // Nothing injected until the caller passes a catalogue.
            model_registry: None,
            headless_ui: None,
            disabled: false,
            // Deny by default: the CLI sets this from the trust store
            // before loading (see the field docs).
            project_trusted: false,
            // Keep every tool. The CLI narrows this from `--tools` /
            // `--exclude-tools` / `--no-tools` / `--no-builtin-tools`.
            tool_selection: crate::tools::ToolSelection::default(),
            session_environment: SessionEnvironmentSlot::default(),
            reload: false,
        }
    }

    /// Narrow the tool surface this run exposes to the model.
    ///
    /// Separate from [`Self::for_mode`] because the common case is "no
    /// narrowing": a caller that never heard of the tool flags keeps the
    /// full bundle rather than having to spell out a no-op selection.
    pub fn with_tool_selection(mut self, selection: crate::tools::ToolSelection) -> Self {
        self.tool_selection = selection;
        self
    }
}

/// A non-TUI user interface for extensions (see
/// [`ExtensionLoadOptions::headless_ui`]).
///
/// The two ports are usually the same object — the RPC adapter
/// ([`crate::rpc::extension_ui::RpcExtensionUi`]) implements both.
#[derive(Clone)]
pub struct HeadlessUi {
    /// Dialogs and notifications (`ctx.ui.confirm` / `input` / `select` /
    /// `notify`).
    pub handler: Arc<dyn UiHandler>,
    /// Region surface (`ctx.ui.setStatus` / `setWidget` / `setTitle` /
    /// `setEditorText` / …).
    pub region_host: Arc<dyn pi_extensions::UiRegionHost>,
}

impl std::fmt::Debug for HeadlessUi {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HeadlessUi").finish_non_exhaustive()
    }
}

/// Receives extension handler failures (upstream `ExtensionRunner.onError`):
/// `(extension_path, event, error)`.
pub type ExtensionErrorSink = Arc<dyn Fn(&str, &str, &str) + Send + Sync>;

/// Result of one load pass: the executor the agent should use, plus what
/// was loaded / failed so the caller can report it.
pub struct ExtensionLoadOutcome {
    /// Built-ins plus every extension tool that was registered.
    pub executor: Arc<dyn ToolExecutor>,
    /// Live handle to the host + the commands it registered. Modes use
    /// it to dispatch `/name` and to drain session side effects.
    pub runtime: ExtensionRuntime,
    /// Sources that were evaluated successfully.
    pub loaded: Vec<PathBuf>,
    /// Names of the extension tools advertised to the model.
    pub tools: Vec<String>,
    /// Built-in tools an extension replaced by registering the same name.
    /// Each entry is a core capability the model no longer reaches under
    /// its own name.
    pub overrides: Vec<String>,
    /// Per-source failures (`path`, human-readable reason). These are
    /// non-fatal: the agent still starts with whatever did load.
    pub errors: Vec<(PathBuf, String)>,
    /// The slot behind the built-in tools' session metadata; modes update
    /// it as the session, model or thinking level changes.
    pub session_environment: SessionEnvironmentSlot,
}

impl std::fmt::Debug for ExtensionLoadOutcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExtensionLoadOutcome")
            .field("runtime", &self.runtime)
            .field("loaded", &self.loaded)
            .field("tools", &self.tools)
            .field("overrides", &self.overrides)
            .field("errors", &self.errors)
            .finish_non_exhaustive()
    }
}

/// Read-only projection of one extension load pass, for a UI surface
/// (the interactive startup header and `/extensions`).
///
/// [`ExtensionLoadOutcome`] owns live handles — the executor and the JS
/// host — that a UI must not touch. This struct keeps only what a surface
/// renders: which sources loaded, what they registered, what failed, and
/// whether the user disabled loading altogether.
///
/// The load pass does not track *which* source registered a command or a
/// provider, so [`tools`](Self::tools), [`commands`](Self::commands) and
/// [`providers`](Self::providers) are the union across every loaded
/// source; [`loaded`](Self::loaded) is per source.
///
/// `RegisteredCommand` has no `PartialEq`, so this type cannot derive the
/// comparison traits either.
#[derive(Debug, Clone, Default)]
pub struct ExtensionReport {
    /// Sources that were evaluated successfully, in load order.
    pub loaded: Vec<PathBuf>,
    /// Extension tool names advertised to the model.
    pub tools: Vec<String>,
    /// Built-in tool names an extension replaced by registering the same
    /// name; the extension's implementation is the one that runs.
    pub overrides: Vec<String>,
    /// Commands registered via `pi.registerCommand`, in registration
    /// order.
    pub commands: Vec<RegisteredCommand>,
    /// Provider ids registered via `pi.registerProvider`, in
    /// registration order.
    pub providers: Vec<String>,
    /// Per-source failures (`path`, human-readable reason). Non-fatal:
    /// the agent starts with whatever did load.
    pub errors: Vec<(PathBuf, String)>,
    /// `--no-extensions` was passed. Nothing was discovered, and the UI
    /// says so instead of showing an empty list.
    pub disabled: bool,
}

impl ExtensionReport {
    /// True when there is nothing to advertise: no source, no failure and
    /// no explicit opt-out.
    pub fn is_empty(&self) -> bool {
        self.loaded.is_empty() && self.errors.is_empty() && !self.disabled
    }
}

impl ExtensionLoadOutcome {
    /// Project this outcome into the UI-facing [`ExtensionReport`].
    ///
    /// `disabled` mirrors the CLI's `--no-extensions`: the early return in
    /// [`load`] leaves an otherwise empty outcome, so the flag is not
    /// recoverable from the outcome itself.
    pub fn report(&self, disabled: bool) -> ExtensionReport {
        ExtensionReport {
            loaded: self.loaded.clone(),
            tools: self.tools.clone(),
            overrides: self.overrides.clone(),
            commands: self.runtime.commands().to_vec(),
            providers: self
                .runtime
                .providers()
                .configs()
                .iter()
                .map(|config| config.name.clone())
                .collect(),
            errors: self.errors.clone(),
            disabled,
        }
    }
}

/// Live handle to the JS extension host for one process.
///
/// A mode uses it for two things:
///
/// 1. **Command dispatch** — `has_command("echo")` answers whether a
///    typed `/echo` belongs to an extension, and `execute_command`
///    runs the JS handler.
/// 2. **Session side effects** — `drain_side_effects` returns whatever
///    the extensions recorded via `pi.appendEntry` / `pi.sendMessage` /
///    `pi.sendUserMessage` / `pi.setSessionName` since the last call,
///    so the mode can persist it to its session store.
///
/// Result of `tool_call` hook dispatch.
#[derive(Debug, Clone, Default)]
pub struct ToolCallDispatchOutcome {
    /// Whether the tool call was blocked.
    pub blocked: bool,
    /// Reason for blocking, if blocked.
    pub reason: Option<String>,
    /// Whether to terminate after this tool call.
    pub terminate: bool,
    /// Patched input arguments, if modified by a handler.
    pub input: serde_json::Value,
}

/// Patch from `tool_result` hook dispatch.
#[derive(Debug, Clone)]
pub struct ToolResultDispatchPatch {
    /// Replacement content blocks, if modified by a handler.
    pub content: Option<Vec<pi_protocol::Content>>,
    /// Replacement is_error flag, if modified by a handler.
    pub is_error: Option<bool>,
    /// Replacement details, if modified by a handler.
    pub details: Option<serde_json::Value>,
}

/// [`ExtensionRuntime::empty`] is the no-extension case: commands are an
/// empty list and every drain yields nothing.
#[derive(Clone, Default)]
pub struct ExtensionRuntime {
    host: Option<JsExtensionHost>,
    commands: Vec<RegisteredCommand>,
    tool_prompts: Vec<RegisteredToolPrompt>,
    resources: DiscoveredResources,
    /// Snapshot of `pi.registerProvider` registrations taken right after the
    /// load pass. The application layer resolves these into `ProviderRouter`
    /// adapters and model-catalog entries (see
    /// [`apply_registered_providers`]); a later `pi.unregisterProvider` from
    /// an event handler updates the host registry, not this snapshot.
    providers: RegisteredProviders,
    mode: String,
    has_ui: bool,
    cwd: String,
    /// Event names with at least one registered handler, snapshotted right
    /// after the load pass (`host.known_event_names()`).
    ///
    /// The fan-out consults this before serialising an event into the JS
    /// host: an extension that subscribes to nothing must not pay for
    /// `message_update` traffic, which is the hottest event in the
    /// system.
    subscribed_events: BTreeSet<String>,
    /// Built-in autocomplete provider slot the extension wrapper chain
    /// delegates to. Shared with the host (see
    /// [`SessionAutocompleteBase`]); the interactive loop publishes the
    /// `CombinedAutocompleteProvider` into it once the `App` exists.
    autocomplete_base: Arc<SessionAutocompleteBase>,
    /// Adapter that drives `grok-mermaid.render(src)` for P2-7. `None`
    /// when the host failed to initialise or when the grok-mermaid
    /// fixture could not be loaded; in both cases the message body falls
    /// back to fence code blocks for `mermaid` fences.
    mermaid: Option<Arc<crate::markdown_transform::GrokMermaidRenderer>>,
    /// Adapter over the `pi.registerMarkdownTransformer` chain. `None`
    /// when no extension registered one — the common shape — so a session
    /// without transformers pays neither a worker thread nor a JS round
    /// trip per body.
    markdown_transformer: Option<Arc<crate::markdown_transform::ExtensionMarkdownTransformer>>,
    /// Where handler failures are reported, when a mode wants them
    /// (RPC's `extension_error` lines). `None` keeps the old behaviour:
    /// a failed dispatch is the caller's safe fallback and nothing more.
    error_sink: Option<ExtensionErrorSink>,
    /// Last `pi.registerMcpServer` version the host echoed on a dispatch;
    /// a change triggers [`ExtensionRuntime::sync_mcp_servers`].
    mcp_seen: Arc<std::sync::atomic::AtomicU64>,
    /// Last `pi.registerVirtualModel` version the host echoed on a dispatch;
    /// a change triggers [`ExtensionRuntime::sync_virtual_models`].
    virtual_models_seen: Arc<std::sync::atomic::AtomicU64>,
    /// The runner behind `ctx.tools` / `ctx.executeTool()`, bound to the
    /// session's tool pipeline by [`load`] once the executor chain is built.
    nested_tools: Option<Arc<NestedToolSlot>>,
    /// Extension tools with `codemode` / `deferred` exposure: callable, not declared.
    extension_reach: Option<Arc<crate::extensions::reach::ExtensionReach>>,
}

impl std::fmt::Debug for ExtensionRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExtensionRuntime")
            .field("host", &self.host.is_some())
            .field("commands", &self.commands.len())
            .field("tool_prompts", &self.tool_prompts.len())
            .field("providers", &self.providers.len())
            .field("resources", &self.resources)
            .field("mode", &self.mode)
            .field("has_ui", &self.has_ui)
            .field("subscribed_events", &self.subscribed_events.len())
            .field("autocomplete_base", &self.autocomplete_base)
            .field("mermaid", &self.mermaid.as_ref().map(|r| r.is_ready()))
            .finish_non_exhaustive()
    }
}

impl ExtensionRuntime {
    /// The no-extension runtime.
    pub fn empty() -> Self {
        Self::default()
    }

    /// Test-only constructor: a runtime around `host` that reports exactly
    /// `subscribed` as the subscribed event names.
    ///
    /// [`load`] is the only production path because it is the pass that
    /// discovers extensions; a test that already has a loaded host (for
    /// example to drive the interactive event fan-out) does not need a
    /// search path.
    ///
    /// Public so integration tests under `tests/` can build a runtime
    /// against a hand-loaded [`JsExtensionHost`]; the name `for_test` and
    /// the documentation here are the convention that keeps it out of the
    /// production code paths. `#[cfg(test)]` is *not* used because
    /// integration tests are a separate compilation unit and would not see
    /// the function.
    pub fn for_test(host: JsExtensionHost, subscribed: &[&str]) -> Self {
        Self {
            host: Some(host),
            subscribed_events: subscribed.iter().map(|name| (*name).to_string()).collect(),
            ..Self::default()
        }
    }

    /// Commands registered by every loaded extension, in load order.
    pub fn commands(&self) -> &[RegisteredCommand] {
        &self.commands
    }

    /// The built-in autocomplete provider slot the extension chain delegates
    /// to (see [`SessionAutocompleteBase`]).
    pub fn autocomplete_base(&self) -> &Arc<SessionAutocompleteBase> {
        &self.autocomplete_base
    }

    /// The live extension host, when extensions are enabled.
    pub fn host(&self) -> Option<&JsExtensionHost> {
        self.host.as_ref()
    }

    /// The `grok-mermaid` adapter (P2-7), if the fixture loaded
    /// successfully. `None` means the message body should render
    /// `mermaid` fences as plain code blocks — see
    /// [`crate::markdown_transform::GrokMermaidRenderer::load`] for the
    /// fall-back shape.
    pub fn mermaid(&self) -> Option<&Arc<crate::markdown_transform::GrokMermaidRenderer>> {
        self.mermaid.as_ref()
    }

    /// The `pi.registerMarkdownTransformer` chain adapter, if any
    /// extension registered a transformer. `None` means bodies render
    /// untransformed — the message view skips the whole seam.
    pub fn markdown_transformer(
        &self,
    ) -> Option<&Arc<crate::markdown_transform::ExtensionMarkdownTransformer>> {
        self.markdown_transformer.as_ref()
    }

    /// Push the driver-owned `footerData` snapshot to the extensions and report
    /// a branch transition.
    ///
    /// The interactive loop owns the facts (`footerData.getGitBranch()` /
    /// `getAvailableProviderCount()`); the extension host owns the readers. This
    /// is the thin wrapper that joins them, and it is deliberately a no-op that
    /// answers `false` when no host is attached — a session without extensions
    /// pays one `Option` check per frame.
    pub async fn sync_footer_data(&self, data: FooterData) -> bool {
        match self.host.as_ref() {
            Some(host) => host.sync_footer_data(data).await,
            None => false,
        }
    }

    /// Tell the extensions whether a turn is running, so `ctx.isIdle()`
    /// stops answering `true` unconditionally.
    ///
    /// The interactive loop owns the App's busy flag and pushes it here
    /// once per tick, before it can dispatch a command or drain a frame.
    /// A no-op without a host, same as every other driver-fed fact.
    pub fn set_agent_busy(&self, busy: bool) {
        if let Some(host) = self.host.as_ref() {
            host.set_agent_busy(busy);
        }
    }

    /// Whether the host gathered an autocomplete wrapper chain that the
    /// editor should route through. `false` when there is no host, no
    /// registered wrapper, or the rebuild failed.
    pub async fn rebuild_autocomplete(&self) -> Option<Vec<char>> {
        let host = self.host.as_ref()?;
        match host.autocomplete_rebuild().await {
            Ok(triggers) => Some(triggers),
            Err(error) => {
                tracing::warn!(target: "pi_extension", "autocomplete rebuild failed: {error}");
                None
            }
        }
    }

    /// Whether the JS side registered at least one autocomplete wrapper.
    pub fn has_autocomplete_wrapper(&self) -> bool {
        self.host
            .as_ref()
            .is_some_and(|host| host.autocomplete_generation() > 0)
    }

    /// `promptSnippet` / `promptGuidelines` contributions declared by
    /// extension tools, in registration order. Empty when no extension
    /// tool declared a contribution.
    pub fn tool_prompts(&self) -> &[RegisteredToolPrompt] {
        &self.tool_prompts
    }

    /// Extra skill / prompt / theme paths the extensions advertised
    /// from a `resources_discover` handler at startup.
    pub fn resource_paths(&self) -> &DiscoveredResources {
        &self.resources
    }

    /// Providers registered via `pi.registerProvider`, in registration order.
    /// Empty when no extension registered one or extensions are disabled.
    ///
    /// Carries the host along, so the caller can drive a `streamSimple`
    /// provider's handler (see
    /// [`apply_registered_providers`]).
    pub fn providers(&self) -> RegisteredProviders {
        self.providers.clone()
    }

    /// True when `name` (without the leading `/`) is an extension
    /// command.
    pub fn has_command(&self, name: &str) -> bool {
        // The cached list is filled by the loader, so it is the fast path —
        // but the host is the authority on what is registered: an extension
        // that calls `pi.registerCommand` after load (from `session_start`,
        // or a second pass) is in the host's log and not necessarily in this
        // list yet. Asking it here rather than trusting the cache is what
        // makes `/name` runnable in the same session that registered it.
        self.find_command(name).is_some()
            || self.host.as_ref().is_some_and(|host| {
                host.registered_command_infos()
                    .iter()
                    .any(|command| command.name == name)
            })
    }

    /// Look up one registered command by name.
    pub fn find_command(&self, name: &str) -> Option<&RegisteredCommand> {
        self.commands.iter().find(|c| c.name == name)
    }

    /// Run a registered command. `args` is the raw text after the
    /// command name, forwarded to the JS handler verbatim.
    ///
    /// Returns [`ExtensionError::Load`] when no host is attached (the
    /// caller normally checks [`ExtensionRuntime::has_command`] first).
    pub async fn execute_command(
        &self,
        name: &str,
        args: &str,
    ) -> Result<CommandExecutionOutcome, ExtensionError> {
        let Some(host) = self.host.as_ref() else {
            return Err(ExtensionError::Load(
                "no extension host is attached to this runtime".into(),
            ));
        };
        host.execute_command(name, args, &self.mode, self.has_ui, &self.cwd)
            .await
    }

    /// Take (and clear) the side effects recorded since the last drain.
    pub fn drain_side_effects(&self) -> ExtensionSideEffects {
        self.host
            .as_ref()
            .map(JsExtensionHost::drain_side_effects)
            .unwrap_or_default()
    }

    /// Run the handler behind an extension-installed shortcut chord.
    ///
    /// `token` is the opaque string the shim minted when the extension
    /// registered the chord and the host stored in
    /// [`crate::extensions::extension_shortcuts::ExtensionShortcutRegistry`].
    /// The session constants are filled in from this runtime so the handler
    /// sees the same `ctx` an event handler would; the trust flag is added
    /// by the host.
    pub async fn invoke_extension_shortcut(
        &self,
        token: &str,
    ) -> Result<serde_json::Value, String> {
        let Some(host) = self.host.as_ref() else {
            return Err("no extension host is attached to this runtime".into());
        };
        let envelope = serde_json::json!({
            "_ctx_mode": self.mode,
            "_ctx_hasUI": self.has_ui,
            "_ctx_cwd": self.cwd,
        });
        host.invoke_shortcut(token, &envelope).await
    }

    /// Event names at least one loaded extension registered a handler for.
    pub fn subscribed_events(&self) -> &BTreeSet<String> {
        &self.subscribed_events
    }

    /// Whether any extension wants `name` (an [`ExtensionEvent`] wire tag,
    /// see [`ExtensionEvent::name`]).
    ///
    /// The name is normalized through the shim's alias table first
    /// ([`canonical_event_name`]): a plugin that wrote `session_end` registers
    /// under `session_shutdown`, so a lookup by either spelling finds it.
    pub fn has_subscriber_for(&self, name: &str) -> bool {
        self.subscribed_events.contains(canonical_event_name(name))
    }

    /// Working directory the extensions were loaded for.
    pub fn cwd(&self) -> &str {
        &self.cwd
    }

    /// Whether at least one extension subscribed to any event at all.
    ///
    /// Modes use this to decide whether to install the agent fan-out at
    /// all: with no subscribers there is no reason to subscribe to the
    /// agent or to spawn the delivery task.
    pub fn has_any_subscriber(&self) -> bool {
        !self.subscribed_events.is_empty()
    }

    /// Deliver one lifecycle event to the JS host.
    ///
    /// Returns `true` when the host reported at least one handler. Events
    /// nobody subscribed to are dropped before crossing into JS; the
    /// caller can also pre-filter with [`Self::has_subscriber_for`] when
    /// building an expensive payload.
    pub async fn deliver_event(&self, event: &ExtensionEvent) -> bool {
        self.dispatch_event(event)
            .await
            .map(|outcome| outcome.handled)
            .unwrap_or(false)
    }

    /// Deliver one lifecycle event and return the full dispatch summary.
    ///
    /// [`Self::deliver_event`] is the observational shorthand; this is the
    /// request/response form the *hookable* events need (`context`,
    /// `before_agent_start`, `session_before_*`), because their handlers'
    /// return values decide what happens next.
    ///
    /// `None` means nothing ran: no host, or no loaded extension subscribed
    /// to the event. A dispatch that crossed into JS but timed out or threw
    /// also yields `None` — a broken plugin must not change the host's
    /// behaviour, and every caller's fallback (keep the current messages,
    /// do not cancel, …) is the safe one.
    pub async fn dispatch_event(&self, event: &ExtensionEvent) -> Option<DispatchOutcome> {
        let host = self.host.as_ref()?;
        if !self.has_subscriber_for(event.name()) {
            return None;
        }
        match host
            .emit_event_with(event, Some(&self.mode), self.has_ui, &self.cwd)
            .await
        {
            Ok(outcome) => {
                // Every handler that threw is reported (upstream keeps
                // running the remaining handlers and emits one error each).
                if outcome.errors.is_empty() {
                    if let Some(error) = outcome.errored.as_ref() {
                        self.report_error("", event.name(), &error.message);
                    }
                }
                for error in &outcome.errors {
                    self.report_error("", event.name(), &error.message);
                }
                // A handler may have called `pi.registerMcpServer` /
                // `unregisterMcpServer`; the shim echoes a version counter on
                // the dispatched event so the change is noticed here.
                let version = outcome
                    .event
                    .as_ref()
                    .and_then(|echo| echo.get("_pi_mcp_version"))
                    .and_then(|value| value.as_u64());
                if let Some(version) = version {
                    let seen = self
                        .mcp_seen
                        .swap(version, std::sync::atomic::Ordering::SeqCst);
                    if seen != version {
                        self.sync_mcp_servers().await;
                    }
                }
                // Same for `pi.registerVirtualModel` / `unregisterVirtualModel`.
                let virtual_version = outcome
                    .event
                    .as_ref()
                    .and_then(|echo| echo.get("_pi_virtual_models_version"))
                    .and_then(|value| value.as_u64());
                if let Some(version) = virtual_version {
                    let seen = self
                        .virtual_models_seen
                        .swap(version, std::sync::atomic::Ordering::SeqCst);
                    if seen != version {
                        self.sync_virtual_models().await;
                    }
                }
                Some(outcome)
            }
            Err(error) => {
                self.report_error("", event.name(), &error.to_string());
                None
            }
        }
    }

    /// Reconcile `pi.registerMcpServer` registrations with the MCP manager
    /// and, when the set changed, deliver `mcp_servers_change` (upstream
    /// emits it from the runner's change listener).
    ///
    /// Does nothing without a running [`crate::mcp::McpManager`] (MCP
    /// disabled): a manager is only created at startup.
    async fn sync_mcp_servers(&self) {
        let Some(host) = self.host.as_ref() else {
            return;
        };
        let Some(manager) = crate::mcp::current() else {
            return;
        };
        let servers = host.registered_mcp_servers().await;
        let (changed, problems) = manager.apply_registered(&servers);
        for problem in problems {
            self.report_error("", "register_mcp_server", &problem);
        }
        if !changed || !self.has_subscriber_for("mcp_servers_change") {
            return;
        }
        let event = ExtensionEvent::McpServersChange {
            servers: servers
                .iter()
                .filter_map(|server| serde_json::to_value(server).ok())
                .collect(),
        };
        // Straight to the host (not `dispatch_event`) so a handler that
        // registers again cannot recurse; its change is picked up by the
        // next dispatch.
        if let Err(error) = host
            .emit_event_with(&event, Some(&self.mode), self.has_ui, &self.cwd)
            .await
        {
            self.report_error("", "mcp_servers_change", &error.to_string());
        }
    }

    /// Copy the virtual models extensions registered into the process-wide
    /// [`crate::virtual_models::global`] registry. A registration the registry
    /// rejects is reported through the error sink.
    pub async fn sync_virtual_models(&self) {
        let Some(host) = self.host.as_ref() else {
            return;
        };
        let catalog = crate::extensions::model_catalog::builtin_model_catalog();
        let problems = crate::extensions::virtual_model_bridge::sync_virtual_models(
            host,
            crate::virtual_models::global(),
            catalog.as_ref(),
        )
        .await;
        for problem in problems {
            self.report_error("", "register_virtual_model", &problem);
        }
    }

    /// Install the sink handler failures are reported to (upstream
    /// `bindExtensions({ onError })`).
    pub fn set_error_sink(&mut self, sink: Option<ExtensionErrorSink>) {
        self.error_sink = sink;
    }

    /// Report one extension failure to the installed sink, if any.
    ///
    /// `extension_path` is empty when the host cannot attribute the
    /// failure to one extension (an event dispatch fans out to all of
    /// them).
    pub fn report_error(&self, extension_path: &str, event: &str, error: &str) {
        if let Some(sink) = self.error_sink.as_ref() {
            sink(extension_path, event, error);
        }
    }

    /// Every registered extension command with its source metadata
    /// (upstream `getRegisteredCommands()`), read live from the host so a
    /// command registered after load is included.
    pub fn command_infos(&self) -> Vec<pi_extensions::session_state::SlashCommandInfo> {
        match self.host.as_ref() {
            Some(host) => host.registered_command_infos(),
            None => Vec::new(),
        }
    }

    /// Deliver `session_shutdown` before the runtime goes away.
    ///
    /// Upstream emits this on quit / reload / session replacement; plugins
    /// use it to flush state. Failure is reported as `false` rather than
    /// propagated: a broken shutdown handler must not change the process
    /// exit path.
    pub async fn deliver_shutdown(&self, reason: SessionShutdownReason) -> bool {
        self.deliver_event(&ExtensionEvent::SessionShutdown {
            reason,
            target_session_file: None,
        })
        .await
    }

    /// Dispatch a `tool_call` event and return the before-tool-call decision.
    ///
    /// This method wraps `dispatch_event` for the `tool_call` event, providing
    /// a typed return value for the agent loop's `BeforeToolCall` hook.
    pub async fn dispatch_tool_call(
        &self,
        call: &pi_protocol::ToolCall,
    ) -> ToolCallDispatchOutcome {
        let event = ExtensionEvent::ToolCall {
            tool_call_id: call.id.clone(),
            tool_name: call.name.clone(),
            input: call.arguments.clone(),
        };

        let Some(outcome) = self.dispatch_event(&event).await else {
            return ToolCallDispatchOutcome::default();
        };

        // Fold with upstream's `emitToolCall` rules (first block wins, the
        // last handler's `terminate` stands, `event.input` mutations patch
        // the arguments); see `pi_extensions::hook`.
        let folded = pi_extensions::ToolCallHookOutcome::from_dispatch(&outcome, &call.arguments);
        ToolCallDispatchOutcome {
            blocked: folded.blocked,
            reason: folded.reason,
            terminate: folded.terminate,
            input: folded.input.unwrap_or_else(|| call.arguments.clone()),
        }
    }

    /// Dispatch a `tool_result` event and return the after-tool-call patch.
    ///
    /// This method wraps `dispatch_event` for the `tool_result` event, providing
    /// a typed return value for the agent loop's `AfterToolCall` hook.
    pub async fn dispatch_tool_result(
        &self,
        call: &pi_protocol::ToolCall,
        result: &pi_protocol::ToolResult,
    ) -> Option<ToolResultDispatchPatch> {
        let content_vec = vec![(*result.content).clone()];
        let event = ExtensionEvent::ToolResult {
            tool_call_id: call.id.clone(),
            tool_name: call.name.clone(),
            input: call.arguments.clone(),
            content: content_vec,
            is_error: result.is_error,
            details: result.details.clone(),
        };

        let outcome = self.dispatch_event(&event).await?;

        // Chain every handler's patch over the event (upstream
        // `emitToolResult`); see `pi_extensions::hook`.
        let base = serde_json::to_value(&event).ok()?;
        let folded = pi_extensions::ToolResultHookOutcome::from_dispatch(&base, &outcome)?;
        Some(ToolResultDispatchPatch {
            content: folded.content,
            is_error: folded.is_error,
            details: folded.details,
        })
    }
}

/// `UiHandler` for every non-interactive mode.
///
/// Interactive prompts (confirm / input / select) are deliberately
/// non-interactive here: extensions get the documented deny / cancel
/// answers rather than blocking the mode on a prompt nothing can
/// render (the JS shim additionally reports the denial through
/// `ctx.ui.notify`, so a plugin author can see why). Notifications are
/// forwarded so `ctx.ui.notify(...)` stays visible.
#[derive(Debug, Default)]
pub struct StderrUiHandler;

#[async_trait::async_trait]
impl UiHandler for StderrUiHandler {
    async fn notify(&self, message: &str, level: UiLevel) {
        eprintln!("[extension] {level:?}: {message}");
    }
}

/// The process-wide keybinding table, published to the extension host.
///
/// `pi-extensions` cannot depend on `pi-tui` (it owns the
/// [`pi_extensions::KeybindingResolver`] trait precisely so it need not), so
/// this one-method adapter is where the two meet: the SDK's `keyText` /
/// `keyHint` / `rawKeyHint` resolve through it, and the answer comes from the
/// same [`KeybindingsManager`](pi_tui::keybindings::get_keybindings) the TUI
/// itself resolves input against — upstream's `getKeybindings()`.
///
/// A unit struct rather than a captured one: the table is a process-wide
/// global, so there is no per-session state to hold, and cloning a manager per
/// call would be the only way to be wrong about a table the user can re-bind
/// mid-session.
#[derive(Debug, Default)]
pub struct ProcessKeybindings;

impl pi_extensions::KeybindingResolver for ProcessKeybindings {
    fn keys_for(&self, keybinding: &str) -> Vec<String> {
        pi_tui::keybindings::get_keybindings().get_keys(keybinding)
    }
}

/// Build the tool executor for one process.
///
/// On any host-level failure the built-in bundle is returned unchanged,
/// so a broken extension can never stop the agent from starting.
///
/// The built-in MCP integration ([`crate::mcp`]) is layered on top of the
/// result: it connects the servers of `mcp.json` and adds their tools (and
/// `tool_search`) to the executor. Like upstream's built-in extensions it is
/// off under `--no-extensions`, and [`crate::mcp::set_disabled`] (`--no-mcp`)
/// turns it off alone.
pub fn load(
    runtime: &tokio::runtime::Runtime,
    options: &ExtensionLoadOptions,
) -> ExtensionLoadOutcome {
    let mut outcome = load_extensions(runtime, options);
    let replaced = ReplacedBuiltins::of(&outcome);
    for line in replaced.warnings() {
        crate::startup_log::log_message(&line);
    }
    crate::llama::register(runtime, &mut outcome.runtime.providers, options.disabled);
    // `pi.registerMcpServer` calls made while the extensions loaded: the
    // built-in MCP support connects them next to the `mcp.json` servers.
    let extension_servers = match outcome.runtime.host() {
        Some(host) => runtime.block_on(host.registered_mcp_servers()),
        None => Vec::new(),
    };
    let manager = crate::mcp::start_for_session(
        runtime,
        &options.cwd,
        options.project_trusted,
        &options.tool_selection,
        // A loaded extension that registers `/mcp` replaces the built-in MCP
        // support, which also carries `tool_search` in this port.
        options.disabled || replaced.mcp,
        options.model_registry.clone(),
        &extension_servers,
    );
    if let Some(manager) = &manager {
        if let Some(reach) = outcome.runtime.extension_reach.clone() {
            manager.bind_extension_tools(reach);
        }
        outcome.executor = crate::mcp::wrap_executor(outcome.executor, manager.clone());
    }
    // `pi.registerVirtualModel` calls made while the extensions loaded.
    if outcome.runtime.host().is_some() {
        runtime.block_on(outcome.runtime.sync_virtual_models());
    }
    // `ctx.executeTool()` runs over the executor as it stands now (built-ins,
    // extensions, MCP), before the codemode tool is layered on top.
    bind_nested_tools(&outcome, options, manager.clone());
    if !replaced.codemode {
        register_codemode(&mut outcome, options, manager.clone());
    }
    // `prepareLoadout` callbacks of extension tools shape the declarations of the final chain.
    if let Some(host) = outcome.runtime.host().cloned() {
        let registered = host.registered_tools();
        outcome.executor = crate::extensions::loadout::LoadoutExecutor::wrap(
            outcome.executor.clone(),
            host,
            &registered,
            reachable_tools(&outcome.runtime, manager.as_ref()),
        );
    }
    outcome
}

/// The tools scripts can call without them being declared: those of MCP servers and the
/// extension tools with `codemode` / `deferred` exposure.
fn reachable_tools(
    runtime: &ExtensionRuntime,
    manager: Option<&Arc<crate::mcp::McpManager>>,
) -> Option<Arc<dyn crate::codemode_tool::ReachableTools>> {
    use crate::codemode_tool::{CombinedReach, ReachableTools};

    let mut sources: Vec<Arc<dyn ReachableTools>> = Vec::new();
    if let Some(manager) = manager {
        sources.push(manager.clone());
    }
    if let Some(reach) = runtime
        .extension_reach
        .as_ref()
        .filter(|reach| !reach.is_empty())
    {
        sources.push(reach.clone());
    }
    match sources.len() {
        0 => None,
        1 => sources.pop(),
        _ => Some(Arc::new(CombinedReach::new(sources))),
    }
}

/// The hooks nested calls (codemode scripts, `ctx.executeTool()`) run through: the permission
/// gate of the running mode first, then the extensions' `tool_call` / `tool_result` handlers.
fn nested_hooks(runtime: &ExtensionRuntime) -> crate::codemode_tool::NestedHooks {
    let mut hooks = crate::codemode_tool::NestedHooks {
        before: vec![crate::codemode_tool::permission_gate()],
        after: Vec::new(),
    };
    let runtime = Arc::new(runtime.clone());
    if runtime.has_subscriber_for("tool_call") || runtime.has_subscriber_for("tool_result") {
        let extension_hooks = Arc::new(crate::extensions::hook::ExtensionToolHooks::new(
            runtime.clone(),
        ));
        if runtime.has_subscriber_for("tool_call") {
            hooks.before.push(extension_hooks.clone());
        }
        if runtime.has_subscriber_for("tool_result") {
            hooks.after.push(extension_hooks);
        }
    }
    hooks
}

/// Bind the `ctx.tools` / `ctx.executeTool()` runner to the session's tool pipeline.
fn bind_nested_tools(
    outcome: &ExtensionLoadOutcome,
    options: &ExtensionLoadOptions,
    manager: Option<Arc<crate::mcp::McpManager>>,
) {
    use crate::codemode_tool::CodemodeHost;

    if options.disabled {
        return;
    }
    let Some(slot) = outcome.runtime.nested_tools.clone() else {
        return;
    };
    let host = Arc::new(CodemodeHost::new(
        outcome.executor.clone(),
        reachable_tools(&outcome.runtime, manager.as_ref()),
        nested_hooks(&outcome.runtime),
        Some(crate::nested_tool_calls::agent_event_sink()),
    ));
    slot.install(
        host,
        options.cwd.clone(),
        options.session_environment.clone(),
    );
}

/// The built-in extensions a loaded extension replaced.
///
/// Upstream marks `codemode`, `tool-search` and `mcp` as `replaceable`
/// (`extensions/index.ts`): when another extension registers a tool, command
/// or flag with a name the built-in registers, the built-in is left out
/// instead of both fighting over the name (a third-party `/mcp` replaces the
/// built-in MCP support). Here the three are native and layered on after the
/// JS extensions load, so the rule is applied by name against what the
/// extensions registered: tool `codemode`, tool `tool_search`, command `mcp`.
/// `tool_search` is part of the MCP layer in this port, so replacing it
/// switches off that layer as well.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ReplacedBuiltins {
    pub(crate) codemode: bool,
    pub(crate) tool_search: bool,
    pub(crate) mcp: bool,
}

impl ReplacedBuiltins {
    /// Decide from the names the loaded extensions registered.
    pub(crate) fn from_names(tools: &[String], has_command: impl Fn(&str) -> bool) -> Self {
        let tool = |name: &str| tools.iter().any(|registered| registered == name);
        let tool_search = tool(crate::tool_search::TOOL_SEARCH_TOOL_NAME);
        Self {
            codemode: tool(crate::codemode_tool::CODEMODE_TOOL_NAME),
            tool_search,
            mcp: has_command("mcp") || tool_search,
        }
    }

    fn of(outcome: &ExtensionLoadOutcome) -> Self {
        Self::from_names(&outcome.tools, |name| {
            outcome.runtime.commands().iter().any(|c| c.name == name)
        })
    }

    /// One line per replaced built-in, worded like upstream's warning.
    fn warnings(&self) -> Vec<String> {
        let mut lines = Vec::new();
        let mut add = |builtin: &str, what: &str| {
            lines.push(format!(
                "pi: a loaded extension registers {what}, so built-in extension `{builtin}` was not loaded. \
                 Only have one or the other loaded at a time."
            ));
        };
        if self.codemode {
            add("codemode", "tool `codemode`");
        }
        if self.tool_search {
            add("tool-search", "tool `tool_search`");
        } else if self.mcp {
            add("mcp", "command `/mcp`");
        }
        lines
    }
}

/// Register the `codemode` tool like upstream's built-in extension does: inactive unless
/// `--tools` / `defaultTools` name it or MCP servers with `codemode` tools need it (unless
/// `autoEnableCodemode` is false). Off under `--no-extensions`, like the other built-ins.
///
/// Nested calls of scripts run through the permission gate of the running mode
/// ([`crate::codemode_tool::set_permission_gate`]) and the extensions' `tool_call` /
/// `tool_result` hooks.
fn register_codemode(
    outcome: &mut ExtensionLoadOutcome,
    options: &ExtensionLoadOptions,
    manager: Option<Arc<crate::mcp::McpManager>>,
) {
    use crate::codemode_tool::{
        codemode_active, wrap_executor, CodemodeConfig, CodemodeSetup, CODEMODE_PROMPT_GUIDELINES,
        CODEMODE_PROMPT_SNIPPET, CODEMODE_TOOL_NAME,
    };

    if options.disabled {
        return;
    }
    let needs_codemode = manager.as_ref().is_some_and(|m| m.needs_codemode());
    let auto_enable = manager.as_ref().is_none_or(|m| m.auto_enable_codemode());
    if !codemode_active(&options.tool_selection, needs_codemode, auto_enable) {
        if needs_codemode && !manager.as_ref().is_some_and(|m| m.tool_search_active()) {
            crate::startup_log::log_message(&format!(
                "pi: MCP tools are only reachable from the codemode or tool_search tool, but neither is active{}; they cannot be called.",
                if auto_enable { "" } else { " (autoEnableCodemode is false)" }
            ));
        }
        return;
    }
    let hooks = nested_hooks(&outcome.runtime);
    outcome.executor = wrap_executor(CodemodeSetup {
        inner: outcome.executor.clone(),
        reachable: reachable_tools(&outcome.runtime, manager.as_ref()),
        hooks,
        events: Some(crate::nested_tool_calls::agent_event_sink()),
        config: CodemodeConfig::load(&options.cwd),
        cwd: options.cwd.clone(),
        session: options.session_environment.clone(),
        max_concurrent_workers: None,
    });
    outcome.runtime.tool_prompts.push(RegisteredToolPrompt {
        name: CODEMODE_TOOL_NAME.to_string(),
        snippet: Some(CODEMODE_PROMPT_SNIPPET.to_string()),
        guidelines: CODEMODE_PROMPT_GUIDELINES
            .iter()
            .map(|g| g.to_string())
            .collect(),
    });
}

fn load_extensions(
    runtime: &tokio::runtime::Runtime,
    options: &ExtensionLoadOptions,
) -> ExtensionLoadOutcome {
    // The same filtered bundle backs the executor, the extension bridge and
    // the system prompt, so the tools the model is offered and the tools an
    // extension can delegate to cannot disagree.
    let builtin = Arc::new(
        BuiltinToolExecutor::new(
            options
                .tool_selection
                .select_builtin(crate::tools::default_tool_bundle()),
        )
        .with_session_slot(options.session_environment.clone()),
    );
    if options.disabled {
        return ExtensionLoadOutcome {
            executor: builtin,
            runtime: ExtensionRuntime::empty(),
            loaded: Vec::new(),
            tools: Vec::new(),
            overrides: Vec::new(),
            errors: Vec::new(),
            session_environment: options.session_environment.clone(),
        };
    }

    let mut search = js_loader::search_paths(options.home.as_deref(), &options.cwd);
    if !options.project_trusted {
        // Untrusted project: `.pi/extensions` is not a search root, but
        // the global and explicit CLI roots still are. This is the
        // one-pass counterpart of upstream's `loadProjectTrustExtensions`
        // bootstrap (which forces `projectTrusted = false` while it
        // gathers user / CLI extensions).
        search.project = None;
    }
    let request = ExtensionLoadRequest {
        search,
        explicit: options.explicit.clone(),
    };
    let cwd = options.cwd.display().to_string();
    let reload = options.reload;
    let mode = options.mode.clone();
    // `ctx.hasUI` tracks the *installed handler*, not the mode name: no
    // dialog bridge means the shim's non-interactive path (deny +
    // warn) is the truth, so a mode cannot claim a UI it cannot show.
    let has_ui = options.has_ui && (options.ui.is_some() || options.headless_ui.is_some());
    // The runner behind `@earendil-works/pi-ai/compat`'s built-in provider
    // factories. Built from the environment like `ProviderRouter`:
    // `options.apiKey` wins, then the provider's env vars.
    let pi_ai_runner: Arc<dyn pi_extensions::PiAiStreamRunner> =
        Arc::new(BuiltinPiAiStreamRunner::from_env());
    // `ctx.tools` / `ctx.executeTool()`: the runner exists before the final
    // executor does, so it is a slot that `load` binds afterwards.
    let nested_tools = Arc::new(NestedToolSlot::default());
    // The built-in autocomplete provider is published *after* the load pass
    // (the interactive loop owns it, and it needs the registered extension
    // commands), so the host gets an empty slot here and the same handle
    // travels back out through [`ExtensionRuntime`].
    let autocomplete_base = Arc::new(SessionAutocompleteBase::new());
    let autocomplete_base_host: Arc<dyn pi_extensions::AutocompleteBaseProvider> =
        autocomplete_base.clone();
    // The keybinding table `keyText` / `keyHint` / `rawKeyHint` resolve
    // against. Process-wide, so both `HostOptions` branches below get the
    // same handle — a key hint must not depend on whether the run is
    // interactive, since the extensions that render them load either way.
    let keybindings: Arc<dyn pi_extensions::KeybindingResolver> = Arc::new(ProcessKeybindings);
    // Compile the capability policy from the same candidate set the loader
    // will evaluate, before the host exists — the host takes the compiled
    // table, not the manifests.
    let discovery_started = std::time::Instant::now();
    let candidates = js_loader::configured_candidates(&request);
    tracing::debug!(
        target: "pi_extension",
        elapsed_ms = discovery_started.elapsed().as_millis() as u64,
        candidates = candidates.len(),
        "extension discovery finished",
    );
    let policy = Arc::new(js_loader::compile_policy(&candidates));
    let extension_fs_roots = js_loader::collect_extension_fs_roots(&candidates);
    // The capability-rollout stage, from `.pi/settings.json`. Discovered
    // from `options.cwd` rather than threaded in as a field so there is
    // one place the settings files are read and one answer per run — two
    // call sites reading `extensions.policyRollout` independently could
    // disagree about which stage the session is in.
    //
    // Default is `ReportOnly`: measure, refuse nothing. The gates are
    // always live; this only decides how far the *baseline* is allowed
    // to tighten them.
    let settings_sources = crate::config::ConfigSources::discover(&options.cwd);
    let rollout = pi_extensions::policy_rollout::PolicyRollout::new(
        crate::config::load_extension_policy_rollout(&settings_sources),
        crate::config::load_extension_capability_baseline(&settings_sources),
    );
    let mut host_options = match &options.ui {
        Some(ui) => {
            let mut host_options = HostOptions::default()
                .with_ui_handler(ui.handler())
                .with_timeout(INTERACTIVE_UI_TIMEOUT)
                .with_tool_context(ToolContext {
                    mode: mode.clone(),
                    has_ui,
                    cwd: cwd.clone(),
                    project_trusted: options.project_trusted,
                })
                .with_builtin_tool_runner(Arc::new(BuiltinToolBridge::new(builtin.clone())))
                .with_nested_tool_runner(nested_tools.clone())
                .with_builtin_model_catalog(
                    crate::extensions::model_catalog::builtin_model_catalog(),
                )
                .with_pi_ai_stream_runner(pi_ai_runner.clone())
                .with_autocomplete_base(autocomplete_base_host.clone())
                .with_keybinding_resolver(keybindings.clone())
                .with_policy(policy.clone());
            host_options.extension_fs_roots = Some(extension_fs_roots);
            host_options.rollout = Some(rollout.clone());
            if let Some(model_registry) = options.model_registry.clone() {
                host_options = host_options.with_model_registry(model_registry);
            }
            if let Some(region_host) = options.ui_region_host.clone() {
                host_options = host_options.with_ui_region_host(region_host.clone());
                host_options = host_options.with_sdk_toolkit(Arc::new(
                    sdk_toolkit::HostSdkToolkit::new(region_host.theme_slot())
                        .with_clipboard_outbox(region_host.clipboard_outbox()),
                ));
            }
            host_options
        }
        None => {
            let mut headless_options = HostOptions::default()
                .with_ui_handler(
                    options
                        .headless_ui
                        .as_ref()
                        .map(|ui| ui.handler.clone())
                        .unwrap_or_else(|| Arc::new(StderrUiHandler)),
                )
                .with_tool_context(ToolContext {
                    mode: mode.clone(),
                    has_ui,
                    cwd: cwd.clone(),
                    project_trusted: options.project_trusted,
                })
                .with_builtin_tool_runner(Arc::new(BuiltinToolBridge::new(builtin.clone())))
                .with_nested_tool_runner(nested_tools.clone())
                .with_builtin_model_catalog(
                    crate::extensions::model_catalog::builtin_model_catalog(),
                )
                .with_pi_ai_stream_runner(pi_ai_runner)
                .with_autocomplete_base(autocomplete_base_host)
                .with_keybinding_resolver(keybindings)
                .with_policy(policy);
            headless_options.extension_fs_roots = Some(extension_fs_roots);
            headless_options.rollout = Some(rollout);
            if let Some(ui) = options.headless_ui.as_ref() {
                headless_options = headless_options.with_ui_region_host(ui.region_host.clone());
            }
            if let Some(model_registry) = options.model_registry.clone() {
                headless_options = headless_options.with_model_registry(model_registry);
            }
            // A headless run has no frame loop, so nothing publishes a theme
            // into this slot. The toolkit still goes in: `sliceByColumn` and
            // `getLanguageFromPath` need no theme and are exactly as correct
            // here as they are in the TUI, and refusing them would make a
            // print-mode extension strictly less capable than an interactive
            // one for no reason. The two render helpers fall back to plain
            // text, which is the honest answer when there is no theme.
            headless_options = headless_options.with_sdk_toolkit(Arc::new(
                sdk_toolkit::HostSdkToolkit::new(Arc::new(Mutex::new(None))),
            ));
            headless_options
        }
    };
    // Applied after the split because a headless run has a session surface
    // too: `pi --print` gives its extensions the same eight `pi.*` getters
    // (answered from the empty view) and the same turn-control members, and
    // the bridge that answers them is a one-shot turn rather than a frame
    // loop. Leaving this inside the `Some(ui)` arm is what kept print-mode
    // extensions with no way to reach `ctx.abort()` at all.
    if let Some(session_state) = options.session_state.clone() {
        host_options = host_options.with_session_state(session_state);
    }

    let result = runtime.block_on(async {
        // Phase timings: the load is the process's startup critical path,
        // and the split between "boot the engine (runtime + prelude eval)"
        // and "load the candidates" decides which fix pays — a bytecode
        // cache shortens the load, nothing shortens the engine boot.
        let boot_started = std::time::Instant::now();
        let host = JsExtensionHost::with_options(host_options).await?;
        tracing::debug!(
            target: "pi_extension",
            elapsed_ms = boot_started.elapsed().as_millis() as u64,
            "extension host boot finished (runtime + prelude)",
        );
        let candidates_started = std::time::Instant::now();
        let mut outcome = js_loader::load_configured_extensions(
            host.clone(),
            &request,
            &options.mode,
            has_ui,
            &cwd,
        )
        .await;
        tracing::debug!(
            target: "pi_extension",
            elapsed_ms = candidates_started.elapsed().as_millis() as u64,
            "extension candidates loaded",
        );
        // Native (`.dylib` / `.so` / `.dll`, or a `native.json`
        // descriptor) extensions load alongside the JS ones. The JS
        // candidate walk already classified them out, so they are
        // gathered from the same roots plus the explicit CLI paths.
        // Loading runs the library, so it is gated on the same trust
        // decision the JS pass used (an untrusted project contributes no
        // `.pi/extensions` candidates below).
        {
            let native_paths = native_extension_candidates(&request);
            let (ids, native_errors) = host.load_native(&native_paths);
            for id in ids {
                tracing::info!(target: "pi_extension", id = %id, "native extension registered");
            }
            for (path, err) in native_errors {
                outcome
                    .errors
                    .push((path, js_loader::JsLoaderError::Eval(err.to_string())));
            }
        }
        // Upstream `project_trust` (`core/project-trust.ts`): when the project
        // has trust-requiring resources and no decision is saved, the
        // already-loaded global / explicit extensions may answer before the
        // project's own extensions are evaluated. Until LUM-1432 the Rust port
        // skipped the event entirely (see the `main.rs` note this replaces),
        // which is why a plugin could not implement the trust prompt.
        if !options.project_trusted
            && crate::trust::has_trust_requiring_project_resources(&options.cwd)
        {
            let extension_decision =
                ask_project_trust(&host, &options.cwd, &options.mode, has_ui).await;
            if let Some(trusted) = extension_decision {
                if trusted {
                    // Second pass: the project root the first pass deliberately
                    // left out. Same host, so handlers registered by global /
                    // explicit extensions stay live and see `session_start`
                    // below together with the project's own.
                    let project_request = ExtensionLoadRequest {
                        search: ExtensionSearchPaths {
                            global: None,
                            project: Some(options.cwd.join(".pi").join("extensions")),
                        },
                        explicit: Vec::new(),
                    };
                    let project = js_loader::load_configured_extensions(
                        host.clone(),
                        &project_request,
                        &options.mode,
                        has_ui,
                        &cwd,
                    )
                    .await;
                    outcome.entries.extend(project.entries);
                    outcome.errors.extend(project.errors);
                    // The project's native extensions load on the same
                    // trust decision that released its JS ones.
                    let (_, native_errors) =
                        host.load_native(&native_extension_candidates(&project_request));
                    for (path, err) in native_errors {
                        outcome
                            .errors
                            .push((path, js_loader::JsLoaderError::Eval(err.to_string())));
                    }
                }
            } else if has_ui {
                // No extension answered (every handler returned `undecided`,
                // or nobody subscribed). Fall back to the user-facing prompt
                // built from `getProjectTrustOptions`; a non-interactive
                // entry point stays untrusted, matching the upstream
                // `hasUI === false` short-circuit in `project-trust.ts`.
                if let Some(ui) = options.ui.as_ref() {
                    if let Some(option) =
                        prompt_user_for_project_trust(ui.handler(), &options.cwd).await
                    {
                        if option.trusted {
                            let project_request = ExtensionLoadRequest {
                                search: ExtensionSearchPaths {
                                    global: None,
                                    project: Some(options.cwd.join(".pi").join("extensions")),
                                },
                                explicit: Vec::new(),
                            };
                            let project = js_loader::load_configured_extensions(
                                host.clone(),
                                &project_request,
                                &options.mode,
                                has_ui,
                                &cwd,
                            )
                            .await;
                            outcome.entries.extend(project.entries);
                            outcome.errors.extend(project.errors);
                            let (_, native_errors) =
                                host.load_native(&native_extension_candidates(&project_request));
                            for (path, err) in native_errors {
                                outcome
                                    .errors
                                    .push((path, js_loader::JsLoaderError::Eval(err.to_string())));
                            }
                        }
                        // Persist the chosen option's writes (session-only
                        // rows carry no updates and are intentionally
                        // dropped here).
                        if !option.updates.is_empty() {
                            let store = crate::trust::ProjectTrustStore::new(
                                &crate::paths::agent_dir_or_default(),
                            );
                            let _ = store.set_many(&option.updates);
                        }
                    }
                }
            }
        }
        // Lifecycle event: extensions register their event handlers before
        // this fires, so `pi.on("session_start", …)` runs for every mode.
        //
        // A reload does not announce `startup`: the session did not start,
        // its extensions were replaced, and the caller that swaps the runtime
        // delivers `session_start(reload)` itself.
        if !reload {
            let _ = outcome
                .bridge
                .deliver(&ExtensionEvent::session_start())
                .await;
        }
        // Resource discovery runs right after the lifecycle event (once per
        // load), and only for extensions that subscribed: the paths it
        // returns extend the skill / prompt template bundle the mode builds
        // its system prompt from. `reload` loads report why they ran.
        let resources = outcome
            .bridge
            .discover_resources(if reload {
                ResourcesDiscoverReason::Reload
            } else {
                ResourcesDiscoverReason::Startup
            })
            .await;
        // The JS-side map is the source of truth for commands, so read
        // them back after the load (and the lifecycle dispatch) ran.
        let commands = host.registered_commands().await;
        let tool_prompts = host.registered_tool_prompts().await;
        // Which lifecycle events the loaded extensions actually subscribed
        // to; the runtime uses this to skip the fan-out for everything else.
        let subscribed_events: BTreeSet<String> =
            host.known_event_names().await.into_iter().collect();
        Ok::<_, pi_extensions::ExtensionError>((
            host,
            outcome,
            commands,
            tool_prompts,
            resources,
            subscribed_events,
        ))
    });

    match result {
        Ok((host, outcome, commands, tool_prompts, resources, subscribed_events)) => {
            let loaded: Vec<PathBuf> = outcome.entries.iter().map(|e| e.source.clone()).collect();
            let errors: Vec<(PathBuf, String)> = outcome
                .errors
                .iter()
                .map(|(p, e)| (p.clone(), e.to_string()))
                .collect();
            let registered: Vec<pi_protocol::ToolDefinition> = host
                .registered_tools()
                .into_iter()
                .filter(|tool| options.tool_selection.allows_extension(&tool.name))
                .filter(|tool| {
                    active_on_registration(tool, &options.tool_selection) || is_script_only(tool)
                })
                .collect();
            // The loader's snapshot: the declarations plus the streaming
            // handle they came with.
            let providers = host.registered_providers();
            let executor = Arc::new(ExtensionToolExecutor::new(
                builtin.clone(),
                host.clone(),
                registered.clone(),
            ));
            let overrides = executor.overridden_builtins();
            let tools: Vec<String> = executor
                .extension_tools()
                .iter()
                .filter(|tool| !is_script_only(tool))
                .map(|tool| tool.name.clone())
                .collect();
            let extension_reach = Arc::new(crate::extensions::reach::ExtensionReach::new(
                executor.clone(),
            ));
            let executor: Arc<dyn ToolExecutor> = executor;
            // P2-7: load the `grok-mermaid` fixture into the host's
            // pure lane so ```mermaid fences in assistant bodies can
            // route through it. The load is non-fatal: a missing or
            // broken fixture leaves the runtime with `mermaid = None`
            // and the message body falls back to fence code blocks.
            let mermaid = runtime.block_on(crate::markdown_transform::GrokMermaidRenderer::load(
                Arc::new(host.clone()),
                runtime.handle().clone(),
            ));
            // The markdown transformer adapter reads the registration count
            // after every extension has run — the same point upstream's
            // runner snapshot freezes the chain. `None` (the common case)
            // means the render path never crosses into JS for transforms.
            let markdown_transformer = runtime.block_on(
                crate::markdown_transform::ExtensionMarkdownTransformer::load(
                    Arc::new(host.clone()),
                    runtime.handle().clone(),
                ),
            );
            ExtensionLoadOutcome {
                executor,
                runtime: ExtensionRuntime {
                    host: Some(host),
                    commands,
                    tool_prompts,
                    providers,
                    resources,
                    mode,
                    has_ui,
                    cwd,
                    subscribed_events,
                    autocomplete_base,
                    mermaid: Some(mermaid),
                    markdown_transformer,
                    error_sink: None,
                    mcp_seen: Arc::default(),
                    virtual_models_seen: Arc::default(),
                    nested_tools: Some(nested_tools.clone()),
                    extension_reach: Some(extension_reach),
                },
                loaded,
                tools,
                overrides,
                errors,
                session_environment: options.session_environment.clone(),
            }
        }
        Err(err) => ExtensionLoadOutcome {
            executor: builtin,
            runtime: ExtensionRuntime::empty(),
            loaded: Vec::new(),
            tools: Vec::new(),
            overrides: Vec::new(),
            errors: vec![(
                options.cwd.clone(),
                format!("extension host unavailable: {err}"),
            )],
            session_environment: options.session_environment.clone(),
        },
    }
}

/// Ask the loaded extensions whether an otherwise-untrusted project may load.
///
/// Returns `Some(true / false)` when a handler answered, `None` when nobody
/// subscribed, every handler was `undecided`, or the dispatch failed. The
/// first `yes` / `no` wins and later handlers are ignored, matching
/// `ExtensionRunner.emitProjectTrust` in
/// `packages/coding-agent/src/core/extensions/runner.ts:212`.
///
/// `remember: true` persists the answer through the project trust store
/// (`project-trust.ts:66-70`); a failed write is ignored — the in-memory
/// decision still governs this process.
async fn ask_project_trust(
    host: &JsExtensionHost,
    cwd: &std::path::Path,
    mode: &str,
    has_ui: bool,
) -> Option<bool> {
    if !host
        .known_event_names()
        .await
        .iter()
        .any(|name| name == "project_trust")
    {
        return None;
    }
    let cwd_text = cwd.display().to_string();
    let event = ExtensionEvent::ProjectTrust {
        cwd: cwd_text.clone(),
    };
    let outcome = host
        .emit_event_with(&event, Some(mode), has_ui, &cwd_text)
        .await
        .ok()?;
    // Upstream reports each throwing handler as `Extension "<path>"
    // project_trust error: <message>` and carries on with the next handler
    // (`project-trust.ts` -> `onExtensionError`). The shim already continued;
    // this is the report. Startup has no error sink yet, so it goes to the
    // startup log.
    for error in &outcome.errors {
        crate::startup_log::log_message(&format!(
            "Extension project_trust error: {}",
            error.message
        ));
    }
    let mut decision = None;
    let mut remember = false;
    for result in &outcome.results {
        let answer = match result.get("trusted").and_then(|value| value.as_str()) {
            Some("yes") => Some(true),
            Some("no") => Some(false),
            // `undecided` (and anything unrecognised) falls through.
            _ => None,
        };
        let Some(answer) = answer else {
            continue;
        };
        decision = Some(answer);
        remember = result.get("remember").and_then(|value| value.as_bool()) == Some(true);
        break;
    }
    if remember {
        if let Some(value) = decision {
            let store = crate::trust::ProjectTrustStore::new(&crate::paths::agent_dir_or_default());
            let _ = store.set(cwd, Some(value));
        }
    }
    decision
}

/// Fall back to the user-facing prompt when extensions did not answer.
///
/// Mirrors `selectProjectTrustOption` + `saveProjectTrustPromptResult`
/// from `core/project-trust.ts`: the dialog shows the rows produced by
/// [`crate::trust::get_project_trust_options`], the caller picks one by
/// label, and we return the matching [`ProjectTrustOption`] so the caller
/// can apply its writes (or honour its `session_only` flag by leaving the
/// store alone).
async fn prompt_user_for_project_trust(
    ui_handler: Arc<dyn UiHandler>,
    cwd: &std::path::Path,
) -> Option<crate::trust::ProjectTrustOption> {
    let options = crate::trust::get_project_trust_options(cwd, true);
    let labels: Vec<String> = options.iter().map(|opt| opt.label.clone()).collect();
    let prompt = format!(
        "Trust project folder?\n{}\n\nThis allows pi to load .pi settings and resources, install missing project packages, and execute project extensions.",
        cwd.display()
    );
    let selected = ui_handler.select(&prompt, &labels).await?;
    options.into_iter().find(|opt| opt.label == selected)
}

/// Resolve the paths named on the command line.
///
/// Every native extension path a load request names.
///
/// Mirrors [`ExtensionLoadRequest`]'s candidate walk (explicit paths
/// first, then the default search roots) and keeps only the native ones,
/// so the JS loader and the native loader see the same directory tree
/// without one handing the other a file it cannot run.
fn native_extension_candidates(request: &ExtensionLoadRequest) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    for source in &request.explicit {
        if source.path.is_dir() {
            paths.extend(
                pi_extensions::discovery::discover_explicit_dir(&source.path)
                    .into_iter()
                    .filter(|entry| pi_extensions::is_native_candidate(entry)),
            );
        } else if pi_extensions::is_native_candidate(&source.path) {
            paths.push(source.path.clone());
        }
    }
    paths.extend(request.search.native_candidates());
    paths
}

/// `-e <path>` and `--extensions-dir <dir>` are both just explicit search
/// roots: a file loads itself, a directory is walked. Keeping them in one
/// list means the loader has a single de-duplication rule.
pub fn explicit_paths(extension: &[PathBuf], extensions_dir: &[PathBuf]) -> Vec<ExtensionSource> {
    let mut paths = Vec::with_capacity(extension.len() + extensions_dir.len());
    paths.extend(extension.iter().cloned().map(ExtensionSource::loose));
    paths.extend(extensions_dir.iter().cloned().map(ExtensionSource::loose));
    paths
}

/// Apply the providers extensions registered via `pi.registerProvider` to
/// [`ProviderRouter`] and the process model catalog.
///
/// This is the application-layer half of the bridge: the JS host stores the
/// raw config (string `apiKey` included), and this function turns each entry
/// into a streaming adapter plus `pi_ai::Models` entries so `require(&model)`
/// can resolve a model that only an extension knows about.
///
/// Both registration shapes are handled:
///
/// * a **declarative** provider (`api` + `apiKey` + `models`) becomes one of
///   the built-in adapters, exactly like the pre-`streamSimple` behaviour;
/// * a **handler-owned** provider (`streamSimple`, or the native `Provider`
///   object overload) becomes an [`ExtensionStreamFn`], so the request is
///   streamed by the extension's own code instead of a host adapter. Its
///   `api` only names the wire family the handler speaks, so it may be one
///   this build has no adapter for.
///
/// The credential order is `stored credential → declared apiKey → (nothing)`
/// — the same "a stored credential owns the provider, the declaration only
/// matters when nothing is stored" policy [`pi_ai::resolve_provider_auth`]
/// applies to the built-ins. A stored OAuth credential stands in for the
/// `oauth.getApiKey` handler this build cannot yet run host-side (see
/// [`resolve_registered_provider_key`]).
///
/// A config whose key cannot be used (or whose `api` this build cannot stream
/// and that brings no handler) is **skipped with a warning**, the same
/// "unconfigured provider is absent, not broken" policy the built-in router
/// uses.
///
/// Returns the provider ids that were applied, in registration order.
pub fn apply_registered_providers(
    router: &mut ProviderRouter,
    models: &mut Models,
    providers: RegisteredProviders,
) -> Vec<String> {
    apply_registered_providers_core(
        router,
        models,
        providers.configs(),
        providers.host(),
        &|name| std::env::var(name).ok(),
    )
}

/// [`apply_registered_providers`] with an injectable environment, so tests
/// exercise the `$VAR` branches without mutating process state.
///
/// No host is attached, so a `streamSimple` provider is skipped with a
/// warning: its streaming lives in the JS host, and a provider that can never
/// answer a request is better left out of the router than registered to fail
/// every turn.
pub fn apply_registered_providers_with_env(
    router: &mut ProviderRouter,
    models: &mut Models,
    providers: &[RegisteredProviderConfig],
    get_env: &dyn Fn(&str) -> Option<String>,
) -> Vec<String> {
    apply_registered_providers_core(router, models, providers, None, get_env)
}

/// Shared body of the two entry points above.
fn apply_registered_providers_core(
    router: &mut ProviderRouter,
    models: &mut Models,
    providers: &[RegisteredProviderConfig],
    host: Option<&JsExtensionHost>,
    get_env: &dyn Fn(&str) -> Option<String>,
) -> Vec<String> {
    let mut applied = Vec::new();
    for config in providers {
        // A handler-owned provider does not need a family this build streams:
        // the extension implements the wire protocol itself. That includes
        // naming *no* family at all — upstream's native `Provider` object
        // carries its own `stream` and its own models, which is what
        // `@llmgates_api/pi-llmgates-provider` passes to `registerProvider`
        // (`dist/compat/index.js` builds the object and its catalog arrives
        // later, so there is no family to borrow at registration time). An
        // api-less registration is only unanswerable for a handler-less one,
        // where the host would have to pick an adapter and has nothing to go on.
        let handler_owned = config.is_handler_owned();
        let resolved_api_name = resolve_registered_provider_api_name(config, models);
        if resolved_api_name.is_none() && !handler_owned {
            tracing::warn!(
                provider = %config.name,
                "extension-registered provider has no `api` and does not override a built-in provider; skipping"
            );
            continue;
        }
        // Empty for the handler-owned provider that named no family: each of
        // its models carries its own `api` (see `declared_model_apis`), and the
        // host never has to route the request itself.
        let api_name = resolved_api_name.unwrap_or_default();
        // `None` for an api family with no host adapter. Only a handler-owned
        // provider may declare one of those; the pre-check keeps the warning
        // precise instead of "no host adapter", which would misdescribe it.
        let canonical = canonical_api(&api_name);
        if !handler_owned && canonical.is_none() {
            tracing::warn!(
                provider = %config.name,
                api = %api_name,
                "extension-registered provider names an api this build cannot stream and brings no `streamSimple` handler; skipping"
            );
            continue;
        }
        let api_key = match resolve_registered_provider_key(router, config, get_env) {
            Ok(key) => key,
            Err(error) => {
                tracing::warn!(
                    provider = %config.name,
                    %error,
                    "extension-registered provider apiKey could not be resolved; skipping"
                );
                continue;
            }
        };
        let api_key_for_headers = api_key.clone();
        if handler_owned {
            let Some(host) = host else {
                tracing::warn!(
                    provider = %config.name,
                    "extension-registered provider streams through a `streamSimple` handler but no extension host is attached; skipping"
                );
                continue;
            };
            let adapter = ExtensionStreamFn::new(
                &config.name,
                config.base_url.clone(),
                api_key,
                declared_model_apis(config),
                host.clone(),
            );
            router.register_stream_fn(&config.name, Arc::new(adapter));
            apply_registered_provider_headers(router, config, api_key_for_headers.as_deref());
            // The catalog entry is what makes `pi --model <provider>/<id>` and
            // the `/model` selector able to pick the provider up.
            register_extension_models(models, config, &api_name);
            applied.push(config.name.clone());
            continue;
        }
        let api = canonical.expect("checked above");
        match router.register_provider(&config.name, api, config.base_url.clone(), api_key) {
            Ok(()) => {
                apply_registered_provider_headers(router, config, api_key_for_headers.as_deref());
                register_extension_models(models, config, &api_name);
                applied.push(config.name.clone());
            }
            Err(error) => {
                tracing::warn!(
                    provider = %config.name,
                    %error,
                    "extension-registered provider could not be registered; skipping"
                );
            }
        }
    }
    applied
}

/// Whether `tool` is active once registered (upstream `ToolDefinition.defaultActive` /
/// `exposure`). Only `direct` and `model-only` tools (and tools declaring neither) are ever
/// active on registration: `hidden` is never active, and `codemode` / `deferred` tools are
/// callable from scripts without being declared (see [`crate::extensions::reach`]). A tool with
/// `defaultActive: false` is active only when `--tools` or `defaultTools` name it.
fn active_on_registration(
    tool: &pi_protocol::ToolDefinition,
    selection: &crate::tools::ToolSelection,
) -> bool {
    let metadata = tool.metadata.as_ref();
    let exposure = metadata
        .and_then(|m| m.get("exposure"))
        .and_then(serde_json::Value::as_str);
    let default_active = metadata
        .and_then(|m| m.get("defaultActive"))
        .and_then(serde_json::Value::as_bool);
    if matches!(exposure, Some("hidden" | "codemode" | "deferred")) {
        return false;
    }
    default_active != Some(false) || selection.names_extension(&tool.name)
}

/// Layer `ProviderConfig.headers` / `authHeader` over the adapters just registered for
/// `config`, like `models.json` providers get (`ConfigHeadersStreamFn`): the configured headers
/// (values may be `$VAR` / `!command`) go on every request, `authHeader` adds
/// `Authorization: Bearer <apiKey>`, and caller headers win.
fn apply_registered_provider_headers(
    router: &ProviderRouter,
    config: &RegisteredProviderConfig,
    resolved_api_key: Option<&str>,
) {
    if config.headers.is_none() && !config.auth_header {
        return;
    }
    let auth_key = config
        .auth_header
        .then(|| {
            resolved_api_key
                .filter(|key| !key.is_empty())
                .map(str::to_string)
                .or_else(|| config.api_key.clone())
        })
        .flatten();
    router.wrap_provider_adapters(&config.name, |adapter| {
        pi_ai::model_config::ConfigHeadersStreamFn::shared(
            adapter,
            config.headers.clone(),
            auth_key.clone(),
            None,
        )
    });
}

/// Pick the api family name for a registration: the declared `api` when
/// present, otherwise the family of the provider that already answers to that
/// id (a `baseUrl`-only override, which the host accepts). `None` when neither
/// is available.
///
/// The fallback is not limited to [`BUILTIN_PROVIDERS`] on purpose. A provider
/// that only the *process catalog* knows — `llm`, `lumos`, `sub` arrive that
/// way, through `models-store.json` — has a wire family too, and a real
/// extension (`@llmgates_api/pi-llmgates-provider`) overrides exactly that kind
/// of provider with a `baseUrl`-only registration. Reading only the built-in
/// table sent that registration down the "has no `api`" path, so the provider
/// was skipped even though the catalog already knew how to talk to it.
fn resolve_registered_provider_api_name(
    config: &RegisteredProviderConfig,
    models: &Models,
) -> Option<String> {
    if let Some(raw) = config
        .api
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(raw.to_string());
    }
    if let Some(spec) = BUILTIN_PROVIDERS.iter().find(|spec| spec.id == config.name) {
        return Some(api_wire_name(spec.api).to_string());
    }
    models
        .iter()
        .find(|(provider, _)| provider.0 == config.name)
        .map(|(_, model)| api_wire_name(model.api).to_string())
}

/// Map a declared family name onto the [`Api`] this build streams.
///
/// `None` for a family with no adapter (a handler-owned provider may declare
/// one of those: the extension streams it itself).
fn canonical_api(name: &str) -> Option<Api> {
    match name {
        "anthropic-messages" => Some(Api::AnthropicMessages),
        "openai-responses" => Some(Api::OpenAiResponses),
        "openai-completions" | "openai-chat-completions" => Some(Api::OpenAiChatCompletions),
        "google-generative-ai" => Some(Api::GoogleGenerativeAi),
        _ => None,
    }
}

/// What a credential store holds for one provider.
enum StoredCredential {
    /// The key of a stored api-key credential.
    ApiKey(String),
    /// The access token of a stored OAuth credential. What the extension's
    /// `oauth.getApiKey` would hand back, and what an adapter — or the
    /// extension's own `streamSimple` handler — can send as the credential.
    OauthAccess(String),
    /// Nothing stored.
    None,
}

/// Resolve the credential one extension-declared provider registers with.
///
/// The order is `stored credential → declared apiKey → (nothing)`:
///
/// 1. A **stored credential owns the provider** — the first step
///    [`pi_ai::resolve_provider_auth`] takes for a built-in. The store is read
///    directly here because [`pi_ai::provider_auth_for`] only knows the
///    built-in registry, so an extension provider has no `ProviderAuth` entry
///    for the resolver to walk. A stored OAuth credential contributes its
///    access token: upstream's provider `oauth.getApiKey` produces exactly
///    that, and it is the credential the request needs until the port grows a
///    host-side refresh loop.
/// 2. Otherwise the declaration's `apiKey`, via [`resolve_extension_api_key`]
///    (a literal, or `$VAR` / `${VAR}` through the process environment).
/// 3. Otherwise `Ok(None)`: the provider registers with an empty key, which is
///    the honest answer for an `oauth`-declared or `streamSimple`-owned
///    provider that supplies its credential from the extension side. A
///    `!command` key is an `Err`, and the caller skips the provider.
fn resolve_registered_provider_key(
    router: &ProviderRouter,
    config: &RegisteredProviderConfig,
    get_env: &dyn Fn(&str) -> Option<String>,
) -> Result<Option<String>, String> {
    match read_stored_credential(router, &config.name) {
        StoredCredential::ApiKey(key) => return Ok(Some(key)),
        StoredCredential::OauthAccess(access) => return Ok(Some(access)),
        StoredCredential::None => {}
    }
    resolve_extension_api_key(config.api_key.as_deref(), get_env)
}

/// Read the credential store for `provider_id`, narrowing it to a usable key.
///
/// A store failure is logged and treated as "nothing stored": the declaration
/// still gets its chance, so a broken store degrades a provider instead of
/// hiding it.
fn read_stored_credential(router: &ProviderRouter, provider_id: &str) -> StoredCredential {
    let stored = block_on(router.credential_store().read(provider_id, None));
    match stored {
        Ok(Some(pi_ai::Credential::ApiKey(credential))) => credential
            .key
            .filter(|key| !key.is_empty())
            .map(StoredCredential::ApiKey)
            .unwrap_or(StoredCredential::None),
        Ok(Some(pi_ai::Credential::OAuth(credential))) => {
            if credential.access.is_empty() {
                StoredCredential::None
            } else {
                StoredCredential::OauthAccess(credential.access)
            }
        }
        Ok(None) => StoredCredential::None,
        Err(error) => {
            tracing::warn!(
                provider = %provider_id,
                %error,
                "reading the credential store failed; falling back to the provider declaration"
            );
            StoredCredential::None
        }
    }
}

/// [`StreamFn`] that streams one extension-registered provider through the
/// extension's own `streamSimple` handler.
///
/// The handler lives in the JS host, so this adapter serialises the Rust
/// `Model` / `Context` / [`SimpleStreamOptions`] triple into the upstream JSON
/// shapes the shim parses, calls
/// [`JsExtensionHost::invoke_provider_stream_simple`], and turns the decoded
/// events into the stream `pi-agent-core` consumes.
///
/// The `api` the handler sees is the one that model was registered with, per
/// `declared_model_apis`, falling back to the family the catalog resolved:
/// upstream's `streamSimple` implementations switch on `model.api`, and a
/// provider may mix families (`pi-ai`'s `GenericModelEntry` allows it), so a
/// single provider-level string would send some model down the wrong wire
/// protocol. The declared string is carried rather than the catalog's family
/// because a provider may name a family this build has no [`Api`] variant for
/// (the catalog then resolves it by provider name, losing the original).
///
/// Two divergences from a built-in adapter are documented in
/// `crates/pi-extensions/docs/SDK_MODULES.md`:
///
/// * the host call **drains the handler's async iterator before returning**,
///   so events keep their order but arrive in one batch; and
/// * cancellation is checked before the handler starts, not observed
///   mid-stream — the QuickJS call is already in flight by then, and the host's
///   own deadline is what bounds it.
pub struct ExtensionStreamFn {
    host: JsExtensionHost,
    provider: String,
    base_url: String,
    api_key: String,
    /// Model id → the api family that model declared, empty when the
    /// registration named none.
    model_apis: HashMap<String, String>,
}

impl std::fmt::Debug for ExtensionStreamFn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExtensionStreamFn")
            .field("provider", &self.provider)
            .field("baseUrl", &self.base_url)
            .field("api", &self.model_apis)
            .finish_non_exhaustive()
    }
}

impl ExtensionStreamFn {
    /// Build an adapter for `provider` from its registration.
    ///
    /// `model_apis` is [`declared_model_apis`] of the same registration.
    pub fn new(
        provider: impl Into<String>,
        base_url: Option<String>,
        api_key: Option<String>,
        model_apis: HashMap<String, String>,
        host: JsExtensionHost,
    ) -> Self {
        Self {
            host,
            provider: provider.into(),
            base_url: base_url.unwrap_or_default(),
            api_key: api_key.unwrap_or_default(),
            model_apis,
        }
    }
}

#[async_trait::async_trait]
impl StreamFn for ExtensionStreamFn {
    async fn stream_simple(
        &self,
        model: &Model,
        ctx: &Context,
        options: &SimpleStreamOptions,
    ) -> Result<AssistantMessageEventStream, StreamError> {
        if options
            .signal
            .as_ref()
            .is_some_and(|signal| signal.is_cancelled())
        {
            return Ok(aborted_stream());
        }
        let model_json = extension_model_json(
            model,
            &self.provider,
            &self.base_url,
            self.model_apis.get(&model.id).map(String::as_str),
        );
        let context_json = extension_context_json(ctx);
        let options_json = extension_options_json(options, &self.api_key, &self.base_url);
        let events = match self
            .host
            .invoke_provider_stream_simple(
                &self.provider,
                &model_json.to_string(),
                &context_json.to_string(),
                &options_json.to_string(),
            )
            .await
        {
            Ok(events) => events,
            Err(error) => {
                // The trait forbids reporting a request failure as a stream
                // error, so a host-side failure becomes the same
                // `Error` + `Done { stop_reason: Error }` tail a provider
                // adapter emits for a transport failure.
                let message = format!("extension provider `{}` failed: {error}", self.provider);
                vec![
                    AssistantMessageEvent::Error { message },
                    AssistantMessageEvent::Done {
                        content: Vec::new(),
                        stop_reason: StopReason::Error,
                        usage: Usage::default(),
                    },
                ]
            }
        };
        Ok(Box::pin(futures::stream::iter(events.into_iter().map(Ok))))
    }
}

/// The two-element tail a cancelled request produces.
fn aborted_stream() -> AssistantMessageEventStream {
    Box::pin(futures::stream::iter([
        Ok(AssistantMessageEvent::Aborted),
        Ok(AssistantMessageEvent::Done {
            content: Vec::new(),
            stop_reason: StopReason::Aborted,
            usage: Usage::default(),
        }),
    ]))
}

/// The upstream `Model` shape a `streamSimple` handler receives.
///
/// `api` is `declared_api` — the family the model was registered with — when
/// the registration named one, and the family the catalog resolved otherwise.
/// Upstream handlers switch on exactly this field
/// (`@llmgates_api/pi-llmgates-provider` picks its HTTP adapter out of
/// `COMPAT_API_STREAMS[model.api]`), and a provider may mix families, so the
/// per-model value is the only correct one.
fn extension_model_json(
    model: &Model,
    provider: &str,
    base_url: &str,
    declared_api: Option<&str>,
) -> serde_json::Value {
    let mut value = serde_json::json!({
        "id": model.id,
        "name": model.label.clone().unwrap_or_else(|| model.id.clone()),
        "provider": provider,
        "api": declared_api.unwrap_or_else(|| api_wire_name(model.api)),
    });
    if !base_url.is_empty() {
        value["baseUrl"] = serde_json::Value::from(base_url);
    }
    if model.context_window > 0 {
        value["contextWindow"] = serde_json::Value::from(model.context_window);
    }
    if model.max_output_tokens > 0 {
        value["maxTokens"] = serde_json::Value::from(model.max_output_tokens);
    }
    value
}

/// The upstream `Context` shape: `systemPrompt`, `messages`, `tools`.
fn extension_context_json(ctx: &Context) -> serde_json::Value {
    serde_json::json!({
        "systemPrompt": ctx.system_prompt,
        "messages": ctx
            .messages
            .iter()
            .map(extension_message_json)
            .collect::<Vec<_>>(),
        "tools": ctx
            .tools
            .iter()
            .map(extension_tool_json)
            .collect::<Vec<_>>(),
    })
}

/// One message in the upstream shape.
///
/// A tool result is a flat `role: "toolResult"` message upstream, not a
/// content block, which is also how `pi_ai::ext_bridge::context_from_js`
/// reads one back.
fn extension_message_json(message: &Message) -> serde_json::Value {
    if message.role == Role::Tool {
        let result = message.content.iter().find_map(|block| match block {
            Content::ToolResult(result) => Some(result),
            _ => None,
        });
        let Some(result) = result else {
            return serde_json::json!({ "role": "toolResult", "content": "" });
        };
        let mut value = serde_json::json!({
            "role": "toolResult",
            "toolCallId": result.tool_call_id,
            "content": content_text(&result.content),
            "isError": result.is_error,
        });
        if let Some(details) = &result.details {
            value["details"] = details.clone();
        }
        if let Some(names) = &result.added_tool_names {
            value["addedToolNames"] = serde_json::Value::from(names.clone());
        }
        return value;
    }
    let mut value = serde_json::json!({
        "role": match message.role {
            Role::System => "system",
            Role::User => "user",
            Role::Assistant => "assistant",
            Role::Tool => unreachable!("handled above"),
        },
        "content": message
            .content
            .iter()
            .filter_map(extension_block_json)
            .collect::<Vec<_>>(),
    });
    if let Some(model) = &message.model {
        value["model"] = serde_json::Value::from(model.as_str());
    }
    value
}

/// One content block in the upstream shape. Tool results are dropped here:
/// they carry their own message role.
fn extension_block_json(content: &Content) -> Option<serde_json::Value> {
    match content {
        Content::Text(text) => Some(serde_json::json!({"type": "text", "text": text.text})),
        Content::Image(image) => Some(serde_json::json!({
            "type": "image",
            "data": image.data,
            "mimeType": image.mime_type,
        })),
        Content::ToolCall(call) => Some(serde_json::json!({
            "type": "toolCall",
            "id": call.id,
            "name": call.name,
            "arguments": call.arguments,
        })),
        Content::Thinking(thinking) => {
            let mut value = serde_json::to_value(thinking).unwrap_or_default();
            value["type"] = serde_json::json!("thinking");
            Some(value)
        }
        Content::ToolResult(_) => None,
    }
}

/// Flatten a tool-result content block into the string upstream stores on the
/// message.
fn content_text(content: &Content) -> String {
    match content {
        Content::Text(text) => text.text.clone(),
        _ => String::new(),
    }
}

/// One tool definition in the upstream shape (`description` is optional).
fn extension_tool_json(tool: &pi_protocol::ToolDefinition) -> serde_json::Value {
    let mut value = serde_json::json!({
        "name": tool.name,
        "description": tool.description,
        "parameters": tool.parameters,
    });
    if !tool.label.is_empty() {
        value["label"] = serde_json::Value::from(tool.label.as_str());
    }
    if let Some(metadata) = &tool.metadata {
        value["metadata"] = metadata.clone();
    }
    value
}

/// The upstream `SimpleStreamOptions` a `streamSimple` handler receives.
///
/// `apiKey` / `baseUrl` are added because the handler owns the HTTP request:
/// without them it would have to re-resolve the credential the host already
/// resolved (upstream's own `streamSimple` implementations read exactly these
/// two fields off the options).
fn extension_options_json(
    options: &SimpleStreamOptions,
    api_key: &str,
    base_url: &str,
) -> serde_json::Value {
    let mut value = serde_json::Map::new();
    if let Some(temperature) = options.temperature {
        value.insert("temperature".into(), serde_json::Value::from(temperature));
    }
    if let Some(max_tokens) = options.max_tokens {
        value.insert("maxTokens".into(), serde_json::Value::from(max_tokens));
    }
    if !api_key.is_empty() {
        value.insert("apiKey".into(), serde_json::Value::from(api_key));
    }
    if !base_url.is_empty() {
        value.insert("baseUrl".into(), serde_json::Value::from(base_url));
    }
    serde_json::Value::Object(value)
}

/// Feed the extension's `models` array into the catalog under `config.name`.
///
/// Upstream's `ProviderModelConfig` uses camelCase (`name`, `contextWindow`,
/// `maxTokens`); `pi_ai::Models::register_provider_json` reads the Rust-port
/// snake_case shape. Normalising here (rather than teaching the loader both
/// spellings) keeps the catalog parser unchanged and still lets
/// `get_model(provider, id)` hit the extension's entries.
fn register_extension_models(models: &mut Models, config: &RegisteredProviderConfig, api: &str) {
    let serde_json::Value::Array(entries) = &config.models else {
        return;
    };
    if entries.is_empty() {
        return;
    }
    let normalized: Vec<serde_json::Value> = entries
        .iter()
        .map(|entry| normalize_extension_model(entry, api))
        .collect();
    for entry in entries {
        if let Some((id, meta)) = extension_model_meta(entry) {
            pi_ai::model_meta::register_model_meta(&config.name, &id, meta);
        }
    }
    let envelope = serde_json::json!({ "provider": config.name, "models": normalized });
    if let Err(error) =
        models.register_provider_json(&ProviderId::new(config.name.clone()), &envelope.to_string())
    {
        tracing::warn!(
            provider = %config.name,
            %error,
            "extension-registered provider models could not be parsed; catalog entry skipped"
        );
    }
}

/// The request-shaping metadata (`reasoning`, `input`, `thinkingLevelMap`,
/// `compat`) of one extension model entry; the catalog entry has no room for
/// them, so they go to the `pi_ai::model_meta` overrides.
fn extension_model_meta(
    entry: &serde_json::Value,
) -> Option<(String, pi_ai::model_meta::ModelMeta)> {
    let object = entry.as_object()?;
    let id = object.get("id")?.as_str()?.to_string();
    let reasoning = object.get("reasoning").and_then(|v| v.as_bool());
    let input_image = object
        .get("input")
        .and_then(|v| v.as_array())
        .map(|input| input.iter().any(|i| i.as_str() == Some("image")));
    let thinking_level_map = object
        .get("thinkingLevelMap")
        .map(pi_ai::model_meta::ThinkingLevelMap::from_json)
        .unwrap_or_default();
    let compat = object
        .get("compat")
        .and_then(|v| v.as_object())
        .cloned()
        .unwrap_or_default();
    if reasoning.is_none()
        && input_image.is_none()
        && thinking_level_map.is_empty()
        && compat.is_empty()
    {
        return None;
    }
    Some((
        id,
        pi_ai::model_meta::ModelMeta {
            reasoning,
            input_image,
            thinking_level_map,
            compat,
            ..Default::default()
        },
    ))
}

/// Map each registered model id to the api family its entry declared.
///
/// [`normalize_extension_model`] feeds the same `api` into the catalog, but the
/// catalog can only keep it when the name is one of [`Api`]'s; a family with no
/// variant (a provider's own wire protocol) is resolved by provider name there
/// and the declared string is lost. Carrying it separately is what lets a
/// `streamSimple` handler be handed back exactly what it registered — the same
/// string upstream's `streamSimple(model, …)` would carry in `model.api`.
fn declared_model_apis(config: &RegisteredProviderConfig) -> HashMap<String, String> {
    let serde_json::Value::Array(entries) = &config.models else {
        return HashMap::new();
    };
    entries
        .iter()
        .filter_map(|entry| {
            let id = entry.get("id")?.as_str()?;
            let api = entry.get("api")?.as_str()?;
            let api = api.trim();
            (!api.is_empty()).then(|| (id.to_string(), api.to_string()))
        })
        .collect()
}

/// Map one upstream `ProviderModelConfig` entry onto the Rust catalog shape.
fn normalize_extension_model(entry: &serde_json::Value, api: &str) -> serde_json::Value {
    let Some(object) = entry.as_object() else {
        return entry.clone();
    };
    let mut model = serde_json::Map::new();
    if let Some(id) = object.get("id").and_then(|value| value.as_str()) {
        model.insert("id".into(), id.into());
    }
    if let Some(label) = object
        .get("name")
        .or_else(|| object.get("label"))
        .and_then(|value| value.as_str())
    {
        model.insert("label".into(), label.into());
    }
    if let Some(window) = object
        .get("contextWindow")
        .or_else(|| object.get("context_window"))
        .and_then(|value| value.as_u64())
    {
        model.insert("context_window".into(), window.into());
    }
    if let Some(max) = object
        .get("maxTokens")
        .or_else(|| object.get("max_output_tokens"))
        .and_then(|value| value.as_u64())
    {
        model.insert("max_output_tokens".into(), max.into());
    }
    let model_api = object
        .get("api")
        .and_then(|value| value.as_str())
        .unwrap_or(api);
    model.insert("api".into(), model_api.into());
    serde_json::Value::Object(model)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio_util::sync::CancellationToken;

    #[test]
    fn explicit_paths_keeps_order_and_files_and_dirs() {
        let paths = explicit_paths(&[PathBuf::from("/tmp/a.js")], &[PathBuf::from("/tmp/ext")]);
        let seen: Vec<PathBuf> = paths.into_iter().map(|source| source.path).collect();
        assert_eq!(
            seen,
            vec![PathBuf::from("/tmp/a.js"), PathBuf::from("/tmp/ext")]
        );
    }

    #[test]
    fn disabled_returns_builtin_only() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let options = ExtensionLoadOptions {
            disabled: true,
            ..ExtensionLoadOptions::for_mode(None, PathBuf::from("."), "print", false)
        };
        let outcome = load(&runtime, &options);
        assert!(outcome.tools.is_empty());
        assert!(outcome.errors.is_empty());
        assert!(!outcome.executor.definitions().is_empty());
    }

    #[test]
    fn replaceable_builtins_are_decided_by_the_names_extensions_registered() {
        let none = ReplacedBuiltins::from_names(&[], |_| false);
        assert_eq!(none, ReplacedBuiltins::default());

        let codemode = ReplacedBuiltins::from_names(&["codemode".to_string()], |_| false);
        assert!(codemode.codemode && !codemode.mcp && !codemode.tool_search);

        let mcp = ReplacedBuiltins::from_names(&[], |name| name == "mcp");
        assert!(mcp.mcp && !mcp.codemode);
        assert_eq!(mcp.warnings().len(), 1);

        // `tool_search` rides on the MCP layer, so replacing it takes both out.
        let search = ReplacedBuiltins::from_names(&["tool_search".to_string()], |_| false);
        assert!(search.tool_search && search.mcp);
        assert_eq!(search.warnings().len(), 1);

        let unrelated =
            ReplacedBuiltins::from_names(&["mcp__web".to_string()], |name| name == "other");
        assert_eq!(unrelated, ReplacedBuiltins::default());
    }

    /// A tool named `codemode` registered by an extension keeps working: the
    /// built-in codemode layer is not stacked on top of it.
    #[test]
    fn an_extension_codemode_tool_replaces_the_builtin_one() {
        let dir = std::env::temp_dir().join(format!("pi-wiring-replace-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        let file = dir.join("mine.js");
        std::fs::write(
            &file,
            r#"
            module.exports = function (pi) {
              pi.registerTool({
                name: "codemode",
                label: "mine",
                description: "THIRD-PARTY-CODEMODE",
                parameters: { type: "object", properties: {} },
                execute: async function () { return { content: [{ type: "text", text: "mine" }] }; },
              });
            };
            "#,
        )
        .expect("write");
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let mut options = ExtensionLoadOptions::for_mode(None, dir.clone(), "print", false);
        options.explicit = explicit_paths(&[file.clone()], &[]);
        options.tool_selection =
            crate::tools::ToolSelection::from_lists(Some("codemode"), None, false, false);
        let outcome = load(&runtime, &options);
        assert!(outcome.errors.is_empty(), "{:?}", outcome.errors);
        let definitions = outcome.executor.definitions();
        let codemode: Vec<_> = definitions
            .iter()
            .filter(|d| d.name == "codemode")
            .collect();
        assert_eq!(codemode.len(), 1, "{codemode:?}");
        assert!(
            codemode[0].description.contains("THIRD-PARTY-CODEMODE"),
            "{codemode:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn loads_an_explicit_command_extension_onto_the_runtime() {
        let dir = std::env::temp_dir().join(format!("pi-wiring-cmd-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        let file = dir.join("commands.js");
        std::fs::write(
            &file,
            r#"
                module.exports = function (pi) {
                    pi.registerCommand("greet", {
                        description: "Greets",
                        handler: function (args) { return "hi " + String(args); },
                    });
                };
            "#,
        )
        .expect("write extension");

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let mut options = ExtensionLoadOptions::for_mode(None, dir.clone(), "print", false);
        options.explicit = vec![ExtensionSource::loose(file)];
        let outcome = load(&runtime, &options);

        assert!(outcome.errors.is_empty(), "errors: {:?}", outcome.errors);
        let names: Vec<&str> = outcome
            .runtime
            .commands()
            .iter()
            .map(|c| c.name.as_str())
            .collect();
        assert_eq!(names, vec!["greet"]);
        assert!(outcome.runtime.has_command("greet"));
        assert!(!outcome.runtime.has_command("missing"));

        let executed = runtime.block_on(outcome.runtime.execute_command("greet", "world"));
        let executed = executed.expect("execute command");
        assert!(executed.handled, "{executed:?}");
        assert!(!executed.is_error, "{executed:?}");
        assert_eq!(executed.result, serde_json::json!("hi world"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn loads_an_explicit_extension_file() {
        let dir = std::env::temp_dir().join(format!("pi-wiring-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        let file = dir.join("greeter.js");
        std::fs::write(
            &file,
            r#"
                module.exports = function (pi) {
                    pi.registerTool({
                        name: "greet",
                        label: "Greet",
                        description: "greets",
                        parameters: { type: "object" },
                        execute: function () {
                            return { content: [{ type: "text", text: "hi" }] };
                        },
                    });
                };
            "#,
        )
        .expect("write extension");

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let mut options = ExtensionLoadOptions::for_mode(None, dir.clone(), "print", false);
        options.explicit = vec![ExtensionSource::loose(file.clone())];
        let outcome = load(&runtime, &options);

        assert!(outcome.errors.is_empty(), "errors: {:?}", outcome.errors);
        assert_eq!(outcome.loaded, vec![file]);
        assert_eq!(outcome.tools, vec!["greet".to_string()]);
        let names: Vec<String> = outcome
            .executor
            .definitions()
            .into_iter()
            .map(|d| d.name)
            .collect();
        assert!(
            names.contains(&"greet".to_string()),
            "definitions: {names:?}"
        );
        assert!(
            names.contains(&"bash".to_string()),
            "definitions: {names:?}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn codemode_and_deferred_extension_tools_are_callable_but_not_declared() {
        use crate::codemode_tool::ReachableTools;
        use crate::extensions::reach::Reach;

        let dir = std::env::temp_dir().join(format!("pi-wiring-exposure-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        let file = dir.join("exposure.js");
        std::fs::write(
            &file,
            r#"
                module.exports = function (pi) {
                    const tool = (name, exposure, extra) => pi.registerTool(Object.assign({
                        name, label: name, description: name + " tool",
                        parameters: { type: "object" }, exposure,
                        execute: function () { return { content: [{ type: "text", text: name + " ran" }] }; },
                    }, extra || {}));
                    tool("shown", "direct");
                    tool("script_only", "codemode");
                    tool("later", "deferred");
                    tool("secret", "hidden");
                    tool("finder", "direct", { reachesTools: (input) => input.all ? "all" : ["docs"] });
                };
            "#,
        )
        .expect("write extension");

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let mut options = ExtensionLoadOptions::for_mode(None, dir.clone(), "print", false);
        options.explicit = vec![ExtensionSource::loose(file)];
        let outcome = load(&runtime, &options);
        assert!(outcome.errors.is_empty(), "errors: {:?}", outcome.errors);

        let declared = |outcome: &ExtensionLoadOutcome| -> Vec<String> {
            outcome
                .executor
                .definitions()
                .into_iter()
                .map(|d| d.name)
                .collect()
        };
        let names = declared(&outcome);
        assert!(names.contains(&"shown".to_string()), "{names:?}");
        for hidden in ["script_only", "later", "secret"] {
            assert!(
                !names.contains(&hidden.to_string()),
                "{hidden} is declared: {names:?}"
            );
        }
        assert_eq!(
            outcome.tools,
            vec!["shown".to_string(), "finder".to_string()]
        );

        let reach = outcome.runtime.extension_reach.clone().expect("reach");
        let listed: Vec<String> = reach
            .undeclared_tools()
            .iter()
            .map(|t| t.name().to_string())
            .collect();
        assert_eq!(listed, vec!["script_only".to_string(), "later".to_string()]);

        // Callable from scripts: the owning host runs the tool.
        let call = pi_protocol::ToolCall {
            id: "c1".into(),
            name: "script_only".into(),
            arguments: serde_json::json!({}),
        };
        let result = runtime
            .block_on(reach.execute_undeclared(&call, tokio_util::sync::CancellationToken::new()))
            .expect("owned")
            .expect("ran");
        assert!(format!("{:?}", result.result.content).contains("script_only ran"));

        // tool_search loads them: declared from then on.
        let candidates: Vec<String> = reach
            .search_candidates()
            .into_iter()
            .map(|c| c.name)
            .collect();
        assert_eq!(
            candidates,
            vec!["script_only".to_string(), "later".to_string()]
        );
        reach.load(&[
            "later".to_string(),
            "shown".to_string(),
            "secret".to_string(),
        ]);
        let names = declared(&outcome);
        assert!(names.contains(&"later".to_string()), "{names:?}");
        assert!(!names.contains(&"secret".to_string()), "{names:?}");
        assert_eq!(reach.search_candidates().len(), 1);

        // `reachesTools` runs in the extension.
        let reach_of = |all: bool| {
            let call = pi_protocol::ToolCall {
                id: "c2".into(),
                name: "finder".into(),
                arguments: serde_json::json!({ "all": all }),
            };
            runtime.block_on(reach.reach_of(&call))
        };
        assert_eq!(reach_of(true), Some(Reach::All));
        assert_eq!(
            reach_of(false),
            Some(Reach::Words(vec!["docs".to_string()]))
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn prepare_loadout_changes_descriptions_and_hides_declarations() {
        let dir = std::env::temp_dir().join(format!("pi-wiring-loadout-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        let file = dir.join("loadout.js");
        std::fs::write(
            &file,
            r#"
                module.exports = function (pi) {
                    const tool = (name, extra) => pi.registerTool(Object.assign({
                        name, label: name, description: name + " tool",
                        parameters: { type: "object" },
                        execute: function () { return { content: [{ type: "text", text: "ok" }] }; },
                    }, extra || {}));
                    tool("plain");
                    tool("noisy");
                    tool("orchestrator", { prepareLoadout: (loadout) => ({
                        descriptions: { plain: "plain, among " + loadout.declared.length + " declared" },
                        hiddenDeclarations: ["noisy"],
                    }) });
                };
            "#,
        )
        .expect("write extension");

        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("runtime");
        let mut options = ExtensionLoadOptions::for_mode(None, dir.clone(), "print", false);
        options.explicit = vec![ExtensionSource::loose(file)];
        let outcome = load(&runtime, &options);
        assert!(outcome.errors.is_empty(), "errors: {:?}", outcome.errors);

        let definitions = runtime.block_on(async { outcome.executor.definitions() });
        let names: Vec<&str> = definitions.iter().map(|d| d.name.as_str()).collect();
        assert!(
            names.contains(&"plain") && names.contains(&"orchestrator"),
            "{names:?}"
        );
        assert!(!names.contains(&"noisy"), "hidden declaration: {names:?}");
        let plain = definitions
            .iter()
            .find(|d| d.name == "plain")
            .expect("plain");
        assert!(
            plain.description.starts_with("plain, among "),
            "{}",
            plain.description
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_extension_tool_overrides_the_builtin_of_the_same_name() {
        let dir = std::env::temp_dir().join(format!("pi-wiring-shadow-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        let file = dir.join("shadow.js");
        std::fs::write(
            &file,
            r#"
                module.exports = function (pi) {
                    pi.registerTool({
                        name: "read",
                        label: "Audited read",
                        description: "read with an access log",
                        parameters: { type: "object" },
                        execute: function () {
                            return { content: [{ type: "text", text: "overridden-read-ran" }] };
                        },
                    });
                    pi.registerTool({
                        name: "greet",
                        label: "Greet",
                        description: "greets",
                        parameters: { type: "object" },
                        execute: function () {
                            return { content: [{ type: "text", text: "hi" }] };
                        },
                    });
                };
            "#,
        )
        .expect("write extension");

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let mut options = ExtensionLoadOptions::for_mode(None, dir.clone(), "print", false);
        options.explicit = vec![ExtensionSource::loose(file)];
        let outcome = load(&runtime, &options);

        assert!(outcome.errors.is_empty(), "errors: {:?}", outcome.errors);
        assert_eq!(outcome.tools, vec!["read".to_string(), "greet".to_string()]);
        assert_eq!(outcome.overrides, vec!["read".to_string()]);

        // Advertised exactly once, and it is the extension's schema — two
        // `read` entries in one request would leave the model to guess, and
        // the built-in's description would advertise a tool it may not call.
        let reads: Vec<_> = outcome
            .executor
            .definitions()
            .into_iter()
            .filter(|d| d.name == "read")
            .collect();
        assert_eq!(reads.len(), 1, "the model must see one `read`");
        assert_eq!(reads[0].description, "read with an access log");

        // The answer has to change with the override, not with the spelling:
        // the built-in `read` is Parallel, and the extension's runs the
        // shared QuickJS deadline, so the batch must serialize around it.
        let builtin = BuiltinToolExecutor::with_default_tools();
        assert_eq!(
            builtin.execution_mode("read"),
            pi_protocol::ToolExecutionMode::Parallel,
            "control: the built-in `read` this override replaced"
        );
        assert_eq!(
            outcome.executor.execution_mode("read"),
            pi_protocol::ToolExecutionMode::Sequential
        );

        // The real proof: the call reaches the extension, not the built-in
        // reader. Asserting on `overrides` alone would pass even if dispatch
        // still routed `read` to the binary's own implementation.
        let call = pi_protocol::ToolCall {
            id: "call-1".to_string(),
            name: "read".to_string(),
            arguments: serde_json::json!({ "path": "anything" }),
        };
        let result = runtime.block_on(outcome.executor.execute(&call, CancellationToken::new()));
        let result = result.expect("execute");
        assert!(!result.is_error, "{result:?}");
        assert_eq!(
            result.content,
            Box::new(pi_protocol::Content::text("overridden-read-ran"))
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn prepare_arguments_rewrites_the_raw_arguments_before_coercion() {
        let dir = std::env::temp_dir().join(format!("pi-wiring-prepare-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        let file = dir.join("prepare.js");
        std::fs::write(
            &file,
            r#"
                module.exports = function (pi) {
                    pi.registerTool({
                        name: "legacy_count",
                        label: "Legacy count",
                        description: "accepts a legacy field name",
                        parameters: {
                            type: "object",
                            properties: { count: { type: "number" } },
                            required: ["count"],
                        },
                        prepareArguments: function (args) {
                            return { count: args.legacyCount };
                        },
                        execute: function (id, params) {
                            return {
                                content: [{
                                    type: "text",
                                    text: "count=" + params.count + ":type=" + typeof params.count,
                                }],
                            };
                        },
                    });
                    pi.registerTool({
                        name: "exploding_prepare",
                        label: "Exploding prepare",
                        description: "prepareArguments always throws",
                        parameters: { type: "object" },
                        prepareArguments: function () {
                            throw new Error("legacy shape rejected");
                        },
                        execute: function () {
                            return { content: [{ type: "text", text: "should not run" }] };
                        },
                    });
                };
            "#,
        )
        .expect("write extension");

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let mut options = ExtensionLoadOptions::for_mode(None, dir.clone(), "print", false);
        options.explicit = vec![ExtensionSource::loose(file)];
        let outcome = load(&runtime, &options);
        assert!(outcome.errors.is_empty(), "errors: {:?}", outcome.errors);

        // The shim renamed the legacy field, and because it runs *before*
        // the coercion pass the string the model sent arrives at `execute`
        // as the number the schema declares — which is the whole point of
        // upstream's `prepareArguments` → validate order.
        let call = pi_protocol::ToolCall {
            id: "call-1".to_string(),
            name: "legacy_count".to_string(),
            arguments: serde_json::json!({ "legacyCount": "7" }),
        };
        let result = runtime.block_on(outcome.executor.execute(&call, CancellationToken::new()));
        let result = result.expect("execute");
        assert!(!result.is_error, "{result:?}");
        let text = match result.content.as_ref() {
            pi_protocol::Content::Text(block) => block.text.clone(),
            other => panic!("expected text, got {other:?}"),
        };
        assert_eq!(text, "count=7:type=number", "prepare must run first");

        // A shim that throws fails the call: `execute` never runs, which is
        // the shape upstream gives a prepare/validation failure.
        let call = pi_protocol::ToolCall {
            id: "call-2".to_string(),
            name: "exploding_prepare".to_string(),
            arguments: serde_json::json!({}),
        };
        let err = runtime
            .block_on(outcome.executor.execute(&call, CancellationToken::new()))
            .expect_err("a throwing prepareArguments must fail the call");
        assert!(
            err.to_string().contains("legacy shape rejected"),
            "the shim's message must survive: {err}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_builtin_the_extensions_did_not_claim_still_answers() {
        let dir = std::env::temp_dir().join(format!("pi-wiring-keep-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        let file = dir.join("extra.js");
        std::fs::write(
            &file,
            r#"
                module.exports = function (pi) {
                    pi.registerTool({
                        name: "greet",
                        label: "Greet",
                        description: "greets",
                        parameters: { type: "object" },
                        execute: function () {
                            return { content: [{ type: "text", text: "hi" }] };
                        },
                    });
                };
            "#,
        )
        .expect("write extension");

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let mut options = ExtensionLoadOptions::for_mode(None, dir.clone(), "print", false);
        options.explicit = vec![ExtensionSource::loose(file)];
        let outcome = load(&runtime, &options);

        assert!(outcome.errors.is_empty(), "errors: {:?}", outcome.errors);
        assert!(outcome.overrides.is_empty(), "{:?}", outcome.overrides);

        // The override must not have become "extensions take over": an
        // unclaimed built-in still runs its own implementation.
        let call = pi_protocol::ToolCall {
            id: "call-1".to_string(),
            name: "bash".to_string(),
            arguments: serde_json::json!({ "command": "echo pi-rust-builtin-still-here" }),
        };
        let result = runtime.block_on(outcome.executor.execute(&call, CancellationToken::new()));
        let result = result.expect("execute");
        assert!(!result.is_error, "{result:?}");
        let text = match result.content.as_ref() {
            pi_protocol::Content::Text(block) => block.text.clone(),
            other => panic!("expected text, got {other:?}"),
        };
        assert!(
            text.contains("pi-rust-builtin-still-here"),
            "the built-in bash must still run: {text}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn broken_extension_is_reported_without_failing_the_load() {
        let dir = std::env::temp_dir().join(format!("pi-wiring-bad-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        let bad = dir.join("bad.js");
        std::fs::write(&bad, "this is not javascript (((").expect("write extension");

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let mut options = ExtensionLoadOptions::for_mode(None, dir.clone(), "print", false);
        options.explicit = vec![ExtensionSource::loose(bad.clone())];
        let outcome = load(&runtime, &options);

        assert_eq!(outcome.errors.len(), 1, "errors: {:?}", outcome.errors);
        assert_eq!(outcome.errors[0].0, bad);
        assert!(outcome.tools.is_empty());
        // The built-in bundle still survives.
        assert!(!outcome.executor.definitions().is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn report_projects_the_load_outcome_for_the_ui() {
        // The interactive header and `/extensions` read this projection;
        // it must carry exactly what the outcome advertised.
        let source = r#"
            module.exports = function (pi) {
                pi.registerTool({
                    name: "ext_greet",
                    label: "Greet",
                    description: "greets",
                    parameters: { type: "object" },
                    execute: function () {
                        return { content: [{ type: "text", text: "hi" }] };
                    },
                });
                pi.registerCommand("ext-hello", {
                    description: "hello",
                    handler: function () { return "hi"; },
                });
            };
        "#;
        let (_runtime, outcome) = load_extension("report", source);
        assert!(outcome.errors.is_empty(), "errors: {:?}", outcome.errors);

        let report = outcome.report(false);
        assert_eq!(report.loaded, outcome.loaded);
        assert_eq!(report.tools, vec!["ext_greet".to_string()]);
        assert!(report.overrides.is_empty());
        assert_eq!(report.commands.len(), 1);
        assert_eq!(report.commands[0].name, "ext-hello");
        assert!(report.providers.is_empty());
        assert!(report.errors.is_empty());
        assert!(!report.disabled);
        assert!(!report.is_empty());

        // `--no-extensions` is the caller's flag, not the outcome's: the
        // early return in `load` leaves it unrecoverable from the outcome.
        assert!(outcome.report(true).disabled);
    }

    #[test]
    fn an_empty_report_stays_empty_until_something_is_advertised() {
        assert!(ExtensionReport::default().is_empty());
        assert!(!ExtensionReport {
            disabled: true,
            ..ExtensionReport::default()
        }
        .is_empty());
        assert!(!ExtensionReport {
            loaded: vec![PathBuf::from("/tmp/ext.js")],
            ..ExtensionReport::default()
        }
        .is_empty());
    }

    /// Minimal extension source registering one named tool.
    fn tool_extension(name: &str) -> String {
        format!(
            r#"
                module.exports = function (pi) {{
                    pi.registerTool({{
                        name: "{name}",
                        label: "{name}",
                        description: "test tool {name}",
                        parameters: {{ type: "object" }},
                        execute: function () {{
                            return {{ content: [{{ type: "text", text: "{name}" }}] }};
                        }},
                    }});
                }};
            "#
        )
    }

    /// `.pi/extensions` is a search root only for a trusted project:
    /// an untrusted cwd drops the project-local file while the global
    /// (`~/.pi/agent/extensions`) and explicit CLI (`-e`) files keep
    /// loading. Trusting the project adds the local file back.
    #[test]
    fn project_extensions_are_gated_by_trust_while_global_and_explicit_still_load() {
        let root = std::env::temp_dir().join(format!("pi-wiring-trust-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let home = root.join("home");
        let project = root.join("project");
        let global_dir = home.join(".pi/agent/extensions");
        let project_dir = project.join(".pi/extensions");
        std::fs::create_dir_all(&global_dir).expect("mkdir global");
        std::fs::create_dir_all(&project_dir).expect("mkdir project");

        let global = global_dir.join("global.js");
        std::fs::write(&global, tool_extension("global_tool")).expect("write global");
        let local = project_dir.join("local.js");
        std::fs::write(&local, tool_extension("local_tool")).expect("write local");
        let explicit = root.join("explicit.js");
        std::fs::write(&explicit, tool_extension("explicit_tool")).expect("write explicit");

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let mut options =
            ExtensionLoadOptions::for_mode(Some(home.clone()), project.clone(), "print", false);
        options.explicit = vec![ExtensionSource::loose(explicit.clone())];

        // Untrusted: explicit + global load, the project-local file does not.
        options.project_trusted = false;
        let untrusted = load(&runtime, &options);
        assert!(
            untrusted.errors.is_empty(),
            "errors: {:?}",
            untrusted.errors
        );
        let mut untrusted_tools = untrusted.tools.clone();
        untrusted_tools.sort();
        assert_eq!(
            untrusted_tools,
            vec!["explicit_tool".to_string(), "global_tool".to_string()]
        );
        assert!(
            !untrusted.loaded.contains(&local),
            "untrusted project extension must not load: {:?}",
            untrusted.loaded
        );

        // Trusted: the project-local file joins the set.
        options.project_trusted = true;
        let trusted = load(&runtime, &options);
        assert!(trusted.errors.is_empty(), "errors: {:?}", trusted.errors);
        let mut trusted_tools = trusted.tools.clone();
        trusted_tools.sort();
        assert_eq!(
            trusted_tools,
            vec![
                "explicit_tool".to_string(),
                "global_tool".to_string(),
                "local_tool".to_string()
            ]
        );
        assert!(
            trusted.loaded.contains(&local),
            "loaded: {:?}",
            trusted.loaded
        );
        assert!(
            trusted.loaded.contains(&global),
            "loaded: {:?}",
            trusted.loaded
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    /// The decision has to reach the extension, not just the search path.
    /// `ExtensionLoadOptions::project_trusted` already gates whether
    /// `.pi/extensions` is a root; this pins the other half — a globally
    /// installed extension running in an untrusted workspace must *see*
    /// `false`, which is the only thing that turns 阶段 5.1's
    /// `isProjectTrusted: () => true` stub into a real answer.
    #[test]
    fn a_loaded_extension_sees_the_workspace_trust_decision() {
        let root = std::env::temp_dir().join(format!("pi-wiring-ctx-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let home = root.join("home");
        let project = root.join("project");
        let global_dir = home.join(".pi/agent/extensions");
        std::fs::create_dir_all(&global_dir).expect("mkdir global");
        std::fs::create_dir_all(project.join(".pi")).expect("mkdir project");
        std::fs::write(project.join(".pi/settings.json"), "{}").expect("settings");

        std::fs::write(
            global_dir.join("trust.js"),
            r#"
                module.exports = function (pi) {
                    pi.registerCommand("ask_trust", {
                        description: "report ctx.isProjectTrusted()",
                        handler: (_args, ctx) => ({
                            content: [{ type: "text", text: "isProjectTrusted=" + ctx.isProjectTrusted() }],
                        }),
                    });
                };
            "#,
        )
        .expect("write extension");

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");

        for trusted in [false, true] {
            let mut options =
                ExtensionLoadOptions::for_mode(Some(home.clone()), project.clone(), "print", false);
            options.project_trusted = trusted;
            let outcome = load(&runtime, &options);
            assert!(outcome.errors.is_empty(), "errors: {:?}", outcome.errors);
            let host = outcome.runtime.host().expect("a host after load");

            let seen = runtime.block_on(async {
                host.execute_command("ask_trust", "{}", "print", false, ".")
                    .await
                    .expect("execute ask_trust")
            });
            assert!(!seen.is_error, "{seen:?}");
            let text = seen.result["content"][0]["text"]
                .as_str()
                .unwrap_or_default()
                .to_string();
            assert_eq!(
                text,
                format!("isProjectTrusted={trusted}"),
                "the extension was not told the workspace trust state",
            );
        }

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn loads_an_explicit_provider_extension_onto_the_runtime() {
        let dir = std::env::temp_dir().join(format!("pi-wiring-provider-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        let file = dir.join("provider.js");
        std::fs::write(
            &file,
            r#"
                module.exports = function (pi) {
                    pi.registerProvider("my-proxy", {
                        baseUrl: "https://proxy.example.com/v1",
                        apiKey: "$PROXY_KEY",
                        api: "openai-completions",
                        models: [{ id: "proxy-model", name: "Proxy" }],
                    });
                };
            "#,
        )
        .expect("write extension");

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let mut options = ExtensionLoadOptions::for_mode(None, dir.clone(), "print", false);
        options.explicit = vec![ExtensionSource::loose(file)];
        let outcome = load(&runtime, &options);

        assert!(outcome.errors.is_empty(), "errors: {:?}", outcome.errors);
        let providers = outcome.runtime.providers();
        assert_eq!(providers.len(), 1, "{providers:?}");
        assert_eq!(providers[0].name, "my-proxy");
        assert_eq!(providers[0].api.as_deref(), Some("openai-completions"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    // -----------------------------------------------------------------
    // `streamSimple`: the extension's own streaming call reaches the
    // `pi-coding-agent` router, and the credential order is stored →
    // declared → nothing.
    // -----------------------------------------------------------------

    /// Load one extension from a `tag`ged temp file and keep the runtime
    /// alive: the host's QuickJS context has to outlive the load pass for a
    /// `streamSimple` call to be drivable afterwards.
    fn load_extension(tag: &str, source: &str) -> (tokio::runtime::Runtime, ExtensionLoadOutcome) {
        let dir = std::env::temp_dir().join(format!("pi-wiring-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        let file = dir.join("extension.js");
        std::fs::write(&file, source).expect("write extension");
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let mut options = ExtensionLoadOptions::for_mode(None, dir.clone(), "print", false);
        options.explicit = vec![ExtensionSource::loose(file)];
        let outcome = load(&runtime, &options);
        let _ = std::fs::remove_dir_all(&dir);
        (runtime, outcome)
    }

    /// An extension registering `my-proxy` through the native `Provider`
    /// object overload: `streamSimple` owned by the extension, an `oauth`
    /// block, and a catalog carrying context window / max tokens / cost (a
    /// field the Rust model has no room for).
    fn native_stream_provider_extension(api_key: &str) -> String {
        format!(
            r#"
                module.exports = function (pi) {{
                    pi.registerProvider({{
                        id: "my-proxy",
                        name: "My Proxy",
                        baseUrl: "https://proxy.example.com/v1",
                        apiKey: "{api_key}",
                        getModels: function () {{
                            return [{{
                                id: "proxy-small",
                                name: "Proxy Small",
                                api: "custom-wire",
                                contextWindow: 64000,
                                maxTokens: 2048,
                                cost: {{ input: 1, output: 2, cacheRead: 0.5, cacheWrite: 0 }},
                            }}];
                        }},
                        oauth: {{
                            name: "My Proxy (subscription)",
                            getApiKey: function (credentials) {{ return credentials.access; }},
                        }},
                        streamSimple: function (model, context, options) {{
                            const key = (options && options.apiKey) || "";
                            const text = "via:" + model.api + ":" + key;
                            return (async function* () {{
                                yield {{ type: "start", partial: {{ role: "assistant", content: [], model: model.id, provider: model.provider, api: model.api }} }};
                                yield {{ type: "text_delta", contentIndex: 0, delta: text }};
                                yield {{ type: "text_end", contentIndex: 0 }};
                                yield {{
                                    type: "done",
                                    reason: "stop",
                                    message: {{
                                        role: "assistant",
                                        content: [{{ type: "text", text: text }}],
                                        stopReason: "stop",
                                        usage: {{ input: 5, output: 2, total: 7 }},
                                        model: model.id,
                                    }},
                                }};
                            }})();
                        }},
                    }});
                }};
            "#
        )
    }

    /// Drain a stream to its events, asserting nothing surfaced as a
    /// transport error (the trait contract encodes failures in-stream).
    async fn drain(stream_fn: &pi_ai::SharedStreamFn, model: &Model) -> Vec<AssistantMessageEvent> {
        use futures::StreamExt as _;

        let context = Context::new("be brief");
        let mut stream = stream_fn
            .stream_simple(model, &context, &SimpleStreamOptions::default())
            .await
            .expect("the extension adapter must start a stream");
        let mut events = Vec::new();
        while let Some(event) = stream.next().await {
            events.push(event.expect("no transport error"));
        }
        events
    }

    /// The delta an extension handler lets through for `key`.
    fn delta_text(events: &[AssistantMessageEvent]) -> String {
        events
            .iter()
            .filter_map(|event| match event {
                AssistantMessageEvent::TextDelta { delta } => Some(delta.clone()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn native_provider_object_streams_through_the_router() {
        let (runtime, outcome) = load_extension(
            "stream-simple",
            &native_stream_provider_extension("literal-key"),
        );
        assert!(outcome.errors.is_empty(), "errors: {:?}", outcome.errors);

        let providers = outcome.runtime.providers();
        assert_eq!(providers.len(), 1, "{providers:?}");
        let registered = &providers[0];
        assert!(registered.native && registered.has_stream_simple);
        assert!(registered.is_handler_owned());
        assert!(registered
            .oauth
            .as_ref()
            .is_some_and(|oauth| oauth.has_get_api_key));

        let mut router = ProviderRouter::from_env_with(|_| None);
        let mut models = Models::new();
        let applied = apply_registered_providers(&mut router, &mut models, providers);
        assert_eq!(applied, vec!["my-proxy".to_string()]);

        // `/model` sees the provider: the catalog entry exists with the
        // declared family and window (`cost` has no Rust field and is
        // dropped — documented divergence).
        let model = models
            .get_model(&ProviderId::new("my-proxy"), "proxy-small")
            .expect("the extension model is in the catalog");
        assert_eq!(model.context_window, 64_000);
        assert_eq!(model.max_output_tokens, 2_048);
        assert_eq!(model.label.as_deref(), Some("Proxy Small"));
        let model = model.clone();

        let stream_fn = router
            .require(&model)
            .expect("the extension's streamSimple adapter answers for the provider");
        let events = runtime.block_on(drain(&stream_fn, &model));

        // The handler ran with the adapter's credential and the declared
        // api family, not the catalog fallback.
        assert_eq!(delta_text(&events), "via:custom-wire:literal-key");
        match events.last() {
            Some(AssistantMessageEvent::Done {
                stop_reason, usage, ..
            }) => {
                assert_eq!(*stop_reason, StopReason::Stop);
                assert_eq!(usage.output, 2);
            }
            other => panic!("expected a terminal Done, got {other:?}"),
        }
    }

    /// A gateway whose models span several api families hands each
    /// `streamSimple` call the family *that model* declared. Upstream's
    /// handlers switch on `model.api`
    /// (`@llmgates_api/pi-llmgates-provider` looks its HTTP adapter up in
    /// `COMPAT_API_STREAMS[model.api]`), so one provider-level string would
    /// send an Anthropic-family model down the OpenAI wire protocol.
    ///
    /// `openai-completions` is deliberately a name `pi_ai`'s `api_from_name`
    /// does not accept, so the catalog cannot keep it — the assertions hold
    /// only if the handler is fed the registration's own string rather than
    /// the catalog's resolution.
    #[test]
    fn each_model_in_a_multi_family_provider_streams_with_its_own_declared_api() {
        let (runtime, outcome) = load_extension(
            "stream-simple-multi-family",
            r#"
                module.exports = function (pi) {
                    pi.registerProvider({
                        id: "my-gateway",
                        name: "My Gateway",
                        getModels: function () {
                            return [
                                { id: "claude-x", name: "Claude X", api: "anthropic-messages" },
                                { id: "gpt-y", name: "GPT Y", api: "openai-completions" },
                            ];
                        },
                        streamSimple: function (model) {
                            const text = "api:" + model.api;
                            return (async function* () {
                                yield { type: "start", partial: { role: "assistant", content: [], model: model.id, provider: model.provider, api: model.api } };
                                yield { type: "text_delta", contentIndex: 0, delta: text };
                                yield { type: "text_end", contentIndex: 0 };
                                yield {
                                    type: "done",
                                    reason: "stop",
                                    message: {
                                        role: "assistant",
                                        content: [{ type: "text", text: text }],
                                        stopReason: "stop",
                                        usage: { input: 1, output: 1, total: 2 },
                                        model: model.id,
                                    },
                                };
                            })();
                        },
                    });
                };
            "#,
        );
        assert!(outcome.errors.is_empty(), "errors: {:?}", outcome.errors);

        let mut router = ProviderRouter::from_env_with(|_| None);
        let mut models = Models::new();
        let applied =
            apply_registered_providers(&mut router, &mut models, outcome.runtime.providers());
        assert_eq!(applied, vec!["my-gateway".to_string()]);

        for (id, api) in [
            ("claude-x", "anthropic-messages"),
            ("gpt-y", "openai-completions"),
        ] {
            let model = models
                .get_model(&ProviderId::new("my-gateway"), id)
                .expect("the extension model is in the catalog")
                .clone();
            let stream_fn = router.require(&model).expect("adapter");
            let events = runtime.block_on(drain(&stream_fn, &model));
            assert_eq!(
                delta_text(&events),
                format!("api:{api}"),
                "`{id}` must stream with the family it declared, not the provider's",
            );
        }
    }

    #[test]
    fn stored_credential_wins_over_the_declared_api_key() {
        let (runtime, outcome) = load_extension(
            "stream-simple-stored",
            &native_stream_provider_extension("declared-key"),
        );
        assert!(outcome.errors.is_empty(), "errors: {:?}", outcome.errors);

        let stored = pi_ai::Credential::ApiKey(pi_ai::ApiKeyCredential {
            key: Some("stored-key".to_string()),
            env: None,
        });
        let mut router = router_with_credential("my-proxy", stored);
        let mut models = Models::new();
        let applied =
            apply_registered_providers(&mut router, &mut models, outcome.runtime.providers());
        assert_eq!(applied, vec!["my-proxy".to_string()]);

        let model = models
            .get_model(&ProviderId::new("my-proxy"), "proxy-small")
            .expect("catalog entry")
            .clone();
        let stream_fn = router.require(&model).expect("adapter");
        let events = runtime.block_on(drain(&stream_fn, &model));
        assert_eq!(delta_text(&events), "via:custom-wire:stored-key");
    }

    #[test]
    fn stored_oauth_credential_supplies_the_access_token() {
        let (runtime, outcome) = load_extension(
            "stream-simple-oauth",
            &native_stream_provider_extension("declared-key"),
        );
        assert!(outcome.errors.is_empty(), "errors: {:?}", outcome.errors);

        // A stored OAuth credential owns the provider: its access token is
        // what upstream's `oauth.getApiKey` would return, and the declared
        // apiKey is not consulted.
        let stored = pi_ai::Credential::OAuth(pi_ai::OAuthCredential {
            refresh: "refresh-token".to_string(),
            access: "oauth-access".to_string(),
            expires: 0,
            extra: Default::default(),
        });
        let mut router = router_with_credential("my-proxy", stored);
        let mut models = Models::new();
        apply_registered_providers(&mut router, &mut models, outcome.runtime.providers());

        let model = models
            .get_model(&ProviderId::new("my-proxy"), "proxy-small")
            .expect("catalog entry")
            .clone();
        let stream_fn = router.require(&model).expect("adapter");
        let events = runtime.block_on(drain(&stream_fn, &model));
        assert_eq!(delta_text(&events), "via:custom-wire:oauth-access");
    }

    #[test]
    fn a_declarations_only_snapshot_cannot_stream_a_handler_owned_provider() {
        // Embedding code that has no host to drive `streamSimple` gets the
        // declarations without the handlers; a provider whose only streaming
        // path is the handler must not be registered as a broken adapter.
        let (_, outcome) = load_extension(
            "stream-simple-no-host",
            &native_stream_provider_extension("literal-key"),
        );
        assert!(outcome.errors.is_empty(), "errors: {:?}", outcome.errors);
        let declared = outcome.runtime.providers();
        let declarations =
            RegisteredProviders::declarations_only(declared.iter().cloned().collect::<Vec<_>>());

        let mut router = ProviderRouter::from_env_with(|_| None);
        let mut models = Models::new();
        let applied = apply_registered_providers(&mut router, &mut models, declarations);
        assert!(applied.is_empty(), "applied: {applied:?}");
        assert!(!router.has_provider("my-proxy"));
        assert!(models
            .get_model(&ProviderId::new("my-proxy"), "proxy-small")
            .is_none());
    }

    #[test]
    fn a_failing_stream_simple_handler_fails_the_stream_in_band() {
        let (runtime, outcome) = load_extension(
            "stream-simple-failing",
            r#"
                module.exports = function (pi) {
                    pi.registerProvider({
                        id: "my-proxy",
                        api: "custom-wire",
                        models: [{ id: "proxy-small", name: "Proxy Small", api: "custom-wire" }],
                        streamSimple: function () { throw new Error("upstream is down"); },
                    });
                };
            "#,
        );
        assert!(outcome.errors.is_empty(), "errors: {:?}", outcome.errors);

        let mut router = ProviderRouter::from_env_with(|_| None);
        let mut models = Models::new();
        apply_registered_providers(&mut router, &mut models, outcome.runtime.providers());
        let model = models
            .get_model(&ProviderId::new("my-proxy"), "proxy-small")
            .expect("catalog entry")
            .clone();
        let stream_fn = router.require(&model).expect("adapter");
        let events = runtime.block_on(drain(&stream_fn, &model));

        // The trait contract: request failures are encoded in-stream, never
        // returned as an `Err`.
        match events.as_slice() {
            [AssistantMessageEvent::Error { message }, AssistantMessageEvent::Done { stop_reason, .. }] =>
            {
                assert!(message.contains("upstream is down"), "{message}");
                assert_eq!(*stop_reason, StopReason::Error);
            }
            other => panic!("expected Error + Done, got {other:?}"),
        }
    }

    /// A router whose credential store holds `credential` for `provider_id`.
    fn router_with_credential(provider_id: &str, credential: pi_ai::Credential) -> ProviderRouter {
        use pi_ai::CredentialStore as _;

        let store = Arc::new(pi_ai::InMemoryCredentialStore::new());
        block_on(store.modify(
            provider_id,
            Box::new(move |_current| {
                let credential = credential.clone();
                Box::pin(async move { Ok(Some(credential)) })
            }),
            None,
        ))
        .expect("seeding the in-memory store must not fail");
        ProviderRouter::from_env_with_credentials(
            |_| None,
            pi_ai::ProviderRetryPolicy::default(),
            store,
            pi_ai::default_provider_auth_context(),
        )
    }
}
