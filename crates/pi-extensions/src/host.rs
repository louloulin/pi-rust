//! Embedded QuickJS host for JS extensions.
//!
//! [`JsExtensionHost`] owns one [`AsyncRuntime`] / [`AsyncContext`]
//! pair, installs the host import functions the JS shim calls into,
//! and evaluates extension source via [`JsExtensionHost::load`].
//! `ExtensionEvent`s are dispatched via [`JsExtensionHost::emit_event`]
//! which calls `_pi_dispatch` on the shim.
//!
//! Tool registrations are accumulated in [`JsExtensionHost::registry`];
//! when the agent calls a tool, the host invokes the JS-side execute
//! function via [`JsExtensionHost::execute_tool`].

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::future::Future;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use base64::engine::general_purpose::{GeneralPurpose, GeneralPurposeConfig, STANDARD as BASE64};
use base64::engine::DecodePaddingMode;
use base64::Engine as _;
use parking_lot::Mutex;
use pi_protocol::{
    AssistantMessageEvent, Content, ExtensionEvent, ImageContent, StopReason, ToolCall,
    ToolDefinition, UiLevel, UiRequest, UiResponse, Usage,
};
use rquickjs_core::function::{Async, Func, Opt, Rest};
use rquickjs_core::prelude::CatchResultExt;
use rquickjs_core::promise::MaybePromise;
use rquickjs_core::{AsyncContext, Ctx, Function, Value};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tokio::io::AsyncReadExt;
use tokio::sync::{mpsc, oneshot, watch, Notify};

use crate::api::{ExtensionCapabilities, ExtensionEntry};
use crate::autocomplete::{AutocompleteBaseProvider, AutocompleteItem, AutocompleteRequest};
use crate::deflate::{self, crc32};
use crate::error::ExtensionError;
use crate::exec_mediation::{
    classify_dangerous_argv, program_risk_tier, redact_argv_for_logging, ExecMediationLedger,
    ExecMediationLedgerEntry, ExecMediationPolicy,
};
use crate::fs_connector::{path_is_in_owned_extension_root, FsConnector, FsConnectorError};
use crate::hostcall_reactor::HostcallReactorMesh;
use crate::intl;
use crate::pi_ai::{PiAiStreamBridge, PiAiStreamRunner, PI_AI_STREAM_TIMEOUT};
use crate::policy_snapshot::{Capability, PolicyDecision, PolicySnapshot};
use crate::registry::ExtensionRegistry;
use crate::runtime::builtins::process as host_process;
use crate::runtime::PRELUDE_SOURCE;
use crate::runtime_risk::{RuntimeRiskConfig, RuntimeRiskRegistry, RuntimeRiskState};
use crate::session_action_origin::SessionActionOrigin;
use crate::tui;

/// Default timeout applied to every host import and event dispatch.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(5);

/// Extra time the host grants an explicit `pi.exec` `options.timeout`
/// before its own per-call deadline fires. The child kills itself at
/// `options.timeout`; the host deadline is raised past that so the
/// extension still receives the `killed: true` result instead of a
/// host-level `ExtensionError::Timeout`.
pub const EXEC_TIMEOUT_GRACE: Duration = Duration::from_secs(1);

/// Upper bound on a single `pi.exec` `options.timeout`. A larger value is
/// clamped so `Instant + timeout` can never overflow (the JS side may pass
/// any number).
const MAX_EXEC_TIMEOUT: Duration = Duration::from_secs(24 * 60 * 60);

/// User-supplied UI handler. The host calls these when a JS extension
/// requests user interaction via `ctx.ui.{confirm,input,select}` or
/// fires a `notify`.
///
/// The methods are `async` because an interactive handler has to
/// *suspend* until the user answers — a key press can arrive seconds
/// (or minutes) after the extension asks. The alternative (a sync trait
/// plus `block_in_place` + a oneshot) would park a tokio worker thread
/// per prompt and panic outright on a `current_thread` runtime, which
/// is what every `pi-extensions` test uses. Awaiting keeps the
/// `ui_worker` task cooperative and leaves the runtime free to drive
/// the QuickJS promise the JS side is awaiting.
///
/// Every method has a non-interactive default (`deny` / `cancel` /
/// no-op) so the bundled non-interactive handler only has to override
/// [`UiHandler::notify`].
#[async_trait]
pub trait UiHandler: Send + Sync + 'static {
    /// Return `true` to accept, `false` to deny.
    async fn confirm(&self, title: &str, body: &str) -> bool {
        let _ = (title, body);
        false
    }
    /// Return `Some(value)` when the user supplies text, `None` to cancel.
    async fn input(&self, title: &str, placeholder: Option<&str>) -> Option<String> {
        let _ = (title, placeholder);
        None
    }
    /// Return `Some(value)` when the user picks an option, `None` to cancel.
    async fn select(&self, title: &str, options: &[String]) -> Option<String> {
        let _ = (title, options);
        None
    }
    /// Surface a notification. Default impl is a no-op.
    async fn notify(&self, message: &str, level: UiLevel) {
        let _ = (message, level);
    }
}

/// No-op UI handler — used when tests don't care about prompts.
#[derive(Debug, Default)]
pub struct NullUiHandler;

impl UiHandler for NullUiHandler {}

/// A `UiHandler` that returns canned answers from a fixed
/// [`ScriptedUiAnswers`]. Useful in tests and the e2e fixture.
#[derive(Debug, Clone, Default)]
pub struct ScriptedUiHandler {
    answers: Arc<Mutex<ScriptedUiAnswers>>,
}

impl ScriptedUiHandler {
    /// Wrap a set of canned answers.
    pub fn new(answers: ScriptedUiAnswers) -> Self {
        Self {
            answers: Arc::new(Mutex::new(answers)),
        }
    }
}

#[async_trait]
impl UiHandler for ScriptedUiHandler {
    async fn confirm(&self, title: &str, _body: &str) -> bool {
        self.answers
            .lock()
            .confirms
            .get(title)
            .copied()
            .unwrap_or(false)
    }
    async fn input(&self, title: &str, _placeholder: Option<&str>) -> Option<String> {
        self.answers.lock().inputs.get(title).cloned()
    }
    async fn select(&self, title: &str, _options: &[String]) -> Option<String> {
        self.answers.lock().selects.get(title).cloned()
    }
}

/// Canned UI answers keyed by title.
#[derive(Debug, Clone, Default)]
pub struct ScriptedUiAnswers {
    /// `confirm(title) → accepted`
    pub confirms: std::collections::HashMap<String, bool>,
    /// `input(title) → text`
    pub inputs: std::collections::HashMap<String, String>,
    /// `select(title) → picked option`
    pub selects: std::collections::HashMap<String, String>,
}

/// Envelope for a UI request flowing from a JS extension to the host.
pub(crate) struct UiRequestEnvelope {
    /// What the extension wants.
    request: UiRequest,
    /// Channel the host writes the answer into.
    reply: oneshot::Sender<Option<UiResponse>>,
}

/// Collected registrations emitted by a JS extension via host imports.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RegistrationLog {
    /// Tools registered in load order.
    pub tools: Vec<ToolDefinition>,
    /// Commands registered in load order.
    pub commands: Vec<RegisteredCommand>,
    /// Bumped whenever a tool or a command registers.
    ///
    /// The driver rebuilds its per-frame tool/command summaries from these
    /// two lists; without a version it has to rebuild them *every frame*,
    /// which is per-keystroke work for lists that change only when an
    /// extension registers — i.e. effectively once per session.
    pub registration_generation: u64,
    /// Custom entries appended via `pi.appendEntry` and host-import
    /// call traces (`ui_notify`, `ui_confirm`, …).
    pub entries: Vec<AppendedEntry>,
    /// Custom messages sent via `pi.sendMessage`.
    pub messages: Vec<serde_json::Value>,
    /// User messages sent via `pi.sendUserMessage`, with the
    /// `deliverAs` mode each asked for.
    pub user_messages: Vec<ExtensionUserMessage>,
    /// Session name set via `pi.setSessionName`.
    pub session_name: Option<String>,
}

/// One `/`-prefixed command registered via `pi.registerCommand`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegisteredCommand {
    /// Command name (the argument the user types after `/`).
    pub name: String,
    /// Short description surfaced in command palette / docs.
    #[serde(default)]
    pub description: String,
}

/// System-prompt contribution declared by a tool registered via
/// `pi.registerTool`.
///
/// `promptSnippet` becomes the tool's line in the prompt's
/// `Available tools` list; `promptGuidelines` are appended to the
/// `Guidelines` section. Both are optional, so a tool that declares
/// neither simply stays out of the prompt while remaining callable
/// through the tool registry.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegisteredToolPrompt {
    /// Tool name (`pi.registerTool` `name`).
    pub name: String,
    /// One-line summary, or `None` when the extension declared none.
    #[serde(default)]
    pub snippet: Option<String>,
    /// Extra guideline bullets contributed by the tool.
    #[serde(default)]
    pub guidelines: Vec<String>,
}

/// An MCP server an extension registered with `pi.registerMcpServer`
/// (upstream `RegisteredMcpServer`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RegisteredMcpServer {
    /// Server name.
    pub name: String,
    /// Raw `mcp.json`-shaped config (`url` or `command`).
    pub config: serde_json::Value,
    /// Registering extension (`<unknown>` when the shim cannot tell).
    #[serde(default, rename = "extensionPath")]
    pub extension_path: String,
}

/// A virtual model an extension registered with `pi.registerVirtualModel`
/// (upstream `ExtensionVirtualModel` minus its `route` function, which stays
/// in the shim and is reached through
/// [`JsExtensionHost::route_virtual_model`]).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegisteredVirtualModel {
    /// Provider the virtual model is listed under.
    pub provider: String,
    /// Model id.
    pub id: String,
    /// Display name (defaults to the id).
    #[serde(default)]
    pub name: String,
    /// Thinking levels offered for selection (`None` means `["off"]`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_levels: Option<Vec<String>>,
    /// Context window shown before the first response.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    /// Max output tokens shown before the first response.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u64>,
    /// Accepted input types (`None` means text and image).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<Vec<String>>,
    /// Registering extension (`<unknown>` when the shim cannot tell).
    #[serde(default)]
    pub extension_path: String,
}

/// API families `pi.registerProvider` may name in `config.api`.
///
/// The string ids mirror the upstream TS `Api` union (and the wire names
/// `pi-ai::models::register_provider_json` accepts), not the Rust enum's
/// `snake_case` serialization. `openai-chat-completions` is accepted as an
/// alias so an extension written against the Rust-port spelling keeps
/// working.
pub const SUPPORTED_PROVIDER_APIS: &[&str] = &[
    "anthropic-messages",
    "openai-responses",
    "openai-completions",
    "google-generative-ai",
];

/// Map an extension-supplied `api` string to a supported family name.
///
/// Returns `None` for an unknown / out-of-scope family (native `streamSimple`
/// APIs, `azure-openai-responses`, `bedrock-converse`, …), which
/// [`validate_registered_provider`] reports to the extension.
pub fn canonical_provider_api(api: &str) -> Option<&'static str> {
    match api {
        "anthropic-messages" => Some("anthropic-messages"),
        "openai-responses" => Some("openai-responses"),
        "openai-completions" | "openai-chat-completions" => Some("openai-completions"),
        "google-generative-ai" => Some("google-generative-ai"),
        _ => None,
    }
}

/// The `oauth` block of a native provider registration (LUM-1199).
///
/// Function-valued fields (`login`, `refreshToken`, `getApiKey`,
/// `modifyModels`) cannot cross the QuickJS boundary, so the host records
/// their **presence** as flags. The shim keeps the live callbacks, which is
/// what a future `/login` slice needs; today the flags only let the
/// application layer treat an oauth-declared provider as authenticated and
/// document the credential-resolution order (stored → oauth → env).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegisteredProviderOauth {
    /// Display name shown in the login UI (defaults to the provider name).
    #[serde(default)]
    pub name: String,
    /// Whether access is backed by a provider subscription.
    #[serde(default)]
    pub is_subscription: bool,
    /// Deprecated upstream; retained for source compatibility only.
    #[serde(default)]
    pub uses_callback_server: bool,
    /// The extension supplied a `login(callbacks)` implementation.
    #[serde(default)]
    pub has_login: bool,
    /// The extension supplied a `refreshToken(credentials, signal)` one.
    #[serde(default)]
    pub has_refresh_token: bool,
    /// The extension supplied `getApiKey(credentials)`.
    #[serde(default)]
    pub has_get_api_key: bool,
    /// The extension supplied the legacy `modifyModels(models, credentials)`.
    #[serde(default)]
    pub has_modify_models: bool,
}

/// A provider registered by an extension via `pi.registerProvider(...)`.
///
/// Two shapes feed this struct:
///
/// * the declarative `pi.registerProvider(name, { baseUrl, apiKey, api,
///   models })` string overload; and
/// * the native `pi.registerProvider(provider)` object overload, which sets
///   [`native`](Self::native) and contributes the same name / `baseUrl` /
///   `apiKey` / `models` fields plus an optional
///   [`oauth`](Self::oauth) block.
///
/// `streamSimple` / `oauth` are **handlers**: the host cannot serialise a JS
/// function, so it records [`has_stream_simple`](Self::has_stream_simple)
/// and the oauth presence flags and leaves the callbacks with the shim. The
/// application layer builds an adapter that calls back into the shim by
/// provider name (see [`JsExtensionHost::invoke_provider_stream_simple`]).
///
/// `apiKey` is kept as the raw string the extension supplied; resolving a
/// `$VAR` reference is the application layer's job (it owns the environment
/// and the credential store), not the sandbox host's.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegisteredProviderConfig {
    /// Provider id the extension registered under.
    pub name: String,
    /// Display name shown in the UI, when the extension supplied one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    /// Base URL override; `None` means "use the API family's default".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    /// Raw API key string (literal / `$VAR` / `${VAR}` / `!command`). The
    /// host never executes the `!command` form.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    /// API family id (see [`SUPPORTED_PROVIDER_APIS`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api: Option<String>,
    /// Raw `models` array from the extension. `Null` when the extension
    /// supplied none (a pure base-URL override).
    #[serde(default)]
    pub models: serde_json::Value,
    /// `true` when the registration came through the native `Provider`
    /// object overload rather than `(name, config)`.
    #[serde(default)]
    pub native: bool,
    /// `true` when the extension supplied a `streamSimple(model, context,
    /// options)` handler. The provider can then stream even when its `api`
    /// names a family this build has no adapter for.
    #[serde(default)]
    pub has_stream_simple: bool,
    /// `oauth` block metadata, when the extension declared one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth: Option<RegisteredProviderOauth>,
    /// `ProviderConfig.headers`: custom headers every request to the provider carries. Values
    /// may be `$VAR` references, resolved by the application layer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headers: Option<std::collections::BTreeMap<String, String>>,
    /// `ProviderConfig.authHeader`: also send `Authorization: Bearer <resolved apiKey>`.
    #[serde(default)]
    pub auth_header: bool,
    /// `true` when the extension supplied a `refreshModels(context)` handler. The handler
    /// stays in the shim; `ctx.modelRegistry.refresh()` runs it and re-registers the list.
    #[serde(default)]
    pub has_refresh_models: bool,
}

/// The `images` / `classifiers` implementations a `pi.registerProvider(name, config)` call
/// supplied, by API id (`ProviderConfig.images` / `.classifiers`). The implementations are
/// functions and stay in the shim; this is what the host can know about them. Kept apart from
/// [`RegisteredProviderConfig`] so that struct's wire shape does not change.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegisteredProviderApis {
    /// Image APIs with a `generateImages` implementation.
    #[serde(default)]
    pub images: Vec<String>,
    /// Classifier APIs with a `classify` implementation.
    #[serde(default)]
    pub classifiers: Vec<String>,
}

/// Best-effort prompt cache lifetimes of one registered model, in seconds per retention tier
/// (upstream `ModelPromptCache`, `providers/model-schema.ts`). A missing tier means the lifetime
/// is unknown, so cache warming leaves it alone.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct PromptCacheLifetimes {
    /// Lifetime of the `short` retention tier.
    pub short_secs: Option<f64>,
    /// Lifetime of the `long` retention tier.
    pub long_secs: Option<f64>,
}

/// Check one model's `promptCache` against upstream's schema: an object whose only keys are the
/// retention tiers, each a number greater than zero.
fn validate_prompt_cache(
    provider: &str,
    index: usize,
    value: &serde_json::Value,
) -> Result<(), String> {
    let fail = |detail: String| {
        Err(format!(
            "pi.registerProvider: provider `{provider}` models[{index}].promptCache {detail}"
        ))
    };
    let Some(object) = value.as_object() else {
        return fail("must be an object keyed by retention tier (`short`, `long`)".into());
    };
    for (tier, seconds) in object {
        if tier != "short" && tier != "long" {
            return fail(format!(
                "has unknown retention tier `{tier}` (expected `short` or `long`)"
            ));
        }
        if !seconds.as_f64().is_some_and(|seconds| seconds > 0.0) {
            return fail(format!(
                "`{tier}` must be a number of seconds greater than 0"
            ));
        }
    }
    Ok(())
}

impl RegisteredProviderConfig {
    /// The prompt cache lifetimes the registration declared for `model_id`
    /// (`models[].promptCache`), or `None` when the model declares none.
    ///
    /// The Rust model catalog has no field for them, so the registration is where they live; the
    /// cache warmer reads them from here instead of from a catalog row.
    pub fn model_prompt_cache(&self, model_id: &str) -> Option<PromptCacheLifetimes> {
        let entry = self
            .models
            .as_array()?
            .iter()
            .find(|entry| entry.get("id").and_then(|id| id.as_str()) == Some(model_id))?;
        let cache = entry.get("promptCache")?.as_object()?;
        Some(PromptCacheLifetimes {
            short_secs: cache.get("short").and_then(|value| value.as_f64()),
            long_secs: cache.get("long").and_then(|value| value.as_f64()),
        })
    }

    /// `true` when the provider streams through extension code rather than a
    /// host adapter — either overload can produce this, and it is what lets a
    /// registration name an `api` this build has no adapter for.
    pub fn is_handler_owned(&self) -> bool {
        self.native || self.has_stream_simple
    }
}

/// Providers registered via `pi.registerProvider`, plus the host that can
/// drive their `streamSimple` handlers.
///
/// The application layer needs both halves at once: the configs to build
/// `pi_ai::Models` entries and the streaming handle to answer a request for a
/// provider whose streaming lives in the extension. Bundling them means
/// [`registered_providers`](JsExtensionHost::registered_providers) can be
/// threaded through unchanged, and a host-less snapshot (built by embedding
/// code that only cares about the declarations) is equally valid —
/// `apply_registered_providers` skips a `streamSimple` provider it cannot
/// drive, with a warning.
///
/// Derefs to `[RegisteredProviderConfig]`, so `.len()`, indexing and `iter()`
/// read the same way they did when this was a plain `Vec`.
#[derive(Clone, Default)]
pub struct RegisteredProviders {
    configs: Vec<RegisteredProviderConfig>,
    host: Option<JsExtensionHost>,
}

impl std::fmt::Debug for RegisteredProviders {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RegisteredProviders")
            .field("configs", &self.configs)
            // The host handle is opaque (no `Debug`); what matters is whether
            // `streamSimple` handlers can be reached through this snapshot.
            .field("host", &self.host.is_some())
            .finish()
    }
}

impl RegisteredProviders {
    /// A snapshot with no host attached: the declarations only.
    pub fn declarations_only(configs: Vec<RegisteredProviderConfig>) -> Self {
        Self {
            configs,
            host: None,
        }
    }

    /// A snapshot paired with the host that can drive its `streamSimple`
    /// handlers.
    pub fn with_host(configs: Vec<RegisteredProviderConfig>, host: JsExtensionHost) -> Self {
        Self {
            configs,
            host: Some(host),
        }
    }

    /// The raw registrations, in registration order.
    pub fn configs(&self) -> &[RegisteredProviderConfig] {
        &self.configs
    }

    /// The host to call `streamSimple` handlers on, when one was attached.
    pub fn host(&self) -> Option<&JsExtensionHost> {
        self.host.as_ref()
    }
}

impl std::ops::Deref for RegisteredProviders {
    type Target = [RegisteredProviderConfig];

    fn deref(&self) -> &Self::Target {
        &self.configs
    }
}

impl From<Vec<RegisteredProviderConfig>> for RegisteredProviders {
    fn from(configs: Vec<RegisteredProviderConfig>) -> Self {
        Self::declarations_only(configs)
    }
}

/// Validate one [`RegisteredProviderConfig`] before it enters the registry.
///
/// Mirrors the checks upstream performs implicitly: a provider needs a name;
/// a provider that declares models needs an API family this build can stream;
/// and an unknown family is rejected with the supported set in the message so
/// an extension author can fix the call without reading the source.
/// Whether the caller may (re)write a registration currently owned by
/// `existing`.
///
/// A collision needs two **known, disjoint** owners. `None` on either side
/// means the host cannot attribute the call, which is not grounds to refuse:
/// the identity slot only holds an extension while *its own* hooks dispatch,
/// so a refresh made from a callback is routinely unattributed.
///
/// The compound case is the one that matters in the field. An event can have
/// several subscribers, so [`HostState::audit_actor_for_event`] arms the slot
/// with all of them joined by `+` — an honest attribution for an audit record,
/// and a value that can never equal the single owner stored at registration
/// time. `@llmgates_api/pi-llmgates-provider` re-registers `llm` from an event
/// handler, so under a strict equality test *every* start logged
/// `Failed to re-register llm: … provider id collision` and the refreshed base
/// URL and model list were dropped. Treating "the current owner is one of the
/// extensions running now" as the same extension keeps the guard aimed at its
/// actual purpose — a different extension may not take a name — while letting
/// a plugin update its own provider.
fn may_rewrite_registration(existing: Option<&str>, caller: Option<&str>) -> bool {
    match (existing, caller) {
        (None, _) | (_, None) => true,
        (Some(existing), Some(caller)) => {
            existing == caller || caller.split('+').any(|member| member == existing)
        }
    }
}

fn validate_registered_provider(config: &RegisteredProviderConfig) -> Result<(), String> {
    if config.name.trim().is_empty() {
        return Err("pi.registerProvider: name must be a non-empty string".into());
    }
    let has_models = match &config.models {
        serde_json::Value::Null => false,
        serde_json::Value::Array(items) => !items.is_empty(),
        _ => return Err("pi.registerProvider: `models` must be an array".into()),
    };
    // A handler-owned provider owns its wire protocol, so the host cannot say
    // which `api` ids are valid for it — upstream allows any string there.
    // Only handler-less registrations must name a family this build has an
    // adapter for.
    let handler_owned = config.is_handler_owned();
    // The `streamSimple` ⇒ `api` rule is the *config* overload's rule, not the
    // native one. Upstream routes a `(name, config)` provider per model by
    // `model.api === extension.api` (`provider-composer.ts:422` rejects a
    // handler with no family, `:470` does the routing), so a config handler
    // without a family is unreachable. A native `Provider` object is never
    // routed that way: `registerNativeProvider` validates the id and nothing
    // else (`model-runtime.ts:741`) because the object carries its own
    // `stream` / `streamSimple`. Demanding `api` here rejected a real plugin
    // — `@llmgates_api/pi-llmgates-provider` registers an object whose
    // catalog is still empty, so it has no family to borrow from a model.
    if !config.native && config.has_stream_simple && config.api.is_none() {
        return Err(format!(
            "pi.registerProvider: provider `{}` registers `streamSimple` but no `api`; set `api` to the family the handler streams",
            config.name
        ));
    }
    match config.api.as_deref() {
        Some(api) if !handler_owned && canonical_provider_api(api).is_none() => {
            return Err(format!(
                "pi.registerProvider: unsupported api `{api}` for provider `{}`; supported: {}",
                config.name,
                SUPPORTED_PROVIDER_APIS.join(", ")
            ));
        }
        Some(_) => {}
        None if has_models && !handler_owned => {
            return Err(format!(
                "pi.registerProvider: provider `{}` declares `models` but no `api`; set `api` to one of: {}",
                config.name,
                SUPPORTED_PROVIDER_APIS.join(", ")
            ))
        }
        None => {}
    }
    if let serde_json::Value::Array(items) = &config.models {
        for (index, item) in items.iter().enumerate() {
            if let Some(cache) = item.get("promptCache") {
                validate_prompt_cache(&config.name, index, cache)?;
            }
        }
    }
    Ok(())
}

/// Decode the upstream-shaped `AssistantMessageEvent` JSON an extension's
/// `streamSimple` handler produced into the port's [`AssistantMessageEvent`].
///
/// The shim's events are the *upstream* shapes (see
/// `pi_ai::ext_bridge::JsEventEncoder`), not the port's, so the mapping is
/// explicit:
///
/// * `text_delta` / `thinking_delta` / `toolcall_delta` / `toolcall_start`
///   carry the delta and are forwarded; the `*_start` / `*_end` framing
///   events carry no information the Rust event set can represent, and are
///   dropped;
/// * `done` carries `{ reason, message }` — the message is converted into the
///   [`Done`](AssistantMessageEvent::Done) payload;
/// * `error` is converted into [`Error`](AssistantMessageEvent::Error) using
///   `error.errorMessage`, falling back to `reason`;
/// * a handler that never emits a terminal event gets a synthetic
///   `Error` + `Done { stop_reason: Error }` tail, matching the [`StreamFn`]
///   contract in `pi-ai`.
///
/// Thinking blocks survive in the `thinking_delta` events but not in the
/// `done` payload: [`Content`] has no thinking variant. The same divergence
/// is documented for the built-in `pi-ai` bridge in `SDK_MODULES.md`.
///
/// [`StreamFn`]: https://docs.rs/pi-ai
pub fn assistant_events_from_js(events: &[serde_json::Value]) -> Vec<AssistantMessageEvent> {
    let mut decoded = Vec::new();
    let mut terminal = false;
    for event in events {
        let kind = event
            .get("type")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default();
        match kind {
            "start" => {
                let model = event
                    .pointer("/partial/model")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default();
                decoded.push(AssistantMessageEvent::Start {
                    model: model.to_string(),
                });
            }
            "text_delta" => {
                if let Some(delta) = event.get("delta").and_then(serde_json::Value::as_str) {
                    decoded.push(AssistantMessageEvent::TextDelta {
                        delta: delta.to_string(),
                    });
                }
            }
            "thinking_delta" => {
                if let Some(delta) = event.get("delta").and_then(serde_json::Value::as_str) {
                    decoded.push(AssistantMessageEvent::ThinkingDelta {
                        delta: delta.to_string(),
                    });
                }
            }
            "toolcall_start" | "toolcall_delta" => {
                let index = event
                    .get("contentIndex")
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or_default() as u32;
                decoded.push(AssistantMessageEvent::ToolCallDelta {
                    index,
                    id: string_field(event, "id"),
                    name: string_field(event, "name"),
                    arguments_delta: string_field(event, "delta"),
                });
            }
            "done" => {
                let message = event.get("message").cloned().unwrap_or_default();
                decoded.push(AssistantMessageEvent::Done {
                    content: content_blocks_from_js(&message),
                    stop_reason: stop_reason_from_js(
                        message
                            .get("stopReason")
                            .or_else(|| event.get("reason"))
                            .and_then(serde_json::Value::as_str),
                    ),
                    usage: usage_from_js(message.get("usage")),
                });
                terminal = true;
            }
            "error" => {
                let message = event
                    .pointer("/error/errorMessage")
                    .and_then(serde_json::Value::as_str)
                    .or_else(|| event.get("reason").and_then(serde_json::Value::as_str))
                    .unwrap_or("streamSimple handler failed");
                decoded.push(AssistantMessageEvent::Error {
                    message: message.to_string(),
                });
                terminal = true;
            }
            _ => {}
        }
    }
    if !terminal {
        decoded.push(AssistantMessageEvent::Error {
            message: "streamSimple handler ended without a terminal event".into(),
        });
        decoded.push(AssistantMessageEvent::Done {
            content: Vec::new(),
            stop_reason: StopReason::Error,
            usage: Usage::default(),
        });
    }
    decoded
}

fn string_field(value: &serde_json::Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(serde_json::Value::as_str)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
}

fn content_blocks_from_js(message: &serde_json::Value) -> Vec<Content> {
    let mut blocks = Vec::new();
    for raw in message
        .get("content")
        .and_then(serde_json::Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
    {
        match raw.get("type").and_then(serde_json::Value::as_str) {
            Some("text") => {
                if let Some(text) = raw.get("text").and_then(serde_json::Value::as_str) {
                    blocks.push(Content::text(text));
                }
            }
            Some("toolCall" | "tool_call") => {
                blocks.push(Content::ToolCall(ToolCall {
                    id: string_field(raw, "id").unwrap_or_default(),
                    name: string_field(raw, "name").unwrap_or_default(),
                    arguments: raw
                        .get("arguments")
                        .cloned()
                        .unwrap_or(serde_json::Value::Null),
                }));
            }
            Some("image") => {
                if let (Some(data), Some(mime_type)) = (
                    raw.get("data").and_then(serde_json::Value::as_str),
                    raw.get("mimeType")
                        .or_else(|| raw.get("mime_type"))
                        .and_then(serde_json::Value::as_str),
                ) {
                    blocks.push(Content::Image(ImageContent {
                        mime_type: mime_type.to_string(),
                        data: data.to_string(),
                    }));
                }
            }
            Some("thinking") => {
                if let Ok(thinking) =
                    serde_json::from_value::<pi_protocol::ThinkingContent>(raw.clone())
                {
                    blocks.push(Content::Thinking(thinking));
                }
            }
            _ => {}
        }
    }
    blocks
}

fn stop_reason_from_js(reason: Option<&str>) -> StopReason {
    match reason.unwrap_or_default() {
        "toolUse" | "tool_use" => StopReason::ToolUse,
        "length" | "maxTokens" | "max_tokens" => StopReason::MaxTokens,
        "aborted" => StopReason::Aborted,
        "error" => StopReason::Error,
        "empty" => StopReason::Empty,
        _ => StopReason::Stop,
    }
}

/// Decode `AssistantMessage.usage` from the extension runtime.
///
/// The counters arrive in upstream's camelCase shape
/// (`packages/ai/src/types.ts:383-404`), where the total is spelled
/// `totalTokens`. `total` is accepted as a fallback because the Rust
/// event bridge emits that spelling ([`crate::host`]'s own
/// `usage_to_js`-style payloads) and a round-tripped frame must not lose
/// the counter.
fn usage_from_js(usage: Option<&serde_json::Value>) -> Usage {
    let number = |key: &str| {
        usage
            .and_then(|value| value.get(key))
            .and_then(serde_json::Value::as_u64)
            .unwrap_or_default() as u32
    };
    // Optional counters stay `None` when the frame omits them: an
    // extension that saw `usage.reasoning` as `0` would conclude the model
    // did no reasoning, which is a different claim from "not reported".
    let optional = |key: &str| {
        usage
            .and_then(|value| value.get(key))
            .filter(|value| value.is_number())
            .map(|_| number(key))
    };
    let dollars = |key: &str| {
        usage
            .and_then(|value| value.get("cost"))
            .and_then(|cost| cost.get(key))
            .and_then(serde_json::Value::as_f64)
            .unwrap_or_default()
    };
    Usage {
        input: number("input"),
        output: number("output"),
        cache_read: number("cacheRead"),
        cache_write: number("cacheWrite"),
        cache_write_1h: optional("cacheWrite1h"),
        reasoning: optional("reasoning"),
        total: {
            let upstream = number("totalTokens");
            if upstream > 0 {
                upstream
            } else {
                number("total")
            }
        },
        cost: pi_protocol::UsageCost {
            input: dollars("input"),
            output: dollars("output"),
            cache_read: dollars("cacheRead"),
            cache_write: dollars("cacheWrite"),
            total: dollars("total"),
        },
    }
}

/// One entry written to the host's log, either via `pi.appendEntry`
/// or as a side-effect trace from a UI call.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppendedEntry {
    /// Custom type tag (`ui_notify`, `ui_confirm`, …) the host can
    /// filter on.
    pub custom_type: String,
    /// JSON payload carried alongside the type tag.
    pub data: serde_json::Value,
}

/// When a `pi.sendUserMessage` reaches the model, relative to the
/// prompts already queued behind the in-flight turn.
///
/// Upstream calls this `deliverAs`
/// (`packages/coding-agent/src/core/extensions/types.ts:1377`). The set
/// is **two** for user messages, not three: `nextTurn` belongs to
/// `sendMessage` / custom messages, which append to the session tree
/// rather than becoming a turn input. `pi_agent_rust` folds all three
/// into one enum used by both calls; the Rust port keeps them apart
/// because the two calls do not share a delivery mechanism here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ExtensionDeliverAs {
    /// Join the turn already running — drains ahead of anything the
    /// user queued with `app.message.followUp`. This is the whole
    /// observable difference: the message reaches the model before the
    /// user's own pending prompts instead of after them.
    Steer,
    /// Wait for the in-flight turn to end, behind every steering
    /// message.
    FollowUp,
}

/// One `pi.sendUserMessage` call, awaiting delivery.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtensionUserMessage {
    /// The prompt text.
    pub text: String,
    /// `None` when the extension passed no `deliverAs`.
    ///
    /// Upstream throws when a turn is in flight and no mode was given
    /// (`agent-session.ts:1220`). This host cannot: the drain happens
    /// after `pi.sendUserMessage` has already returned to the
    /// extension, so there is no call left to reject. The consumer
    /// ([`ExtensionDeliverAs`]) therefore has to pick, and the only
    /// choice that cannot reorder the user's own queued prompts behind
    /// an extension the user cannot see is `FollowUp`.
    #[serde(default)]
    pub deliver_as: Option<ExtensionDeliverAs>,
}

/// Read one `pi.sendUserMessage` payload.
///
/// The shim sends `{text, deliverAs?}` and is the global's only
/// caller, so any other shape is an error rather than a guess — the
/// old code coerced every non-string to its JSON text, which handed
/// the model `{"deliverAs":"steer"}` as the prompt when a call was
/// malformed.
fn parse_user_message(value: &serde_json::Value) -> Result<ExtensionUserMessage, String> {
    let object = match value {
        serde_json::Value::Object(object) => object,
        other => {
            return Err(format!(
                "expected an object with a `text` field, got {}",
                type_name_of(other)
            ))
        }
    };
    let text = object
        .get("text")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| "expected a string `text`".to_string())?;
    let deliver_as = match object.get("deliverAs") {
        None | Some(serde_json::Value::Null) => None,
        Some(raw) => Some(
            serde_json::from_value::<ExtensionDeliverAs>(raw.clone()).map_err(|_| {
                let name = raw.as_str().unwrap_or("a non-string value");
                format!("`deliverAs` must be \"steer\" or \"followUp\", got {name:?}")
            })?,
        ),
    };
    Ok(ExtensionUserMessage {
        text: text.to_string(),
        deliver_as,
    })
}

/// The JSON type of a value, for an error that has to name what arrived.
fn type_name_of(value: &serde_json::Value) -> &'static str {
    match value {
        serde_json::Value::Null => "null",
        serde_json::Value::Bool(_) => "a boolean",
        serde_json::Value::Number(_) => "a number",
        serde_json::Value::String(_) => "a string",
        serde_json::Value::Array(_) => "an array",
        serde_json::Value::Object(_) => "an object",
    }
}

/// Outcome of invoking an extension-registered slash command through
/// [`JsExtensionHost::execute_command`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandExecutionOutcome {
    /// `true` when a command with that name existed and its handler
    /// ran. `false` means the name is not an extension command.
    pub handled: bool,
    /// `true` when the handler threw or rejected.
    pub is_error: bool,
    /// The handler's return value normalised to JSON (`null` for
    /// `undefined` / non-serialisable values).
    pub result: serde_json::Value,
    /// Error text when `is_error` is `true`.
    pub error: Option<String>,
}

/// Everything the host accumulated since the previous
/// [`JsExtensionHost::drain_side_effects`] call.
///
/// Tool / command registrations are deliberately *not* part of this
/// snapshot: they describe the loaded extension set and are read via
/// [`JsExtensionHost::registered_tools`] /
/// [`JsExtensionHost::registered_commands`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ExtensionSideEffects {
    /// Entries appended via `pi.appendEntry`. UI call traces
    /// (`ui_confirm` / `ui_notify` / …) are diagnostics only and are
    /// dropped by [`JsExtensionHost::drain_side_effects`].
    pub entries: Vec<AppendedEntry>,
    /// Custom messages sent via `pi.sendMessage`.
    pub messages: Vec<serde_json::Value>,
    /// User messages sent via `pi.sendUserMessage`, with the
    /// `deliverAs` mode each asked for.
    pub user_messages: Vec<ExtensionUserMessage>,
    /// Session name set via `pi.setSessionName` since the last drain.
    pub session_name: Option<String>,
}

/// Configuration for [`JsExtensionHost::with_options`].
#[derive(Clone, Default)]
pub struct HostOptions {
    /// Per-call timeout. `None` falls back to [`DEFAULT_TIMEOUT`].
    pub timeout: Option<Duration>,
    /// Optional UI handler. Defaults to [`NullUiHandler`].
    pub ui_handler: Option<Arc<dyn UiHandler>>,
    /// Context the shim hands to a tool's `execute(args, ctx)`.
    pub tool_context: ToolContext,
    /// Optional runner behind the JS `create*Tool` factories.
    ///
    /// `pi-extensions` cannot depend on the crate that owns the
    /// concrete built-in bundle, so the host is injected here and the
    /// shim reaches it through the `host_builtin_tool_definition` (sync)
    /// and `host_builtin_tool` (async) imports. Without it the factories
    /// still import and return objects, but their `execute` rejects with
    /// a clear error.
    pub builtin_tool_runner: Option<Arc<dyn BuiltinToolRunner>>,
    /// Optional reader for the built-in model catalog behind the JS
    /// `getModels` (`@earendil-works/pi-ai/compat`).
    ///
    /// `pi-extensions` cannot depend on `pi-ai`, so the crate that owns
    /// the generated tables injects the catalog here and the shim reaches
    /// it through the `host_builtin_models` import. Without it `getModels`
    /// returns the empty list, which is upstream's answer for a provider
    /// it has no models for.
    pub builtin_model_catalog: Option<Arc<dyn BuiltinModelCatalog>>,
    /// Optional runner behind the JS `@earendil-works/pi-ai/compat`
    /// provider factories (`anthropicMessagesApi` / `openAIResponsesApi`).
    ///
    /// `pi-extensions` cannot depend on `pi-ai`, so the crate that owns
    /// the concrete providers injects the runner here and the shim reaches
    /// it through the `host_pi_ai_stream_*` imports. Without it the
    /// factories still import and return a stream, but that stream
    /// terminates with a named error event.
    pub pi_ai_stream_runner: Option<Arc<dyn PiAiStreamRunner>>,
    /// Optional runner behind `ctx.tools` / `ctx.executeTool()` of an
    /// extension tool's `execute` context (upstream `ExtensionToolContext`).
    ///
    /// The embedding crate owns the tool pipeline (validation, permission
    /// gate, `tool_call` / `tool_result` hooks), so it injects the runner and
    /// the shim reaches it through `host_nested_tools` (sync) and
    /// `host_nested_tool_execute` (async). Without it `ctx.tools` is empty and
    /// `ctx.executeTool()` resolves to an `isError` outcome, which is the
    /// shape upstream documents for a tool that cannot be called.
    pub nested_tool_runner: Option<Arc<dyn NestedToolRunner>>,
    /// Optional provider streaming for `@earendil-works/pi-agent-core`'s
    /// `Agent` (LUM-…). Without it the class still constructs — an
    /// extension that only reads `state` or calls `abort` keeps working —
    /// and the first `prompt` fails with a named stream error.
    ///
    /// Injected rather than reached for because `AgentOptions::stream_fn`
    /// is a `pi-ai` type and this crate deliberately does not depend on
    /// the crate that owns the providers; see
    /// [`crate::sdk_agent::AgentStreamFactory`].
    pub agent_streams: Option<Arc<dyn crate::sdk_agent::AgentStreamFactory>>,
    /// Optional host of the region / overlay surface behind
    /// `ctx.ui.setWidget` / `setHeader` / `setFooter` /
    /// `setEditorComponent` / `custom`.
    ///
    /// `pi-extensions` cannot depend on the crate that owns the TUI, so the
    /// adapter that owns the interactive `App` implements [`UiRegionHost`]
    /// and injects it here; the shim reaches it through the synchronous
    /// `host_ui_region` import and the host forwards each mutation on a
    /// dedicated worker task. Without it the methods degrade to the
    /// non-interactive behaviour (no region is installed).
    pub ui_region_host: Option<Arc<dyn UiRegionHost>>,
    /// Optional host of the session-level `pi.*` surface:
    /// `getActiveTools` / `setActiveTools` / `getAllTools` / `getCommands` /
    /// `getSessionName` / `getThinkingLevel` / `setThinkingLevel` /
    /// `setModel`.
    ///
    /// Same shape of injection as [`HostOptions::ui_region_host`] and for
    /// the same reason: the state lives in `pi-coding-agent`'s
    /// `AgentSession`, and that crate depends on this one, so the port is
    /// declared here and injected from there. The shim reaches it through
    /// the synchronous `host_session_state` import plus the async
    /// `host_session_set_model`.
    ///
    /// Unlike the slots above, `None` here is **not** a degraded mode. The
    /// methods are part of the published [`STABLE_API`](crate::STABLE_API)
    /// surface, so a shim that simply omitted them would turn every call
    /// into `TypeError: pi.getActiveTools is not a function` — the failure
    /// the corpus shows in fifteen packages. The shim therefore always
    /// defines them and answers from an empty snapshot when nothing is
    /// injected, which is what a print-mode or RPC session genuinely has.
    pub session_state: Option<Arc<dyn crate::session_state::SessionStateHost>>,
    /// Optional host of `ctx.modelRegistry` — the read half of upstream's
    /// `ModelRegistry` facade (`getAll` / `find` / `getAvailable` /
    /// `hasConfiguredAuth` / `getApiKeyAndHeaders` / `refresh`, …).
    ///
    /// Same shape of injection as [`HostOptions::session_state`] and for the
    /// same reason: the catalog and the credential store live in `pi-ai`,
    /// which this crate does not depend on. The shim reaches it through the
    /// synchronous `host_model_registry` import plus the async
    /// `host_model_registry_call` one; `stream` / `streamSimple` / `complete`
    /// stay in JS, because the shim already resolves those from its own api
    /// provider registry.
    ///
    /// As with `session_state`, `None` is not a degraded mode: the shim
    /// always defines the object and answers the empty view, so an extension
    /// that reads `ctx.modelRegistry.getAll()` on a host with no catalog
    /// gets `[]` rather than a `TypeError`.
    pub model_registry: Option<Arc<dyn crate::model_registry::ModelRegistryHost>>,
    /// Optional built-in autocomplete provider behind
    /// `ctx.ui.addAutocompleteProvider`.
    ///
    /// Same shape of injection as [`HostOptions::ui_region_host`]: the
    /// interactive adapter owns the concrete
    /// `CombinedAutocompleteProvider` and implements
    /// [`AutocompleteBaseProvider`] over it, and the shim's wrapper chain
    /// reaches it through the synchronous `host_ui_autocomplete` import.
    /// Without it the chain still loads, but a wrapper that delegates
    /// receives `None` and the built-in completion is unchanged.
    pub autocomplete_base: Option<Arc<dyn AutocompleteBaseProvider>>,
    /// The pure text / render helpers the SDK specifiers re-export
    /// (`sliceByColumn`, `getLanguageFromPath`, `highlightCode`, `renderDiff`).
    ///
    /// Same shape of injection as [`HostOptions::ui_region_host`], and for the
    /// same reason: the implementations live in `pi-tui` and
    /// `pi-coding-agent`, both of which sit above this crate, so the port is
    /// declared here and the embedder fills it in. The shim reaches it through
    /// the synchronous `host_sdk_*` imports.
    ///
    /// Unlike the other slots, `None` here is not a degraded mode — the shim
    /// leaves the corresponding export unregistered and throws the upstream
    /// `ERR_PI_SDK_UNIMPLEMENTED` error on call, because a missing
    /// highlighter and a highlight that returned nothing are different
    /// answers and an extension can only handle the first one.
    pub sdk_toolkit: Option<Arc<dyn crate::sdk_toolkit::SdkToolkit>>,
    /// The keybinding table `keyText` / `keyHint` / `rawKeyHint` read.
    ///
    /// Same shape of injection as [`HostOptions::autocomplete_base`]: the
    /// `pi-tui` crate owns the process-wide `KeybindingsManager`, implements
    /// [`KeybindingResolver`] over it, and the shim's key-hint helpers reach
    /// it through the synchronous `host_keybinding_keys` import. Synchronous
    /// for the same reason as the autocomplete bridge: the caller is a plain
    /// `keyText("app.tools.expand")` inside a string template, and nothing in
    /// that path can await.
    ///
    /// Unlike the other slots, `None` here is not a degraded mode — the
    /// shim throws a named error, because upstream's answer for an unbound
    /// key is the empty string and a host that cannot answer must be
    /// distinguishable from a key with nothing bound to it.
    pub keybinding_resolver: Option<Arc<dyn KeybindingResolver>>,
    /// Compiled capability policy every side-effecting host import
    /// consults (see [`crate::policy_snapshot`]).
    ///
    /// Built by the caller from the loaded extensions' manifests and
    /// frozen once; the host only reads it. `None` means no policy was
    /// configured, and the host substitutes
    /// [`PolicySnapshot::permissive`] — the report-only posture of the
    /// staged rollout. Callers that mean to restrict must pass a
    /// snapshot; [`PolicySnapshot::default`] is the deny-everything one.
    pub policy: Option<Arc<PolicySnapshot>>,
    /// Risk-tier policy for `pi.exec`. `None` resolves to
    /// [`ExecMediationPolicy::Disabled`], which still classifies and
    /// records every call in the ledger but refuses nothing.
    ///
    /// That default is deliberate and is the first rung of the staged
    /// rollout in `docs/EXTENSIONS.md`: the upstream example extensions
    /// call `sudo` / `mount` / `dd` as a matter of course, and a
    /// `Permissive` default would start refusing them the moment this
    /// code shipped. The ledger is the measurement that tells an
    /// operator which extensions would be affected before the default
    /// moves.
    pub exec_policy: Option<ExecMediationPolicy>,
    /// Thresholds for the runtime risk layer. `None` resolves to
    /// [`RuntimeRiskConfig::permissive`]: counters are recorded and
    /// readable through [`JsExtensionHost::runtime_risk_state`], but no
    /// threshold can flip the phase, so nothing is refused.
    ///
    /// This is the same report-only default as [`Self::exec_policy`] and
    /// [`Self::fs`], and for the same reason: an extension that has
    /// never been measured should not be refused on the strength of a
    /// guess. The counts it accumulates are the baseline an operator
    /// needs before turning enforcement on — see the three-stage
    /// rollout in `docs/EXTENSIONS.md`.
    pub runtime_risk: Option<RuntimeRiskConfig>,
    /// Which stage of the deny-by-default migration this host runs at.
    ///
    /// `None` resolves to [`PolicyRollout::report_only`]: every policy
    /// decision is recorded and readable through
    /// [`JsExtensionHost::policy_audit`], but nothing is refused. That
    /// is the correct default while the 69 manifest-less upstream
    /// examples are the only extensions installed — see
    /// [`crate::policy_rollout`] for why this is three stages and not a
    /// flag.
    pub rollout: Option<crate::policy_rollout::PolicyRollout>,
    /// Extensions whose hostcalls are refused outright, by id.
    ///
    /// The kill switch is unconditional: unlike a policy denial it does
    /// not consult the snapshot, so it works for an extension that has
    /// no manifest and therefore no policy entry. This is the lever an
    /// operator pulls when an extension is misbehaving *now* and cannot
    /// wait for a phase to escalate.
    pub killed_extensions: Option<std::collections::HashSet<String>>,
    /// Filesystem scope for `node:fs`. `None` resolves to
    /// [`FsConnector::pass_through`]: `..` and symlink traversal are
    /// refused and the 16 MiB write cap applies, but the path is not
    /// confined to a root list.
    ///
    /// The default is pass-through rather than cwd-confined because
    /// confinement is only meaningful for an extension that declared
    /// one, and no upstream extension does. Confining to cwd by
    /// default would refuse `readFileSync` of a path the *user* named
    /// — `tool-override.ts` does exactly that — which is the feature,
    /// not an escape. A caller that has read the manifest and wants
    /// the roots enforced passes a connector built with
    /// [`FsConnector::with_scope`].
    pub fs: Option<FsConnector>,
    /// Each extension's declared fs roots, keyed by extension id.
    ///
    /// [`FsConnector::with_scope`] confines one connector to one
    /// extension, but a host built for many extensions shares a single
    /// connector, and separately-confined scopes still leak into each
    /// other: extension A scoped to `/w` can read `/w/b/secret` when
    /// extension B, scoped to `/w/b`, is the only one granted it. This
    /// map is what lets the dispatch apply
    /// [`crate::fs_connector::path_is_in_owned_extension_root`] —
    /// containment is not authority. Empty (the default, and the state
    /// for all 69 manifest-less upstream examples) disables the check.
    pub extension_fs_roots: Option<HashMap<String, Vec<PathBuf>>>,
}

impl HostOptions {
    /// The policy the host will enforce, applying the `None` fallback.
    ///
    /// Both host constructors resolve through this so the two cannot drift
    /// into disagreeing about what an unconfigured policy means.
    pub(crate) fn resolved_policy(&self) -> Arc<PolicySnapshot> {
        self.policy
            .clone()
            .unwrap_or_else(|| Arc::new(PolicySnapshot::permissive()))
    }

    /// The configured rollout, with its manifest set filled in from the
    /// same snapshot the gates query.
    ///
    /// A method rather than inline code at each `Inner` construction site
    /// because there are two of them (`with_options` and
    /// `IsolatedJsExtensionHost::new`) and a second copy of "read the
    /// manifest ids off the snapshot" is exactly the drift this rollout
    /// is about: the two must agree or a manifest-bearing extension gets
    /// judged by its baseline.
    pub(crate) fn resolved_rollout(&self) -> crate::policy_rollout::PolicyRollout {
        let mut rollout = self
            .rollout
            .clone()
            .unwrap_or_else(crate::policy_rollout::PolicyRollout::report_only);
        rollout.set_manifest_ids(self.resolved_policy().manifest_ids().map(str::to_string));
        rollout
    }
}

/// The session context an extension tool sees as its second argument.
///
/// Upstream calls `execute(args, ctx)` with the same `ExtensionContext`
/// events and commands receive, so `ctx.hasUI` / `ctx.mode` decide
/// whether `ctx.ui.confirm` can prompt. The Rust host stores it once per
/// host (the mode never changes mid-session) instead of threading it
/// through every [`JsExtensionHost::execute_tool`] call site.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolContext {
    /// `ctx.mode` (`tui` / `print` / `rpc`).
    pub mode: String,
    /// `ctx.hasUI` — `true` only when a real interactive handler exists.
    pub has_ui: bool,
    /// `ctx.cwd`.
    pub cwd: String,
    /// `ctx.isProjectTrusted()` — the workspace trust decision the host
    /// established for this session.
    ///
    /// Defaults to `true` for a host that never evaluated trust, and that
    /// default is load-bearing rather than lazy: an extension only runs if
    /// its resources were consented to, either because the workspace was
    /// trusted or because the user named the path explicitly on the command
    /// line. A host that skipped the evaluation has not declined to trust
    /// anything. The CLI never relies on it — it fills this from
    /// [`crate::workspace_trust`](https://docs.rs/pi-coding-agent) before
    /// loading anything.
    pub project_trusted: bool,
}

impl Default for ToolContext {
    fn default() -> Self {
        Self {
            mode: "print".to_string(),
            has_ui: false,
            cwd: String::new(),
            project_trusted: true,
        }
    }
}

impl std::fmt::Debug for HostOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostOptions")
            .field("timeout", &self.timeout)
            .field(
                "ui_handler",
                &self.ui_handler.as_ref().map(|_| "<dyn UiHandler>"),
            )
            .field("tool_context", &self.tool_context)
            .field(
                "builtin_tool_runner",
                &self
                    .builtin_tool_runner
                    .as_ref()
                    .map(|_| "<dyn BuiltinToolRunner>"),
            )
            .field(
                "nested_tool_runner",
                &self
                    .nested_tool_runner
                    .as_ref()
                    .map(|_| "<dyn NestedToolRunner>"),
            )
            .field(
                "builtin_model_catalog",
                &self
                    .builtin_model_catalog
                    .as_ref()
                    .map(|_| "<dyn BuiltinModelCatalog>"),
            )
            .field(
                "pi_ai_stream_runner",
                &self
                    .pi_ai_stream_runner
                    .as_ref()
                    .map(|_| "<dyn PiAiStreamRunner>"),
            )
            .field(
                "ui_region_host",
                &self.ui_region_host.as_ref().map(|_| "<dyn UiRegionHost>"),
            )
            .field(
                "session_state",
                &self
                    .session_state
                    .as_ref()
                    .map(|_| "<dyn SessionStateHost>"),
            )
            .field(
                "model_registry",
                &self
                    .model_registry
                    .as_ref()
                    .map(|_| "<dyn ModelRegistryHost>"),
            )
            .field(
                "autocomplete_base",
                &self
                    .autocomplete_base
                    .as_ref()
                    .map(|_| "<dyn AutocompleteBaseProvider>"),
            )
            .field(
                "sdk_toolkit",
                &self.sdk_toolkit.as_ref().map(|_| "<dyn SdkToolkit>"),
            )
            .field(
                "keybinding_resolver",
                &self
                    .keybinding_resolver
                    .as_ref()
                    .map(|_| "<dyn KeybindingResolver>"),
            )
            .finish()
    }
}

impl HostOptions {
    /// Override the per-call timeout.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }
    /// Install a UI handler.
    pub fn with_ui_handler(mut self, handler: Arc<dyn UiHandler>) -> Self {
        self.ui_handler = Some(handler);
        self
    }
    /// Set the context tool executions see.
    pub fn with_tool_context(mut self, context: ToolContext) -> Self {
        self.tool_context = context;
        self
    }
    /// Install the runner behind the built-in `create*Tool` factories.
    pub fn with_builtin_tool_runner(mut self, runner: Arc<dyn BuiltinToolRunner>) -> Self {
        self.builtin_tool_runner = Some(runner);
        self
    }
    /// Install the runner behind `ctx.tools` / `ctx.executeTool()`.
    pub fn with_nested_tool_runner(mut self, runner: Arc<dyn NestedToolRunner>) -> Self {
        self.nested_tool_runner = Some(runner);
        self
    }
    /// Install the reader behind the JS `getModels`.
    pub fn with_builtin_model_catalog(mut self, catalog: Arc<dyn BuiltinModelCatalog>) -> Self {
        self.builtin_model_catalog = Some(catalog);
        self
    }
    /// Install the runner behind the built-in pi-ai provider factories.
    pub fn with_pi_ai_stream_runner(mut self, runner: Arc<dyn PiAiStreamRunner>) -> Self {
        self.pi_ai_stream_runner = Some(runner);
        self
    }
    /// Install the host of the region / overlay surface behind
    /// `ctx.ui.setWidget` / `setHeader` / `setFooter` /
    /// `setEditorComponent` / `custom`.
    pub fn with_ui_region_host(mut self, host: Arc<dyn UiRegionHost>) -> Self {
        self.ui_region_host = Some(host);
        self
    }
    /// Serve the session-level `pi.*` getters / setters from `state`.
    pub fn with_session_state(
        mut self,
        state: Arc<dyn crate::session_state::SessionStateHost>,
    ) -> Self {
        self.session_state = Some(state);
        self
    }
    /// Serve `ctx.modelRegistry` from `host`.
    pub fn with_model_registry(
        mut self,
        host: Arc<dyn crate::model_registry::ModelRegistryHost>,
    ) -> Self {
        self.model_registry = Some(host);
        self
    }
    /// Install the built-in autocomplete provider behind
    /// `ctx.ui.addAutocompleteProvider`.
    pub fn with_autocomplete_base(mut self, base: Arc<dyn AutocompleteBaseProvider>) -> Self {
        self.autocomplete_base = Some(base);
        self
    }

    /// Serve the SDK text / render helpers from `toolkit`.
    pub fn with_sdk_toolkit(mut self, toolkit: Arc<dyn crate::sdk_toolkit::SdkToolkit>) -> Self {
        self.sdk_toolkit = Some(toolkit);
        self
    }

    /// Answer `keyText` / `keyHint` / `rawKeyHint` from `resolver`.
    pub fn with_keybinding_resolver(mut self, resolver: Arc<dyn KeybindingResolver>) -> Self {
        self.keybinding_resolver = Some(resolver);
        self
    }

    /// Enforce `policy` on every side-effecting host import.
    pub fn with_policy(mut self, policy: Arc<PolicySnapshot>) -> Self {
        self.policy = Some(policy);
        self
    }
}

/// Outcome of running one built-in tool through [`BuiltinToolRunner`].
///
/// Mirrors [`ToolExecutionOutcome`] on the wire: `content` is a list of
/// serialized [`pi_protocol::Content`] blocks, `is_error` the error flag
/// and `details` the opaque structured payload. `content` is a block list
/// rather than a single `String` so an image returned by the built-in
/// `read` tool survives the bridge instead of being flattened to text.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BuiltinToolOutcome {
    /// Content blocks, each a serialized [`pi_protocol::Content`].
    #[serde(default)]
    pub content: Vec<serde_json::Value>,
    /// Whether the tool surfaced an error result.
    #[serde(default)]
    pub is_error: bool,
    /// Optional structured details surfaced by the tool.
    #[serde(default)]
    pub details: Option<serde_json::Value>,
}

/// Definition metadata for one built-in tool.
///
/// [`BuiltinToolRunner::definition`] returns it and the shim hands
/// `parameters` to the JS factory, so the schema an extension sees is
/// the exact one the host executor coerces arguments against.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BuiltinToolDefinition {
    /// Tool name (`read`, `bash`, …).
    pub name: String,
    /// Human-readable label.
    pub label: String,
    /// Model-facing description.
    pub description: String,
    /// JSON Schema for the tool's argument object.
    pub parameters: serde_json::Value,
}

/// Host-side implementation of the built-in tools the JS `create*Tool`
/// factories wrap.
///
/// `pi-extensions` cannot depend on `pi-coding-agent` (that would be a
/// cycle), so the concrete built-in bundle is injected through
/// [`HostOptions::builtin_tool_runner`]. Two host imports reach it:
/// [`BuiltinToolRunner::definition`] backs the *synchronous*
/// `host_builtin_tool_definition` import, because a factory has to hand
/// out `parameters` the moment `createReadTool(cwd)` is called, and
/// [`BuiltinToolRunner::run`] backs the async `host_builtin_tool` import
/// the tool's `execute` awaits.
pub trait BuiltinToolRunner: Send + Sync + 'static {
    /// Definition for a built-in tool, or `None` when the runner does not
    /// know the name. `None` makes the JS factory fall back to a
    /// permissive `{ "type": "object" }` schema, and its `execute`
    /// reject with "not available".
    fn definition(&self, name: &str) -> Option<BuiltinToolDefinition>;

    /// Run one built-in tool.
    ///
    /// `cwd` is the directory the factory was created with
    /// (`createReadTool(cwd)`), or `None` when the extension passed no
    /// argument. An [`Err`] is a *host-level* failure — the runner is
    /// unusable or the name is unknown — and the shim turns it into a
    /// rejected promise. A tool that merely failed returns
    /// `Ok(BuiltinToolOutcome { is_error: true, .. })`, which the shim
    /// passes through as a structured tool result.
    fn run<'a>(
        &'a self,
        name: String,
        args: serde_json::Value,
        cwd: Option<String>,
    ) -> Pin<Box<dyn Future<Output = Result<BuiltinToolOutcome, String>> + Send + 'a>>;
}

/// Final outcome of one nested tool call made through
/// [`NestedToolRunner::run`] (upstream `AgentToolCallOutcome`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NestedToolOutcome {
    /// Id the call ran under, `<calling id>/<n>`.
    pub tool_call_id: String,
    /// Content blocks, each a serialized [`pi_protocol::Content`].
    #[serde(default)]
    pub content: Vec<serde_json::Value>,
    /// Whether the call failed, was blocked or was rejected.
    #[serde(default)]
    pub is_error: bool,
    /// Optional structured details of the result.
    #[serde(default)]
    pub details: Option<serde_json::Value>,
    /// Milliseconds the call took, when it ran.
    #[serde(default)]
    pub duration_ms: Option<u64>,
}

/// Host-side implementation of `ctx.tools` / `ctx.executeTool()`
/// (upstream `ExtensionToolContext`).
///
/// A nested call runs through the *same* pipeline as a model-issued one —
/// argument validation, the permission gate, `tool_call` / `tool_result`
/// hooks — which only the embedding crate owns, so it is injected through
/// [`HostOptions::nested_tool_runner`]. Two host imports reach it:
/// `host_nested_tools` (synchronous, backs the `ctx.tools` list) and
/// `host_nested_tool_execute` (async, backs `ctx.executeTool`).
pub trait NestedToolRunner: Send + Sync + 'static {
    /// Tools `executeTool` can call, with their definitions.
    fn tools(&self) -> Vec<BuiltinToolDefinition>;

    /// Run `name` on behalf of the tool call `caller_id`.
    ///
    /// Never fails: unknown tools, validation errors, blocked calls and
    /// thrown errors come back as an `is_error` outcome, which is the
    /// contract upstream documents for `ctx.executeTool()`.
    fn run<'a>(
        &'a self,
        caller_id: String,
        name: String,
        args: serde_json::Value,
    ) -> Pin<Box<dyn Future<Output = NestedToolOutcome> + Send + 'a>>;
}

// ---------------------------------------------------------------------------
// Built-in model catalog (`@earendil-works/pi-ai/compat`'s `getModels`).
//
// `pi-extensions` cannot depend on `pi-ai`, which owns the generated
// provider tables, so the crate that owns them injects this and the shim
// reaches it through the synchronous `host_builtin_models` import. Without
// it `getModels` returns the empty list, which is exactly what upstream
// returns for a provider it has no models for.

/// Read-only view of the generated built-in model catalog.
///
/// The values are the *upstream* `Model` shape, because extensions read
/// them as such (`model.id`, `model.contextWindow`, …). Fields the Rust
/// `ModelSpec` cannot carry — `input` modalities, `compat`,
/// `thinkingLevelMap` — are absent rather than guessed; see
/// `docs/SDK_MODULES.md`.
pub trait BuiltinModelCatalog: Send + Sync + 'static {
    /// The models of one provider, in catalog order, or `None` for a
    /// provider this build does not know.
    fn models(&self, provider: &str) -> Option<Vec<serde_json::Value>>;

    /// Every provider this build has models for, in catalog order.
    ///
    /// Upstream's `getBuiltinProviders` returns exactly this — the keys of
    /// the generated catalog — so it is a list of provider ids, not
    /// `Provider` objects.
    fn provider_ids(&self) -> Vec<String>;
}

// ---------------------------------------------------------------------------
// Region / overlay surface (`ctx.ui.setWidget` / `setHeader` / `setFooter` /
// `setEditorComponent` / `custom`).
//
// `pi-extensions` cannot depend on the TUI crate, so the adapter that owns
// the `App` implements [`UiRegionHost`] and installs it through
// [`HostOptions::ui_region_host`]. The shim registers every JS component
// under a numeric id; the host wraps that id in a [`JsComponent`] and the
// adapter calls back into it from its render loop.
// ---------------------------------------------------------------------------

/// Where an extension widget renders relative to the editor region.
///
/// Mirrors upstream `ExtensionWidgetOptions.placement`
/// (`packages/coding-agent/src/core/extensions/types.ts`), whose two legal
/// values are `"aboveEditor"` and `"belowEditor"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UiWidgetPlacement {
    /// Between the message view and the editor (the upstream default).
    #[default]
    Above,
    /// Between the editor and the status bar.
    Below,
}

impl UiWidgetPlacement {
    /// Parse the JS spelling; anything unknown is `aboveEditor`, matching
    /// upstream's `?? "aboveEditor"` fallback.
    pub fn from_js(value: &str) -> Self {
        match value {
            "belowEditor" => Self::Below,
            _ => Self::Above,
        }
    }
}

/// Anchor for a `ctx.ui.custom` overlay when `overlay: true`.
///
/// Mirrors the nine members of the upstream `OverlayAnchor` union.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum UiCustomAnchor {
    /// Centred (the upstream default).
    #[default]
    Center,
    /// Top-left corner.
    TopLeft,
    /// Top-right corner.
    TopRight,
    /// Bottom-left corner.
    BottomLeft,
    /// Bottom-right corner.
    BottomRight,
    /// Centred on the top edge.
    TopCenter,
    /// Centred on the bottom edge.
    BottomCenter,
    /// Centred on the left edge.
    LeftCenter,
    /// Centred on the right edge.
    RightCenter,
}

impl UiCustomAnchor {
    /// Parse an upstream `OverlayAnchor`; unrecognised values are `center`.
    pub fn from_js(value: &str) -> Self {
        match value {
            "top-left" => Self::TopLeft,
            "top-right" => Self::TopRight,
            "bottom-left" => Self::BottomLeft,
            "bottom-right" => Self::BottomRight,
            "top-center" => Self::TopCenter,
            "bottom-center" => Self::BottomCenter,
            "left-center" => Self::LeftCenter,
            "right-center" => Self::RightCenter,
            _ => Self::Center,
        }
    }
}

/// Options a `ctx.ui.custom(factory, options)` call passes through to the
/// region host.
///
/// Upstream nests the geometry under `options.overlayOptions`; the shim
/// flattens the fields the port honours onto this struct.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UiCustomOptions {
    /// Render as a floating overlay instead of an editor-region panel.
    pub overlay: bool,
    /// Overlay width in columns (`overlayOptions.width`).
    pub width: Option<u16>,
    /// Maximum overlay height in rows (`overlayOptions.maxHeight`).
    pub max_height: Option<u16>,
    /// Overlay anchor (`overlayOptions.anchor`).
    pub anchor: Option<UiCustomAnchor>,
    /// Per-edge inset from the terminal edges (`overlayOptions.margin`; a
    /// number applies to all four sides).
    pub margin: UiCustomMargin,
    /// Horizontal offset from the anchor (`overlayOptions.offsetX`).
    pub offset_x: i16,
    /// Vertical offset from the anchor (`overlayOptions.offsetY`).
    pub offset_y: i16,
    /// Minimum overlay width in columns (`overlayOptions.minWidth`).
    pub min_width: Option<u16>,
    /// Row position overriding the anchor (`overlayOptions.row`).
    pub row: Option<UiCustomPosition>,
    /// Column position overriding the anchor (`overlayOptions.col`).
    pub col: Option<UiCustomPosition>,
    /// Do not capture keyboard focus when shown
    /// (`overlayOptions.nonCapturing`).
    pub non_capturing: bool,
}

/// Per-edge overlay margin (upstream `OverlayMargin`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiCustomMargin {
    /// Top inset in rows.
    pub top: u16,
    /// Right inset in columns.
    pub right: u16,
    /// Bottom inset in rows.
    pub bottom: u16,
    /// Left inset in columns.
    pub left: u16,
}

/// An absolute or percentage overlay position (upstream `SizeValue`).
///
/// Percentages are in tenths of a percent so the type stays `Eq`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum UiCustomPosition {
    /// Absolute cell index.
    Abs(i16),
    /// Percentage of the free space, in tenths of a percent.
    Percent(u32),
}

impl UiCustomPosition {
    /// Parse a JSON `number | "NN%"` value; anything else is `None`.
    pub fn from_json(value: &serde_json::Value) -> Option<Self> {
        match value {
            serde_json::Value::Number(number) => number.as_f64().map(|value| {
                Self::Abs(
                    value
                        .round()
                        .clamp(f64::from(i16::MIN), f64::from(i16::MAX)) as i16,
                )
            }),
            serde_json::Value::String(text) => {
                let percent: f64 = text.trim().strip_suffix('%')?.parse().ok()?;
                (percent.is_finite() && percent >= 0.0)
                    .then(|| Self::Percent((percent * 10.0).round() as u32))
            }
            _ => None,
        }
    }
}

/// One open overlay's live state, published for the synchronous
/// `OverlayHandle.isFocused()` / `getBounds()` / `isHidden()` getters.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
pub struct UiOverlayState {
    /// The session token `customOpen` returned.
    pub session: u64,
    /// Whether the overlay holds keyboard focus.
    pub focused: bool,
    /// Whether it is temporarily hidden.
    pub hidden: bool,
    /// Last painted `[row, col, width, height]`, when visible.
    pub bounds: Option<[u16; 4]>,
}

/// A component the shim registered on behalf of an extension.
///
/// The struct is a handle to the QuickJS side: [`render`](Self::render),
/// [`handle_input`](Self::handle_input) and [`dispose`](Self::dispose) call
/// back into the shim (`__pi_ui_render_component` / …) from whichever thread
/// the region host drives its render loop. It is `Send + Sync`, so it travels
/// from the host's region worker into the TUI.
///
/// The QuickJS context is **not** re-entrant from a render thread that already
/// holds it, and [`AsyncContext`](rquickjs_core::AsyncContext) serialises access
/// behind an async mutex, so every call here is a plain
/// `AsyncContext::async_with` on the runtime: the caller awaits it, and a
/// component that stalls is cut off by the host's per-call timeout rather than
/// deadlocking the frame.
#[derive(Clone)]
pub struct JsComponent {
    inner: Arc<Inner>,
    id: u64,
}

impl std::fmt::Debug for JsComponent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JsComponent").field("id", &self.id).finish()
    }
}

impl JsComponent {
    /// The shim-side registry id.
    pub fn id(&self) -> u64 {
        self.id
    }

    /// Call the component's `render(width)`.
    ///
    /// A component that throws, or a render that exceeds the host's per-call
    /// timeout, yields no lines: a broken extension widget must leave the rest
    /// of the frame intact rather than take the TUI down.
    pub async fn render(&self, width: u16) -> UiComponentRender {
        let context = self.inner.context.clone();
        let id = self.id;
        let future = AsyncContext::async_with(&context, async |ctx| {
            let Ok(func) = ctx.globals().get::<_, Function>("__pi_ui_render_component") else {
                return UiComponentRender::default();
            };
            let Ok(raw) = func.call::<_, String>((id, width)) else {
                return UiComponentRender::default();
            };
            parse_component_render(&raw)
        });
        match tokio::time::timeout(self.inner.timeout, future).await {
            Ok(rendered) => {
                // Remembered for the driver's release filter: a component
                // that asked for key releases must keep receiving them, and
                // one that stopped asking clears the flag on its next
                // render. A disposed component can leave it set until the
                // next render of anything, which costs one wasted call
                // rather than a dropped event.
                self.inner
                    .state
                    .lock()
                    .key_release_wanted
                    .store(rendered.wants_key_release, Ordering::Relaxed);
                rendered
            }
            Err(_) => {
                tracing::warn!(
                    target: "pi_extension",
                    "ctx.ui component {id} render timed out after {:?}",
                    self.inner.timeout
                );
                UiComponentRender::default()
            }
        }
    }

    /// Deliver raw terminal input to the component's `handleInput`.
    ///
    /// Returns whether the component declares `handleInput` at all. Upstream's
    /// `handleInput(data)` returns `void` — the TUI, not the component, decides
    /// whether a key was consumed — so the port reports "handled" for any
    /// component that implements the hook.
    pub async fn handle_input(&self, data: &str) -> bool {
        let context = self.inner.context.clone();
        let id = self.id;
        let data = data.to_string();
        let future = AsyncContext::async_with(&context, async |ctx| {
            let Ok(func) = ctx.globals().get::<_, Function>("__pi_ui_component_input") else {
                return false;
            };
            func.call::<_, bool>((id, data)).unwrap_or(false)
        });
        match tokio::time::timeout(self.inner.timeout, future).await {
            Ok(handled) => handled,
            Err(_) => {
                tracing::warn!(target: "pi_extension", "ctx.ui component {id} handleInput timed out");
                false
            }
        }
    }

    /// Deliver one normalized mouse event to the component's `handleMouse`.
    ///
    /// The async half of the port; [`Self::handle_mouse_blocking`] is what
    /// the TUI's sync dispatch calls. `event` is the wire-shaped
    /// `TuiMouseEvent` (`type` / `button` / `x` / `y` / `screenX` /
    /// `screenY` / `width` / `height` / `modifiers`) with `x`/`y` already
    /// relative to the component's region — the coordinates a component
    /// drawing its own rows needs.
    ///
    /// `None` means "no answer": the component is gone, did not declare
    /// the hook, threw, or timed out. Every one of those is a
    /// keep-dispatching answer upstream would also produce (a throwing
    /// handler is reported in the log rather than swallowed), so the
    /// caller does not have to tell them apart.
    pub async fn handle_mouse(&self, event: &serde_json::Value) -> Option<JsMouseOutcome> {
        let context = self.inner.context.clone();
        let id = self.id;
        let event_json = event.to_string();
        let future = AsyncContext::async_with(&context, async |ctx| {
            let Ok(func) = ctx.globals().get::<_, Function>("__pi_ui_component_mouse") else {
                return None;
            };
            let Ok(raw) = func.call::<_, String>((id, event_json)) else {
                return None;
            };
            parse_component_mouse(&raw)
        });
        match tokio::time::timeout(self.inner.timeout, future).await {
            Ok(outcome) => outcome,
            Err(_) => {
                tracing::warn!(target: "pi_extension", "ctx.ui component {id} handleMouse timed out");
                None
            }
        }
    }

    /// The sync entry point the TUI's mouse dispatch needs.
    ///
    /// pi-tui's `Component::handle_mouse` is synchronous — it returns the
    /// dispatch result to the caller in the same call — so the round trip
    /// into the async host has to be paid synchronously too. It is paid on
    /// a dedicated worker thread with its own `current_thread` runtime,
    /// the same shape `markdown_transform::ExtensionMarkdownTransformer`
    /// uses for its per-render bridge and for the same reason: a click is
    /// rare, a block_on is not, and borrowing the caller's runtime would
    /// mean blocking the very thread that has to drive the answer.
    ///
    /// A failed send (the worker is shutting down with the process) and a
    /// timeout both answer `None` — keep dispatching — rather than
    /// blocking the frame.
    pub fn handle_mouse_blocking(&self, event: &serde_json::Value) -> Option<JsMouseOutcome> {
        static BRIDGE: std::sync::OnceLock<MouseBridge> = std::sync::OnceLock::new();
        let bridge = BRIDGE.get_or_init(MouseBridge::start);
        bridge.call(self, event)
    }

    /// Run the component's `invalidate()`.
    ///
    /// The counterpart of [`Self::render`] for a change the component cannot
    /// observe by itself. Upstream's `Tui.invalidate` (`tui.ts:873-876`) walks
    /// every mounted root and overlay entry, and a component that caches its
    /// own lines — the common case in the installed corpus — relies on being
    /// told: the cache is what `invalidate` clears, so a frame that skips it
    /// paints the previous frame's text and looks like a component that
    /// ignored the change rather than one that was never asked.
    ///
    /// Returns whether the component implements `invalidate` at all, which is
    /// the same answer [`Self::handle_input`] gives for its hook. A missing
    /// hook is not an error: most components have no cached state to drop.
    pub async fn invalidate(&self) -> bool {
        let context = self.inner.context.clone();
        let id = self.id;
        let future = AsyncContext::async_with(&context, async |ctx| {
            let Ok(func) = ctx
                .globals()
                .get::<_, Function>("__pi_ui_component_invalidate")
            else {
                return false;
            };
            func.call::<_, bool>((id,)).unwrap_or(false)
        });
        match tokio::time::timeout(self.inner.timeout, future).await {
            Ok(handled) => handled,
            Err(_) => {
                tracing::warn!(target: "pi_extension", "ctx.ui component {id} invalidate timed out");
                false
            }
        }
    }

    /// Call an optional host-driven hook on the component
    /// (`setExpanded(bool)`, `setPaddingX(n)`, `setAutocompleteMaxVisible(n)`),
    /// the way upstream's host calls them on a custom header / editor.
    ///
    /// `argument_json` is the JSON-encoded single argument. Returns whether
    /// the component implements the hook; only the three names above are
    /// accepted.
    pub async fn call_hook(&self, hook: &str, argument_json: &str) -> bool {
        let context = self.inner.context.clone();
        let id = self.id;
        let hook = hook.to_string();
        let argument = argument_json.to_string();
        let future = AsyncContext::async_with(&context, async |ctx| {
            let Ok(func) = ctx.globals().get::<_, Function>("__pi_ui_component_hook") else {
                return false;
            };
            func.call::<_, bool>((id, hook, argument)).unwrap_or(false)
        });
        match tokio::time::timeout(self.inner.timeout, future).await {
            Ok(handled) => handled,
            Err(_) => {
                tracing::warn!(target: "pi_extension", "ctx.ui component {id} hook timed out");
                false
            }
        }
    }

    /// Drop the component, calling its `dispose` exactly once. Idempotent:
    /// the shim removes the component from its registry on the first call.
    pub async fn dispose(&self) {
        let context = self.inner.context.clone();
        let id = self.id;
        let future = AsyncContext::async_with(&context, async |ctx| {
            if let Ok(func) = ctx
                .globals()
                .get::<_, Function>("__pi_ui_dispose_component")
            {
                let _ = func.call::<_, bool>((id,));
            }
        });
        let _ = tokio::time::timeout(self.inner.timeout, future).await;
    }
}

/// One render of a JS component.
///
/// `has_input` comes from the shim rather than an extra round trip: the
/// render envelope already knows whether the component object carries a
/// `handleInput` method, and the TUI needs that flag synchronously (see
/// [`JsComponent::handle_input`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UiComponentRender {
    /// Lines the component produced for the requested width.
    pub lines: Vec<String>,
    /// Whether the component implements `handleInput`.
    pub has_input: bool,
    /// Whether the component asked for key *release* events
    /// (`Component.wantsKeyRelease`, upstream `tui.ts:124`).
    ///
    /// The driver filters releases centrally — a component that did not ask
    /// would type every character twice — so this travels with the render
    /// rather than in a channel of its own: the moment a component renders
    /// is the moment it is known to be live.
    pub wants_key_release: bool,
    /// Whether the component implements `handleMouse`
    /// (`Component.handleMouse?`, upstream `tui.ts:123`).
    ///
    /// The declaration is static — a component either takes mouse events
    /// or it does not — so it rides with the render for the same reason
    /// `has_input` does: the driver's dispatch path learns what the
    /// component wants from the answer it already has, and a component
    /// with no mouse handler never sees a speculative first event.
    pub has_mouse: bool,
    /// The overlay's `visible(termW, termH)` callback answered `false` for
    /// this frame. Inverted so a failed render (all-default) stays visible.
    pub overlay_hidden: bool,
}

/// Parse the shim's `__pi_ui_render_component` envelope.
fn parse_component_render(raw: &str) -> UiComponentRender {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(raw) else {
        return UiComponentRender::default();
    };
    if value.get("ok").and_then(|v| v.as_bool()) != Some(true) {
        if let Some(error) = value.get("error").and_then(|v| v.as_str()) {
            tracing::warn!(target: "pi_extension", "ctx.ui component render failed: {error}");
        }
        return UiComponentRender::default();
    }
    let lines = value
        .get("lines")
        .and_then(|v| v.as_array())
        .map(|lines| {
            lines
                .iter()
                .map(|line| line.as_str().unwrap_or_default().to_string())
                .collect()
        })
        .unwrap_or_default();
    let wants_key_release = value
        .get("wantsKeyRelease")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let has_input = value
        .get("hasInput")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let has_mouse = value
        .get("hasMouse")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let overlay_hidden = value
        .get("overlayHidden")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    UiComponentRender {
        lines,
        has_input,
        wants_key_release,
        has_mouse,
        overlay_hidden,
    }
}

/// What a component's `handleMouse` answered.
///
/// The port of upstream's `TuiMouseEventResult`
/// (`packages/tui/src/tui.ts:63-74`): a component either declines the
/// event — `declared: false`, the TUI keeps dispatching — or answers with
/// the three flags the TUI acts on. `handled` stops propagation,
/// `capture` routes every later event to this component, `focus` moves
/// the keyboard focus.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct JsMouseOutcome {
    /// The component implements `handleMouse`.
    pub declared: bool,
    /// The component claims the event.
    pub handled: bool,
    /// Keep every later mouse event on this component.
    pub capture: bool,
    /// Move keyboard focus to this component.
    pub focus: bool,
}

/// Parse the `__pi_ui_component_mouse` envelope.
///
/// `None` for anything that is not a clean `ok: true` answer: the caller's
/// keep-dispatching answer covers a malformed envelope, a component that
/// is gone, and a handler that threw, and the throwing case is logged here
/// because it is the only one an operator can act on.
fn parse_component_mouse(raw: &str) -> Option<JsMouseOutcome> {
    let value = serde_json::from_str::<serde_json::Value>(raw).ok()?;
    if value.get("ok").and_then(|v| v.as_bool()) != Some(true) {
        if let Some(error) = value.get("error").and_then(|v| v.as_str()) {
            tracing::warn!(target: "pi_extension", "ctx.ui component handleMouse failed: {error}");
        }
        return None;
    }
    let flag = |name: &str| value.get(name).and_then(|v| v.as_bool()).unwrap_or(false);
    Some(JsMouseOutcome {
        declared: flag("declared"),
        handled: flag("handled"),
        capture: flag("capture"),
        focus: flag("focus"),
    })
}

/// The worker that makes [`JsComponent::handle_mouse_blocking`] possible.
///
/// One per process, started on first use: a `current_thread` runtime that
/// is never left running (so dropping it never happens — the runtime is
/// leaked deliberately, exactly like the Mermaid renderer's bridge) plus
/// one OS thread draining requests. Calls go through a channel rather than
/// a shared `Mutex` so the caller never holds a lock across the wait, and
/// the event JSON is moved rather than cloned — a mouse event is small,
/// but the hot path here is a click, not a frame.
struct MouseBridge {
    tx: std::sync::mpsc::Sender<(
        JsComponent,
        serde_json::Value,
        std::sync::mpsc::Sender<Option<JsMouseOutcome>>,
    )>,
}

impl MouseBridge {
    fn start() -> Self {
        // Leaked on purpose: a tokio runtime dropped from inside one of
        // its own worker threads panics, and this runtime only ever runs
        // inside its own thread.
        let runtime: &'static tokio::runtime::Runtime = Box::leak(Box::new(
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("pi mouse bridge runtime"),
        ));
        let (tx, rx) = std::sync::mpsc::channel::<(
            JsComponent,
            serde_json::Value,
            std::sync::mpsc::Sender<Option<JsMouseOutcome>>,
        )>();
        let _ = std::thread::Builder::new()
            .name("pi-component-mouse".into())
            .spawn(move || {
                while let Ok((component, event, reply)) = rx.recv() {
                    let outcome = runtime.block_on(component.handle_mouse(&event));
                    let _ = reply.send(outcome);
                }
            });
        Self { tx }
    }

    fn call(&self, component: &JsComponent, event: &serde_json::Value) -> Option<JsMouseOutcome> {
        let (reply_tx, reply_rx) = std::sync::mpsc::channel();
        self.tx
            .send((component.clone(), event.clone(), reply_tx))
            .ok()?;
        // The host's own timeout bounds the JS side; this one bounds the
        // wait for it, so a wedged worker cannot freeze the frame loop.
        reply_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .ok()
            .flatten()
    }
}

/// Which of the two extension renderer registries a
/// [`JsExtensionHost::render_custom`] call addresses.
///
/// The two registries differ in what they receive: a message renderer gets
/// the whole `CustomMessage` (`content` / `display` / `details`), an entry
/// renderer gets `{ customType, data }` — the pair
/// `pi.appendEntry` wrote.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CustomRenderKind {
    /// `pi.registerMessageRenderer` (`loader.ts:341`).
    Message,
    /// `pi.registerEntryRenderer` (`loader.ts:351`).
    Entry,
}

impl CustomRenderKind {
    /// Wire name passed to the shim's `__pi_render_custom`.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Message => "message",
            Self::Entry => "entry",
        }
    }
}

/// Which of a tool's two renderer slots
/// [`JsExtensionHost::render_tool`] addresses.
///
/// Upstream splits a tool row in half: `renderCall(args, theme, context)`
/// runs when the arguments are complete, `renderResult(result, options,
/// theme, context)` runs once the tool produced output. The two are separate
/// functions with separate component lifetimes, so the port keeps them
/// separate rather than inventing one call that carries both.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolRenderSlot {
    /// `renderCall`.
    Call,
    /// `renderResult`.
    Result,
}

impl ToolRenderSlot {
    /// The wire name the shim switches on.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Call => "call",
            Self::Result => "result",
        }
    }
}

/// Who owns a tool row's outer shell.
///
/// Upstream's `renderShell: "default" | "self"` on a tool definition
/// (`packages/coding-agent/src/modes/interactive/components/tool-execution.ts:129`).
/// `Default` means the host wraps the renderer's lines in its own tinted
/// `Box`; `SelfRender` means the renderer paints its own framing and the host
/// must not paint a status background or fold the block, because folding a
/// self-owned shell would cut the renderer's own border in half.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolRenderShell {
    /// The host draws the standard coloured shell (`renderShell: "default"`
    /// or absent).
    Default,
    /// The renderer draws its own framing (`renderShell: "self"`).
    SelfRender,
}

impl ToolRenderShell {
    /// Parse the shim's wire spelling. Anything other than the exact
    /// `"self"` (including no value at all) is the default shell, matching
    /// `definition.renderShell === "self"` upstream.
    pub fn from_wire(raw: Option<&str>) -> Self {
        match raw {
            Some("self") => Self::SelfRender,
            _ => Self::Default,
        }
    }

    /// The wire spelling the shim uses.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::SelfRender => "self",
        }
    }
}

/// Outcome of [`JsExtensionHost::render_tool`].
///
/// Distinct arms rather than an `Option<Vec<String>>` because the three
/// cases have three different callers: `NotRegistered` means "keep the
/// built-in rendering", `Failed` is a real defect worth a warning, and
/// `Rendered` is the component the host has to keep alive and pump.
#[derive(Debug, Clone)]
pub enum ToolRender {
    /// The tool declared no renderer for this slot — or no tool with that
    /// name is registered at all. The caller keeps its own rendering.
    ///
    /// `shell` is still reported: the shell decision belongs to the tool
    /// *declaration*, so a tool that declares `renderShell: "self"` and only
    /// a `renderResult` must already have the host chrome suppressed while
    /// its call is still in flight.
    NotRegistered {
        /// The declaration's shell; [`ToolRenderShell::Default`] when no tool
        /// with that name is registered.
        shell: ToolRenderShell,
    },
    /// The renderer ran and failed. The string is the reason, already
    /// surfaced by the shim.
    Failed(String),
    /// The renderer produced a component. Unlike
    /// [`CustomRender::Rendered`] this is **not** disposed: a tool row
    /// re-renders on every frame and its component is long-lived, so the
    /// caller holds the [`JsComponent`] until the call retires.
    ///
    /// `shell` is the tool declaration's `renderShell` decision, carried
    /// alongside the component because the two are declared together and the
    /// driver must apply the shell to *both* halves of the row.
    Rendered {
        /// The live component the driver renders every frame.
        component: JsComponent,
        /// Who paints the outer shell.
        shell: ToolRenderShell,
    },
}

impl PartialEq for ToolRender {
    /// Compares the component by its shim-side registry id.
    ///
    /// `JsComponent` is a handle into QuickJS and deliberately carries no
    /// `PartialEq` (two handles to the same component would be a wrong
    /// answer for equality in general). For the tests this enum exists to
    /// serve, "the same component" and "the same registry id" are the same
    /// question, so the comparison is defined here rather than derived. The
    /// shell is part of the answer too: two renders of the same component
    /// with different shell ownership are not the same outcome.
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::NotRegistered { shell: a }, Self::NotRegistered { shell: b }) => a == b,
            (Self::Failed(a), Self::Failed(b)) => a == b,
            (
                Self::Rendered {
                    component: a,
                    shell: shell_a,
                },
                Self::Rendered {
                    component: b,
                    shell: shell_b,
                },
            ) => a.id() == b.id() && shell_a == shell_b,
            _ => false,
        }
    }
}

impl Eq for ToolRender {}

/// Outcome of [`JsExtensionHost::render_custom`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CustomRender {
    /// No extension registered a renderer for this `customType`. The caller
    /// renders the payload itself.
    NotRegistered,
    /// A renderer exists but did not produce usable output. The string is the
    /// reason, already surfaced by the shim.
    Failed(String),
    /// The renderer produced these lines. Always accompanied by a dispose:
    /// the component is single-use.
    Rendered(UiComponentRender),
}

/// Facts only the interactive driver owns, read back by a custom footer
/// through `footerData` (upstream `ReadonlyFooterDataProvider`,
/// `packages/coding-agent/src/core/footer-data-provider.ts:387-390`).
///
/// This is the one `ctx.ui` surface that runs **host → JS**: the driver pushes
/// a snapshot ([`JsExtensionHost::sync_footer_data`]) and the shim queries it
/// back synchronously from `footerData.getGitBranch()` /
/// `footerData.getAvailableProviderCount()` (region op `"footerData"`). Every
/// other `ctx.ui` call is a JS → host mutation. `getExtensionStatuses()` is
/// neither: the shim keeps that map itself, because the mutations that fill it
/// (`ctx.ui.setStatus`) already pass through it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FooterData {
    /// `getGitBranch()` — the branch of the repository the session runs in,
    /// `None` outside a repository or on a detached HEAD (the same contract
    /// `pi-coding-agent`'s `footer::git_branch` implements).
    pub git_branch: Option<String>,
    /// `getAvailableProviderCount()` — how many providers are routable in this
    /// session, counted the way the built-in footer counts them.
    pub available_provider_count: usize,
}

/// The keybindings an extension's `keyText` / `keyHint` / `rawKeyHint`
/// resolve against.
///
/// `pi-extensions` cannot depend on `pi-tui`, so that crate implements this
/// over the same process-wide `KeybindingsManager` the TUI resolves input
/// against (upstream's `setKeybindings` / `getKeybindings`), and injects it
/// through [`HostOptions::with_keybinding_resolver`]. The shim reaches it
/// through the synchronous `host_keybinding_keys` import.
///
/// A keybinding with no bound key answers with an empty vector — that is
/// upstream's own answer, and the consumers render "configure this" instead of
/// a chord. The *absent resolver* is the other case, and the shim turns that
/// into a named error instead, because `pi-subagents/src/tui/render.js` branches
/// on whether `keyText` produced text: an empty string there means "unbound",
/// and a resolver that cannot answer must not look like one.
pub trait KeybindingResolver: Send + Sync + 'static {
    /// The keys bound to `keybinding`, in the manager's own order. Empty when
    /// the keybinding exists but nothing is bound to it.
    fn keys_for(&self, keybinding: &str) -> Vec<String>;
}

/// The terminal palette an extension's `ctx.ui.theme` styles with.
///
/// A snapshot, not a handle: the shim needs the answer *synchronously*
/// (`ctx.ui.theme.fg("accent", text)` sits inside a string template, and
/// `render(width)` on the next frame cannot await), and the owning side
/// already publishes an immutable `Theme`, so a snapshot is what can
/// honestly be handed out. The cost is that the shim holds a stale
/// palette until the host pushes a new one, which the region pump does
/// once per frame it sees the theme change.
///
/// Slot names are the upstream JSON keys (`accent`, `selectedBg`, …)
/// because that is what an extension passes to `fg` / `bg` — see
/// upstream `theme.ts:41` (`ThemeColor`) and `:92` (`ThemeBg`).
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct UiPalette {
    /// True when the theme emits no escapes at all, so every helper
    /// returns its text unchanged. Mirrors `Theme::is_plain`.
    pub plain: bool,
    /// Foreground slot name to its ANSI prefix.
    pub fg: BTreeMap<String, String>,
    /// Background slot name to its ANSI prefix.
    pub bg: BTreeMap<String, String>,
}

impl UiPalette {
    /// Wrap `text` in a foreground colour, or return it unchanged when
    /// the theme is plain or the slot is unknown.
    ///
    /// The reset suffix is fixed (`\x1b[39m`) rather than derived: it is
    /// the SGR "default foreground" code and is identical for every
    /// slot, which is why only the prefix has to travel.
    pub fn wrap_fg(&self, slot: &str, text: &str) -> String {
        if self.plain {
            return text.to_string();
        }
        match self.fg.get(slot) {
            Some(prefix) => format!("{prefix}{text}\x1b[39m"),
            None => text.to_string(),
        }
    }

    /// Wrap `text` in a background colour; see [`UiPalette::wrap_fg`].
    pub fn wrap_bg(&self, slot: &str, text: &str) -> String {
        if self.plain {
            return text.to_string();
        }
        match self.bg.get(slot) {
            Some(prefix) => format!("{prefix}{text}\x1b[49m"),
            None => text.to_string(),
        }
    }
}

/// The terminal geometry an extension's `tui.terminal` reports.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
pub struct UiTerminalSize {
    /// Usable columns.
    pub columns: u16,
    /// Usable rows.
    pub rows: u16,
}

/// Everything about the host an extension may read synchronously.
///
/// One snapshot rather than two, because both halves are published by
/// the same per-frame step and read through the same synchronous
/// channel: splitting them would mean two slots to keep current and two
/// round trips to keep in sync.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct UiEnvironment {
    /// The palette `ctx.ui.theme` styles with.
    pub palette: UiPalette,
    /// The size `tui.terminal` reports.
    pub terminal: UiTerminalSize,
    /// What `ctx.ui.theme.getColorMode()` answers: the colour depth the
    /// palette above was built for.
    ///
    /// Upstream's union is `"truecolor" | "256color"` (`theme.ts:104`), and
    /// this host adds `"plain"` for the theme it builds when the terminal
    /// takes no ANSI at all (`NO_COLOR`, a pipe, a test). Reporting one of
    /// upstream's two there would tell an extension to emit escapes this
    /// session has decided not to emit — a divergence that is worth naming
    /// because an extension branching on the mode would otherwise take the
    /// wrong branch in exactly the case where it matters.
    pub mode: String,
}

/// The interactive facts `ctx.ui`'s synchronous getters answer from.
///
/// A second slot next to [`UiEnvironment`] rather than extra fields on it,
/// and the reason is the publish fingerprint. `UiEnvironment` is rebuilt
/// only when the palette or the geometry moves, because building it costs
/// 65 ANSI strings. Two of the values here change on *every keystroke*
/// (`editor_text`) or on a toggle (`tools_expanded`), so folding them in
/// would either rebuild the palette per keypress or need a second, cheaper
/// fingerprint inside one struct — at which point they are two snapshots
/// wearing a trenchcoat.
///
/// Every field answers a getter that upstream types as a plain value
/// (`getEditorText(): string`, `getToolsExpanded(): boolean`), never a
/// `Promise`. That is the whole reason these need a published slot: the JS
/// side has nothing to await, so a queued region command cannot serve them.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct UiInteractive {
    /// `ctx.ui.getEditorText()` — the draft currently in the composer.
    pub editor_text: String,
    /// `ctx.ui.getToolsExpanded()` — whether tool result blocks are
    /// expanded in the transcript.
    pub tools_expanded: bool,
    /// `ctx.ui.getEditorComponent()` — the token naming the installed
    /// custom editor, or `None` when the built-in one is in use.
    ///
    /// A token rather than the component: the factory is a JS closure and
    /// cannot cross the bridge, so the shim keeps the function and the
    /// host keeps only the identity. The shim answers the getter from its
    /// own map when this names an entry, which is what makes it return the
    /// *same function object* the extension passed to
    /// `setEditorComponent` rather than a copy of it.
    pub editor_component: Option<String>,
    /// `ctx.ui.getAllThemes()` — every installed theme.
    pub themes: Vec<UiThemeEntry>,
    /// Live state of every open `ctx.ui.custom` overlay, for the
    /// `OverlayHandle` getters.
    pub overlays: Vec<UiOverlayState>,
}

/// One entry of `ctx.ui.getAllThemes()`.
///
/// A named struct rather than the `(name, path)` tuple the host keeps
/// internally: serde renders a tuple as a JSON *array*, and upstream's
/// `getAllThemes` returns objects (`types.ts:271`,
/// `{ name: string; path: string | undefined }[]`). An extension that
/// wrote `theme.name` would have read `undefined` off an array.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, serde::Serialize)]
pub struct UiThemeEntry {
    /// Theme name, as `ctx.ui.setTheme` / `getTheme` take it.
    pub name: String,
    /// Where the theme was loaded from, or `None` for a built-in.
    ///
    /// `Option` rather than an empty string so the serialized value is
    /// upstream's own `undefined`: a caller branching on
    /// `theme.path === undefined` has to work.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

/// Adapter behind the `ctx.ui` region surface.
///
/// `pi-extensions` cannot depend on the crate that owns the TUI, so that crate
/// implements this trait and injects it through
/// [`HostOptions::ui_region_host`]; the shim reaches it through the
/// synchronous `host_ui_region` import and every mutation is forwarded on the
/// host's region worker task. Implementations therefore never run on the
/// render thread and must not block.
#[async_trait]
pub trait UiRegionHost: Send + Sync + 'static {
    /// Install (`Some`) or clear (`None`) the widget registered under `key`.
    async fn set_widget(
        &self,
        key: String,
        placement: UiWidgetPlacement,
        component: Option<JsComponent>,
    );
    /// Install or clear the header region.
    async fn set_header(&self, component: Option<JsComponent>);
    /// Install or clear the footer region.
    async fn set_footer(&self, component: Option<JsComponent>);
    /// Install or clear the editor-region component.
    async fn set_editor_component(&self, component: Option<JsComponent>);
    /// Install or clear one extension status line — `ctx.ui.setStatus(key,
    /// text)`. `None` deletes the key (upstream's `undefined` clear,
    /// `footer-data-provider.ts:140-147`).
    async fn set_status(&self, key: String, text: Option<String>);
    /// Set the terminal window/tab title — `ctx.ui.setTitle(title)`.
    ///
    /// Upstream hands the string straight to `Terminal.setTitle`
    /// (`interactive-mode.ts:2443`, OSC 0 at `terminal.ts:520`); the adapter
    /// is what turns it into bytes, and it is expected to sanitise control
    /// characters before they reach the terminal.
    async fn set_title(&self, title: String);
    /// Open a `ctx.ui.custom` session. `session` is the token the shim passes
    /// back to [`set_custom_visible`](Self::set_custom_visible) and
    /// [`close_custom`](Self::close_custom).
    async fn open_custom(&self, session: u64, component: JsComponent, options: UiCustomOptions);
    /// Close a custom session, handing the factory's result back to Rust
    /// consumers (`None` when the extension resolved with nothing).
    async fn close_custom(&self, session: u64, result: Option<String>);
    /// Show or hide a custom session without closing it.
    async fn set_custom_visible(&self, session: u64, visible: bool);
    /// Focus an overlay and bring it to the front (`OverlayHandle.focus`).
    async fn focus_custom(&self, _session: u64) {}
    /// Release an overlay's focus (`OverlayHandle.unfocus`).
    async fn unfocus_custom(&self, _session: u64) {}
    /// Set the theme by name — `ctx.ui.setTheme(name)`.
    /// Upstream calls `app.setTheme(name)` (`interactive-mode.ts:2443`).
    async fn set_theme(&self, name: String) -> Result<(), String>;
    /// The current theme palette and terminal geometry.
    ///
    /// Synchronous for the same reason [`UiRegionHost::set_theme`] is
    /// queued rather than awaited: `ctx.ui.theme.fg("accent", text)` and
    /// `tui.terminal.columns` both sit inside plain string templates, so
    /// there is nothing there that could await. The host therefore keeps
    /// the snapshot current on its own — the interactive adapter
    /// refreshes it from the `App` every frame — and this only reads.
    ///
    /// `None` means "nothing published": the shim then keeps its identity
    /// style helpers and its 80x24 terminal, which is the right answer for
    /// a headless host and for an interactive one that has not drawn a
    /// frame yet.
    fn environment(&self) -> Option<UiEnvironment> {
        let _ = self;
        None
    }
    /// The interactive facts `ctx.ui`'s synchronous getters read.
    ///
    /// Same synchronous contract as [`Self::environment`] and for the same
    /// reason: `getEditorText()` returns a `string`, so the value has to be
    /// there when the JS side asks. The owning side keeps it current on its
    /// own — the interactive adapter refreshes it from the `App` every
    /// frame — and this only reads.
    ///
    /// `None` means "nothing published yet". The shim then answers
    /// `getEditorText()` with `""`, `getToolsExpanded()` with `false`,
    /// `getEditorComponent()` with `undefined` and `getAllThemes()` with
    /// `[]`, which is what a headless host and an interactive one that has
    /// not drawn a frame yet should both say.
    fn interactive(&self) -> Option<UiInteractive> {
        None
    }
    /// Set the editor text — `ctx.ui.setEditorText(text)`.
    /// Upstream calls `app.setEditorText(text)`.
    async fn set_editor_text(&self, text: String);
    /// Add a prompt to the editor's recall history — the `addToHistory(text)`
    /// an editor component exposes (`packages/tui/src/components/editor.ts:415`).
    ///
    /// Reached through `ctx.ui.setEditorComponent` rather than through an
    /// op of its own: an SDK `Editor` / `CustomEditor` built by a factory is
    /// bound to the host composer instead of replacing it
    /// (`runtime/PRELUDE_SOURCE`), and this is how the entries it buffered
    /// reach the real recall list that `Up` / `Down` walk. A host without an
    /// editor ignores them, so the default is a no-op.
    async fn editor_history(&self, _text: String) {}
    /// Paste the given text into the editor at the cursor
    /// (`ctx.ui.pasteToEditor(text)`).
    ///
    /// Upstream calls `app.pasteToEditor(text)`
    /// (`packages/coding-agent/src/core/extensions/types.ts:205-211`).
    /// Default impl forwards through [`Self::set_editor_text`] — the
    /// terminal cursor is irrelevant for the Rust port's editor which
    /// always inserts at the caret position.
    async fn paste_to_editor(&self, text: String) {
        self.set_editor_text(text).await;
    }
    /// Replace the streaming working message
    /// (`ctx.ui.setWorkingMessage(message)`).
    ///
    /// Upstream keeps the message in `app.workingMessage`
    /// (`interactive-mode.ts:2319-2324`) so the spinner row reads from
    /// it. The Rust port routes it through [`Self::set_status`] under the
    /// reserved key `__working_message`; the working-indicator loop reads
    /// it back on the next tick.
    async fn set_working_message(&self, message: Option<String>) {
        self.set_status("__working_message".to_string(), message)
            .await;
    }
    /// Show or hide the streaming spinner row
    /// (`ctx.ui.setWorkingVisible(visible)`).
    ///
    /// Upstream toggles `app.isWorkingVisible`
    /// (`interactive-mode.ts:2326-2330`); the port routes the flag
    /// through the status channel under the reserved key
    /// `__working_visible`.
    async fn set_working_visible(&self, visible: bool) {
        self.set_status(
            "__working_visible".to_string(),
            Some(if visible { "true" } else { "false" }.to_string()),
        )
        .await;
    }
    /// Replace the hidden-thinking block label
    /// (`ctx.ui.setHiddenThinkingLabel(label)`).
    ///
    /// Upstream keeps the label in `app.hiddenThinkingLabel`
    /// (`interactive-mode.ts:2338-2341`); the port routes it through the
    /// status channel under the reserved key `__hidden_thinking_label`.
    async fn set_hidden_thinking_label(&self, label: Option<String>) {
        self.set_status("__hidden_thinking_label".to_string(), label)
            .await;
    }
    /// Expand or collapse every tool result block in the transcript
    /// (`ctx.ui.setToolsExpanded(expanded)`).
    ///
    /// Upstream toggles `app.toolsExpanded`
    /// (`interactive-mode.ts:2343-2347`); the port routes the flag
    /// through the status channel under the reserved key
    /// `__tools_expanded`.
    async fn set_tools_expanded(&self, expanded: bool) {
        self.set_status(
            "__tools_expanded".to_string(),
            Some(if expanded { "true" } else { "false" }.to_string()),
        )
        .await;
    }

    /// Configure the working indicator
    /// (`ctx.ui.setWorkingIndicator(options?)`).
    ///
    /// Upstream hands the options straight to the active status indicator's
    /// `setIndicator` (`interactive-mode.ts:2164-2170`), where
    /// `WorkingIndicatorOptions` is `{frames?: string[], intervalMs?: number}`
    /// (`types.ts:118-123`). The port routes them through the status channel
    /// under the reserved key `__working_indicator` — the same transport as
    /// the three settings above — because the indicator is owned by the TUI's
    /// frame loop, not by this host.
    ///
    /// `options` is the shim's JSON encoding: `null` for "restore the
    /// defaults" (upstream's call with no argument), otherwise the object
    /// with whichever of `frames` / `intervalMs` the extension set. Frames
    /// travel as the strings upstream's type says they are — rendered
    /// verbatim, so an extension supplies its own colours.
    async fn set_working_indicator(&self, options: Option<String>) {
        self.set_status(
            "__working_indicator".to_string(),
            Some(options.unwrap_or_else(|| "null".to_string())),
        )
        .await;
    }
    /// Read the editor's current text synchronously
    /// (`ctx.ui.getEditorText(): string`).
    ///
    /// The default reads [`Self::interactive`] rather than carrying its own
    /// field, so a host that publishes the snapshot cannot answer this one
    /// way and the shim the other. `None` there means "not published yet",
    /// which is also `None` here.
    fn get_editor_text(&self) -> Option<String> {
        self.interactive().map(|state| state.editor_text)
    }
    /// Resolve a theme by name (`ctx.ui.getTheme(name): Theme | null`).
    ///
    /// The default answers from [`Self::interactive`]: a name is a theme
    /// the host has installed when the published list contains it. Hosts
    /// that resolve names some other way (a plugin registry, say) override
    /// this rather than leaving the list to disagree with them.
    fn get_theme(&self, name: &str) -> Option<String> {
        self.interactive()?
            .themes
            .into_iter()
            .find(|theme| theme.name == name)
            .map(|theme| theme.name)
    }
    /// Every installed theme, as `(name, path)` pairs
    /// (`ctx.ui.getAllThemes(): Array<{name, path}>`).
    ///
    /// The default answers from [`Self::interactive`]; see
    /// [`Self::get_theme`] for why the two read one source.
    fn get_all_themes(&self) -> Vec<(String, String)> {
        self.interactive()
            .map(|state| {
                state
                    .themes
                    .into_iter()
                    .map(|theme| {
                        let path = theme.path.unwrap_or_default();
                        (theme.name, path)
                    })
                    .collect()
            })
            .unwrap_or_default()
    }
    /// The current tool-block expanded state
    /// (`ctx.ui.getToolsExpanded(): boolean`).
    ///
    /// The default answers from [`Self::interactive`]. `false` is the
    /// honest answer for a host that has published nothing: the App's own
    /// initial state is collapsed.
    fn get_tools_expanded(&self) -> bool {
        self.interactive()
            .map(|state| state.tools_expanded)
            .unwrap_or(false)
    }
    /// The currently installed editor component factory, if any
    /// (`ctx.ui.getEditorComponent(): EditorFactory | null`).
    ///
    /// The default answers from [`Self::interactive`], which carries the
    /// *token* rather than the component: the factory is a JS closure, so
    /// only its identity can cross this boundary.
    fn get_editor_component(&self) -> Option<String> {
        self.interactive().and_then(|state| state.editor_component)
    }
    /// Subscribe to raw terminal input (`ctx.ui.onTerminalInput(fn)`).
    ///
    /// Returns a token the caller uses to unsubscribe. The default
    /// returns `0` (no-op subscription); hosts that own the App's input
    /// pipeline override this to register a hook.
    fn on_terminal_input(&self, _handler: Box<dyn std::any::Any + Send + Sync>) -> u64 {
        0
    }
    /// Install an autocomplete provider
    /// (`ctx.ui.addAutocompleteProvider(provider)`).
    ///
    /// The default impl is a no-op; the TUI host overrides this to
    /// append to the App's provider chain.
    fn add_autocomplete_provider(&self, _provider: String) {}
    /// Open a multi-line editor dialog and resolve with the entered
    /// text (`ctx.ui.editor(title, prefill): Promise<string | null>`).
    ///
    /// Upstream returns `Promise<string | null>`
    /// (`packages/coding-agent/src/core/extensions/types.ts:227-234`):
    /// the dialog is modal, multi-line, and `null` means the user
    /// dismissed the dialog without submitting. The default impl
    /// resolves with `None` — only the TUI host overrides this to open
    /// a real editor.
    async fn editor(&self, title: String, prefill: Option<String>) -> Option<String> {
        let _ = (title, prefill);
        None
    }
    /// Register a markdown AST transformer
    /// (`pi.registerMarkdownTransformer(transformer)`).
    ///
    /// Upstream applies transformers after `marked()` parses the
    /// message and before the renderer walks the tree
    /// (`packages/coding-agent/src/core/extensions/types.ts:236-243`).
    /// The default impl is a no-op; the TUI host overrides this to
    /// append to the App's transformer chain. `transformer` is opaque
    /// here so the extensions crate doesn't pin a concrete type —
    /// the TUI host decodes the JSON payload itself.
    fn register_markdown_transformer(&self, _transformer: String) {}
    /// Register a message renderer for one custom message type
    /// (`pi.registerMessageRenderer(customType, renderer)`).
    ///
    /// Upstream calls the renderer for every `CustomMessage` entry
    /// whose `customType` matches
    /// (`packages/coding-agent/src/core/extensions/types.ts:245-253`).
    /// The default impl is a no-op; the TUI host overrides this to
    /// append to its renderer registry. `customType` is a free-form
    /// string so extensions can pick their own type names; `renderer`
    /// is the opaque payload.
    fn register_message_renderer(&self, _role: String, _renderer: String) {}
    /// Register an entry renderer for one custom session-entry type
    /// (`pi.registerEntryRenderer(customType, renderer)`).
    ///
    /// Upstream keeps entry renderers in
    /// `packages/coding-agent/src/core/extensions/types.ts:255-262`;
    /// unlike message renderers, entry renderers render *into* the
    /// transcript but do not feed the LLM context. The default impl
    /// is a no-op; the TUI host overrides this to install the renderer
    /// in its entry-renderer chain.
    fn register_entry_renderer(&self, _custom_type: String, _renderer: String) {}
    /// Register an extension keybinding
    /// (`pi.registerShortcut(chord, options)`).
    ///
    /// Upstream keeps extension shortcuts separate from the app-level
    /// [`crate::keybindings`] table and runs them after the host
    /// matching step
    /// (`packages/coding-agent/src/core/extensions/runner.ts:72-91`).
    /// The default impl returns `Err` ("not implemented"); the TUI
    /// host overrides this to install the shortcut and reports a
    /// conflict with the reserved key set defined in
    /// [`crate::keybindings`]. The opaque `chord` and `callback`
    /// payloads let the extensions crate avoid pinning a concrete
    /// type — the TUI host decodes the JSON itself.
    ///
    /// `description` is what `/hotkeys` prints next to the chord, so
    /// dropping it here leaves the one human-readable label an
    /// extension author wrote unused. It is `None` when the extension
    /// supplied no `description` (the shim sends `null` in that case,
    /// which is a legal upstream call).
    ///
    /// `extension_path` is the host's own record of which extension
    /// owns the chord, read from the identity the load armed — not a
    /// wire field, so the shim cannot forge it. `/hotkeys` falls back
    /// to it when there is no `description`.
    fn register_shortcut(
        &self,
        _chord: String,
        _callback: String,
        _description: Option<String>,
        _extension_path: Option<String>,
    ) -> Result<u64, String> {
        Err("register_shortcut is not implemented by this host".to_string())
    }
    /// Register an extension CLI flag
    /// (`pi.registerFlag(flag)`).
    ///
    /// Upstream routes extension flags through the CLI parser and
    /// feeds values back to the extension via
    /// `packages/coding-agent/src/core/extensions/types.ts:264-273`.
    /// The default impl is a no-op; the TUI host overrides this to
    /// install the flag into the extension flag table.
    fn register_flag(&self, _flag: String) {}
    /// Whether this host can show a `ctx.ui.custom` component.
    ///
    /// A host with no render surface (upstream's RPC mode answers
    /// `custom()` with `undefined`, `rpc-mode.ts`) returns `false`, and
    /// `customOpen` then reports `ok:false` so the shim resolves the
    /// handle with `undefined` instead of leaving it open forever.
    fn supports_custom(&self) -> bool {
        true
    }
}

/// One queued region mutation from the shim to the [`UiRegionHost`].
pub(crate) enum RegionCommand {
    /// Install / clear the widget registered under `key`.
    Widget {
        key: String,
        placement: UiWidgetPlacement,
        component: Option<JsComponent>,
    },
    /// Install / clear the header.
    Header(Option<JsComponent>),
    /// Install / clear the footer.
    Footer(Option<JsComponent>),
    /// Install / clear the editor-region component.
    Editor(Option<JsComponent>),
    /// Install / clear one extension status text.
    Status { key: String, text: Option<String> },
    /// Set the terminal window/tab title.
    Title(String),
    /// Open a custom session.
    OpenCustom {
        session: u64,
        component: JsComponent,
        options: UiCustomOptions,
    },
    /// Close a custom session.
    CloseCustom {
        session: u64,
        result: Option<String>,
    },
    /// Show / hide a custom session.
    SetCustomVisible { session: u64, visible: bool },
    /// Focus a custom overlay.
    FocusCustom { session: u64 },
    /// Release a custom overlay's focus.
    UnfocusCustom { session: u64 },
    /// Set the theme by name.
    Theme(String),
    /// Set the editor text.
    EditorText(String),
    /// Insert text at the editor's caret, leaving the rest of the draft in
    /// place (`ctx.ui.pasteToEditor`).
    ///
    /// A distinct variant from [`Self::EditorText`] rather than a reuse of
    /// it: upstream's paste *adds* to the draft
    /// (`types.ts:215`, `app.pasteToEditor`), and folding it into
    /// `setEditorText` would silently replace a half-written prompt — the
    /// exact case `pasteToEditor` exists for.
    PasteToEditor(String),
    /// Add a prompt to the editor's recall history.
    ///
    /// Sibling of [`Self::EditorText`] for a bound editor's `addToHistory`:
    /// a recall entry is neither a replacement nor an insertion, it joins the
    /// list `Up` / `Down` walk.
    EditorHistory(String),
}

/// Parse `overlayOptions.margin`: a number (all sides) or a per-edge object.
fn parse_overlay_margin(value: Option<&serde_json::Value>) -> UiCustomMargin {
    let cell = |value: Option<&serde_json::Value>| -> u16 {
        value
            .and_then(serde_json::Value::as_f64)
            .map_or(0, |value| value.max(0.0).min(f64::from(u16::MAX)) as u16)
    };
    match value {
        Some(serde_json::Value::Object(edges)) => UiCustomMargin {
            top: cell(edges.get("top")),
            right: cell(edges.get("right")),
            bottom: cell(edges.get("bottom")),
            left: cell(edges.get("left")),
        },
        Some(number @ serde_json::Value::Number(_)) => {
            let all = cell(Some(number));
            UiCustomMargin {
                top: all,
                right: all,
                bottom: all,
                left: all,
            }
        }
        _ => UiCustomMargin::default(),
    }
}

/// Drain region mutations into the injected [`UiRegionHost`].
///
/// The shim's `host_ui_region` import is synchronous (it has to hand the
/// `custom` session token straight back), so it only enqueues here; this worker
/// is what actually awaits the adapter and the TUI. The worker only exists when
/// an adapter was injected — [`handle_region_call`] reports `ok:false`
/// otherwise, which is the non-interactive path.
async fn region_worker(
    mut rx: mpsc::UnboundedReceiver<RegionCommand>,
    host: Arc<dyn UiRegionHost>,
) {
    while let Some(command) = rx.recv().await {
        match command {
            RegionCommand::Widget {
                key,
                placement,
                component,
            } => host.set_widget(key, placement, component).await,
            RegionCommand::Header(component) => host.set_header(component).await,
            RegionCommand::Footer(component) => host.set_footer(component).await,
            RegionCommand::Editor(component) => host.set_editor_component(component).await,
            RegionCommand::Status { key, text } => host.set_status(key, text).await,
            RegionCommand::Title(title) => host.set_title(title).await,
            RegionCommand::OpenCustom {
                session,
                component,
                options,
            } => host.open_custom(session, component, options).await,
            RegionCommand::CloseCustom { session, result } => {
                host.close_custom(session, result).await
            }
            RegionCommand::SetCustomVisible { session, visible } => {
                host.set_custom_visible(session, visible).await
            }
            RegionCommand::FocusCustom { session } => host.focus_custom(session).await,
            RegionCommand::UnfocusCustom { session } => host.unfocus_custom(session).await,
            RegionCommand::Theme(name) => {
                let _ = host.set_theme(name).await;
            }
            RegionCommand::EditorText(text) => {
                host.set_editor_text(text).await;
            }
            RegionCommand::PasteToEditor(text) => {
                host.paste_to_editor(text).await;
            }
            RegionCommand::EditorHistory(text) => {
                host.editor_history(text).await;
            }
        }
    }
}

/// Body of the synchronous `host_ui_region(op, payloadJson)` import.
///
/// Returns a JSON envelope: `{"ok":true}` (plus `session` for `customOpen`) or
/// `{"ok":false,"error":"…"}`. The shim is the only caller and turns
/// `ok:false` into the same "region unavailable" behaviour it uses in
/// non-interactive mode, so a missing or dead adapter never throws into the
/// extension.
fn handle_region_call(
    op: &str,
    payload_json: &str,
    region_tx: Option<&mpsc::UnboundedSender<RegionCommand>>,
    inner: &Arc<Inner>,
) -> String {
    let payload: serde_json::Value =
        serde_json::from_str(payload_json).unwrap_or(serde_json::Value::Null);
    let component_id = payload
        .get("componentId")
        .and_then(|value| value.as_u64())
        .unwrap_or(0);
    let component = (component_id != 0).then(|| JsComponent {
        inner: inner.clone(),
        id: component_id,
    });
    let send =
        |command: RegionCommand| -> bool { region_tx.is_some_and(|tx| tx.send(command).is_ok()) };
    match op {
        "setWidget" => {
            let key = payload
                .get("key")
                .and_then(|value| value.as_str())
                .unwrap_or_default()
                .to_string();
            let placement = UiWidgetPlacement::from_js(
                payload
                    .get("placement")
                    .and_then(|value| value.as_str())
                    .unwrap_or("aboveEditor"),
            );
            region_envelope(
                send(RegionCommand::Widget {
                    key,
                    placement,
                    component,
                }),
                serde_json::Value::Null,
            )
        }
        "setHeader" => region_envelope(
            send(RegionCommand::Header(component)),
            serde_json::Value::Null,
        ),
        "setFooter" => region_envelope(
            send(RegionCommand::Footer(component)),
            serde_json::Value::Null,
        ),
        "setEditorComponent" => region_envelope(
            send(RegionCommand::Editor(component)),
            serde_json::Value::Null,
        ),
        "setStatus" => {
            let key = payload
                .get("key")
                .and_then(|value| value.as_str())
                .unwrap_or_default()
                .to_string();
            // The shim sends `null` for `setStatus(key, undefined)`; an absent
            // field means the same thing, which keeps both spellings on one
            // clear path.
            let text = match payload.get("text") {
                Some(serde_json::Value::String(text)) => Some(text.clone()),
                _ => None,
            };
            region_envelope(
                send(RegionCommand::Status { key, text }),
                serde_json::Value::Null,
            )
        }
        "setTitle" => {
            // The shim stringifies before calling (`setTitle(title: string)`
            // upstream), so a missing field means an empty title — which OSC 0
            // renders as "no title", the same as upstream interpolating an
            // empty value into its template literal.
            let title = payload
                .get("title")
                .and_then(|value| value.as_str())
                .unwrap_or_default()
                .to_string();
            region_envelope(send(RegionCommand::Title(title)), serde_json::Value::Null)
        }
        "customOpen" => {
            if inner
                .region_host
                .as_ref()
                .is_some_and(|host| !host.supports_custom())
            {
                return region_envelope(
                    false,
                    serde_json::json!({"error": "custom components are not supported by this host"}),
                );
            }
            let Some(component) = component else {
                return region_envelope(
                    false,
                    serde_json::json!({"error": "custom component is not registered"}),
                );
            };
            let options = UiCustomOptions {
                overlay: payload
                    .get("overlay")
                    .and_then(|value| value.as_bool())
                    .unwrap_or(false),
                width: payload
                    .get("width")
                    .and_then(|value| value.as_u64())
                    .map(|value| value as u16),
                max_height: payload
                    .get("maxHeight")
                    .and_then(|value| value.as_u64())
                    .map(|value| value as u16),
                anchor: payload
                    .get("anchor")
                    .and_then(|value| value.as_str())
                    .map(UiCustomAnchor::from_js),
                margin: parse_overlay_margin(payload.get("margin")),
                offset_x: payload
                    .get("offsetX")
                    .and_then(|value| value.as_i64())
                    .unwrap_or(0)
                    .clamp(i64::from(i16::MIN), i64::from(i16::MAX))
                    as i16,
                offset_y: payload
                    .get("offsetY")
                    .and_then(|value| value.as_i64())
                    .unwrap_or(0)
                    .clamp(i64::from(i16::MIN), i64::from(i16::MAX))
                    as i16,
                min_width: payload
                    .get("minWidth")
                    .and_then(|value| value.as_u64())
                    .map(|value| value.min(u64::from(u16::MAX)) as u16),
                row: payload.get("row").and_then(UiCustomPosition::from_json),
                col: payload.get("col").and_then(UiCustomPosition::from_json),
                non_capturing: payload
                    .get("nonCapturing")
                    .and_then(|value| value.as_bool())
                    .unwrap_or(false),
            };
            let session = inner.next_ui_session.fetch_add(1, Ordering::Relaxed);
            if !send(RegionCommand::OpenCustom {
                session,
                component,
                options,
            }) {
                return region_envelope(
                    false,
                    serde_json::json!({"error": "region host is not running"}),
                );
            }
            region_envelope(true, serde_json::json!({"session": session}))
        }
        "customClose" => {
            let session = payload
                .get("session")
                .and_then(|value| value.as_u64())
                .unwrap_or(0);
            let result = payload
                .get("result")
                .filter(|value| !value.is_null())
                .map(|value| match value {
                    serde_json::Value::String(text) => text.clone(),
                    other => other.to_string(),
                });
            region_envelope(
                send(RegionCommand::CloseCustom { session, result }),
                serde_json::Value::Null,
            )
        }
        "customFocus" | "customUnfocus" => {
            let session = payload
                .get("session")
                .and_then(|value| value.as_u64())
                .unwrap_or(0);
            let command = if op == "customFocus" {
                RegionCommand::FocusCustom { session }
            } else {
                RegionCommand::UnfocusCustom { session }
            };
            region_envelope(send(command), serde_json::Value::Null)
        }
        "customSetVisible" => {
            let session = payload
                .get("session")
                .and_then(|value| value.as_u64())
                .unwrap_or(0);
            let visible = payload
                .get("visible")
                .and_then(|value| value.as_bool())
                .unwrap_or(true);
            region_envelope(
                send(RegionCommand::SetCustomVisible { session, visible }),
                serde_json::Value::Null,
            )
        }
        "setTheme" => {
            let name = payload
                .get("name")
                .and_then(|value| value.as_str())
                .unwrap_or_default();
            region_envelope(
                send(RegionCommand::Theme(name.to_string())),
                serde_json::Value::Null,
            )
        }
        "setEditorText" => {
            let text = payload
                .get("text")
                .and_then(|value| value.as_str())
                .unwrap_or_default();
            region_envelope(
                send(RegionCommand::EditorText(text.to_string())),
                serde_json::Value::Null,
            )
        }
        // The only *query* on this bridge: `footerData.getGitBranch()` /
        // `getAvailableProviderCount()` read the snapshot the driver pushed
        // through [`JsExtensionHost::sync_footer_data`]. Nothing is queued, so
        // the answer is available even before the region worker has applied
        // any mutation, and a non-interactive host answers the untouched
        // default (branch `null`, count `0`) exactly like upstream's provider
        // before its first resolve.
        "footerData" => {
            let field = payload
                .get("field")
                .and_then(|value| value.as_str())
                .unwrap_or_default();
            let snapshot = inner.footer_data.lock().clone();
            let value = match field {
                "gitBranch" => {
                    serde_json::json!(snapshot.as_ref().and_then(|data| data.git_branch.clone()))
                }
                "availableProviderCount" => serde_json::json!(snapshot
                    .as_ref()
                    .map(|data| data.available_provider_count)
                    .unwrap_or(0)),
                other => {
                    return region_envelope(
                        false,
                        serde_json::json!({
                            "error": format!("unknown footerData field `{other}`")
                        }),
                    )
                }
            };
            region_envelope(true, serde_json::json!({"value": value}))
        }
        // Not a mutation either: the shim asks for what it may read
        // synchronously — the palette its `ctx.ui.theme` helpers wrap
        // text with, and the geometry its `tui.terminal` reports. Answered
        // from the host's own snapshot (refreshed by the interactive
        // adapter every frame) so this stays a pure read that never waits
        // on the region worker.
        // `ctx.ui.onTerminalInput` — a registration count, not a value the
        // shim reads back. The op table is the existing channel, so this
        // costs no new import.
        "terminalInput" => {
            let count = payload
                .get("handlers")
                .and_then(|value| value.as_u64())
                .unwrap_or(0);
            inner.state.lock().terminal_input_handlers = count as usize;
            region_envelope(true, serde_json::Value::Null)
        }
        "environment" => {
            let environment = inner
                .region_host
                .as_ref()
                .and_then(|host| host.environment());
            match environment {
                Some(environment) => region_envelope(
                    true,
                    serde_json::to_value(environment).unwrap_or(serde_json::Value::Null),
                ),
                None => region_envelope(false, serde_json::Value::Null),
            }
        }
        // The second synchronous read, for the same reason as
        // `"environment"` above: `ctx.ui.getEditorText()` returns a
        // `string` and `getToolsExpanded()` a `boolean`, so neither can be
        // answered by a queued command. One op rather than four because the
        // four getters all read one snapshot, and a snapshot published per
        // frame is only coherent if it is read in one piece.
        "interactive" => {
            let interactive = inner
                .region_host
                .as_ref()
                .and_then(|host| host.interactive());
            match interactive {
                Some(interactive) => region_envelope(
                    true,
                    serde_json::to_value(interactive).unwrap_or(serde_json::Value::Null),
                ),
                None => region_envelope(false, serde_json::Value::Null),
            }
        }
        // `ctx.ui.pasteToEditor(text)` (`types.ts:215`). Queued like every
        // other mutation: the extension does not learn whether the draft
        // changed, only that the request was accepted.
        "pasteToEditor" => {
            let text = payload
                .get("text")
                .and_then(|value| value.as_str())
                .unwrap_or_default()
                .to_string();
            region_envelope(
                send(RegionCommand::PasteToEditor(text)),
                serde_json::Value::Null,
            )
        }
        // A bound editor's `addToHistory(text)`. Same queued contract as
        // `pasteToEditor`: the extension learns the entry was accepted, not
        // where it landed in the recall list.
        "editorHistory" => {
            let text = payload
                .get("text")
                .and_then(|value| value.as_str())
                .unwrap_or_default()
                .to_string();
            region_envelope(
                send(RegionCommand::EditorHistory(text)),
                serde_json::Value::Null,
            )
        }
        // Not a mutation: the shim asks the host to poll its async driver so
        // a component factory it just scheduled actually runs. See
        // [`wake_async_driver`].
        "wake" => region_envelope(true, serde_json::Value::Null),
        // `pi.registerShortcut` (`types.ts:1320`, `loader.ts:310-318`).
        // Unlike every op above this one is answered here rather than
        // queued: the shim turns a rejection into a `TypeError` at
        // registration time, so a *collision* with a reserved
        // keybinding is reported to the author where they can act on it
        // instead of turning into a keybinding that silently does
        // nothing.
        //
        // `token` is opaque — the shim minted it, the host stores it, and
        // `JsExtensionHost::invoke_shortcut` hands it back so the shim can
        // find the handler. `chord` is the real key id, and the adapter is
        // the only layer that knows the reserved set.
        "registerShortcut" => {
            let chord = payload
                .get("chord")
                .and_then(|value| value.as_str())
                .unwrap_or_default()
                .to_string();
            let token = payload
                .get("token")
                .and_then(|value| value.as_str())
                .unwrap_or_default()
                .to_string();
            if token.is_empty() {
                return region_envelope(
                    false,
                    serde_json::json!({"error": "shortcut token is missing"}),
                );
            }
            // The shim sends `null` when the extension wrote no
            // description, which upstream allows; an empty string is
            // normalized to `None` so `/hotkeys` can skip the row's
            // label instead of printing a blank.
            let description = payload
                .get("description")
                .and_then(|value| value.as_str())
                .filter(|text| !text.is_empty())
                .map(str::to_string);
            // The registration happens synchronously inside
            // `_pi_load_extension`, so the actor the load armed is
            // still current and names the extension that owns this
            // chord.
            let owner = inner.state.lock().pending_extension.clone();
            let Some(region_host) = inner.region_host.as_ref() else {
                // No keybinding surface — `pi -p`, `--rpc`, or any embedder
                // that never built a `TuiUi`. Upstream loads the
                // extension anyway (`loader.ts:310-318` is a plain map
                // write guarded only by `assertActive()`) and the chord
                // never fires, because the interactive key loop is the
                // only reader of that map. Refusing here instead killed
                // the whole load with a `TypeError` for two installed
                // packages, and was the shim's only *throwing* region
                // surface: every other op in this match denies and
                // reports through `regionsAvailable` /
                // `reportDenied` and lets the load continue.
                //
                // So accept, keep the registration reachable (the token
                // still reaches `invoke_shortcut`, which needs no region
                // host), and record it. "宁可响，不可静默" is about not
                // being silent — accepting plus this ledger plus the log
                // line below satisfies it, where throwing satisfied it by
                // refusing to load a package that is not broken.
                let actor = owner.clone().unwrap_or_else(|| "<unknown>".to_string());
                let id = {
                    let mut state = inner.state.lock();
                    let id = state.undeliverable_shortcuts.len();
                    state
                        .undeliverable_shortcuts
                        .push((chord.clone(), actor.clone()));
                    id
                };
                tracing::info!(
                    target: "pi_extension",
                    extension = %actor,
                    chord = %chord,
                    "extension registered a shortcut in a mode with no keybinding surface; it will never fire",
                );
                return region_envelope(true, serde_json::json!({"id": id}));
            };
            match region_host.register_shortcut(chord, token, description, owner) {
                Ok(id) => region_envelope(true, serde_json::json!({"id": id})),
                Err(error) => region_envelope(false, serde_json::json!({"error": error})),
            }
        }
        other => region_envelope(
            false,
            serde_json::json!({"error": format!("unknown region op `{other}`")}),
        ),
    }
}

/// Ask the async driver to poll: a region call can schedule JS work (the
/// `custom` factory runs on a microtask) that only the driver's job loop can
/// run. Pushing a no-op Rust task wakes the driver (its waker is registered
/// with the runtime's spawner), and the driver drains the JS job queue on the
/// next poll.
///
/// The push has to happen *after* the current JS turn ends — draining the job
/// queue synchronously inside the import would run a `custom` factory before
/// the extension's own turn finished, so an immediately-resolved handle would
/// open and close a session it deliberately never opened.
fn wake_async_driver(ctx: &Ctx<'_>) {
    ctx.spawn(async {});
}

/// Render a JSON envelope for one synchronous host import, merging
/// `extra`'s object fields in. Used by `host_ui_region` and
/// `host_ui_autocomplete`.
/// The `{"ok":false,"error":…}` envelope `host_session_state` hands back for
/// an op it cannot serve.
///
/// One helper for both "no adapter injected" and "the adapter does not
/// implement this op" because the shim's answer is the same for both: the
/// method exists, the host declined it, and the extension gets the upstream
/// `ERR_PI_SDK_UNIMPLEMENTED` error rather than a `TypeError`. Splitting
/// them would buy a distinction no extension can act on.
fn session_state_unavailable(op: &str) -> String {
    session_state_error(&format!(
        "no host is wired for the session state op {op:?}; see docs/SDK_MODULES.md"
    ))
}

/// The error envelope both session-state imports share.
fn session_state_error(message: &str) -> String {
    serde_json::json!({"ok": false, "error": message}).to_string()
}

/// The `{"ok":false,"error":…}` envelope `host_model_registry*` hands back
/// for an op it cannot serve.
///
/// One helper for both "no adapter injected" and "the adapter does not
/// implement this op", matching [`session_state_unavailable`]: the method
/// exists on the object upstream defines, the host declined it, and the shim
/// turns that into the upstream `ERR_PI_SDK_UNIMPLEMENTED` error rather than
/// a `TypeError`.
fn model_registry_unavailable(op: &str) -> String {
    session_state_error(&format!(
        "no host is wired for the model registry op {op:?}; see docs/SDK_MODULES.md"
    ))
}

/// The `pi.registerProvider` registrations, in the JSON shape the shim needs.
///
/// The settings/credentials apiKey resolution happens outside this crate, so
/// the raw `apiKey` string (`literal` / `$VAR`) travels through untouched and
/// the shim forwards it to the async import for the resolution it cannot do.
fn registered_provider_table(state: &HostState) -> Vec<serde_json::Value> {
    state
        .providers
        .iter()
        .map(|entry| {
            serde_json::json!({
                "name": entry.config.name,
                "displayName": entry.config.display_name,
                "baseUrl": entry.config.base_url,
                "apiKey": entry.config.api_key,
                "api": entry.config.api,
                "models": entry.config.models,
                "native": entry.config.native,
                "hasStreamSimple": entry.config.has_stream_simple,
                "oauth": entry.config.oauth,
            })
        })
        .collect()
}

/// The models an extension-registered provider contributes, in the upstream
/// `Model` shape.
///
/// `pi.registerProvider(name, { models: [...] })` is the documented way to add
/// a gateway's catalogue, and upstream's `ModelRegistry.getAll()` shows those
/// entries alongside the built-ins — `pi-background-tasks` builds its whole
/// context-window index from `getAll()`, so a provider this build's generated
/// table has never heard of still has to appear.
///
/// `provider` and `api` are stamped from the registration because a model
/// entry is written without them (upstream's `ProviderConfigInput.models`
/// omits both). `input` defaults to `["text"]`: upstream types it as a
/// required array and the corpus reads it (`model.input.includes("text")`), so
/// an omitted field would be a `TypeError` rather than a conservative answer.
fn registered_provider_models(state: &HostState) -> Vec<serde_json::Value> {
    let mut models = Vec::new();
    for entry in &state.providers {
        let config = &entry.config;
        let Some(list) = config.models.as_array() else {
            continue;
        };
        for model in list {
            let Some(object) = model.as_object() else {
                continue;
            };
            let mut value = object.clone();
            value.insert(
                "provider".to_string(),
                serde_json::Value::String(config.name.clone()),
            );
            if !value.contains_key("api") {
                if let Some(api) = config.api.as_deref() {
                    value.insert(
                        "api".to_string(),
                        serde_json::Value::String(api.to_string()),
                    );
                }
            }
            if !value.contains_key("name") {
                if let Some(id) = value.get("id").and_then(serde_json::Value::as_str) {
                    value.insert(
                        "name".to_string(),
                        serde_json::Value::String(id.to_string()),
                    );
                }
            }
            value
                .entry("input".to_string())
                .or_insert_with(|| serde_json::json!(["text"]));
            models.push(serde_json::Value::Object(value));
        }
    }
    models
}

fn region_envelope(ok: bool, extra: serde_json::Value) -> String {
    let mut value = serde_json::json!({"ok": ok});
    if let (Some(map), Some(extra)) = (value.as_object_mut(), extra.as_object()) {
        for (key, item) in extra {
            map.insert(key.clone(), item.clone());
        }
    }
    value.to_string()
}

// ---------------------------------------------------------------------------
// Autocomplete provider surface (`ctx.ui.addAutocompleteProvider`).
//
// The shim owns the wrapper chain (each factory receives the provider it
// stacks on, upstream `interactive-mode.ts:734-745`) and the host owns the
// built-in provider the chain delegates to. Two directions cross the ABI:
//
// * JS → Rust, synchronous: `host_ui_autocomplete(op, payloadJson)` answers a
//   delegation to the built-in provider and records a (re-)registration. It
//   has to be synchronous because the wrapper calls `current.getSuggestions`
//   from inside a plain function call — there is nothing to await.
// * Rust → JS, driven by the host: `_pi_autocomplete_call(op, payloadJson)`
//   invokes the chain. The shim answers with a JSON string in the same turn
//   (see the `apply` contract in `prelude.mjs`), so the call completes in
//   one poll and can be reached from the editor's synchronous provider
//   without deadlocking.
// ---------------------------------------------------------------------------

/// Body of the synchronous `host_ui_autocomplete(op, payloadJson)` import.
///
/// Returns a JSON envelope (`{"ok":true,…}` / `{"ok":false,"error":…}`);
/// the shim turns `ok:false` into a delegation that reports "nothing to
/// complete" so a host without an interactive adapter behaves exactly like
/// the built-in provider alone.
fn handle_autocomplete_call(
    op: &str,
    payload_json: &str,
    base: Option<&Arc<dyn AutocompleteBaseProvider>>,
    generation: &AtomicU64,
) -> String {
    let payload: serde_json::Value =
        serde_json::from_str(payload_json).unwrap_or(serde_json::Value::Null);
    let base_missing = || {
        region_envelope(
            false,
            serde_json::json!({"error": "no built-in autocomplete provider is installed"}),
        )
    };
    match op {
        // `ctx.ui.addAutocompleteProvider` pushed a factory. The chain itself
        // lives in JS; the host only needs to know that it changed so the
        // interactive loop can rebuild the trigger table.
        "register" => {
            generation.fetch_add(1, Ordering::Relaxed);
            region_envelope(true, serde_json::Value::Null)
        }
        "baseGetSuggestions" => {
            let Some(base) = base else {
                return base_missing();
            };
            let request: AutocompleteRequest = match serde_json::from_value(payload) {
                Ok(request) => request,
                Err(error) => {
                    return region_envelope(
                        false,
                        serde_json::json!({"error": format!("invalid request: {error}")}),
                    )
                }
            };
            let suggestions = base.get_suggestions(&request);
            region_envelope(
                true,
                serde_json::json!({"suggestions": serde_json::to_value(suggestions).unwrap_or(serde_json::Value::Null)}),
            )
        }
        "baseApplyCompletion" => {
            let Some(base) = base else {
                return base_missing();
            };
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct ApplyPayload {
                #[serde(flatten)]
                request: AutocompleteRequest,
                item: AutocompleteItem,
                #[serde(default)]
                prefix: String,
            }
            let parsed: ApplyPayload = match serde_json::from_value(payload) {
                Ok(parsed) => parsed,
                Err(error) => {
                    return region_envelope(
                        false,
                        serde_json::json!({"error": format!("invalid apply payload: {error}")}),
                    )
                }
            };
            let completion = base.apply_completion(&parsed.request, &parsed.item, &parsed.prefix);
            region_envelope(
                true,
                serde_json::json!({"completion": serde_json::to_value(completion).unwrap_or(serde_json::Value::Null)}),
            )
        }
        "baseShouldTriggerFileCompletion" => {
            let Some(base) = base else {
                return base_missing();
            };
            let request: AutocompleteRequest = match serde_json::from_value(payload) {
                Ok(request) => request,
                Err(error) => {
                    return region_envelope(
                        false,
                        serde_json::json!({"error": format!("invalid request: {error}")}),
                    )
                }
            };
            region_envelope(
                true,
                serde_json::json!({"value": base.should_trigger_file_completion(&request)}),
            )
        }
        other => region_envelope(
            false,
            serde_json::json!({"error": format!("unknown autocomplete op `{other}`")}),
        ),
    }
}

/// Body of the synchronous `host_keybinding_keys(name)` import.
///
/// Returns a JSON envelope (`{"ok":true,"keys":[…]}` /
/// `{"ok":false,"error":…}`), reusing [`region_envelope`] so the shim-side
/// client is a copy of the one it already has. A keybinding nothing is bound
/// to answers `{"ok":true,"keys":[]}` — upstream's own answer. A missing
/// resolver answers `ok:false`, which the shim turns into a named error
/// rather than into an empty chord, because consumers branch on whether
/// `keyText` produced text.
fn handle_keybinding_call(
    keybinding: &str,
    resolver: Option<&Arc<dyn KeybindingResolver>>,
) -> String {
    let Some(resolver) = resolver else {
        return region_envelope(
            false,
            serde_json::json!({"error": "no keybinding surface is installed"}),
        );
    };
    region_envelope(
        true,
        serde_json::json!({"keys": resolver.keys_for(keybinding)}),
    )
}

/// Embedded QuickJS host. Cloning shares the underlying runtime +
/// context; both must be driven from a tokio runtime.
#[derive(Clone)]
pub struct JsExtensionHost {
    inner: Arc<Inner>,
}

/// Live `node:child_process` children, keyed by the shim-visible handle.
type Children = Arc<Mutex<HashMap<u64, Arc<ChildEntry>>>>;

/// The base dispatch budget, in both the form `drive_call` waits on and the
/// form a caller reporting a timeout needs.
///
/// `armed_at` is not redundant with `deadline`. [`ExtensionError::Timeout`]
/// carries one `Duration` and is built by two different halves of a race
/// (see [`Inner::interrupted_as_timeout`]): the tokio timer, which has the
/// budget in hand, and the bytecode interrupt handler, which only has the
/// fact that time has passed. If the interrupt path reported the *overrun*
/// instead, a 5-second budget killed 40 ms late would be reported as
/// "timed out after 40ms" — a number that reads as an order of magnitude
/// faster than the limit that was actually exceeded. Both paths must report
/// the same thing, so the budget is recovered from the arming rather than
/// recomputed from how late the interrupt noticed.
#[derive(Clone, Copy)]
pub(crate) struct BaseDeadline {
    armed_at: Instant,
    deadline: Instant,
}

impl BaseDeadline {
    /// The allowance this arming grants, including any time
    /// [`credit_ui_wait`] handed back. Never zero in practice, and never
    /// negative: a credited wait only ever moves `deadline` forward.
    fn budget(self) -> Duration {
        self.deadline.saturating_duration_since(self.armed_at)
    }
}

/// Shared host services used by both the single-runtime [`JsExtensionHost`]
/// and the per-extension isolation layer (`extension_isolation`).
///
/// `pub(crate)` so `extension_isolation` can install the same shim +
/// host imports into a freshly allocated `AsyncContext` per extension,
/// reusing the existing state / UI / exec / provider plumbing instead
/// of duplicating ~1700 lines of host import bindings.
pub(crate) struct Inner {
    /// Kept alive so the [`AsyncContext`](rquickjs_core::AsyncContext)
    /// below remains valid; the context holds a clone of the runtime
    /// but dropping the original would invalidate it.
    ///
    /// In isolated mode (`extension_isolation`) each extension owns its
    /// own runtime+context stored in `ExtensionSlot`; this field still
    /// exists to keep the type uniform but is unused.
    #[allow(dead_code)]
    pub(crate) runtime: rquickjs_core::AsyncRuntime,
    /// Process-level facts `process.*` ops answer from: when the host was
    /// built, and the engine allocator snapshot kept fresh by a background
    /// task. One field rather than two so the op table takes one handle.
    pub(crate) runtime_facts: RuntimeFacts,
    /// `performance`'s monotonic clock and User Timing buffer.
    ///
    /// Shared by every extension this host runs, which is the compatible
    /// shape rather than a compromise: node's user timing buffer is a
    /// property of the process, so two extensions in one node process
    /// already share one. See [`crate::web_platform`].
    pub(crate) performance: crate::web_platform::PerformanceState,
    /// The bytes behind every `Blob` and `File` this host has handed out.
    ///
    /// Per host rather than per process, unlike `performance` above: a
    /// blob handle is a capability, and the whole point of keeping the
    /// bytes on this side of the bridge is that an extension cannot read
    /// or forge one. Sharing the store across extensions would make a
    /// handle from one extension readable by the next. See
    /// [`crate::web_binary`].
    pub(crate) binary: crate::web_binary::BinaryStore,
    /// Live `ReadableStream` / `WritableStream` halves, keyed by the
    /// handle the prelude passes back. Per host and for the same reason
    /// as `binary` above: a stream handle is a capability over a queue,
    /// and one extension's `controller.close()` must not be able to land
    /// on a stream another extension is feeding. See
    /// [`crate::web_streams`].
    pub(crate) streams: crate::web_streams::StreamStore,
    /// Live `WebSocket` connections, keyed by the handle the prelude
    /// passes back. Per host, like `binary` above and for the same
    /// reason: a connection is a capability, so a handle from one
    /// extension must not name a socket another one opened. See
    /// [`crate::web_socket`].
    pub(crate) sockets: crate::web_socket::SocketStore,
    /// Live `fs.watch` watchers, keyed by the handle the prelude passes
    /// back. Per host, for the same reason `sockets` above is: a watcher
    /// is a capability over a path, so a handle from one extension must
    /// not name a watcher another one opened. See [`crate::fs_watch`].
    pub(crate) watches: crate::fs_watch::WatchStore,
    /// Live `node:fs` descriptors. Per host and **not** per extension,
    /// which is the one place this table breaks the pattern the two above
    /// set: a descriptor is a number, and an extension cannot be stopped
    /// from passing one that belongs to another the way it cannot name
    /// another extension's watcher handle. The isolation is bought back at
    /// the path instead — every `fs.open` goes through [`FsConnector`], so
    /// the number is only ever as powerful as the scope check that issued
    /// it, and [`crate::fs_descriptors::DescriptorStore::clear`] closes the
    /// lot when the host goes.
    pub(crate) descriptors: crate::fs_descriptors::DescriptorStore,
    /// Live `node:fs` directory handles, for the `fs.opendir` family.
    /// Per host and not per extension, and the numbers are no more
    /// isolated than the descriptors' above — what bounds them is that
    /// every `fs.opendir` goes through [`FsConnector`], exactly as every
    /// `fs.open` does, and that
    /// [`crate::fs_dir::DirStore::clear`] closes the lot when the host
    /// goes. See [`crate::fs_dir`] for why the stream lives in Rust at
    /// all.
    pub(crate) directories: crate::fs_dir::DirStore,
    /// Live `node:child_process` children, keyed by the handle the shim
    /// passes back. [`Drop`] kills whatever is left so a detached child
    /// can never outlive the host that started it.
    pub(crate) children: Children,
    /// Allocates the `node:child_process` handles above.
    pub(crate) next_child: Arc<AtomicU64>,
    /// Live `node:http` listeners, keyed by the id `listen` handed back.
    /// [`Drop`] closes every one, so a listener cannot outlive the host that
    /// bound its port. See [`crate::http_server`].
    pub(crate) http: crate::http_server::HttpServers,
    /// Live `node:net` connections and listeners, keyed by the handle the
    /// fragment wraps in a `Socket` / `Server`. [`Drop`] closes every one,
    /// so a connection thread cannot outlive the host that opened it — a
    /// thread owns a real file descriptor. See [`crate::net_tcp`].
    pub(crate) net: crate::net_tcp::TcpRegistry,
    /// Live `node:zlib` `Transform` codecs, keyed by the handle the shim's
    /// class body wraps around each one. A codec has to outlive the call
    /// that fed it, because a chunk boundary can land in the middle of a
    /// deflate block. See [`crate::zlib_stream`].
    pub(crate) zlib_streams: crate::zlib_stream::StreamRegistry,
    /// The `node:sqlite` connection and statement tables. Same shape as the
    /// zlib registry: handles live here, the JavaScript side holds numbers.
    pub(crate) sqlite: crate::sqlite::DatabaseRegistry,
    /// The `node:http2` sessions. Same shape as the TCP registry: handles
    /// live here, the JavaScript side holds numbers.
    pub(crate) http2: crate::http2_client::H2Registry,
    /// The `WebAssembly` engine. wasmtime's `Store` is `!Send` while this
    /// struct has to be, so the engine lives on its own thread and this is
    /// a channel pair to it. See [`crate::webassembly::WasmHandle`].
    pub(crate) wasm: crate::webassembly::WasmHandle,
    pub(crate) context: rquickjs_core::AsyncContext,
    pub(crate) ui_tx: mpsc::UnboundedSender<UiRequestEnvelope>,
    pub(crate) state: Arc<Mutex<HostState>>,
    pub(crate) timeout: Duration,
    /// Set only when the embedder passed an explicit
    /// [`HostOptions::timeout`]. `None` lets each event pick its own budget
    /// from [`ExtensionEvent::default_timeout_ms`]; `Some` pins every event
    /// to the caller's value, which is what an explicit `with_timeout`
    /// promises. Without this slot the two cases are indistinguishable once
    /// resolved, and an explicit override would be silently ignored for
    /// informational events.
    pub(crate) timeout_override: Option<Duration>,
    /// Context handed to tool executions (see [`ToolContext`]).
    pub(crate) tool_context: ToolContext,
    /// Runner behind the JS `create*Tool` factories (see
    /// [`BuiltinToolRunner`]).
    pub(crate) builtin_tool_runner: Option<Arc<dyn BuiltinToolRunner>>,
    /// Runner behind `ctx.tools` / `ctx.executeTool()` (see
    /// [`NestedToolRunner`]).
    pub(crate) nested_tool_runner: Option<Arc<dyn NestedToolRunner>>,
    /// Reader behind the JS `getModels` (see [`BuiltinModelCatalog`]).
    pub(crate) builtin_model_catalog: Option<Arc<dyn BuiltinModelCatalog>>,
    /// Runner behind the JS `pi-ai/compat` provider factories (see
    /// [`PiAiStreamRunner`]).
    pub(crate) pi_ai_stream_runner: Option<Arc<dyn PiAiStreamRunner>>,
    /// Live built-in provider streams started through
    /// `host_pi_ai_stream_start` (see [`crate::pi_ai`]).
    pub(crate) pi_ai: PiAiStreamBridge,
    /// The `pi-agent-core` `Agent` bridge, reached through the
    /// `host_sdk_agent_*` imports. Always present — an agent with no
    /// provider still has state, `abort` and a queue.
    pub(crate) sdk_agent: crate::sdk_agent::AgentBridge,
    /// Wall-clock nanos deadline the JS interrupt handler checks on
    /// every iteration. `u64::MAX` means "no deadline active".
    pub(crate) deadline_nanos: Arc<AtomicU64>,
    /// The same base deadline as [`Inner::deadline_nanos`], in `Instant`
    /// form, because the two halves of the timeout read it two ways:
    /// `drive_call` waits on this one and the bytecode interrupt compares
    /// the other. Held here so [`credit_ui_wait`] can move both — a
    /// budget that the two halves disagree about is not a budget.
    pub(crate) base_deadline: Mutex<Option<BaseDeadline>>,
    /// How many UI replies are outstanding right now.
    ///
    /// Non-zero means the host is waiting on a person, and the dispatch
    /// budget is suspended for the duration: nothing of the extension is
    /// running while a dialog is up, so no amount of reading is a
    /// runaway. The elapsed time is handed back by [`credit_ui_wait`] on
    /// release, so this only ever *defers* the deadline, never extends
    /// the call's total allowance — a counter, not a reset, so an
    /// extension cannot buy unbounded time by asking again.
    ///
    /// Read by [`drive_call`] only. The bytecode interrupt handler
    /// deliberately does not consult it: the interrupt is what stops an
    /// extension that walked away from a dialog it opened and went on to
    /// burn CPU, and a shared counter cannot tell that case from the
    /// legitimate one — it counts replies owed, not bytecode running.
    pub(crate) ui_waits: Arc<AtomicUsize>,
    /// In-flight `pi.exec` calls: the cancel channel and the deadline
    /// extension (see [`ExecBridge`]).
    pub(crate) execs: ExecBridge,
    /// Risk-tier policy applied to every `pi.exec` before a process is
    /// spawned (see [`crate::exec_mediation::mediate`]).
    pub(crate) exec_policy: ExecMediationPolicy,
    /// Append-only record of every mediated `pi.exec`, refused or not.
    /// Carries the redacted argv, never the raw one.
    pub(crate) exec_ledger: Arc<ExecMediationLedger>,
    /// Region mutations queued by the synchronous `host_ui_region` import
    /// and drained by [`region_worker`]. `None` when no
    /// [`UiRegionHost`] was injected: every region call then reports
    /// `ok:false` instead of queueing work nobody will apply.
    pub(crate) region_tx: Option<mpsc::UnboundedSender<RegionCommand>>,
    /// The adapter itself, kept alongside [`Self::region_tx`] because
    /// `registerShortcut` is the one region-shaped call that has to answer
    /// *synchronously*: a chord colliding with a reserved keybinding is
    /// reported to the extension as a `TypeError` at registration time,
    /// and queueing would have nothing to report. Every other op is a
    /// mutation whose success the shim does not need to know.
    ///
    /// `None` is not a rejection reason for that call — see
    /// [`HostState::undeliverable_shortcuts`]. It is a rejection reason
    /// for every other op in `handle_region_call`.
    pub(crate) region_host: Option<Arc<dyn UiRegionHost>>,
    /// The injected [`crate::session_state::SessionStateHost`], shared with
    /// the `host_session_*` imports. `None` is a real state, not a missing
    /// feature: the shim answers the getters from an empty snapshot and the
    /// setters report `ERR_PI_SDK_UNIMPLEMENTED`, which is the pair of
    /// answers a non-interactive session genuinely has.
    pub(crate) session_state: Option<Arc<dyn crate::session_state::SessionStateHost>>,
    /// The injected [`crate::model_registry::ModelRegistryHost`], shared with
    /// the `host_model_registry*` imports.
    pub(crate) model_registry: Option<Arc<dyn crate::model_registry::ModelRegistryHost>>,
    /// Allocates the session tokens `ctx.ui.custom` hands back to the shim.
    pub(crate) next_ui_session: Arc<AtomicU64>,
    /// Latest `footerData` snapshot the interactive driver pushed. `None`
    /// until the first push: `getGitBranch()` then answers `null`, which is
    /// upstream's "not resolved yet / not in a repo" answer and is what a
    /// non-interactive host keeps returning.
    pub(crate) footer_data: Arc<Mutex<Option<FooterData>>>,
    /// Built-in provider the extension's autocomplete wrapper chain
    /// delegates to (see [`AutocompleteBaseProvider`]). `None` when no
    /// interactive adapter was injected.
    pub(crate) autocomplete_base: Option<Arc<dyn AutocompleteBaseProvider>>,
    /// The injected [`crate::sdk_toolkit::SdkToolkit`], shared with the
    /// `host_sdk_*` imports. `None` when no embedder wired one, which is
    /// what makes the shim report those SDK exports as unimplemented rather
    /// than call into nothing.
    pub(crate) sdk_toolkit: Option<Arc<dyn crate::sdk_toolkit::SdkToolkit>>,
    /// Bumped every time the shim registers an autocomplete wrapper
    /// (`ctx.ui.addAutocompleteProvider`). The interactive loop compares it
    /// per tick to decide whether the chain — and therefore the editor's
    /// trigger table — has to be rebuilt.
    pub(crate) autocomplete_generation: Arc<AtomicU64>,
    /// The keybinding table the SDK's key-hint helpers read (see
    /// [`KeybindingResolver`]). `None` when no adapter was injected, which the
    /// shim reports as a named error rather than as "nothing is bound".
    pub(crate) keybinding_resolver: Option<Arc<dyn KeybindingResolver>>,
    /// The Rust ESM loader's view of this host, installed on the runtime at
    /// boot. Kept here because the running extension changes per `load()`
    /// and the resolver reads "which extension is loading" through it.
    pub(crate) module_host: Arc<HostModuleHost>,
    /// Untruncated reasons for the loader's resolve/load failures.
    ///
    /// QuickJS formats a thrown error into a 255-byte buffer, so the tail
    /// of a containment message (the part naming the boundary) is cut off
    /// before an extension author sees it. The loader records the full
    /// text here and the host reads it back when it converts the engine's
    /// error into a `Load` error.
    pub(crate) module_errors: Arc<crate::runtime::ModuleErrorSink>,
    /// Compiled capability policy the side-effecting host imports consult
    /// (see [`crate::policy_snapshot`]). Frozen at construction; shared
    /// because the interactive layer and the per-extension isolation layer
    /// each hold their own runtime but must agree on the rules.
    pub(crate) policy: Arc<PolicySnapshot>,
    /// The only path by which an extension reaches the filesystem (see
    /// [`crate::fs_connector`]). Cloned per call site; the connector is
    /// itself an `Arc` so that is cheap.
    pub(crate) fs: FsConnector,
    /// Per-extension fs roots, consulted on top of the connector's own
    /// scope so one extension cannot reach into another's (see
    /// [`HostOptions::extension_fs_roots`]).
    pub(crate) extension_fs_roots: Arc<HashMap<String, Vec<PathBuf>>>,
    /// Per-extension risk state. Consulted at the same two gates as the
    /// policy snapshot — `host_node_call` and `host_exec` — because those
    /// are the only calls that produce a side effect, and a risk layer
    /// that watched the harmless ones would trip on a busy read loop
    /// while missing the spawn it exists to catch.
    pub(crate) runtime_risk: RuntimeRiskRegistry,
    /// Thresholds every extension's state is created with. Kept on the
    /// host so a state first seen mid-session is configured the same way
    /// as one registered at load.
    pub(crate) runtime_risk_config: RuntimeRiskConfig,
    /// The staged migration from "record every decision" to "refuse
    /// what is outside the baseline". See [`crate::policy_rollout`].
    pub(crate) rollout: crate::policy_rollout::PolicyRollout,
    /// The kill switch. Separate from the risk phase on purpose: this is
    /// an operator's lever, not a threshold's conclusion, and it must
    /// work for an extension that has no manifest and therefore no policy
    /// entry to consult.
    pub(crate) reactor: Arc<HostcallReactorMesh>,
    /// Whether a turn is running, pushed by the interactive driver each
    /// tick. `ctx.isIdle()` reads it through the `host_is_idle` global.
    /// Defaults to idle, which is the honest answer for a host with no
    /// driver — nothing is running because nothing can be.
    pub(crate) agent_busy: Arc<AtomicBool>,
}

/// One provider registration plus who made it.
///
/// The owner is not part of the wire contract — the shim's JSON cannot set
/// it. It is read off [`HostState::pending_extension`] at the call site,
/// the same way `host_register_event` attributes events, and it exists for
/// one decision: whether a repeated `name` is the same extension updating
/// its own provider (allowed) or a second extension taking over a name it
/// does not own (rejected).
#[derive(Debug, Clone)]
pub(crate) struct ProviderEntry {
    pub config: RegisteredProviderConfig,
    /// `None` when the registration came from outside an extension
    /// dispatch — an embedder seeding a provider, say.
    pub owner: Option<String>,
}

#[derive(Default)]
pub(crate) struct HostState {
    pub(crate) registry: ExtensionRegistry,
    pub(crate) log: RegistrationLog,
    /// Providers registered via `pi.registerProvider`, in registration
    /// order. A repeated `name` from the *same* extension overwrites in
    /// place, so the last write wins without losing the provider's
    /// original position — the application layer reads this once per load
    /// pass. A `name` claimed by a *different* extension is rejected
    /// instead: see [`HostState::register_provider`].
    pub(crate) providers: Vec<ProviderEntry>,
    /// Index of [`HostState::log::tools`] into [`HostState::registry`]
    /// so `host_register_tool` can attribute tools to the extension
    /// that registered them without widening the host-import ABI.
    pub(crate) pending_extension: Option<String>,
    /// Which extension registered each command name. Commands are not
    /// folded into the registry entry the way tools are, so this map
    /// is what lets `execute_command` re-arm
    /// [`HostState::pending_extension`] for the call — without it a
    /// mutation made from a command handler would be attributed to
    /// `<unknown>`.
    pub(crate) command_owners: Vec<(String, String)>,
    /// Which extensions subscribed to each event name. An event can
    /// have several subscribers, so unlike commands this maps one
    /// name to a list; [`HostState::audit_actor_for_event`] joins them
    /// rather than picking one arbitrarily.
    pub(crate) event_owners: Vec<(String, String)>,
    /// How many `ctx.ui.onTerminalInput` handlers the shim currently holds.
    ///
    /// The driver owns the raw byte stream, so it is the one that has to
    /// know whether a call into JS is worth making: with none registered —
    /// the common case — it must not pay a round trip per keystroke. The
    /// shim reports this through the existing `host_ui_region` op table.
    pub(crate) terminal_input_handlers: usize,
    /// Whether any live `ctx.ui` component asked for key *release* events
    /// (`Component.wantsKeyRelease`). Set by the component's own render.
    pub(crate) key_release_wanted: std::sync::atomic::AtomicBool,
    /// Native (`.dylib` / `.so` / `.dll`) extensions loaded alongside
    /// the JS ones. Kept separate from [`HostState::registry`] because
    /// their tools execute in Rust rather than through QuickJS: a tool
    /// call has to be routed to [`LoadedNativeExtension::execute_tool`]
    /// instead of `_pi_execute_tool`.
    pub(crate) native_extensions: Vec<Arc<crate::native_runtime::LoadedNativeExtension>>,
    /// Every mutating action taken on behalf of an extension, in
    /// order, with the trust token issued for it. Kept out of
    /// [`ExtensionSideEffects`] deliberately: that struct is
    /// `Serialize + Deserialize` and is the wire format between the
    /// host and the application layer, so adding a field there would
    /// break every consumer. This is an audit ledger, read through
    /// [`JsExtensionHost::mutation_audit`].
    pub(crate) mutation_audit: Vec<SessionActionOrigin>,
    /// Chords accepted by `pi.registerShortcut` while this host had no
    /// keybinding surface, as `(chord, extension id)` in registration
    /// order. Read through [`JsExtensionHost::undeliverable_shortcuts`].
    ///
    /// Empty on every interactive host, and non-empty on a headless one
    /// only for extensions that registered a shortcut. Upstream has no
    /// such concept — `loader.ts:310-318` writes the chord into a
    /// per-extension map and only the interactive runner ever reads it,
    /// so `pi -p` loads the extension and the chord simply never fires.
    /// The entry exists so the accept is *reportable* rather than
    /// silent; see the `registerShortcut` arm of `handle_region_call`
    /// for why refusing instead was the wrong answer.
    pub(crate) undeliverable_shortcuts: Vec<(String, String)>,
}

impl HostState {
    /// Record that a mutating action was taken on behalf of the
    /// extension currently executing.
    ///
    /// Every `pi.appendEntry` / `sendMessage` / `sendUserMessage` /
    /// `setSessionName` goes through here, so the audit trail cannot
    /// be bypassed by adding a new mutating import and forgetting to
    /// log it. The origin is issued against
    /// [`HostState::pending_extension`] — the extension whose handler
    /// is on the stack — so the log names the actor, not the host.
    fn audit_mutation(&mut self, action: &str) {
        let actor = self
            .pending_extension
            .clone()
            .unwrap_or_else(|| "<unknown>".to_string());
        let origin = SessionActionOrigin::issue(&actor, action);
        self.mutation_audit.push(origin.clone());
        tracing::info!(
            target: "pi_extension",
            extension_id = %origin.extension_id,
            action = %origin.action,
            issued_at_unix = origin.issued_at_unix,
            signature = %origin.signature,
            origin = %origin.label(),
            "mutating extension action"
        );
    }

    /// The extensions subscribed to `event_name`, joined with `+` when
    /// there is more than one.
    ///
    /// Several extensions can subscribe to the same event, so there is
    /// no single correct actor. Joining is the honest answer: it names
    /// every extension whose handler ran, and it cannot be mistaken for
    /// a claim that one of them alone did the mutation. An event with
    /// no subscribers yields `None`, which the caller records as
    /// `<unknown>`.
    fn audit_actor_for_event(&self, event_name: &str) -> Option<String> {
        let mut owners: Vec<&str> = self
            .event_owners
            .iter()
            .filter(|(name, _)| name == event_name)
            .map(|(_, owner)| owner.as_str())
            .filter(|owner| !owner.is_empty())
            .collect();
        owners.dedup();
        if owners.is_empty() {
            return None;
        }
        Some(owners.join("+"))
    }

    /// Insert / overwrite one provider registration (validated first).
    ///
    /// A repeated `name` is a collision when the existing entry belongs to a
    /// *known* different extension. Overwriting instead would silently repoint
    /// another extension's `baseUrl`, `apiKey` and model list — the first
    /// extension keeps rendering its own models against the second one's
    /// endpoint, with no error anywhere. Re-registering under the same name
    /// *is* the update path and stays allowed, so this only separates
    /// "I changed my provider" from "I took yours".
    ///
    /// An **unattributed** call (`owner == None`) is not a collision. The
    /// identity slot only holds an extension while its hooks dispatch, so a
    /// registration made from a callback that outlived the dispatch — a timer,
    /// a promise continuation, `onModelsChanged` — arrives with no owner even
    /// though it comes from the extension that already owns the id. Refusing
    /// it dropped the update on the floor: `@llmgates_api/pi-llmgates-provider`
    /// logs `Failed to re-register llm: … provider id collision` on every
    /// start and then keeps serving a stale base URL and model list, because
    /// the refresh path is exactly that callback. When both owners are known
    /// and differ, the guard still fires.
    fn register_provider(
        &mut self,
        config: RegisteredProviderConfig,
        owner: Option<String>,
    ) -> Result<(), String> {
        validate_registered_provider(&config)?;
        if let Some(existing) = self
            .providers
            .iter_mut()
            .find(|entry| entry.config.name == config.name)
        {
            if !may_rewrite_registration(existing.owner.as_deref(), owner.as_deref()) {
                return Err(format!(
                    "pi.registerProvider: provider id collision: `{}` is already registered by {}; this call is attributed to {}",
                    config.name,
                    existing.owner.as_deref().unwrap_or("the host"),
                    owner.as_deref().unwrap_or("<no extension>")
                ));
            }
            existing.config = config;
            if existing.owner.is_none() {
                existing.owner = owner;
            }
            return Ok(());
        }
        self.providers.push(ProviderEntry { config, owner });
        Ok(())
    }

    /// Drop a provider registration; a no-op when `name` is unknown.
    fn unregister_provider(&mut self, name: &str) {
        self.providers.retain(|entry| entry.config.name != name);
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        // Ask every surviving child's wait task to kill it. The process
        // is also protected by `kill_on_drop`, so a runtime shutdown that
        // aborts the wait task still reaps it.
        let children: Vec<Arc<ChildEntry>> = self.children.lock().values().cloned().collect();
        for child in children {
            child.killed.store(true, Ordering::Relaxed);
            if let Some(kill) = child.kill_tx.lock().take() {
                let _ = kill.send(SIGKILL);
            }
        }
        // `pi.exec` children are owned by [`run_child`]'s future rather
        // than by a dedicated wait task, so ask every surviving call to
        // kill its child too.
        self.execs.cancel_all();
        // Trip the cancel token of every live built-in provider stream so
        // a runner that spawns work behind it stops with the host.
        self.pi_ai.cancel_all();
        // Abort every live socket. A `WebSocket` thread owns a real file
        // descriptor and would otherwise keep reading until the peer
        // closed, past the life of the host that opened it.
        self.sockets.abort_all();
        // And every live TCP connection and listener. A connection thread
        // owns a real file descriptor and an accept thread owns a
        // listening socket; leaving either behind would keep a peer
        // waiting on a socket nobody reads, past the life of the host that
        // opened it. Same reason as `sockets.abort_all()` above, and the
        // same reason the two are adjacent.
        self.net.shutdown_all();
        // Release every live `fs.watch`. Each watcher holds a kernel
        // stream and a parked thread; leaving either behind would outlive
        // the runtime whose extensions opened it.
        self.watches.abort_all();
        // Close every live descriptor. A `File` dropped here releases the
        // kernel handle; leaving the map populated would keep an fd open
        // for the life of the process, which is the one outcome a
        // descriptor table exists to make impossible.
        self.descriptors.clear();
        // And every live directory handle. A `ReadDir` holds an open
        // kernel directory stream, so leaving the map populated keeps a
        // handle open for the life of the process — the same leak the
        // descriptor table above exists to make impossible, and the same
        // reason the two clears are adjacent rather than one clearing both.
        self.directories.clear();
    }
}

impl Inner {
    /// Arm the JS interrupt deadline for one host call, returning both the
    /// [`Instant`] (so the interrupt handler and [`drive_call`] agree on
    /// the base) and a guard that restores the previous value on drop.
    ///
    /// The restore is what makes nesting safe. `deadline_nanos` is a
    /// single slot, so a call that armed while another call was in
    /// flight overwrote it — and an inner call that finished cleared it
    /// to "unarmed", leaving the *outer* call with no timeout at all. A
    /// `while (true)` in extension A would then run forever as soon as
    /// extension B had finished any host call. Same shape as
    /// [`Inner::with_actor`], and for the same reason: pairing by hand
    /// holds only on the success path.
    pub(crate) fn arm_deadline(&self) -> (Instant, DeadlineGuard<'_>) {
        self.arm_deadline_for(self.timeout)
    }

    /// Arm the deadline with a caller-chosen budget instead of
    /// [`Inner::timeout`].
    ///
    /// Event dispatch uses this so each event can pick its own tier (see
    /// [`ExtensionEvent::default_timeout_ms`]); everything else keeps
    /// [`Inner::arm_deadline`]. Splitting it out rather than adding a
    /// parameter keeps the ten non-event arm sites unchanged.
    pub(crate) fn arm_deadline_for(&self, budget: Duration) -> (Instant, DeadlineGuard<'_>) {
        let armed_at = Instant::now();
        let deadline = armed_at + budget;
        let previous = self
            .deadline_nanos
            .swap(system_time_nanos(deadline), Ordering::Relaxed);
        *self.base_deadline.lock() = Some(BaseDeadline { armed_at, deadline });
        (
            deadline,
            DeadlineGuard {
                inner: self,
                previous,
            },
        )
    }

    /// The armed budget if it has already run out, or `None` while it is
    /// still in the future (or nothing is armed).
    ///
    /// The QuickJS interrupt handler fires *inside* `Ctx::with`, so a run
    /// that trips the budget comes back as an ordinary JS error whose
    /// message is `interrupted` — not as `drive_call`'s `Err(())`. That
    /// makes the deadline the only thing that can tell a genuine timeout
    /// apart from an extension that threw the same word itself, so callers
    /// that see `interrupted` check here before reporting it verbatim.
    ///
    /// Returns the *budget*, not the overage — see [`BaseDeadline`].
    pub(crate) fn expired_budget(&self) -> Option<Duration> {
        let armed = (*self.base_deadline.lock())?;
        if Instant::now() > armed.deadline {
            Some(armed.budget())
        } else {
            None
        }
    }

    /// Reclassify an error the interrupt handler may have produced as a
    /// [`ExtensionError::Timeout`], or `None` if it is a genuine JS error.
    ///
    /// The interrupt handler is polled on every bytecode iteration, so it can
    /// win the race against `drive_call`'s timer by microseconds. When it does,
    /// the run returns from `Ctx::with` as an ordinary JS error reading
    /// `interrupted` and lands on the `Ok(Err(e))` arm, where it would be
    /// reported as a runtime or load failure — "your bundle is malformed" for
    /// what is actually an expired budget. The deadline is the only thing that
    /// can tell the two apart, so the rewrite is gated on it: an extension
    /// that throws the word itself keeps its own message.
    ///
    /// Takes the message rather than an error type because the call sites hold
    /// different types — a `rquickjs_core::Error` on the load path, an
    /// `ExtensionError` already converted on the dispatch paths — and the rule
    /// only ever looked at the text.
    ///
    /// One rule, shared by every call site that can see this error. Writing it
    /// per call site is how the `interrupted` diagnosis went missing on the
    /// load path in the first place, and how the tool path then missed it too.
    pub(crate) fn interrupted_as_timeout(&self, message: &str) -> Option<ExtensionError> {
        if !message.contains("interrupted") {
            return None;
        }
        self.expired_budget().map(ExtensionError::Timeout)
    }

    /// Attribute hostcalls made during `body` to `actor`, restoring the
    /// previous identity on the way out.
    ///
    /// [`HostState::pending_extension`] is a single slot, so saving and
    /// restoring — rather than writing `None` — is what keeps a nested
    /// dispatch from erasing its caller's identity. `execute_command`
    /// calling `emit_event` is the concrete case: the inner dispatch's
    /// exit would otherwise clear the outer command's actor, and every
    /// mutation after it would be attributed to `<unknown>`.
    ///
    /// The restore lives in [`Drop`] rather than at each call site
    /// because two of the sites had it on the success path only, which
    /// leaked the identity on error and on timeout.
    pub(crate) async fn with_actor<F, T>(&self, actor: Option<String>, body: F) -> T
    where
        F: std::future::Future<Output = T>,
    {
        let _guard = ActorGuard::arm(self, actor);
        body.await
    }

    /// The synchronous sibling of [`Inner::with_actor`], for dispatch
    /// paths that are not `async` (native extensions run in Rust and
    /// never enter the JS runtime, so making them await a future that
    /// never yields would buy nothing).
    pub(crate) fn with_actor_sync<F, T>(&self, actor: Option<String>, body: F) -> T
    where
        F: FnOnce() -> T,
    {
        let _guard = ActorGuard::arm(self, actor);
        body()
    }
}

/// Record the call and report whether the extension may proceed.
fn record_and_permit(state: &RuntimeRiskState) -> bool {
    let phase = state.record_hostcall();
    phase.permits_hostcalls()
}

/// The kill-switch and risk-phase half of admission, factored out so the
/// two gates that consult it — `host_node_call` and `host_exec` — cannot
/// drift into checking different things. It is a free function rather
/// than a method on [`Inner`] because both gates live in `'static`
/// closures that outlive the borrow of `inner` and can only hold clones
/// of the three pieces it needs.
///
/// Two checks, in this order:
///
/// 1. **The kill switch** (`HostcallReactorMesh::is_killed`) is
///    unconditional and deliberately independent of
///    [`PolicySnapshot`]. A policy denial needs a manifest to deny
///    against, and the extensions most worth killing are exactly the
///    ones that shipped without one — an operator pulling this lever
///    must not have to first find a policy entry for the extension.
/// 2. **The risk phase**, score-driven. This is the only place the
///    counters are recorded on the hostcall path, because a threshold
///    that trips on a read loop would be noise, and one that never
///    sees the spawn it exists to catch would be theatre.
///
/// Both record the call first, so a refused call is still counted. An
/// extension with no identity — a host function reached outside any
/// dispatch — is never refused: there is no per-extension budget to
/// charge it to, and silently attributing it to some extension would
/// be a guess.
fn risk(
    registry: &RuntimeRiskRegistry,
    config: &RuntimeRiskConfig,
    mesh: &HostcallReactorMesh,
    actor: Option<&str>,
) -> Option<String> {
    let actor = actor?;
    if mesh.is_killed(actor) {
        return Some(format!(
            "hostcall refused: extension '{actor}' is under the host's kill switch"
        ));
    }
    let state = registry.state_for(actor, config.clone());
    if !record_and_permit(&state) {
        return Some(format!(
            "hostcall refused: extension '{actor}' is in risk phase '{}' ({})",
            state.phase().name(),
            state
                .last_breach()
                .unwrap_or_else(|| "no breach recorded".to_string())
        ));
    }
    None
}

/// Restores [`HostState::pending_extension`] when dropped, including on
/// the `?` / early-return paths a hand-written clear would skip.
pub(crate) struct ActorGuard<'a> {
    state: &'a Arc<Mutex<HostState>>,
    previous: Option<String>,
}

impl<'a> ActorGuard<'a> {
    pub(crate) fn arm(inner: &'a Inner, actor: Option<String>) -> Self {
        let mut s = inner.state.lock();
        let previous = std::mem::replace(&mut s.pending_extension, actor);
        Self {
            state: &inner.state,
            previous,
        }
    }
}

impl Drop for ActorGuard<'_> {
    fn drop(&mut self) {
        self.state.lock().pending_extension = self.previous.take();
    }
}

/// Restores the interrupt deadline an in-flight host call was holding.
///
/// The `pi.exec` / pi-ai sub-deadlines are reset only when this guard is
/// the outermost one. An inner call does not own them — they were armed
/// by whoever is running outside — and clearing them on the way out
/// would strip the outer call's in-flight child of the grace window
/// `drive_call` raised for it.
pub(crate) struct DeadlineGuard<'a> {
    inner: &'a Inner,
    previous: u64,
}

impl Drop for DeadlineGuard<'_> {
    fn drop(&mut self) {
        self.inner
            .deadline_nanos
            .store(self.previous, Ordering::Relaxed);
        if self.previous == u64::MAX {
            self.inner.execs.reset_deadline();
            self.inner.pi_ai.reset_deadline();
        }
    }
}

/// Give back the time a human spent.
///
/// The dispatch budget exists to bound how long extension *code* runs, not
/// how long a person takes to read a dialog. Before this, a 500ms
/// informational event that opened a confirm was killed while the dialog was
/// still on screen, and the 5s actionable tier was simply a longer wait for
/// the same thing — no tier sizes a person, and upstream's `ui.confirm` has
/// no machine timeout at all.
///
/// So the wait is not shortened, it is *not charged*: when a UI reply
/// arrives, every live deadline moves forward by exactly the time that
/// passed. The extension then gets its full budget for the work it does
/// after the dialog, which is the only thing the budget was ever meant to
/// measure. Charging the wait instead — granting a fresh budget on release —
/// would be wrong the moment an extension opens dialogs in a loop, which is
/// exactly how a runaway would look.
///
/// All four slots move together because they are four readings of one
/// deadline: the base in `Instant` form ([`Inner::base_deadline`], which
/// `drive_call` waits on), the base in wall-clock nanos
/// ([`Inner::deadline_nanos`], which the bytecode interrupt compares), and
/// the `pi.exec` / pi-ai sub-deadlines, which are checked against the same
/// wall clock. `u64::MAX` is "unarmed" and must stay that way.
fn credit_ui_wait(inner: &Inner, waited: Duration) {
    let nanos = u64::try_from(waited.as_nanos()).unwrap_or(u64::MAX - 1);
    if nanos == 0 {
        return;
    }
    let push = |slot: &AtomicU64| {
        slot.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
            if current == u64::MAX {
                // Unarmed stays unarmed: crediting a wait must not
                // conjure a deadline for a call that never armed one.
                Some(u64::MAX)
            } else {
                Some(current.saturating_add(nanos))
            }
        })
        .ok();
    };
    push(&inner.deadline_nanos);
    inner.execs.credit_deadline(nanos);
    inner.pi_ai.credit_deadline(nanos);
    let mut base = inner.base_deadline.lock();
    if let Some(mut armed) = *base {
        // Only the deadline moves; `armed_at` stays put, so the reported
        // budget grows by the wait credited here. That is what "the wait is
        // free" has to mean for a timeout message to stay honest.
        armed.deadline += waited;
        *base = Some(armed);
    }
}

/// Holds the dispatch deadline open for as long as a UI reply is pending.
///
/// Dropped on every exit — the reply arriving, the channel closing, or a
/// `?` — because a guard that only runs on the success path is exactly the
/// shape that leaked `pending_extension` (see [`ActorGuard`]) and the
/// deadline slot itself (see [`DeadlineGuard`]).
pub(crate) struct UiWaitGuard<'a> {
    inner: &'a Inner,
    started: Instant,
}

impl<'a> UiWaitGuard<'a> {
    pub(crate) fn arm(inner: &'a Inner) -> Self {
        inner.ui_waits.fetch_add(1, Ordering::Relaxed);
        Self {
            inner,
            started: Instant::now(),
        }
    }
}

impl Drop for UiWaitGuard<'_> {
    fn drop(&mut self) {
        let elapsed = self.started.elapsed();
        // Release before crediting: the credit moves deadlines forward,
        // and doing that while the count still said "a human is being
        // waited on" would leave the next extension to resume inside a
        // window the host still believes is suspended.
        self.inner.ui_waits.fetch_sub(1, Ordering::Relaxed);
        credit_ui_wait(self.inner, elapsed);
    }
}

/// Drive one host call to completion under the host deadline.
///
/// This is the previous `tokio::time::timeout(inner.timeout, future)` with
/// two additions: while an in-flight `pi.exec` that passed an explicit
/// `options.timeout` is registered, the deadline is raised to that
/// `options.timeout + [`EXEC_TIMEOUT_GRACE`]` so the child's own timeout
/// decides the outcome — the host must not cut a call short before the
/// deadline the extension asked for. And while a UI reply is outstanding,
/// the elapsed human time is credited back (see [`credit_ui_wait`]), so a
/// dialog does not eat the extension's own budget.
///
/// The base deadline is read out of [`Inner::base_deadline`] on every
/// iteration rather than passed in, which is what lets the second
/// adjustment reach it.
///
/// `Err(())` means the deadline fired; the future is dropped (as
/// `tokio::time::timeout` did) and every exec / provider stream still in
/// flight is killed first, because a `host_exec` (or
/// `host_pi_ai_stream_next`) future lives on in the QuickJS async pool after
/// the JS call that awaited it is dropped.
pub(crate) async fn drive_call<F>(inner: &Inner, future: F) -> Result<F::Output, ()>
where
    F: std::future::Future,
{
    tokio::pin!(future);
    loop {
        // A human is being waited on. The budget bounds how long extension
        // *work* runs, and nothing is running while a dialog is up, so
        // neither half of the timeout may cut this short — the wait is
        // credited back by `UiWaitGuard` on release, leaving the
        // extension's full budget for the code that runs after the
        // dialog. Waiting here rather than extending by the elapsed time
        // is what makes that credit exact: nothing has elapsed yet.
        if inner.ui_waits.load(Ordering::Relaxed) > 0 {
            return Ok(future.await);
        }
        // The base deadline is read from `Inner` rather than taken as an
        // argument because `credit_ui_wait` moves it while the call is
        // parked on a human; a value captured at arm time would go on
        // expiring through the exact wait it is supposed to absorb.
        //
        // `None` means no call armed one, which every call site does
        // immediately before. Rather than treat that as "unbounded" and
        // hang, fall back to a fresh default budget: a caller that forgot
        // to arm degrades to the pre-existing behaviour instead of
        // losing its timeout entirely.
        //
        // Scoped in a block on purpose: a `match` scrutinee keeps its
        // temporary alive to the end of the match, so writing this as
        // `match *inner.base_deadline.lock()` would hold the guard across
        // the rest of the loop body — including the `select!` that polls
        // the extension, whose `credit_ui_wait` takes the same
        // non-reentrant lock on this very thread.
        let base_deadline = {
            let armed = *inner.base_deadline.lock();
            match armed {
                Some(armed) => armed.deadline,
                None => Instant::now() + inner.timeout,
            }
        };
        // A live built-in provider stream raises the deadline to its own
        // bound (`PI_AI_STREAM_TIMEOUT`): a single extension tool call can
        // drive a whole model turn.
        let mut deadline = match inner.execs.deadline() {
            Some(exec) if exec > base_deadline => exec,
            _ => base_deadline,
        };
        if let Some(pi_ai) = inner.pi_ai.deadline() {
            if pi_ai > deadline {
                deadline = pi_ai;
            }
        }
        if Instant::now() >= deadline {
            inner.execs.cancel_all();
            inner.pi_ai.cancel_all();
            return Err(());
        }
        tokio::select! {
            output = &mut future => return Ok(output),
            () = tokio::time::sleep_until(tokio::time::Instant::from_std(deadline)) => {}
        }
    }
}

impl JsExtensionHost {
    /// Build a new host with default options.
    pub async fn new() -> Result<Self, ExtensionError> {
        Self::with_options(HostOptions::default()).await
    }

    /// Build a new host with a UI handler attached.
    pub async fn with_handler(ui_handler: Arc<dyn UiHandler>) -> Result<Self, ExtensionError> {
        Self::with_options(HostOptions {
            ui_handler: Some(ui_handler),
            ..HostOptions::default()
        })
        .await
    }

    /// Build a new host with the given options.
    pub async fn with_options(opts: HostOptions) -> Result<Self, ExtensionError> {
        let timeout_override = opts.timeout;
        let timeout = opts.timeout.unwrap_or(DEFAULT_TIMEOUT);
        let runtime = rquickjs_core::AsyncRuntime::new().map_err(ExtensionError::from)?;
        let context = rquickjs_core::AsyncContext::full(&runtime)
            .await
            .map_err(ExtensionError::from)?;
        let (ui_tx, ui_rx) = mpsc::unbounded_channel::<UiRequestEnvelope>();
        // The region channel only exists alongside a [`UiRegionHost`]; see
        // the `region_tx` field docs.
        let (region_tx, region_rx) = if opts.ui_region_host.is_some() {
            let (tx, rx) = mpsc::unbounded_channel::<RegionCommand>();
            (Some(tx), Some(rx))
        } else {
            (None, None)
        };
        let state = Arc::new(Mutex::new(HostState::default()));
        let deadline_nanos = Arc::new(AtomicU64::new(u64::MAX));
        let execs = ExecBridge::new();
        let pi_ai = PiAiStreamBridge::new();
        let sdk_agent = crate::sdk_agent::AgentBridge::new(opts.agent_streams.clone());
        let policy = opts.resolved_policy();
        let rollout = opts.resolved_rollout();
        // Built before `inner` because the loader's `ModuleHost` handle is
        // an `Inner` field, and the handle needs the same `state` the rest
        // of the host uses.
        let module_host = Arc::new(HostModuleHost {
            state: state.clone(),
            virtual_specifiers: std::sync::Mutex::new(std::collections::HashSet::new()),
            virtual_facades: std::sync::Mutex::new(std::collections::HashMap::new()),
            virtual_exports: std::sync::Mutex::new(std::collections::HashMap::new()),
            entry_sources: std::sync::Mutex::new(std::collections::HashMap::new()),
        });
        let module_errors = Arc::new(crate::runtime::ModuleErrorSink::new());
        // One instant for both the process facts and `performance`, so
        // `performance.now()` and `process.uptime()` cannot disagree about
        // when the runtime started.
        let started = Instant::now();
        let inner = Arc::new(Inner {
            runtime: runtime.clone(),
            runtime_facts: RuntimeFacts {
                started,
                memory: std::sync::Arc::new(crate::runtime::builtins::process::EngineMemory::new()),
            },
            // Same origin instant as `runtime_facts.started`: `performance`
            // answers "how long since this runtime could first have run",
            // and the two answers only agree if they start together.
            performance: crate::web_platform::PerformanceState::new(started),
            binary: crate::web_binary::BinaryStore::new(),
            streams: crate::web_streams::StreamStore::new(),
            sockets: crate::web_socket::SocketStore::new(),
            watches: crate::fs_watch::WatchStore::new(),
            descriptors: crate::fs_descriptors::DescriptorStore::new(),
            directories: crate::fs_dir::DirStore::new(),
            children: Arc::new(Mutex::new(HashMap::new())),
            next_child: Arc::new(AtomicU64::new(1)),
            http: crate::http_server::HttpServers::new(),
            net: crate::net_tcp::TcpRegistry::new(),
            zlib_streams: crate::zlib_stream::StreamRegistry::new(),
            sqlite: crate::sqlite::DatabaseRegistry::new(),
            http2: crate::http2_client::H2Registry::new(),
            wasm: crate::webassembly::WasmHandle::new(),
            context: context.clone(),
            ui_tx,
            state,
            timeout,
            timeout_override,
            tool_context: opts.tool_context.clone(),
            builtin_tool_runner: opts.builtin_tool_runner.clone(),
            nested_tool_runner: opts.nested_tool_runner.clone(),
            builtin_model_catalog: opts.builtin_model_catalog.clone(),
            pi_ai_stream_runner: opts.pi_ai_stream_runner.clone(),
            sdk_agent,
            pi_ai,
            deadline_nanos: deadline_nanos.clone(),
            base_deadline: Mutex::new(None),
            ui_waits: Arc::new(AtomicUsize::new(0)),
            execs,
            exec_policy: opts.exec_policy.unwrap_or(ExecMediationPolicy::Disabled),
            exec_ledger: Arc::new(ExecMediationLedger::new()),
            fs: opts.fs.clone().unwrap_or_else(FsConnector::pass_through),
            extension_fs_roots: Arc::new(opts.extension_fs_roots.clone().unwrap_or_default()),
            runtime_risk: RuntimeRiskRegistry::new(),
            runtime_risk_config: opts
                .runtime_risk
                .clone()
                .unwrap_or_else(RuntimeRiskConfig::permissive),
            reactor: {
                let mesh = HostcallReactorMesh::new(1, 64);
                for id in opts.killed_extensions.iter().flatten() {
                    mesh.apply_lane_kill_switch(id);
                }
                Arc::new(mesh)
            },
            agent_busy: Arc::new(AtomicBool::new(false)),
            region_tx,
            region_host: opts.ui_region_host.clone(),
            session_state: opts.session_state.clone(),
            model_registry: opts.model_registry.clone(),
            next_ui_session: Arc::new(AtomicU64::new(1)),
            footer_data: Arc::new(Mutex::new(None)),
            autocomplete_base: opts.autocomplete_base.clone(),
            sdk_toolkit: opts.sdk_toolkit.clone(),
            autocomplete_generation: Arc::new(AtomicU64::new(0)),
            keybinding_resolver: opts.keybinding_resolver.clone(),
            module_host: module_host.clone(),
            module_errors: module_errors.clone(),
            policy,
            rollout,
        });

        // `process.memoryUsage()` needs QuickJS's allocator accounting, and
        // the only reachable accessor — `AsyncRuntime::memory_usage` — is
        // `async` because it takes the runtime lock, which is the same lock
        // JS holds while it runs. A host op cannot await there without
        // deadlocking, so the op reads a snapshot: one reading now, before
        // any JS has run, and a refresher that wakes twice a second.
        {
            let memory = inner.runtime_facts.memory.clone();
            memory.store(&runtime.memory_usage().await);
            let weak_runtime = runtime.weak();
            tokio::spawn(async move {
                loop {
                    // `try_ref` rather than a strong clone: a strong handle
                    // held across the sleep would keep the runtime — and
                    // every extension in it — alive after the host was
                    // dropped.
                    let Some(runtime) = weak_runtime.try_ref() else {
                        return;
                    };
                    let usage = runtime.memory_usage().await;
                    memory.store(&usage);
                    drop(runtime);
                    tokio::time::sleep(Duration::from_millis(500)).await;
                }
            });
        }

        // Install host imports + shim, then read back the module inventory
        // the Rust ESM loader resolves against.
        let boot_inner = inner.clone();
        let bridge = AsyncContext::async_with(&context, async |ctx| {
            let bridge = install_prelude_and_boot(&ctx, &boot_inner)?;
            install_cli_flag_values(&ctx)?;
            Ok::<_, ExtensionError>(bridge)
        })
        .await?;
        bridge.install(&module_host);

        // Install the Rust ESM loader. From here on every `import` the
        // engine resolves — static, dynamic, transitive — goes through
        // `crate::runtime`. One `pair` call, not two: the resolver and the
        // loader share a single compiled-body cache, and building them
        // separately would give each half its own — so every module would
        // be transpiled twice and a 5 MB bundle would be parsed again on
        // each dynamic import.
        let handle: Arc<dyn crate::runtime::ModuleHost> = module_host;
        let (resolver, loader) = crate::runtime::pair(handle, module_errors);
        runtime.set_loader(resolver, loader).await;

        // Spawn the runtime driver so JS promises + Async host imports
        // are pumped even when the host is otherwise idle.
        tokio::spawn(runtime.drive());

        // Install an interrupt handler that aborts the JS loop when
        // the deadline is exceeded. QuickJS calls the handler on every
        // bytecode iteration, so an infinite `while(true)` is caught
        // within a few thousand opcodes rather than blocking the host
        // forever.
        let interrupt_deadline = deadline_nanos.clone();
        let interrupt_exec_deadline = inner.execs.deadline_nanos.clone();
        let interrupt_pi_ai_deadline = inner.pi_ai.deadline_nanos();
        runtime
            .set_interrupt_handler(Some(Box::new(move || {
                let now = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_nanos() as u64)
                    .unwrap_or(0);
                let base = interrupt_deadline.load(Ordering::Relaxed);
                let exec = interrupt_exec_deadline.load(Ordering::Relaxed);
                let pi_ai = interrupt_pi_ai_deadline.load(Ordering::Relaxed);
                // `u64::MAX` means "unarmed": take whichever deadline *is*
                // armed, and the later one when several are.
                let mut deadline = u64::MAX;
                for candidate in [base, exec, pi_ai] {
                    if candidate != u64::MAX {
                        deadline = if deadline == u64::MAX {
                            candidate
                        } else {
                            deadline.max(candidate)
                        };
                    }
                }
                if deadline == u64::MAX {
                    return false;
                }
                now >= deadline
            })))
            .await;

        // Spawn the UI worker.
        let worker_state = inner.state.clone();
        let worker_handler = opts.ui_handler.clone();
        tokio::spawn(ui_worker(ui_rx, worker_handler, worker_state));

        // Spawn the region worker, but only when a [`UiRegionHost`] is
        // actually attached: without one there is nothing to drive, and
        // `handle_region_call` reports `ok:false` so the shim's
        // non-interactive path takes over.
        if let (Some(region_ui_host), Some(region_rx)) = (opts.ui_region_host.clone(), region_rx) {
            tokio::spawn(region_worker(region_rx, region_ui_host));
        }

        Ok(Self { inner })
    }

    /// Per-call timeout.
    pub fn timeout(&self) -> Duration {
        self.inner.timeout
    }

    /// Render a custom message or session entry through the renderer an
    /// extension registered for its `customType`.
    ///
    /// This is the read side of `pi.registerMessageRenderer` /
    /// `pi.registerEntryRenderer` (`loader.ts:341` / `:351`). The renderer
    /// itself never leaves QuickJS: the shim builds the component and hands
    /// back a registry id, this method renders it through the same
    /// [`JsComponent`] bridge every `ctx.ui` region uses, and then disposes
    /// it — a transcript row is drawn once, so keeping the component alive
    /// would leak an entry in the shim's registry per rendered message.
    ///
    /// [`CustomRender::NotRegistered`] is the answer the caller needs to
    /// distinguish "this extension registered no renderer" from "the
    /// renderer threw": the first falls back to the host's own text, the
    /// second is a real failure worth reporting.
    pub async fn render_custom(
        &self,
        kind: CustomRenderKind,
        custom_type: &str,
        payload: &serde_json::Value,
        options: &serde_json::Value,
        width: u16,
    ) -> CustomRender {
        let context = self.inner.context.clone();
        let custom_type = custom_type.to_string();
        let kind_str = kind.as_str().to_string();
        let payload_json = payload.to_string();
        let options_json = options.to_string();
        let future = AsyncContext::async_with(&context, async |ctx| {
            let Ok(func) = ctx.globals().get::<_, Function>("__pi_render_custom") else {
                return Err(CustomRender::NotRegistered);
            };
            let Ok(raw) =
                func.call::<_, String>((kind_str, custom_type, payload_json, options_json))
            else {
                return Err(CustomRender::Failed("renderer call failed".to_string()));
            };
            let Ok(value) = serde_json::from_str::<serde_json::Value>(&raw) else {
                return Err(CustomRender::Failed(
                    "renderer returned a malformed envelope".to_string(),
                ));
            };
            if value.get("ok").and_then(|ok| ok.as_bool()) != Some(true) {
                return Err(CustomRender::Failed(
                    value
                        .get("error")
                        .and_then(|error| error.as_str())
                        .unwrap_or("renderer failed")
                        .to_string(),
                ));
            }
            value
                .get("componentId")
                .and_then(|id| id.as_u64())
                .filter(|id| *id != 0)
                .ok_or(CustomRender::NotRegistered)
        });
        let component_id = match tokio::time::timeout(self.inner.timeout, future).await {
            Ok(Ok(id)) => id,
            Ok(Err(outcome)) => return outcome,
            Err(_) => {
                return CustomRender::Failed(format!(
                    "custom renderer timed out after {:?}",
                    self.inner.timeout
                ))
            }
        };
        let component = JsComponent {
            inner: self.inner.clone(),
            id: component_id,
        };
        let rendered = component.render(width).await;
        component.dispose().await;
        CustomRender::Rendered(rendered)
    }

    /// Run a tool's `renderCall` / `renderResult` and hand back the
    /// component it produced.
    ///
    /// This is the missing half of `pi.registerTool`: until now the host kept
    /// `name` / `label` / `description` / `parameters` and silently dropped
    /// the two renderer closures, so seven installed packages shipped custom
    /// tool rows that never appeared. The component cannot cross this
    /// boundary — it is a live JavaScript object with methods — so the shim
    /// keeps it in the same registry `ctx.ui.custom` uses and returns a
    /// numeric id, which is what [`ToolRender::Rendered`] carries.
    ///
    /// `context` is the set of `ToolRenderContext` scalars the host owns
    /// (`toolCallId` / `args` / `cwd` / `expanded` / …). `lastComponent` and
    /// `state` are **not** supplied by the caller: they are per tool-call row
    /// state that only the shim can hold identity across two renders for, so
    /// it keeps them itself.
    ///
    /// The returned component is deliberately *not* disposed here — the
    /// caller renders it every frame — which is the one behavioural
    /// difference from [`Self::render_custom`].
    pub async fn render_tool(
        &self,
        name: &str,
        slot: ToolRenderSlot,
        payload: &serde_json::Value,
        context: &serde_json::Value,
    ) -> ToolRender {
        let context_handle = self.inner.context.clone();
        let name = name.to_string();
        let slot = slot.as_str().to_string();
        let payload_json = payload.to_string();
        let context_json = context.to_string();
        let future = AsyncContext::async_with(&context_handle, async |ctx| {
            let Ok(func) = ctx.globals().get::<_, Function>("__pi_tool_render") else {
                return Err(ToolRender::NotRegistered {
                    shell: ToolRenderShell::Default,
                });
            };
            let Ok(raw) = func.call::<_, String>((name, slot, payload_json, context_json)) else {
                return Err(ToolRender::Failed("tool renderer call failed".to_string()));
            };
            let Ok(value) = serde_json::from_str::<serde_json::Value>(&raw) else {
                return Err(ToolRender::Failed(
                    "tool renderer returned a malformed envelope".to_string(),
                ));
            };
            if value.get("ok").and_then(|ok| ok.as_bool()) != Some(true) {
                return Err(ToolRender::Failed(
                    value
                        .get("error")
                        .and_then(|error| error.as_str())
                        .unwrap_or("tool renderer failed")
                        .to_string(),
                ));
            }
            // `renderShell` rides on every renderer answer because the shell
            // decision belongs to the tool declaration, not to the slot; see
            // [`ToolRenderShell::from_wire`].
            let shell =
                ToolRenderShell::from_wire(value.get("renderShell").and_then(|s| s.as_str()));
            // `componentId: 0` is the shim's "this tool declared no renderer
            // for this slot", not a failure — the caller keeps its own
            // rendering, but still applies the declaration's shell.
            let Some(component_id) = value
                .get("componentId")
                .and_then(|id| id.as_u64())
                .filter(|id| *id != 0)
            else {
                return Err(ToolRender::NotRegistered { shell });
            };
            Ok((component_id, shell))
        });
        let (component_id, shell) = match tokio::time::timeout(self.inner.timeout, future).await {
            Ok(Ok(id)) => id,
            Ok(Err(outcome)) => return outcome,
            Err(_) => {
                return ToolRender::Failed(format!(
                    "tool renderer timed out after {:?}",
                    self.inner.timeout
                ))
            }
        };
        ToolRender::Rendered {
            component: JsComponent {
                inner: self.inner.clone(),
                id: component_id,
            },
            shell,
        }
    }

    /// Drop the per-row renderer state a finished tool call left in the
    /// shim (`state` + `lastComponent`).
    ///
    /// Without this the shim's row table grows by one entry per tool call for
    /// the life of the process. Never fails: a missing row means the call
    /// never rendered, which is the common case.
    pub async fn release_tool_render(&self, name: &str, tool_call_id: &str) {
        let context = self.inner.context.clone();
        let name = name.to_string();
        let tool_call_id = tool_call_id.to_string();
        let future = AsyncContext::async_with(&context, async |ctx| {
            if let Ok(func) = ctx.globals().get::<_, Function>("__pi_tool_render_release") {
                let _ = func.call::<_, bool>((name, tool_call_id));
            }
        });
        let _ = tokio::time::timeout(self.inner.timeout, future).await;
    }

    /// How many markdown transformers extensions registered.
    ///
    /// The caller is the driver's transformer adapter, built once after the
    /// extensions have loaded; a `0` here means the render path never needs
    /// to cross into JS at all, so it is the number that decides whether the
    /// adapter exists at all.
    pub async fn markdown_transformer_count(&self) -> usize {
        let context = self.inner.context.clone();
        let future = AsyncContext::async_with(&context, async |ctx| {
            ctx.globals()
                .get::<_, Function>("__pi_markdown_transformer_count")
                .ok()
                .and_then(|func| func.call::<_, usize>(()).ok())
                .unwrap_or(0)
        });
        tokio::time::timeout(self.inner.timeout, future)
            .await
            .unwrap_or(0)
    }

    /// Apply the extension markdown transformer chain to one body.
    ///
    /// `kind` is upstream's `messageType` spelling (`"user"` /
    /// `"assistant"` / `"assistant-thinking"`), `is_streaming` and
    /// `available_width` the other two `MarkdownTransformContext` scalars.
    /// The chain's own contract lives in the shim (`__pi_markdown_transform`):
    /// transformers apply in registration order, a throw or a non-string
    /// keeps the current markdown, and nothing propagates. Every failure on
    /// this side — the global missing, the call throwing, a timeout —
    /// degrades the same way: the input body comes back unchanged, because
    /// the caller is a render path that must paint something.
    pub async fn markdown_transform(
        &self,
        markdown: &str,
        kind: &str,
        is_streaming: bool,
        available_width: usize,
    ) -> String {
        let context = self.inner.context.clone();
        let markdown = markdown.to_string();
        let context_json = serde_json::json!({
            "messageType": kind,
            "isStreaming": is_streaming,
            "availableWidth": available_width,
        })
        .to_string();
        let body = markdown.clone();
        let future = AsyncContext::async_with(&context, async |ctx| {
            let Ok(func) = ctx.globals().get::<_, Function>("__pi_markdown_transform") else {
                return None;
            };
            let Ok(transformed) = func.call::<_, String>((body, context_json)) else {
                return None;
            };
            Some(transformed)
        });
        match tokio::time::timeout(self.inner.timeout, future).await {
            Ok(Some(transformed)) => transformed,
            _ => markdown,
        }
    }

    /// Run the handler bound to an installed shortcut chord.
    ///
    /// `token` is the opaque string the shim minted at registration time and
    /// the host stored in the registry; it is handed straight back so the
    /// shim can find the handler. `envelope` carries the same `_ctx_*`
    /// fields every dispatch envelope carries, so a shortcut handler builds
    /// the same `ctx` an event handler would — the trust flag is filled in
    /// here rather than by the caller so there is one place that answers
    /// it, exactly as [`Self::emit_event_with`] does.
    ///
    /// A handler that throws comes back as `Err`, never as a panic: the
    /// caller is the interactive key dispatcher, and a broken extension must
    /// not take the driver down over one keypress.
    pub async fn invoke_shortcut(
        &self,
        token: &str,
        envelope: &serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        let mut envelope = envelope.clone();
        if let Some(obj) = envelope.as_object_mut() {
            obj.insert(
                "_ctx_projectTrusted".into(),
                serde_json::Value::Bool(self.inner.tool_context.project_trusted),
            );
        }
        let context = self.inner.context.clone();
        let token = token.to_string();
        let envelope_json = envelope.to_string();
        let future = AsyncContext::async_with(&context, async |ctx| {
            let Ok(func) = ctx.globals().get::<_, Function>("__pi_invoke_shortcut") else {
                return Err("this host cannot invoke extension shortcuts".to_string());
            };
            // `__pi_invoke_shortcut` is an `async function`, so the call
            // yields a promise rather than the envelope. Upstream awaits
            // the handler too (`runner.ts:72-91`), so the promise has to
            // be resolved here or every handler would be reported as a
            // failed conversion.
            let promise: MaybePromise = func
                .call::<_, MaybePromise>((token, envelope_json))
                .catch(&ctx)
                .map_err(|error| error.throw(&ctx))
                .map_err(|error| format!("shortcut handler call failed: {error}"))?;
            let raw: String = promise
                .into_future()
                .await
                .map_err(|error| format!("shortcut handler call failed: {error}"))?;
            Ok(raw)
        });
        let raw = match tokio::time::timeout(self.inner.timeout, future).await {
            Ok(Ok(raw)) => raw,
            Ok(Err(error)) => return Err(error),
            Err(_) => {
                return Err(format!(
                    "extension shortcut timed out after {:?}",
                    self.inner.timeout
                ))
            }
        };
        let value: serde_json::Value =
            serde_json::from_str(&raw).map_err(|err| format!("malformed shortcut reply: {err}"))?;
        if value.get("ok").and_then(|ok| ok.as_bool()) == Some(true) {
            Ok(value
                .get("result")
                .cloned()
                .unwrap_or(serde_json::Value::Null))
        } else {
            Err(value
                .get("error")
                .and_then(|error| error.as_str())
                .unwrap_or("shortcut handler failed")
                .to_string())
        }
    }

    /// Push the driver-owned `footerData` snapshot into the host.
    ///
    /// Returns `true` when this push **moved the branch** — the transition a
    /// custom footer subscribes to with `footerData.onBranchChange(cb)`. The
    /// first push only seeds the snapshot and does *not* count as a change:
    /// upstream's `onBranchChange` fires on a `HEAD` change, never on the
    /// initial value (`footer-data-provider.ts:149-160`).
    ///
    /// A change also calls the shim's `__pi_footer_branch_changed()` hook, so
    /// a subscriber that exists at that moment is told without waiting for a
    /// render. A subscriber that throws is caught shim-side (the callback is
    /// extension code) and never propagates into the driver's frame.
    pub async fn sync_footer_data(&self, data: FooterData) -> bool {
        let previous = self.inner.footer_data.lock().replace(data.clone());
        let changed = previous.is_some_and(|old| old.git_branch != data.git_branch);
        if changed {
            self.notify_branch_change().await;
        }
        changed
    }

    /// The snapshot [`sync_footer_data`](Self::sync_footer_data) last stored.
    ///
    /// Exposed for the driver's own assertions (and for a host that wants to
    /// seed one footer region without a round trip); the JS side reads it
    /// through the `"footerData"` region op.
    pub fn footer_data(&self) -> Option<FooterData> {
        self.inner.footer_data.lock().clone()
    }

    /// Fire the shim's `footerData.onBranchChange` subscribers.
    ///
    /// Best effort by design: a missing hook (an older shim, or a context that
    /// has already been torn down) and a hook that runs past the host timeout
    /// both leave the new snapshot stored, so the next `getGitBranch()` still
    /// answers the current branch.
    async fn notify_branch_change(&self) {
        let context = self.inner.context.clone();
        let future = AsyncContext::async_with(&context, async |ctx| {
            if let Ok(func) = ctx
                .globals()
                .get::<_, Function>("__pi_footer_branch_changed")
            {
                let _ = func.call::<_, ()>(());
            }
        });
        let _ = tokio::time::timeout(self.inner.timeout, future).await;
    }

    /// Borrow the accumulated registration log (tools / commands / entries).
    pub fn log(&self) -> RegistrationLog {
        self.inner.state.lock().log.clone()
    }

    /// The version of the tool/command registration lists.
    ///
    /// A caller that summarises those lists (the driver's per-frame snapshot)
    /// can cache the summary and rebuild it only when this number moves, so
    /// the work happens when an extension registers rather than once per
    /// frame.
    pub fn registration_generation(&self) -> u64 {
        self.inner.state.lock().log.registration_generation
    }

    /// Borrow the registered tools across every loaded extension,
    /// JS / TS and native alike.
    ///
    /// A native extension's tools are derived from its descriptor, so
    /// they appear here even though they never enter the JS registry —
    /// the agent advertises one unified tool list.
    pub fn registered_tools(&self) -> Vec<ToolDefinition> {
        let state = self.inner.state.lock();
        let mut tools: Vec<ToolDefinition> = state.registry.tools().cloned().collect();
        for native in &state.native_extensions {
            tools.extend(native.tool_definitions());
        }
        tools
    }

    /// The native extensions loaded into this host.
    pub fn native_extensions(&self) -> Vec<Arc<crate::native_runtime::LoadedNativeExtension>> {
        self.inner.state.lock().native_extensions.clone()
    }

    /// Find the native extension that declares `tool`, if any.
    fn native_tool_owner(
        &self,
        tool: &str,
    ) -> Option<Arc<crate::native_runtime::LoadedNativeExtension>> {
        self.inner
            .state
            .lock()
            .native_extensions
            .iter()
            .find(|ext| ext.descriptor.tools.iter().any(|t| t.name == tool))
            .cloned()
    }

    /// Invoke an extension-registered provider's `streamSimple` handler and
    /// decode the events it produced.
    ///
    /// `model_json` / `context_json` / `options_json` are the upstream
    /// `Model` / `Context` / `SimpleStreamOptions` shapes the application
    /// layer serialises; the shim parses them and calls
    /// `provider.streamSimple(model, context, options)`. The events are
    /// **collected before returning**: the handler's async iterator is
    /// drained in one host call, so the returned vector is ordered but not
    /// incremental (see the divergence note in `EXTENSIONS.md`).
    ///
    /// Fails with [`ExtensionError::Runtime`] when no handler of that name
    /// exists or the handler threw, and [`ExtensionError::Timeout`] when the
    /// host deadline fired.
    pub async fn invoke_provider_stream_simple(
        &self,
        name: &str,
        model_json: &str,
        context_json: &str,
        options_json: &str,
    ) -> Result<Vec<AssistantMessageEvent>, ExtensionError> {
        let context = self.inner.context.clone();
        // One `streamSimple` call drives a whole model turn, not one request:
        // the shim collects every event before the call resolves (see
        // `collectProviderEvents` in `runtime/prelude.mjs`), so the budget
        // has to cover the turn. The default host budget is 5s headless,
        // which killed any slower-but-valid turn with `extension call timed
        // out after 5s` even though the built-in pi-ai path raises its own
        // deadline to this same bound (`PI_AI_STREAM_TIMEOUT`). Arm the
        // provider budget here so an extension-owned provider gets the same
        // ceiling as a built-in one.
        let timeout = PI_AI_STREAM_TIMEOUT;
        let name = name.to_string();
        let model_json = model_json.to_string();
        let context_json = context_json.to_string();
        let options_json = options_json.to_string();
        let (_deadline_instant, _deadline_guard) =
            self.inner.arm_deadline_for(PI_AI_STREAM_TIMEOUT);
        let result = drive_call(
            &self.inner,
            AsyncContext::async_with(&context, async |ctx| {
                let exec: Function = ctx
                    .globals()
                    .get("_pi_provider_stream_simple")
                    .map_err(ExtensionError::from)?;
                let raw_promise: MaybePromise = exec
                    .call::<_, MaybePromise>((name, model_json, context_json, options_json))
                    .catch(&ctx)
                    .map_err(|e| e.throw(&ctx))?;
                let raw: String = raw_promise
                    .into_future()
                    .await
                    .map_err(ExtensionError::from)?;
                let envelope: serde_json::Value =
                    serde_json::from_str(&raw).map_err(ExtensionError::from)?;
                if envelope.get("ok").and_then(serde_json::Value::as_bool) != Some(true) {
                    let message = envelope
                        .get("error")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("streamSimple handler failed")
                        .to_string();
                    return Err(ExtensionError::Runtime(message));
                }
                let events = envelope
                    .get("events")
                    .and_then(serde_json::Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                Ok::<_, ExtensionError>(assistant_events_from_js(&events))
            }),
        )
        .await;
        match result {
            Ok(Ok(events)) => Ok(events),
            Ok(Err(e)) => Err(e),
            Err(()) => Err(ExtensionError::Timeout(timeout)),
        }
    }

    /// Providers registered via `pi.registerProvider(name, config)`, in
    /// registration order (a repeated name overwrites in place). Empty
    /// when no extension registered one, so `--no-extensions` and a
    /// plain host both yield `[]`.
    ///
    /// The snapshot is a clone: the application layer resolves `apiKey`
    /// and builds adapters from it, and mutating the returned value must
    /// not change the host registry. It carries this host along so a
    /// [`has_stream_simple`](RegisteredProviderConfig::has_stream_simple)
    /// provider can be driven through
    /// [`invoke_provider_stream_simple`](Self::invoke_provider_stream_simple)
    /// without the caller having to keep the two values paired.
    pub fn registered_providers(&self) -> RegisteredProviders {
        let providers: Vec<RegisteredProviderConfig> = self
            .inner
            .state
            .lock()
            .providers
            .iter()
            .map(|entry| entry.config.clone())
            .collect();
        RegisteredProviders::with_host(providers, self.clone())
    }

    /// Remove one provider registration (the host side of
    /// `pi.unregisterProvider`). A no-op when `name` is unknown.
    pub fn unregister_provider(&self, name: &str) {
        self.inner.state.lock().unregister_provider(name);
    }

    /// List every slash command registered via `pi.registerCommand`,
    /// across all loaded extensions, in registration order. The JS-side
    /// `_pi.commands` map is the source of truth so a command is listed
    /// exactly once even when several extensions register.
    pub async fn registered_commands(&self) -> Vec<RegisteredCommand> {
        let context = self.inner.context.clone();
        AsyncContext::async_with(&context, async |ctx| {
            let func: Function = ctx
                .globals()
                .get("_pi_registered_commands")
                .map_err(ExtensionError::from)?;
            let raw: String = func.call::<_, String>(()).map_err(ExtensionError::from)?;
            let parsed: serde_json::Value =
                serde_json::from_str(&raw).map_err(ExtensionError::from)?;
            let mut commands = parsed
                .get("commands")
                .cloned()
                .map(serde_json::from_value::<Vec<RegisteredCommand>>)
                .transpose()
                .map_err(ExtensionError::from)?
                .unwrap_or_default();
            // Native extensions register commands from their descriptor,
            // so they never appear in the shim's `_pi.commands` map.
            for native in &self.inner.state.lock().native_extensions {
                for command in &native.descriptor.slash_commands {
                    if commands.iter().any(|c| c.name == command.name) {
                        continue;
                    }
                    commands.push(RegisteredCommand {
                        name: command.name.clone(),
                        description: command.description.clone().unwrap_or_default(),
                    });
                }
            }
            Ok::<_, ExtensionError>(commands)
        })
        .await
        .unwrap_or_default()
    }

    /// Every registered tool, in the shape `pi.getAllTools()` reports.
    ///
    /// A sibling of [`Self::registered_tools`] rather than a replacement:
    /// that one is the agent's tool list and carries no ownership, while
    /// `ToolInfo` is upstream's `Pick<ToolDefinition, …> & { sourceInfo }`
    /// (`types.ts:1645`) and an extension reading `info.sourceInfo.path` has
    /// to get a real path, not a guess.
    ///
    /// The owner comes from the registry's `tool_pairs` rather than being
    /// looked up per tool, so a session with a hundred tools does not take a
    /// hundred registry scans.
    pub fn registered_tool_infos(&self) -> Vec<crate::session_state::ToolInfo> {
        let state = self.inner.state.lock();
        let owners: std::collections::HashMap<String, String> =
            state.registry.tool_pairs().collect();
        // `source` is a `PathBuf`, so the map is owned rather than borrowed
        // — the `Cow` from `to_string_lossy` cannot outlive the iteration.
        let paths: std::collections::HashMap<&str, String> = state
            .registry
            .extensions()
            .map(|entry| {
                (
                    entry.id.as_str(),
                    entry.source.to_string_lossy().into_owned(),
                )
            })
            .collect();
        state
            .registry
            .tools()
            .map(|definition| {
                let owner = owners
                    .get(definition.name.as_str())
                    .cloned()
                    .unwrap_or_default();
                crate::session_state::ToolInfo {
                    name: definition.name.clone(),
                    description: definition.description.clone(),
                    parameters: definition.parameters.clone(),
                    // Upstream's `promptGuidelines` comes off the
                    // registration, not off `ToolDefinition` (which has no
                    // such field), so a definition read from the registry
                    // has none. `None` is the honest answer and is what an
                    // extension branching on the field expects.
                    prompt_guidelines: None,
                    source_info: crate::session_state::SourceInfo {
                        path: paths.get(owner.as_str()).cloned().unwrap_or_default(),
                        source: owner.to_string(),
                        scope: "package".to_string(),
                        origin: "extension".to_string(),
                        base_dir: None,
                    },
                }
            })
            .collect()
    }

    /// Every registered slash command, in the shape `pi.getCommands()`
    /// reports (`SlashCommandInfo`, `slash-commands.ts:6`).
    ///
    /// Built from the registration log rather than by asking the shim:
    /// `pi.getCommands()` has to report *who* registered each command, and
    /// the shim's `_pi.commands` map has no owner — only `host_register_command`
    /// does, because the host knows which extension is loading at that moment.
    /// Going through the log is also synchronous, so a snapshot build does
    /// not have to enter the isolate and can be called from the render loop.
    ///
    /// Native (Rust) extensions are appended after the JS ones, matching
    /// [`Self::registered_commands`]' precedence: a JS command of the same
    /// name wins.
    pub fn registered_command_infos(&self) -> Vec<crate::session_state::SlashCommandInfo> {
        let state = self.inner.state.lock();
        let mut infos: Vec<crate::session_state::SlashCommandInfo> = Vec::new();
        for command in &state.log.commands {
            let owner = state
                .command_owners
                .iter()
                .find(|(name, _)| *name == command.name)
                .map(|(_, owner)| owner.clone())
                .unwrap_or_default();
            let path = state
                .registry
                .extensions()
                .find(|entry| entry.id == owner)
                .map(|entry| entry.source.to_string_lossy().into_owned())
                .unwrap_or_default();
            // The shim normalises an absent `description` to `""`
            // (`prelude.mjs:2890`). Upstream's `SlashCommandInfo.description`
            // is optional, so an omitted description reads back as
            // *absent* here rather than as an empty string an extension
            // would render as a blank help line.
            let description = if command.description.is_empty() {
                None
            } else {
                Some(command.description.clone())
            };
            infos.push(crate::session_state::SlashCommandInfo {
                name: command.name.clone(),
                description,
                source: "extension".to_string(),
                source_info: crate::session_state::SourceInfo {
                    path,
                    source: owner,
                    scope: "package".to_string(),
                    origin: "extension".to_string(),
                    base_dir: None,
                },
            });
        }
        for native in &state.native_extensions {
            for command in &native.descriptor.slash_commands {
                if infos.iter().any(|info| info.name == command.name) {
                    continue;
                }
                infos.push(crate::session_state::SlashCommandInfo {
                    name: command.name.clone(),
                    description: command.description.clone(),
                    source: "extension".to_string(),
                    source_info: crate::session_state::SourceInfo {
                        path: native.source.to_string_lossy().into_owned(),
                        source: native.descriptor.id.clone(),
                        scope: "package".to_string(),
                        origin: "extension".to_string(),
                        base_dir: None,
                    },
                });
            }
        }
        infos
    }

    /// Whether a live `ctx.ui` component asked for key release events.
    ///
    /// The driver filters releases centrally (`Component.wantsKeyRelease`,
    /// upstream `tui.ts:124`), so it asks this before dropping one.
    pub fn wants_key_release(&self) -> bool {
        self.inner
            .state
            .lock()
            .key_release_wanted
            .load(Ordering::Relaxed)
    }

    /// How many `ctx.ui.onTerminalInput` handlers the shim holds.
    ///
    /// The driver calls this before delivering a chunk: zero means the round
    /// trip into JS would be pure cost, once per keystroke.
    pub fn terminal_input_handler_count(&self) -> usize {
        self.inner.state.lock().terminal_input_handlers
    }

    /// Deliver one raw input chunk to the `ctx.ui.onTerminalInput` handlers.
    ///
    /// `data` is the chunk as the terminal sent it (the driver's `raw`, not a
    /// decoded key): that is what upstream's handler receives
    /// (`interactive-mode.ts:2382` hands the input chain the raw string), and
    /// it is what lets a handler match an escape sequence no decoded event
    /// preserves.
    ///
    /// A failure here is the dispatch itself failing, never a handler
    /// throwing — the shim catches per handler and keeps going, because one
    /// bad plugin must not stop the user's typing.
    pub async fn dispatch_terminal_input(
        &self,
        data: &str,
    ) -> Result<TerminalInputOutcome, ExtensionError> {
        if self.terminal_input_handler_count() == 0 {
            return Ok(TerminalInputOutcome::default());
        }
        let context = self.inner.context.clone();
        let payload = serde_json::to_string(data).unwrap_or_else(|_| "\"\"".to_string());
        let result = AsyncContext::async_with(&context, async |ctx| {
            let dispatch: Function = ctx
                .globals()
                .get("_pi_terminal_input")
                .map_err(ExtensionError::from)?;
            let raw: String = dispatch.call::<_, String>((payload,))?;
            serde_json::from_str::<TerminalInputOutcome>(&raw).map_err(ExtensionError::from)
        });
        result.await
    }

    /// Invoke a command registered via `pi.registerCommand`.
    ///
    /// `args` is the raw text the user typed after the command name —
    /// the upstream handler signature is `handler(args: string, ctx)`,
    /// so it is forwarded verbatim. `mode` / `has_ui` / `cwd` populate
    /// the `ctx` fields the handler reads.
    pub async fn execute_command(
        &self,
        name: &str,
        args: &str,
        mode: &str,
        has_ui: bool,
        cwd: &str,
    ) -> Result<CommandExecutionOutcome, ExtensionError> {
        let context = self.inner.context.clone();
        let state = self.inner.state.clone();
        let timeout = self.inner.timeout;
        let name = name.to_string();
        let args = args.to_string();
        // A native extension's commands run in Rust, so they are not in
        // the shim's `_pi.commands` map. Route them through
        // `pi_native_call("command:<name>", …)` first.
        let native_owner: Option<Arc<crate::native_runtime::LoadedNativeExtension>> = self
            .inner
            .state
            .lock()
            .native_extensions
            .iter()
            .find(|ext| ext.descriptor.slash_commands.iter().any(|c| c.name == name))
            .cloned();
        if let Some(native) = native_owner {
            let ctx = serde_json::json!({
                "mode": mode,
                "hasUI": has_ui,
                "cwd": cwd,
                "projectTrusted": self.inner.tool_context.project_trusted,
            });
            let result = self
                .inner
                .with_actor(Some(native.descriptor.id.clone()), async {
                    native.call(
                        &format!("command:{name}"),
                        &serde_json::json!({ "args": args, "ctx": ctx }).to_string(),
                    )
                })
                .await;
            return Ok(match result {
                Ok(value) => CommandExecutionOutcome {
                    handled: true,
                    is_error: value.get("error").is_some(),
                    error: value
                        .get("error")
                        .and_then(|e| e.as_str())
                        .map(str::to_string),
                    result: value,
                },
                Err(err) => CommandExecutionOutcome {
                    handled: true,
                    is_error: true,
                    result: serde_json::Value::Null,
                    error: Some(err.to_string()),
                },
            });
        }
        let ctx_json = serde_json::json!({
            "mode": mode,
            "hasUI": has_ui,
            "cwd": cwd,
            "projectTrusted": self.inner.tool_context.project_trusted,
            // `ctx.waitForIdle()` is command-context only upstream
            // (`types.ts:355-389`): it is declared on
            // `ExtensionCommandContext`, not on the plain `ExtensionContext`
            // an event handler receives. The two ctx shapes are built by the
            // same `buildCtx` in the shim, so the distinction has to travel
            // as a field — without it the shim would have to publish
            // `waitForIdle` on every event ctx as well, and an event handler
            // that awaited it would be waiting from inside the turn it is
            // asking to end.
            "command": true,
        })
        .to_string();
        // Arm the interrupt deadline, then drive the whole call under it.
        // `drive_call` extends the deadline while a `pi.exec` with an
        // explicit `options.timeout` is in flight.
        let (_deadline_instant, _deadline_guard) = self.inner.arm_deadline();

        // Re-arm the audit actor for the duration of the call, so a
        // mutation made from this command's handler is attributed to
        // the extension that registered the command rather than to
        // `<unknown>`. One QuickJS context is driven at a time, so
        // this cannot race another handler — but the command handler
        // can emit an event, and that nested dispatch restores this
        // identity rather than clearing it.
        let command_owner = {
            let s = state.lock();
            s.command_owners
                .iter()
                .find(|(cmd, _)| *cmd == name)
                .map(|(_, ext)| ext.clone())
        };
        let result = self
            .inner
            .with_actor(command_owner, async {
                drive_call(
                    &self.inner,
                    AsyncContext::async_with(&context, async |ctx| {
                        let where_ = format!("command `{name}`");
                        let exec: Function = ctx
                            .globals()
                            .get("_pi_execute_command")
                            .map_err(ExtensionError::from)?;
                        let raw_promise: MaybePromise = exec
                            .call::<_, MaybePromise>((name, args, ctx_json))
                            .catch(&ctx)
                            .map_err(|caught| dispatch_error(&where_, &caught))?;
                        let raw: String = match raw_promise.into_future().await {
                            Ok(raw) => raw,
                            Err(err) => return Err(extension_error_from(&ctx, err, &where_)),
                        };
                        let outcome: CommandExecutionOutcome =
                            serde_json::from_str(&raw).map_err(ExtensionError::from)?;
                        Ok::<_, ExtensionError>(outcome)
                    }),
                )
                .await
            })
            .await;
        match result {
            Ok(Ok(outcome)) => Ok(outcome),
            Ok(Err(e)) => {
                // The same interrupt-handler race the load path has, reached
                // here by a dispatch that ran out of budget mid-execution.
                // Reported as a Runtime error it reads as "your extension is
                // broken" when the truth is "it was too slow" — and it only
                // surfaces under load, because that is when the race is
                // winnable. The rule lives in `interrupted_as_timeout`, so
                // every dispatch path classifies it the same way.
                if let Some(rewritten) = self.inner.interrupted_as_timeout(&e.to_string()) {
                    return Err(rewritten);
                }
                Err(ExtensionError::Runtime(e.to_string()))
            }
            Err(()) => Err(ExtensionError::Timeout(timeout)),
        }
    }

    /// Every mutating action taken so far, in order, each with the
    /// [`SessionActionOrigin`] issued for it.
    ///
    /// `appendEntry` / `sendMessage` / `sendUserMessage` /
    /// `setSessionName` all route through
    /// [`HostState::audit_mutation`], so this list is the complete
    /// audit trail — an extension cannot mutate session state without
    /// appearing here. The actor is
    /// [`HostState::pending_extension`], i.e. the extension whose
    /// handler was on the stack, not the host.
    pub fn mutation_audit(&self) -> Vec<SessionActionOrigin> {
        self.inner.state.lock().mutation_audit.clone()
    }

    /// Shortcut chords this session accepted while no keybinding surface
    /// existed, as `(chord, extension id)` in registration order.
    ///
    /// Always empty on a host built with a
    /// [`UiRegionHost`](crate::host::UiRegionHost) — there the chord went
    /// to the interactive key loop, which is the only thing that can
    /// deliver it. Non-empty here means an extension asked for a key it
    /// can never be sent, and the operator is the one who has to know
    /// that, because nothing else in the session says so.
    pub fn undeliverable_shortcuts(&self) -> Vec<(String, String)> {
        self.inner.state.lock().undeliverable_shortcuts.clone()
    }

    /// Refuse every `host_node_call` and `host_exec` from `extension_id`
    /// until [`Self::lift_extension_kill`].
    ///
    /// This is the lever for an extension that is misbehaving now. It
    /// does not consult the policy snapshot, so it works for an
    /// extension that shipped without a manifest and therefore has no
    /// policy entry to deny — which is the population most likely to
    /// need it.
    pub fn kill_extension(&self, extension_id: &str) {
        self.inner.reactor.apply_lane_kill_switch(extension_id);
    }

    /// Undo [`Self::kill_extension`].
    pub fn lift_extension_kill(&self, extension_id: &str) {
        self.inner.reactor.lift_lane_kill_switch(extension_id);
    }

    /// The extensions currently under the kill switch.
    pub fn killed_extensions(&self) -> Vec<String> {
        self.inner.reactor.killed_lanes()
    }

    /// The risk state for `extension_id`, created with the host's
    /// configured thresholds on first sight.
    ///
    /// This is the read side that makes the risk layer's default
    /// defensible: with
    /// [`HostOptions::runtime_risk`] left unset the counters are still
    /// recorded, so an operator can see what enforcement *would* have
    /// refused before turning it on.
    pub fn runtime_risk_state(&self, extension_id: &str) -> RuntimeRiskState {
        self.inner
            .runtime_risk
            .state_for(extension_id, self.inner.runtime_risk_config.clone())
    }

    /// The rollout state, for an operator moving the ladder.
    ///
    /// Read-only on purpose. `observed()` is the input to a *reviewed*
    /// baseline, so exposing a setter here would let the measured
    /// usage become the measured authority without a human ever seeing
    /// the diff — which is the failure the report-only stage exists to
    /// avoid.
    pub fn policy_rollout(&self) -> &crate::policy_rollout::PolicyRollout {
        &self.inner.rollout
    }

    /// Take (and clear) the side effects accumulated since the last
    /// drain: appended entries, custom / user messages and the session
    /// name. Tool and command registrations are left intact.
    ///
    /// UI call traces (`ui_confirm`, `ui_input`, `ui_select`,
    /// `ui_notify`, `ui_answer_*`) are drained from the host log too but
    /// are not returned: they are diagnostics, already surfaced through
    /// the `UiHandler` / `pi_extension` tracing target, and persisting
    /// them into a session would add noise the upstream format does not
    /// have.
    pub fn drain_side_effects(&self) -> ExtensionSideEffects {
        let mut s = self.inner.state.lock();
        let entries: Vec<AppendedEntry> = std::mem::take(&mut s.log.entries)
            .into_iter()
            .filter(|entry| !entry.custom_type.starts_with("ui_"))
            .collect();
        ExtensionSideEffects {
            entries,
            messages: std::mem::take(&mut s.log.messages),
            user_messages: std::mem::take(&mut s.log.user_messages),
            session_name: s.log.session_name.take(),
        }
    }

    /// Tell the host whether a turn is currently running, so `ctx.isIdle()`
    /// can answer with something other than a constant.
    ///
    /// The interactive driver calls this once per tick with the App's own
    /// busy flag. Relaxed ordering is enough: the value is a snapshot for
    /// the next dispatch, not a synchronisation primitive, and a tick
    /// that reads a slightly stale flag can only ever report the
    /// previous turn's state.
    pub fn set_agent_busy(&self, busy: bool) {
        self.inner.agent_busy.store(busy, Ordering::Relaxed);
    }

    /// Borrow the registered extensions as a snapshot.
    pub fn registered_extensions(&self) -> Vec<ExtensionEntry> {
        self.inner
            .state
            .lock()
            .registry
            .extensions()
            .cloned()
            .collect()
    }

    /// Evaluate an extension source string and call its default
    /// export with the host-installed `pi` global.
    ///
    /// Two module contracts are accepted, matching upstream's
    /// `jiti.import(extensionPath, { default: true })`:
    ///
    /// * CommonJS — `module.exports = function (pi) { … }`, the shape
    ///   the upstream TypeScript source compiles to; and
    /// * ESM — `import { join } from "node:path"; export default
    ///   function (pi) { … }`, the upstream source form. The loader
    ///   declares it as a real module, so the static import resolves
    ///   through the virtual module table and `import.meta` is
    ///   injected from `entry.source`.
    ///
    /// `entry.source` is the path the module is declared under, so
    /// `import.meta.url` resolves to the extension's own path and load
    /// errors name the file.
    ///
    /// `entry` is registered with the [`ExtensionRegistry`] under
    /// `entry.id` so [`JsExtensionHost::registered_tools`] can be
    /// cross-checked.
    pub async fn load(&self, entry: ExtensionEntry, source: &str) -> Result<(), ExtensionError> {
        let context = self.inner.context.clone();
        let state = self.inner.state.clone();
        let entry_clone = entry.clone();
        let source_path = entry_clone.source.clone();
        let source_path_text = source_path.to_string_lossy().to_string();
        let timeout = self.inner.timeout;

        // Register the entry first so tools / commands that arrive during
        // the load can be folded back into it once evaluation returns.
        // The identity itself is armed by `with_actor` around the load
        // call below, which also restores it on the error paths.
        {
            let mut s = state.lock();
            s.registry
                .register(entry.clone(), ExtensionCapabilities::default());
        }

        // Compile the body the caller handed us and deposit it for the
        // loader. `load()` takes the source as an argument rather than
        // reading the file, because the CLI transpiles first and tests pass
        // an inline string; publishing the body here is what makes the
        // module the loader declares the one the caller gave.
        let entry_body = compile_entry(source, &source_path)?;
        // The entry is declared directly from this body rather than read
        // back through the loader, so the loader's link-time import check
        // has to run here too. Without it a named import of a documented
        // gap in the entry module is left to the engine, which reports a
        // bare "Could not find export" and loses the module's own reason.
        if let Err(reason) =
            crate::runtime::check_virtual_imports(self.inner.module_host.as_ref(), &entry_body)
        {
            return Err(ExtensionError::Load(format!(
                "{}: runtime error: {}: {}",
                entry_clone.id, source_path_text, reason
            )));
        }
        self.inner
            .module_host
            .put_entry_source(source_path.clone(), entry_body.clone());

        // Arm the JS interrupt handler with the call deadline, then drive
        // the load under it (`drive_call` extends it for an in-flight
        // `pi.exec` with an explicit `options.timeout`).
        let (_deadline_instant, _deadline_guard) = self.inner.arm_deadline();

        let entry_body_for_eval = entry_body.clone();
        let result = self
            .inner
            .with_actor(Some(entry.id.clone()), async {
                // The outer `Err(())` is the deadline firing and belongs
                // to the caller; only the inner error is an extension
                // error. Draining therefore slots into the inner arm
                // rather than short-circuiting the whole thing.
                match drive_call(
                    &self.inner,
                    AsyncContext::async_with(&context, async |ctx| {
                        evaluate_entry_module(&ctx, &source_path_text, &entry_body_for_eval).await
                    }),
                )
                .await
                {
                    Err(()) => Err(()),
                    Ok(Err(e)) => Ok(Err(e)),
                    Ok(Ok(())) => Ok(Ok(())),
                }
            })
            .await;

        // The body has been declared; a second load of the same path reads
        // the real file (or the caller's next body) rather than this one.
        self.inner.module_host.take_entry_source(&source_path);

        match result {
            Ok(Ok(())) => {
                let mut s = state.lock();
                // Fold the tools that landed during this load into this
                // extension's registry entry. Every other entry keeps
                // its tools: loading a second extension (a user-level
                // one next to a project-local one, say) must not wipe
                // the first extension's registrations.
                let tools = std::mem::take(&mut s.log.tools);
                s.registry.set_tools(&entry_clone.id, tools);
                Ok(())
            }
            Ok(Err(e)) => {
                // A run that trips the interrupt handler mid-parse comes
                // back as a plain JS error reading `interrupted`, so it
                // lands here instead of on the `Err(())` arm below and gets
                // reported as a load failure. `pi-lens` (a 4.97 MB module)
                // is the case that motivated this. The rule lives in
                // `interrupted_as_timeout`, shared with the tool path.
                if let Some(rewritten) = self.inner.interrupted_as_timeout(&e.to_string()) {
                    return Err(rewritten);
                }
                // The engine truncates a thrown message to 255 bytes, which
                // cuts off the tail of a containment refusal — the part that
                // names the boundary. If the loader recorded the reason for
                // the most recent failure, that untruncated text is the
                // better error and names the file the import came from.
                if let Some(reason) = self.inner.module_errors.take() {
                    return Err(ExtensionError::Load(format!(
                        "{}: runtime error: {}: {}",
                        entry_clone.id, source_path_text, reason
                    )));
                }
                Err(ExtensionError::Load(format!("{}: {}", entry_clone.id, e)))
            }
            Err(()) => Err(ExtensionError::Timeout(timeout)),
        }
    }

    /// Load native extensions from a list of paths.
    ///
    /// Each path is a shared library (driven through `pi_native_init`) or
    /// a descriptor JSON. The loaded extensions join
    /// [`JsExtensionHost::registered_tools`] / event dispatch alongside
    /// the JS ones. Returns the ids of the extensions that loaded plus
    /// per-path failures, so one broken `.dylib` is reported without
    /// discarding the rest.
    pub fn load_native(
        &self,
        paths: &[std::path::PathBuf],
    ) -> (Vec<String>, Vec<(std::path::PathBuf, ExtensionError)>) {
        let (loaded, errors) = crate::native_runtime::load_native_extensions_from_specs(paths);
        let mut ids = Vec::new();
        let mut state = self.inner.state.lock();
        for ext in loaded {
            ids.push(ext.descriptor.id.clone());
            tracing::info!(
                target: "pi_extension",
                id = %ext.descriptor.id,
                path = %ext.source.display(),
                has_library = ext.has_library(),
                tools = ext.descriptor.tools.len(),
                "native extension loaded"
            );
            state.native_extensions.push(Arc::new(ext));
        }
        (ids, errors)
    }

    /// Register a pure JS module under `id` and return its captured
    /// export names.
    ///
    /// A pure module is one whose exports are stateless functions the
    /// host wants to call synchronously without going through the RPC
    /// hostcall lane (e.g. grok-mermaid's `render(src) -> MermaidArt`).
    /// Unlike [`Self::load`], the module does *not* register tools,
    /// commands, hooks, or session lifecycle callbacks — `pi` is
    /// installed but never invoked. The shim's `_pi_register_pure`
    /// evaluates the source with the same ESM rewrite as
    /// `_pi_load_extension`, captures the named exports at the end of
    /// the body (so `const` bindings are out of TDZ), and stashes them
    /// under `id` for later [`Self::invoke_pure`] calls.
    ///
    /// The returned `Vec<String>` lists the export names in source
    /// order; the same names are accepted by `invoke_pure`. Re-calling
    /// with the same `id` overwrites the previous registration.
    ///
    /// `source` is the module text; `path` is forwarded to `import.meta`
    /// for diagnostics (use `""` for an inline module).
    pub async fn load_pure(
        &self,
        id: &str,
        source: &str,
        path: &str,
    ) -> Result<Vec<String>, ExtensionError> {
        if id.is_empty() {
            return Err(ExtensionError::Load(
                "_pi_register_pure: id must be a non-empty string".to_string(),
            ));
        }
        let context = self.inner.context.clone();
        let timeout = self.inner.timeout;
        let id_owned = id.to_string();

        // The module needs a name: `import.meta.url` derives from it and an
        // error names it. A caller with no path gets a synthetic one, which
        // is the same statement the shim made with `<inline pure module>`.
        let name = if path.is_empty() {
            format!("pi://pure/{id}")
        } else {
            path.to_string()
        };
        let name_path = std::path::PathBuf::from(&name);

        // Same pipeline as an extension entry: TS strip, type-only erase,
        // then the CommonJS transform. The difference is what happens to the
        // evaluated module — an extension's `default` is called as a
        // factory, a pure module's namespace *is* the answer.
        let body = compile_entry(source, std::path::Path::new(&name))?;
        if let Err(reason) =
            crate::runtime::check_virtual_imports(self.inner.module_host.as_ref(), &body)
        {
            return Err(ExtensionError::Load(format!("{name}: {reason}")));
        }
        self.inner
            .module_host
            .put_entry_source(name_path.clone(), body.clone());

        let (_deadline_instant, _deadline_guard) = self.inner.arm_deadline();
        let name_for_eval = name.clone();
        let body_for_eval = body;
        let result = drive_call(
            &self.inner,
            AsyncContext::async_with(&context, async |ctx| {
                evaluate_pure_module(&ctx, &name_for_eval, &body_for_eval, &id_owned).await
            }),
        )
        .await;

        // The body has been declared; a second registration of the same path
        // reads the caller's next body rather than this one.
        self.inner.module_host.take_entry_source(&name_path);

        match result {
            Ok(Ok(names)) => Ok(names),
            Ok(Err(e)) => Err(e),
            Err(()) => Err(ExtensionError::Timeout(timeout)),
        }
    }

    /// Invoke a named export of a previously-registered pure module and
    /// decode the JS return value into `T`.
    ///
    /// `args` is the single positional argument the JS export receives;
    /// a stateless renderer like grok-mermaid expects its input string
    /// here. Pass `serde_json::Value::Null` to call with no argument.
    /// The result is the JSON the JS return value serialises to, which
    /// `T` is then deserialised from — so the caller's expected shape
    /// must match what the JS export returns.
    ///
    /// This bypasses the RPC hostcall dispatch (each `invoke_pure` is
    /// one synchronous JS call under the host deadline) so it is the
    /// right lane for libraries that already expose `render(src) ->
    /// Value` shapes. Stateful extensions (tools, commands, hooks) must
    /// keep using [`Self::execute_tool`], [`Self::execute_command`] and
    /// [`Self::emit_event`].
    pub async fn invoke_pure<T: DeserializeOwned + Send + 'static>(
        &self,
        id: &str,
        export: &str,
        args: serde_json::Value,
    ) -> Result<T, ExtensionError> {
        let context = self.inner.context.clone();
        let timeout = self.inner.timeout;
        let id_owned = id.to_string();
        let export_owned = export.to_string();
        let args_json = args.to_string();
        let (_deadline_instant, _deadline_guard) = self.inner.arm_deadline();
        let result = drive_call(
            &self.inner,
            AsyncContext::async_with(&context, async |ctx| {
                let where_ = format!("pure `{export}` of `{id_owned}`");
                let func: Function = ctx
                    .globals()
                    .get("_pi_invoke_pure")
                    .map_err(ExtensionError::from)?;
                let raw: String = func
                    .call::<_, String>((id_owned, export_owned, args_json))
                    .catch(&ctx)
                    .map_err(|caught| dispatch_error(&where_, &caught))?;
                let parsed: serde_json::Value =
                    serde_json::from_str(&raw).map_err(ExtensionError::from)?;
                if parsed.get("ok").and_then(serde_json::Value::as_bool) != Some(true) {
                    let message = parsed
                        .get("error")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("pure invocation failed")
                        .to_string();
                    return Err(ExtensionError::Runtime(message));
                }
                let result_value = parsed.get("result").cloned().ok_or_else(|| {
                    ExtensionError::Runtime("pure invocation returned no result".to_string())
                })?;
                let decoded: T =
                    serde_json::from_value(result_value).map_err(ExtensionError::from)?;
                Ok::<_, ExtensionError>(decoded)
            }),
        )
        .await;
        match result {
            Ok(Ok(value)) => Ok(value),
            Ok(Err(e)) => Err(e),
            Err(()) => Err(ExtensionError::Timeout(timeout)),
        }
    }

    /// Dispatch an [`ExtensionEvent`] to every subscribed handler in
    /// every loaded extension. Returns the dispatch summary the shim
    /// produced (number of handlers invoked, async marker, etc.).
    pub async fn emit_event(
        &self,
        event: &ExtensionEvent,
    ) -> Result<DispatchOutcome, ExtensionError> {
        self.emit_event_with(event, None, false, "").await
    }

    /// Dispatch an event with explicit context fields (mode, hasUI,
    /// cwd) supplied by the agent runtime.
    pub async fn emit_event_with(
        &self,
        event: &ExtensionEvent,
        mode: Option<&str>,
        has_ui: bool,
        cwd: &str,
    ) -> Result<DispatchOutcome, ExtensionError> {
        let mut envelope = serde_json::to_value(event).map_err(ExtensionError::from)?;
        if let Some(obj) = envelope.as_object_mut() {
            if let Some(m) = mode {
                obj.insert("_ctx_mode".into(), serde_json::Value::String(m.into()));
            }
            obj.insert("_ctx_hasUI".into(), serde_json::Value::Bool(has_ui));
            obj.insert("_ctx_cwd".into(), serde_json::Value::String(cwd.into()));
            obj.insert(
                "_ctx_projectTrusted".into(),
                serde_json::Value::Bool(self.inner.tool_context.project_trusted),
            );
        }
        let event_json = serde_json::to_string(&envelope).map_err(ExtensionError::from)?;
        let context = self.inner.context.clone();
        // An explicit `HostOptions::timeout` pins every event, because that
        // is what the caller asked for. Otherwise the event picks its own
        // tier: a fire-and-forget `message_update` must not be able to hold
        // the agent for the full actionable budget, and
        // `session_before_compact` needs room for a real compaction request.
        let timeout = self
            .inner
            .timeout_override
            .unwrap_or_else(|| Duration::from_millis(event.default_timeout_ms()));
        // Native extensions answer events in Rust, so fold their
        // responses in before the JS dispatch. A descriptor-only native
        // extension returns its canned `eventResponses` entry; a library
        // extension runs `pi_native_call("event:<name>", …)`.
        let native_outcome = self.dispatch_native_event(event.name(), &envelope);
        // Arm the interrupt deadline, then drive the dispatch under it
        // (`drive_call` extends it for an in-flight `pi.exec` with an
        // explicit `options.timeout`).
        let (_deadline_instant, _deadline_guard) = self.inner.arm_deadline_for(timeout);
        // Arm the audit actor with the subscribers of this event. An
        // event can have several, so they are joined rather than one
        // being picked arbitrarily — a wrong single attribution would
        // be worse than an obviously-compound one.
        let event_actor = self.inner.state.lock().audit_actor_for_event(event.name());
        let result = self
            .inner
            .with_actor(event_actor, async {
                drive_call(
                    &self.inner,
                    AsyncContext::async_with(&context, async |ctx| {
                        // Not `dispatch_error`, unlike the command / tool /
                        // pure sites. This closure is the one place a local
                        // of its own makes the enclosing future stop being
                        // provably `Send`: `emit_event_with` is reached
                        // through `#[async_trait]`, whose boxed future has
                        // to be `Send` for every `'js` the async context
                        // hands out *and* for the `&ExtensionEvent` /
                        // `Option<&str>` / `&str` the caller borrowed, and
                        // rustc gives up on that combination ("Send is not
                        // general enough") as soon as the closure captures
                        // anything new. Nothing is lost by it: a subscriber
                        // that throws is reported by the shim as
                        // `DispatchOutcome.errored`, message and all, and
                        // this arm only sees a failure of the dispatch
                        // itself.
                        let dispatch: Function = ctx
                            .globals()
                            .get("_pi_dispatch")
                            .map_err(ExtensionError::from)?;
                        let raw_promise: MaybePromise = dispatch
                            .call::<_, MaybePromise>((event_json,))
                            .catch(&ctx)
                            .map_err(ExtensionError::from)?;
                        let raw: String = raw_promise
                            .into_future()
                            .await
                            .map_err(ExtensionError::from)?;
                        let outcome: DispatchOutcome =
                            serde_json::from_str(&raw).map_err(ExtensionError::from)?;
                        Ok::<_, ExtensionError>(outcome)
                    }),
                )
                .await
            })
            .await;
        match result {
            Ok(Ok(mut outcome)) => {
                if let Some(native) = native_outcome {
                    outcome.subscribers += native.subscribers;
                    outcome.handled = outcome.handled || native.handled;
                    outcome.results.extend(native.results);
                }
                Ok(outcome)
            }
            Ok(Err(e)) => Err(ExtensionError::Runtime(e.to_string())),
            Err(()) => Err(ExtensionError::Timeout(timeout)),
        }
    }

    /// Run every native extension subscribed to `event_name`.
    ///
    /// Returns `None` when nothing native subscribed, so the common case
    /// (no native extensions) adds no allocation. A handler that throws
    /// is reported through [`DispatchOutcome::results`] as an error
    /// object rather than failing the whole dispatch: one bad native
    /// extension must not stop the JS handlers from running.
    fn dispatch_native_event(
        &self,
        event_name: &str,
        envelope: &serde_json::Value,
    ) -> Option<DispatchOutcome> {
        let subscribers: Vec<Arc<crate::native_runtime::LoadedNativeExtension>> = self
            .inner
            .state
            .lock()
            .native_extensions
            .iter()
            .filter(|ext| ext.descriptor.event_hooks.iter().any(|h| h == event_name))
            .cloned()
            .collect();
        if subscribers.is_empty() {
            return None;
        }
        let mut outcome = DispatchOutcome {
            handled: true,
            ..DispatchOutcome::default()
        };
        for ext in subscribers {
            outcome.subscribers += 1;
            // Each iteration arms and restores around its own call. A shared
            // `set`/`clear = None` pair would leak the last subscriber's
            // identity into whatever dispatched this event.
            let event_actor = Some(ext.descriptor.id.clone());
            let response = self.inner.with_actor_sync(event_actor, || {
                if let Some(canned) = ext.descriptor.event_responses.get(event_name) {
                    Ok(canned.clone())
                } else if ext.has_library() {
                    ext.call(
                        &format!("event:{event_name}"),
                        &serde_json::to_string(envelope).unwrap_or_else(|_| "null".to_string()),
                    )
                } else {
                    Ok(serde_json::json!({
                        "type": event_name,
                        "native": true,
                        "extensionId": ext.descriptor.id,
                    }))
                }
            });
            outcome.results.push(match response {
                Ok(value) => value,
                Err(err) => serde_json::json!({
                    "error": err.to_string(),
                    "extensionId": ext.descriptor.id,
                }),
            });
        }
        Some(outcome)
    }

    /// Execute a registered tool by name with the given arguments
    /// (as JSON). Returns the [`ToolExecutionOutcome`] the JS-side
    /// `execute` produced.
    ///
    /// Uses an empty tool-call id. Callers that have the real id from
    /// the agent's [`ToolCall`](pi_protocol::ToolCall) should use
    /// [`JsExtensionHost::execute_tool_with_id`], so an upstream
    /// extension's `execute(toolCallId, …)` sees it.
    pub async fn execute_tool(
        &self,
        name: &str,
        args_json: &str,
    ) -> Result<ToolExecutionOutcome, ExtensionError> {
        self.execute_tool_with_id(name, args_json, "").await
    }

    /// Like [`JsExtensionHost::execute_tool`], but passes `tool_call_id`
    /// through to the extension's `execute(toolCallId, …)`.
    ///
    /// Upstream `ToolDefinition.execute` is positional
    /// (`execute(toolCallId, params, signal, onUpdate, ctx)`); a
    /// verbatim upstream extension reads that first argument, so the
    /// agent's real id has to reach it.
    pub async fn execute_tool_with_id(
        &self,
        name: &str,
        args_json: &str,
        tool_call_id: &str,
    ) -> Result<ToolExecutionOutcome, ExtensionError> {
        // A native extension's tools run in Rust, not through QuickJS,
        // so they never reach `_pi_execute_tool`. Route them first: a
        // native tool name is not in the JS registry, so without this
        // the call would fall through to an "unknown tool" error.
        if let Some(native) = self.native_tool_owner(name) {
            let args: serde_json::Value = serde_json::from_str(args_json)
                .map_err(|err| ExtensionError::Protocol(err.to_string()))?;
            // Attribute a mutation made from a native handler to the
            // native extension, mirroring the JS path's audit arming.
            let native_actor = Some(native.descriptor.id.clone());
            let value = self
                .inner
                .with_actor(native_actor, async { native.execute_tool(name, &args) })
                .await;
            return value.map(|value| ToolExecutionOutcome {
                content: value
                    .get("content")
                    .and_then(|c| serde_json::from_value(c.clone()).ok())
                    .unwrap_or_default(),
                details: value.get("details").cloned(),
                is_error: false,
            });
        }
        let context = self.inner.context.clone();
        let timeout = self.inner.timeout;
        let name = name.to_string();
        let args = args_json.to_string();
        let tool_call_id = tool_call_id.to_string();
        // Arm the interrupt deadline, then drive the tool under it
        // (`drive_call` extends it for an in-flight `pi.exec` with an
        // explicit `options.timeout`).
        let (_deadline_instant, _deadline_guard) = self.inner.arm_deadline();
        // Same audit arming as `execute_command`: the tool's owner is
        // already in the registry, so a `pi.sendUserMessage` from a
        // tool's `execute` is attributed to the extension that
        // registered the tool. Read the owner before arming — the guard
        // takes the same lock.
        let tool_owner = self.inner.state.lock().registry.tool_owner(&name);
        let result = self
            .inner
            .with_actor(tool_owner, async {
                drive_call(
                    &self.inner,
                    AsyncContext::async_with(&context, async |ctx| {
                        let where_ = format!("tool `{name}`");
                        let exec: Function = ctx
                            .globals()
                            .get("_pi_execute_tool")
                            .map_err(ExtensionError::from)?;
                        let raw_promise: MaybePromise = exec
                            .call::<_, MaybePromise>((name, args, tool_call_id))
                            .catch(&ctx)
                            .map_err(|caught| dispatch_error(&where_, &caught))?;
                        let raw: String = match raw_promise.into_future().await {
                            Ok(raw) => raw,
                            Err(err) => return Err(extension_error_from(&ctx, err, &where_)),
                        };
                        let outcome: ToolExecutionOutcome =
                            serde_json::from_str(&raw).map_err(ExtensionError::from)?;
                        Ok::<_, ExtensionError>(outcome)
                    }),
                )
                .await
            })
            .await;
        match result {
            Ok(Ok(outcome)) => Ok(outcome),
            Ok(Err(e)) => {
                // The same interrupt-handler race the load path has, reached
                // here by a dispatch that ran out of budget mid-execution.
                // Reported as a Runtime error it reads as "your extension is
                // broken" when the truth is "it was too slow" — and it only
                // surfaces under load, because that is when the race is
                // winnable. The rule lives in `interrupted_as_timeout`, so
                // every dispatch path classifies it the same way.
                if let Some(rewritten) = self.inner.interrupted_as_timeout(&e.to_string()) {
                    return Err(rewritten);
                }
                Err(ExtensionError::Runtime(e.to_string()))
            }
            Err(()) => Err(ExtensionError::Timeout(timeout)),
        }
    }

    /// Run a registered tool's optional `prepareArguments` shim over raw
    /// argument JSON, returning the rewritten arguments.
    ///
    /// Upstream runs this before schema validation
    /// (`packages/agent/src/agent-loop.ts:594-597`) so a tool that accepts a
    /// legacy argument shape can normalise it first. This host has no
    /// TypeBox validation step, so the caller
    /// ([`pi-coding-agent`'s extension tool executor]) runs this before its
    /// coercion pass instead — the same relative position, the closest
    /// equivalent a coercion-only pipeline can offer.
    ///
    /// * `Ok(None)` — the tool declares no shim, or is not a JS tool.
    /// * `Ok(Some(value))` — the shim ran and returned `value`.
    /// * `Err(_)` — the shim threw, or returned something that is not JSON.
    ///   The caller reports this as the tool call's error, which is the
    ///   shape an upstream validation failure would take.
    pub async fn prepare_tool_arguments(
        &self,
        name: &str,
        args_json: &str,
    ) -> Result<Option<serde_json::Value>, ExtensionError> {
        // A native extension never registers a JS entry, so the JS global
        // answers `prepared: false` for it; routing around the engine keeps
        // the call cheap and the answer identical.
        if self.native_tool_owner(name).is_some() {
            return Ok(None);
        }
        let context = self.inner.context.clone();
        let timeout = self.inner.timeout;
        let name = name.to_string();
        let args = args_json.to_string();
        let (_deadline_instant, _deadline_guard) = self.inner.arm_deadline();
        let result = drive_call(
            &self.inner,
            AsyncContext::async_with(&context, async |ctx| {
                let where_ = format!("tool `{name}`");
                let prepare: Function = ctx
                    .globals()
                    .get("_pi_prepare_tool_arguments")
                    .map_err(ExtensionError::from)?;
                let raw_promise: MaybePromise = prepare
                    .call::<_, MaybePromise>((name, args))
                    .catch(&ctx)
                    .map_err(|caught| dispatch_error(&where_, &caught))?;
                let raw: String = match raw_promise.into_future().await {
                    Ok(raw) => raw,
                    Err(err) => return Err(extension_error_from(&ctx, err, &where_)),
                };
                let reply: serde_json::Value =
                    serde_json::from_str(&raw).map_err(ExtensionError::from)?;
                if reply.get("ok").and_then(serde_json::Value::as_bool) != Some(true) {
                    return Err(ExtensionError::Runtime(format!(
                        "{where_}: prepareArguments: {}",
                        reply
                            .get("error")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or("unknown error")
                    )));
                }
                if reply.get("prepared").and_then(serde_json::Value::as_bool) != Some(true) {
                    return Ok(None);
                }
                Ok(Some(
                    reply
                        .get("arguments")
                        .cloned()
                        .unwrap_or(serde_json::Value::Null),
                ))
            }),
        )
        .await;
        match result {
            Ok(Ok(value)) => Ok(value),
            Ok(Err(e)) => {
                if let Some(rewritten) = self.inner.interrupted_as_timeout(&e.to_string()) {
                    return Err(rewritten);
                }
                Err(ExtensionError::Runtime(e.to_string()))
            }
            Err(()) => Err(ExtensionError::Timeout(timeout)),
        }
    }

    /// Run one of the JS shim entry points that answer a tool-definition callback
    /// (`_pi_prepare_loadout`, `_pi_tool_reaches`) and return its `{ ok, ... }` reply.
    ///
    /// `Ok(None)` for a native tool (it never registers a JS entry) and when the tool declares no
    /// such callback (`present: false`). `Err(_)` when the callback threw or did not return JSON.
    async fn call_tool_callback(
        &self,
        global: String,
        what: String,
        name: String,
        payload: String,
    ) -> Result<Option<serde_json::Value>, ExtensionError> {
        if self.native_tool_owner(&name).is_some() {
            return Ok(None);
        }
        let context = self.inner.context.clone();
        let timeout = self.inner.timeout;
        let (_deadline_instant, _deadline_guard) = self.inner.arm_deadline();
        let result = drive_call(
            &self.inner,
            AsyncContext::async_with(&context, async |ctx| {
                let where_ = format!("tool `{name}`");
                let failure = format!("{where_}: {what}");
                drop(what);
                let call: Function = ctx.globals().get(global).map_err(ExtensionError::from)?;
                let raw_promise: MaybePromise = call
                    .call::<_, MaybePromise>((name, payload))
                    .catch(&ctx)
                    .map_err(|caught| dispatch_error(&where_, &caught))?;
                let raw: String = match raw_promise.into_future().await {
                    Ok(raw) => raw,
                    Err(err) => return Err(extension_error_from(&ctx, err, &where_)),
                };
                let reply: serde_json::Value =
                    serde_json::from_str(&raw).map_err(ExtensionError::from)?;
                if reply.get("ok").and_then(serde_json::Value::as_bool) != Some(true) {
                    return Err(ExtensionError::Runtime(format!(
                        "{failure}: {}",
                        reply
                            .get("error")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or("unknown error")
                    )));
                }
                if reply.get("present").and_then(serde_json::Value::as_bool) != Some(true) {
                    return Ok(None);
                }
                Ok(Some(reply))
            }),
        )
        .await;
        match result {
            Ok(Ok(value)) => Ok(value),
            Ok(Err(e)) => {
                if let Some(rewritten) = self.inner.interrupted_as_timeout(&e.to_string()) {
                    return Err(rewritten);
                }
                Err(ExtensionError::Runtime(e.to_string()))
            }
            Err(()) => Err(ExtensionError::Timeout(timeout)),
        }
    }

    /// Run a registered tool's optional `prepareLoadout` over the loadout JSON (upstream
    /// `ToolDefinition.prepareLoadout`, called whenever the active tools change).
    ///
    /// `Ok(Some(changes))` is the `{ descriptions?, hiddenDeclarations? }` it returned (an empty
    /// object when it returned nothing); `Ok(None)` when the tool declares no such callback.
    pub async fn prepare_loadout(
        &self,
        name: &str,
        loadout_json: &str,
    ) -> Result<Option<serde_json::Value>, ExtensionError> {
        Ok(self
            .call_tool_callback(
                "_pi_prepare_loadout".to_string(),
                "prepareLoadout".to_string(),
                name.to_string(),
                loadout_json.to_string(),
            )
            .await?
            .map(|reply| {
                reply
                    .get("changes")
                    .cloned()
                    .unwrap_or_else(|| serde_json::json!({}))
            }))
    }

    /// Run a registered tool's optional `reachesTools` over the call's input (upstream
    /// `ToolDefinition.reachesTools`): `"all"` or the words that may name the tools it reaches.
    ///
    /// `Ok(None)` when the tool declares no such callback.
    pub async fn tool_reaches(
        &self,
        name: &str,
        input_json: &str,
    ) -> Result<Option<serde_json::Value>, ExtensionError> {
        Ok(self
            .call_tool_callback(
                "_pi_tool_reaches".to_string(),
                "reachesTools".to_string(),
                name.to_string(),
                input_json.to_string(),
            )
            .await?
            .map(|reply| {
                reply
                    .get("reach")
                    .cloned()
                    .unwrap_or(serde_json::Value::Null)
            }))
    }

    /// The autocomplete registration generation.
    ///
    /// Bumped by the shim's `ctx.ui.addAutocompleteProvider` (through the
    /// synchronous `host_ui_autocomplete` import). An interactive loop that
    /// installed the composed provider caches the value it last saw and
    /// rebuilds when it changes, so a wrapper registered *after* startup is
    /// still reflected in the editor's trigger table.
    pub fn autocomplete_generation(&self) -> u64 {
        self.inner.autocomplete_generation.load(Ordering::Relaxed)
    }

    /// Whether a built-in provider was injected (see
    /// [`HostOptions::autocomplete_base`]).
    pub fn has_autocomplete_base(&self) -> bool {
        self.inner.autocomplete_base.is_some()
    }

    /// Whether a keybinding resolver was injected (see
    /// [`HostOptions::keybinding_resolver`]).
    pub fn has_keybinding_resolver(&self) -> bool {
        self.inner.keybinding_resolver.is_some()
    }

    /// The keys bound to `keybinding`, or `None` when no resolver was
    /// installed.
    ///
    /// `Some(vec![])` and `None` are different answers: the first is upstream's
    /// own answer for a keybinding nothing is bound to, the second means this
    /// host cannot answer at all. The shim keeps them apart on purpose.
    pub fn keys_for(&self, keybinding: &str) -> Option<Vec<String>> {
        self.inner
            .keybinding_resolver
            .as_ref()
            .map(|resolver| resolver.keys_for(keybinding))
    }

    /// Invoke the extension autocomplete chain.
    ///
    /// `op` is one of `rebuild` / `getSuggestions` / `applyCompletion` /
    /// `shouldTriggerFileCompletion`; the returned string is the shim's JSON
    /// envelope. Synchronous provider callbacks answer in the *same* turn; a
    /// callback that returns a Promise is awaited, bounded by the host's
    /// per-call deadline.
    pub async fn autocomplete_call(
        &self,
        op: &str,
        payload_json: &str,
    ) -> Result<String, ExtensionError> {
        let context = self.inner.context.clone();
        let timeout = self.inner.timeout;
        let op = op.to_string();
        let payload = payload_json.to_string();
        let (_deadline_instant, _deadline_guard) = self.inner.arm_deadline();
        let result = drive_call(
            &self.inner,
            AsyncContext::async_with(&context, async |ctx| {
                let call: Function = ctx
                    .globals()
                    .get("_pi_autocomplete_call")
                    .map_err(ExtensionError::from)?;
                // A plain string when every provider callback is synchronous,
                // a promise of one when a callback returned a Promise.
                let reply: MaybePromise = call
                    .call::<_, MaybePromise>((op, payload))
                    .catch(&ctx)
                    .map_err(|e| ExtensionError::Runtime(e.to_string()))?;
                let raw: String = reply
                    .into_future()
                    .await
                    .catch(&ctx)
                    .map_err(|e| ExtensionError::Runtime(e.to_string()))?;
                Ok::<_, ExtensionError>(raw)
            }),
        )
        .await;
        match result {
            Ok(Ok(raw)) => Ok(raw),
            Ok(Err(e)) => Err(e),
            Err(()) => Err(ExtensionError::Timeout(timeout)),
        }
    }

    /// Rebuild the JS-side wrapper chain against the installed base provider
    /// and report the chain's deduplicated trigger characters — upstream
    /// `setupAutocompleteProvider`'s `[...new Set(triggerCharacters)]`
    /// (`interactive-mode.ts:736-743`).
    ///
    /// An empty vector means "no wrapper contributed a trigger character",
    /// which is also the answer when no wrapper is registered at all.
    pub async fn autocomplete_rebuild(&self) -> Result<Vec<char>, ExtensionError> {
        let raw = self.autocomplete_call("rebuild", "{}").await?;
        let parsed: serde_json::Value = serde_json::from_str(&raw).map_err(ExtensionError::from)?;
        let triggers = parsed
            .get("triggerCharacters")
            .and_then(|value| value.as_array())
            .map(|array| {
                array
                    .iter()
                    .filter_map(|value| value.as_str())
                    .filter_map(|value| value.chars().next())
                    .collect()
            })
            .unwrap_or_default();
        Ok(triggers)
    }

    /// List the names of every tool registered so far.
    pub async fn registered_tool_names(&self) -> Vec<String> {
        let context = self.inner.context.clone();
        AsyncContext::async_with(&context, async |ctx| {
            let func: Function = ctx
                .globals()
                .get("_pi_registered_tools")
                .map_err(ExtensionError::from)?;
            let raw: String = func.call::<_, String>(()).map_err(ExtensionError::from)?;
            let parsed: serde_json::Value =
                serde_json::from_str(&raw).map_err(ExtensionError::from)?;
            let names = parsed
                .get("tools")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(str::to_owned))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            Ok::<_, ExtensionError>(names)
        })
        .await
        .unwrap_or_default()
    }

    /// The CLI flags every loaded extension declared with
    /// `pi.registerFlag`, in registration order — what `pi --help` lists and
    /// what the CLI checks unknown `--flag`s against.
    pub async fn registered_flags(&self) -> Vec<crate::cli_flags::RegisteredFlag> {
        let context = self.inner.context.clone();
        AsyncContext::async_with(&context, async |ctx| {
            let func: Function = ctx
                .globals()
                .get("_pi_registered_flags")
                .map_err(ExtensionError::from)?;
            let raw: String = func.call::<_, String>(()).map_err(ExtensionError::from)?;
            let parsed: serde_json::Value =
                serde_json::from_str(&raw).map_err(ExtensionError::from)?;
            let flags = parsed
                .get("flags")
                .cloned()
                .map(serde_json::from_value::<Vec<crate::cli_flags::RegisteredFlag>>)
                .transpose()
                .map_err(ExtensionError::from)?
                .unwrap_or_default();
            Ok::<_, ExtensionError>(flags)
        })
        .await
        .unwrap_or_default()
    }

    /// MCP servers extensions registered with `pi.registerMcpServer` and not
    /// unregistered since, in registration order.
    pub async fn registered_mcp_servers(&self) -> Vec<RegisteredMcpServer> {
        let context = self.inner.context.clone();
        AsyncContext::async_with(&context, async |ctx| {
            let func: Function = ctx
                .globals()
                .get("__pi_registered_mcp_servers")
                .map_err(ExtensionError::from)?;
            let raw: String = func.call::<_, String>(()).map_err(ExtensionError::from)?;
            let servers = serde_json::from_str::<Vec<RegisteredMcpServer>>(&raw)
                .map_err(ExtensionError::from)?;
            Ok::<_, ExtensionError>(servers)
        })
        .await
        .unwrap_or_default()
    }

    /// Virtual models extensions registered with `pi.registerVirtualModel`
    /// and not unregistered since, in registration order.
    pub async fn registered_virtual_models(&self) -> Vec<RegisteredVirtualModel> {
        let context = self.inner.context.clone();
        AsyncContext::async_with(&context, async |ctx| {
            let func: Function = ctx
                .globals()
                .get("__pi_registered_virtual_models")
                .map_err(ExtensionError::from)?;
            let raw: String = func.call::<_, String>(()).map_err(ExtensionError::from)?;
            let models = serde_json::from_str::<Vec<RegisteredVirtualModel>>(&raw)
                .map_err(ExtensionError::from)?;
            Ok::<_, ExtensionError>(models)
        })
        .await
        .unwrap_or_default()
    }

    /// Ask the extension that registered `provider/id` to route one request
    /// (`route(request, ctx)`), and answer the `ModelRoute` it returned
    /// (`{model, thinkingLevel, state?}`).
    ///
    /// `request` is the upstream `ModelRouteRequest` in JSON form. An
    /// unknown virtual model, a router that throws, and a malformed route are
    /// all `Err` with a readable message; the caller decides how a failed
    /// route is reported (upstream leaves the virtual model on the message).
    pub async fn route_virtual_model(
        &self,
        provider: &str,
        id: &str,
        request: &serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        let context = self.inner.context.clone();
        let timeout = self.inner.timeout;
        let provider = provider.to_string();
        let id = id.to_string();
        let request_json = request.to_string();
        let (_deadline_instant, _deadline_guard) = self.inner.arm_deadline();
        let owner = self.virtual_model_owner(&provider, &id).await;
        let result = self
            .inner
            .with_actor(owner, async {
                drive_call(
                    &self.inner,
                    AsyncContext::async_with(&context, async |ctx| {
                        let where_ = "virtual model route".to_string();
                        let route: Function = ctx
                            .globals()
                            .get("__pi_virtual_model_route")
                            .map_err(ExtensionError::from)?;
                        let raw_promise: MaybePromise = route
                            .call::<_, MaybePromise>((provider, id, request_json))
                            .catch(&ctx)
                            .map_err(|caught| dispatch_error(&where_, &caught))?;
                        let raw: String = match raw_promise.into_future().await {
                            Ok(raw) => raw,
                            Err(err) => return Err(extension_error_from(&ctx, err, &where_)),
                        };
                        Ok::<_, ExtensionError>(raw)
                    }),
                )
                .await
            })
            .await;
        let raw = match result {
            Ok(Ok(raw)) => raw,
            Ok(Err(error)) => return Err(error.to_string()),
            Err(()) => return Err(ExtensionError::Timeout(timeout).to_string()),
        };
        let envelope: serde_json::Value =
            serde_json::from_str(&raw).map_err(|error| error.to_string())?;
        if envelope.get("ok").and_then(|ok| ok.as_bool()) == Some(true) {
            Ok(envelope
                .get("route")
                .cloned()
                .unwrap_or(serde_json::Value::Null))
        } else {
            Err(envelope
                .get("error")
                .and_then(|error| error.as_str())
                .unwrap_or("virtual model routing failed")
                .to_string())
        }
    }

    /// The registering extension of one virtual model, for audit attribution.
    async fn virtual_model_owner(&self, provider: &str, id: &str) -> Option<String> {
        self.registered_virtual_models()
            .await
            .into_iter()
            .find(|model| model.provider == provider && model.id == id)
            .map(|model| model.extension_path)
            .filter(|path| !path.is_empty() && path != "<unknown>")
    }

    /// The `images` / `classifiers` API ids the extension that registered `provider` supplied
    /// implementations for. Empty for an unknown provider or one that supplied none.
    pub async fn registered_provider_apis(&self, provider: &str) -> RegisteredProviderApis {
        let context = self.inner.context.clone();
        let provider = provider.to_string();
        AsyncContext::async_with(&context, async |ctx| {
            let func: Function = ctx
                .globals()
                .get("__pi_registered_provider_apis")
                .map_err(ExtensionError::from)?;
            let raw: String = func
                .call::<_, String>((provider,))
                .map_err(ExtensionError::from)?;
            let apis = serde_json::from_str::<RegisteredProviderApis>(&raw)
                .map_err(ExtensionError::from)?;
            Ok::<_, ExtensionError>(apis)
        })
        .await
        .unwrap_or_default()
    }

    /// How many resolvers extensions registered with
    /// `pi.registerToolRenderer`. The resolvers themselves run inside
    /// [`Self::render_tool`].
    pub async fn tool_renderer_resolver_count(&self) -> usize {
        let context = self.inner.context.clone();
        AsyncContext::async_with(&context, async |ctx| {
            let func: Function = ctx
                .globals()
                .get("__pi_registered_tool_renderer_count")
                .map_err(ExtensionError::from)?;
            let count: u32 = func.call::<_, u32>(()).map_err(ExtensionError::from)?;
            Ok::<_, ExtensionError>(count as usize)
        })
        .await
        .unwrap_or(0)
    }

    /// List the prompt contributions of every tool registered via
    /// `pi.registerTool`, in registration order. Used to describe
    /// extension tools in the system prompt.
    pub async fn registered_tool_prompts(&self) -> Vec<RegisteredToolPrompt> {
        let context = self.inner.context.clone();
        AsyncContext::async_with(&context, async |ctx| {
            let func: Function = ctx
                .globals()
                .get("_pi_registered_tool_prompts")
                .map_err(ExtensionError::from)?;
            let raw: String = func.call::<_, String>(()).map_err(ExtensionError::from)?;
            let parsed: serde_json::Value =
                serde_json::from_str(&raw).map_err(ExtensionError::from)?;
            let tools = parsed
                .get("tools")
                .cloned()
                .map(serde_json::from_value::<Vec<RegisteredToolPrompt>>)
                .transpose()
                .map_err(ExtensionError::from)?
                .unwrap_or_default();
            Ok::<_, ExtensionError>(tools)
        })
        .await
        .unwrap_or_default()
    }

    /// List the event names with at least one registered handler.
    pub async fn known_event_names(&self) -> Vec<String> {
        let context = self.inner.context.clone();
        AsyncContext::async_with(&context, async |ctx| {
            let func: Function = ctx
                .globals()
                .get("_pi_known_event_names")
                .map_err(ExtensionError::from)?;
            let raw: String = func.call::<_, String>(()).map_err(ExtensionError::from)?;
            let parsed: serde_json::Value =
                serde_json::from_str(&raw).map_err(ExtensionError::from)?;
            let names = parsed
                .get("events")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(str::to_owned))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            Ok::<_, ExtensionError>(names)
        })
        .await
        .unwrap_or_default()
    }
}

/// What the `ctx.ui.onTerminalInput` handlers did with one input chunk.
///
/// Upstream's `TerminalInputHandler` (`types.ts:115`) answers
/// `{ consume?, data? } | undefined`, and the two halves mean different
/// things: `data` replaces what the editor receives, `consume` swallows it.
/// Both are carried out of the shim rather than folded into a single
/// boolean, because "claimed" and "rewritten" are different decisions a
/// driver has to make differently.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TerminalInputOutcome {
    /// A handler returned `{ consume: true }`.
    pub consume: bool,
    /// A handler replaced the input; `None` means it passed through.
    pub data: Option<String>,
}

/// Summary of a `_pi_dispatch` call as returned by the shim.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct DispatchOutcome {
    /// Whether the extension had any handler for this event.
    pub handled: bool,
    /// Number of handlers that ran (sync portion).
    #[serde(default)]
    pub subscribers: usize,
    /// Synchronous results the handlers returned, in registration
    /// order. Handlers that returned a thenable show up as
    /// `{"async": true}`.
    #[serde(default)]
    pub results: Vec<serde_json::Value>,
    /// First handler-level error the shim caught, if any.
    #[serde(default)]
    pub errored: Option<DispatchError>,
    /// Every handler error, in handler order. A throwing handler does not
    /// stop the handlers after it (except for `tool_call` / `user_bash`, where
    /// the throw propagates), so one event can report several.
    #[serde(default)]
    pub errors: Vec<DispatchError>,
    /// The event object the handlers received, after any in-place
    /// mutation they performed.
    ///
    /// Upstream hooks patch tool arguments by mutating `event.input`
    /// (`packages/coding-agent/src/core/extensions/types.ts`:
    /// "To modify arguments, mutate `event.input` in place instead"). The
    /// shim hands each handler the same parsed object and echoes it back
    /// here, so the host can read the patched arguments. Only the
    /// successful dispatch path carries it; `None` means "no handler
    /// touched anything", which is also what an older shim returns.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event: Option<serde_json::Value>,
}

impl DispatchOutcome {
    /// Fold per-slot dispatch outcomes into one host-wide summary.
    /// The isolated host runs `_pi_dispatch` once per extension; this
    /// collapses the N outcomes into the shape the shared host returns
    /// (one `handled` flag, the union of subscribers / results, the
    /// first error, the last mutated event).
    pub fn aggregate(outcomes: &[DispatchOutcome]) -> DispatchOutcome {
        let mut out = DispatchOutcome::default();
        for o in outcomes {
            out.handled = out.handled || o.handled;
            out.subscribers += o.subscribers;
            out.results.extend(o.results.iter().cloned());
            if out.errored.is_none() && o.errored.is_some() {
                out.errored = o.errored.clone();
            }
            out.errors.extend(o.errors.iter().cloned());
            if o.event.is_some() {
                out.event = o.event.clone();
            }
        }
        out
    }
}

/// Failure surfaced by a JS-side handler.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DispatchError {
    /// Error message raised by the JS handler (stringified).
    #[serde(default)]
    pub message: String,
}

/// Extra resource paths an extension advertised from a
/// `resources_discover` handler.
///
/// Rust port of the `ResourcesDiscoverResult` the upstream
/// `ExtensionRunner.emitResourcesDiscover` collects. Relative paths are
/// resolved against the session `cwd` by the loader that consumes them,
/// matching upstream's `resolveResourcePath`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DiscoveredResources {
    /// Skill files / directories to load in addition to the defaults.
    pub skill_paths: Vec<PathBuf>,
    /// Prompt template files / directories to load in addition.
    pub prompt_paths: Vec<PathBuf>,
    /// Theme files. Collected for parity with upstream; the Rust TUI has
    /// no theme system yet, so nothing consumes them.
    pub theme_paths: Vec<PathBuf>,
}

impl DiscoveredResources {
    /// True when no extension contributed anything: the caller can skip
    /// re-deriving its resource bundle entirely.
    pub fn is_empty(&self) -> bool {
        self.skill_paths.is_empty() && self.prompt_paths.is_empty() && self.theme_paths.is_empty()
    }

    /// Fold one extension's JSON result into the accumulator.
    ///
    /// A handler returns `{ skillPaths?, promptPaths?, themePaths? }`;
    /// anything else (a bare string, `null`, a number) is ignored
    /// instead of failing the whole discovery pass, because a single
    /// misbehaving extension must not take away the paths its peers
    /// returned.
    pub fn absorb_value(&mut self, value: &serde_json::Value) {
        let Some(object) = value.as_object() else {
            return;
        };
        collect_paths(object.get("skillPaths"), &mut self.skill_paths);
        collect_paths(object.get("promptPaths"), &mut self.prompt_paths);
        collect_paths(object.get("themePaths"), &mut self.theme_paths);
    }

    /// Build the aggregate from a `_pi_dispatch` summary, dropping the
    /// duplicate paths two handlers may both advertise.
    pub fn from_dispatch(outcome: &DispatchOutcome) -> Self {
        let mut discovered = Self::default();
        for result in &outcome.results {
            discovered.absorb_value(result);
        }
        discovered.dedup();
        discovered
    }

    /// Remove duplicate paths while keeping first-seen order (upstream
    /// `mergePaths`).
    pub fn dedup(&mut self) {
        dedup_paths(&mut self.skill_paths);
        dedup_paths(&mut self.prompt_paths);
        dedup_paths(&mut self.theme_paths);
    }
}

fn collect_paths(value: Option<&serde_json::Value>, out: &mut Vec<PathBuf>) {
    let Some(entries) = value.and_then(serde_json::Value::as_array) else {
        return;
    };
    for entry in entries {
        // Upstream entries are plain strings. Accept `{ "path": "..." }`
        // too: that is the shape the runner wraps them into internally, so
        // an extension that echoes it back still works.
        let raw = match entry {
            serde_json::Value::String(path) => Some(path.as_str()),
            serde_json::Value::Object(object) => object.get("path").and_then(|p| p.as_str()),
            _ => None,
        };
        if let Some(path) = raw {
            let trimmed = path.trim();
            if !trimmed.is_empty() {
                out.push(PathBuf::from(trimmed));
            }
        }
    }
}

fn dedup_paths(paths: &mut Vec<PathBuf>) {
    let mut seen: Vec<PathBuf> = Vec::with_capacity(paths.len());
    paths.retain(|path| {
        if seen.contains(path) {
            return false;
        }
        seen.push(path.clone());
        true
    });
}

/// Result of invoking a registered tool's JS execute function.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ToolExecutionOutcome {
    /// Whether the tool surfaced an error result.
    #[serde(default)]
    pub is_error: bool,
    /// Content blocks produced by the tool. Each entry must round-trip
    /// through [`pi_protocol::Content`].
    #[serde(default)]
    pub content: Vec<serde_json::Value>,
    /// Optional structured details surfaced by the tool.
    #[serde(default)]
    pub details: Option<serde_json::Value>,
}

// ---------------------------------------------------------------------------
// Host import bodies.
//
// These are written as plain async fns so the closure wrapping in
// `install_imports` doesn't have to spell out the Future return type
// each time — `Func::from(|a, b| async_fn(a, b, ...))` works because the
// closure's return type is the Future returned by `async_fn`, satisfying
// `Async<F>: IntoJsFunc`.
// ---------------------------------------------------------------------------

async fn host_confirm_impl(
    title: String,
    body: String,
    ui_tx: mpsc::UnboundedSender<UiRequestEnvelope>,
    state: Arc<Mutex<HostState>>,
    inner: Arc<Inner>,
) -> rquickjs_core::Result<bool> {
    let (tx, rx) = oneshot::channel();
    let _ = ui_tx.send(UiRequestEnvelope {
        request: UiRequest::Confirm {
            title: title.clone(),
            body,
        },
        reply: tx,
    });
    tracing::debug!(target: "pi_extension", "waiting on confirm UI reply");
    // Armed *after* the send: a handler that answers instantly must not
    // buy the extension a free budget, and one that never answers still
    // has a human on the other end.
    let wait = UiWaitGuard::arm(&inner);
    let answer = rx
        .await
        .ok()
        .flatten()
        .and_then(|resp| match resp {
            UiResponse::Confirm { accepted } => Some(accepted),
            _ => None,
        })
        .unwrap_or(false);
    drop(wait);
    tracing::debug!(target: "pi_extension", "got confirm UI reply: {}", answer);
    state.lock().log.entries.push(AppendedEntry {
        custom_type: "ui_confirm".into(),
        data: serde_json::json!({"title": title, "accepted": answer}),
    });
    Ok(answer)
}

async fn host_input_impl(
    title: String,
    placeholder: String,
    ui_tx: mpsc::UnboundedSender<UiRequestEnvelope>,
    state: Arc<Mutex<HostState>>,
    inner: Arc<Inner>,
) -> rquickjs_core::Result<Option<String>> {
    let placeholder_opt = if placeholder.is_empty() {
        None
    } else {
        Some(placeholder)
    };
    let (tx, rx) = oneshot::channel();
    let _ = ui_tx.send(UiRequestEnvelope {
        request: UiRequest::Input {
            title: title.clone(),
            placeholder: placeholder_opt,
        },
        reply: tx,
    });
    let wait = UiWaitGuard::arm(&inner);
    let value: Option<String> = rx.await.ok().flatten().and_then(|resp| match resp {
        UiResponse::Input { value } => Some(value),
        _ => None,
    });
    drop(wait);
    state.lock().log.entries.push(AppendedEntry {
        custom_type: "ui_input".into(),
        data: serde_json::json!({"title": title, "value": value}),
    });
    Ok(value)
}

async fn host_select_impl(
    title: String,
    options_json: String,
    ui_tx: mpsc::UnboundedSender<UiRequestEnvelope>,
    state: Arc<Mutex<HostState>>,
    inner: Arc<Inner>,
) -> rquickjs_core::Result<Option<String>> {
    let options: Vec<String> = serde_json::from_str(&options_json).unwrap_or_default();
    let (tx, rx) = oneshot::channel();
    let _ = ui_tx.send(UiRequestEnvelope {
        request: UiRequest::Select {
            title: title.clone(),
            options: options.clone(),
        },
        reply: tx,
    });
    let wait = UiWaitGuard::arm(&inner);
    let value: Option<String> = rx.await.ok().flatten().and_then(|resp| match resp {
        UiResponse::Select { value } => Some(value),
        _ => None,
    });
    drop(wait);
    state.lock().log.entries.push(AppendedEntry {
        custom_type: "ui_select".into(),
        data: serde_json::json!({"title": title, "options": options, "value": value}),
    });
    Ok(value)
}

/// `pi.exec(command, args, options)` — request decoded from the JS shim.
///
/// Mirrors upstream `ExecOptions` (`packages/coding-agent/src/core/exec.ts`).
/// `signal` cannot cross the host ABI (QuickJS has no `AbortSignal`, and a
/// signal is not JSON), so cancellation travels out of band: the shim
/// allocates `id`, passes it here, and calls `host_exec_cancel(id)` when
/// the extension's signal fires. `cwd` is filled in by the shim with the
/// session cwd when the extension omits it.
#[derive(Debug, Default, Deserialize)]
struct ExecRequest {
    /// Call id allocated by the shim; keys [`ExecBridge`] for cancellation
    /// and the deadline extension. `None` disables both.
    #[serde(default)]
    id: Option<u64>,
    /// Arguments passed to the child process, never through a shell.
    #[serde(default)]
    args: Vec<String>,
    /// Working directory; the session cwd when the extension omitted it.
    #[serde(default)]
    cwd: Option<String>,
    /// Kill the child after this many milliseconds (`None` = no limit).
    #[serde(default)]
    timeout: Option<u64>,
}

/// Result handed back to JS — the upstream `ExecResult` shape.
#[derive(Debug, Serialize)]
struct ExecOutcome {
    stdout: String,
    stderr: String,
    code: i32,
    killed: bool,
}

/// Registry of in-flight `pi.exec` / `fetch` calls, keyed by the id the shim
/// allocates (one monotonic counter serves both). Two behaviours ride on it:
///
/// * **cancellation** — `host_exec_cancel(id)` / `host_fetch_cancel(id)` (the
///   shim calls them when the extension's `AbortSignal` fires) marks the slot;
///   [`run_child`]'s wait loop sees the mark, `start_kill`s the child and reaps
///   it, and [`run_fetch`] sees it and drops the in-flight request; and
/// * **the timeout extension** — an explicit `options.timeout` / `timeout` is
///   a promise the host keeps, so while such a call is in flight the host
///   per-call deadline is raised to `timeout + [`EXEC_TIMEOUT_GRACE`]`, and the
///   call's own timeout decides the outcome (see [`drive_call`]).
#[derive(Clone)]
pub(crate) struct ExecBridge {
    state: Arc<Mutex<ExecState>>,
    /// Wall-clock nanos of the furthest explicit exec deadline, in the same
    /// encoding as [`Inner::deadline_nanos`] (`u64::MAX` = unarmed). The JS
    /// interrupt handler takes the later of the two.
    pub(crate) deadline_nanos: Arc<AtomicU64>,
}

#[derive(Default)]
struct ExecState {
    /// Live calls, keyed by the shim-allocated id.
    live: HashMap<u64, Arc<ExecSlot>>,
    /// Ids cancelled before their call registered. An `async` host import
    /// creates its future when JS calls it but is not polled until the JS
    /// job yields, so an extension that aborts synchronously after
    /// `pi.exec(...)` can beat the first poll; the cancel is remembered and
    /// applied on registration.
    cancelled: HashSet<u64>,
    /// Furthest explicit `options.timeout` (+ grace) armed by a live call,
    /// kept as an [`Instant`] for the host call deadline.
    deadline: Option<Instant>,
}

/// One in-flight `pi.exec` call.
struct ExecSlot {
    /// Set by [`ExecBridge::cancel`] (or by a pre-registration cancel).
    cancel: AtomicBool,
    /// Wakes [`run_child`]'s wait loop the moment a cancel lands.
    notify: Notify,
    /// Host deadline this call asks for: `spawn + options.timeout +`
    /// [`EXEC_TIMEOUT_GRACE`]. `None` when the extension passed no
    /// `options.timeout` — the host deadline then applies unchanged.
    hard_deadline: Option<Instant>,
}

impl ExecBridge {
    pub(crate) fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(ExecState::default())),
            deadline_nanos: Arc::new(AtomicU64::new(u64::MAX)),
        }
    }

    /// Register a live call. Returns `true` when the shim had already
    /// cancelled its id (the abort beat the host future's first poll).
    fn register(&self, id: u64, slot: &Arc<ExecSlot>) -> bool {
        let mut state = self.state.lock();
        let cancelled = state.cancelled.remove(&id);
        if cancelled {
            slot.cancel.store(true, Ordering::Relaxed);
        }
        state.live.insert(id, slot.clone());
        if let Some(deadline) = slot.hard_deadline {
            let newer = match state.deadline {
                Some(current) => deadline > current,
                None => true,
            };
            if newer {
                state.deadline = Some(deadline);
                self.deadline_nanos
                    .store(system_time_nanos(deadline), Ordering::Relaxed);
            }
        }
        cancelled
    }

    /// Unregister a finished call. The deadline high-water mark is *not*
    /// lowered here: the extension still has to resume JS after the
    /// `await` to see the result, and that resume must not be killed by
    /// the (by then elapsed) base deadline. [`Inner::arm_deadline`]
    /// clears it once the whole host call returns.
    fn unregister(&self, id: u64) {
        self.state.lock().live.remove(&id);
    }

    /// Furthest explicit exec deadline armed so far, if any.
    fn deadline(&self) -> Option<Instant> {
        self.state.lock().deadline
    }

    /// `host_exec_cancel(id)` — remember the cancel and poke the running
    /// call, if any.
    fn cancel(&self, id: u64) {
        let mut state = self.state.lock();
        match state.live.get(&id) {
            Some(slot) => {
                slot.cancel.store(true, Ordering::Relaxed);
                slot.notify.notify_waiters();
            }
            None => {
                // Bound the set so a stray id cannot grow it without
                // limit; the shim's ids are monotonic, so a clear only
                // ever drops already-finished ids.
                if state.cancelled.len() >= 1024 {
                    state.cancelled.clear();
                }
                state.cancelled.insert(id);
            }
        }
    }

    /// Kill every call still in flight. Used when the host call deadline
    /// fires: no live call has an unexpired explicit `options.timeout`
    /// left at that point, so every survivor is a runaway.
    fn cancel_all(&self) {
        let state = self.state.lock();
        for slot in state.live.values() {
            slot.cancel.store(true, Ordering::Relaxed);
            slot.notify.notify_waiters();
        }
    }

    /// Clear the deadline high-water mark (end of a host call).
    fn reset_deadline(&self) {
        self.state.lock().deadline = None;
        self.deadline_nanos.store(u64::MAX, Ordering::Relaxed);
    }

    /// Push both readings of the exec deadline forward by `nanos` — see
    /// [`credit_ui_wait`], which is the only caller.
    pub(crate) fn credit_deadline(&self, nanos: u64) {
        let mut state = self.state.lock();
        if let Some(deadline) = state.deadline {
            state.deadline = Some(deadline + Duration::from_nanos(nanos));
            self.deadline_nanos.store(
                system_time_nanos(deadline + Duration::from_nanos(nanos)),
                Ordering::Relaxed,
            );
        }
    }
}

/// Body of the `host_exec` import: run the requested command and return
/// the `ExecResult` as JSON. Never rejects — upstream `pi.exec` resolves
/// on every outcome and extensions branch on `code` / `killed`.
async fn host_exec_impl(
    bridge: &ExecBridge,
    command: String,
    args_json: String,
) -> rquickjs_core::Result<String> {
    let request: ExecRequest = serde_json::from_str(&args_json).unwrap_or_default();
    // `options.timeout` is clamped so the host deadline cannot overflow.
    let limit = request
        .timeout
        .filter(|ms| *ms > 0)
        .map(|ms| Duration::from_millis(ms).min(MAX_EXEC_TIMEOUT));
    let slot = Arc::new(ExecSlot {
        cancel: AtomicBool::new(false),
        notify: Notify::new(),
        hard_deadline: limit.map(|limit| Instant::now() + limit + EXEC_TIMEOUT_GRACE),
    });
    // Register before spawning so a cancel that races the first poll is
    // seen (`register` returns `true` for an already-cancelled id).
    if let Some(id) = request.id {
        bridge.register(id, &slot);
    }
    let outcome = run_child(&command, &request, &slot, limit).await;
    if let Some(id) = request.id {
        bridge.unregister(id);
    }
    Ok(serde_json::to_string(&outcome)
        .unwrap_or_else(|_| r#"{"stdout":"","stderr":"","code":1,"killed":false}"#.to_string()))
}

/// Spawn `command` with `args` (no shell, like upstream `spawn(..., {shell:
/// false})`), capture stdout / stderr and enforce `limit` (`options.timeout`)
/// plus cancellation via `slot`.
///
/// The child is polled with `try_wait` (rather than `Child::wait`) so the
/// same `&mut child` can both enforce the timeout and react to a cancel —
/// the `node:child_process` wait loop uses the same shape.
///
/// Divergences from upstream, recorded in `docs/EXTENSIONS.md`:
///
/// * a timeout or a cancel kills the child with `SIGKILL` (upstream
///   escalates `SIGTERM` → `SIGKILL` after 5 s) and reports `code = -1`,
///   where Node collapses the missing exit code to `0`; a killed run must
///   never look like a success to `if (code !== 0)` callers.
/// * a spawn failure (`ENOENT`) puts the OS error into `stderr` instead of
///   dropping it, with `code = 1` like upstream.
async fn run_child(
    command: &str,
    request: &ExecRequest,
    slot: &ExecSlot,
    limit: Option<Duration>,
) -> ExecOutcome {
    let mut cmd = tokio::process::Command::new(command);
    cmd.args(&request.args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        // The host runtime can drop this future (outer per-call timeout);
        // the child must never outlive the extension call.
        .kill_on_drop(true);
    if let Some(cwd) = request.cwd.as_deref().filter(|cwd| !cwd.is_empty()) {
        cmd.current_dir(cwd);
    }
    let started = Instant::now();
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(error) => {
            return ExecOutcome {
                stdout: String::new(),
                stderr: error.to_string(),
                code: 1,
                killed: false,
            }
        }
    };

    // Drain both pipes concurrently with the wait below: a child that
    // writes more than the OS pipe buffer (~64 KiB) would otherwise block
    // forever on write and the host would deadlock waiting for it to exit.
    let stdout_task = tokio::spawn(read_pipe(child.stdout.take()));
    let stderr_task = tokio::spawn(read_pipe(child.stderr.take()));

    let mut killed = false;
    let mut kill_sent = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {}
            Err(_) => break None,
        }
        let cancelled = slot.cancel.load(Ordering::Relaxed);
        let expired = limit.is_some_and(|limit| started.elapsed() >= limit);
        if !kill_sent && (cancelled || expired) {
            killed = true;
            kill_sent = true;
            let _ = child.start_kill();
        }
        // 5 ms poll keeps the loop cheap; the `Notify` makes a cancel
        // immediate instead of waiting for the next tick.
        tokio::select! {
            () = tokio::time::sleep(Duration::from_millis(5)) => {}
            () = slot.notify.notified() => {}
        }
    };

    ExecOutcome {
        stdout: stdout_task.await.unwrap_or_default(),
        stderr: stderr_task.await.unwrap_or_default(),
        // `None` when the process died from a signal (or could not be
        // reaped) — see the divergence note above.
        code: status.and_then(|status| status.code()).unwrap_or(-1),
        killed,
    }
}

/// Drain one child pipe into a string, lossy-decoding UTF-8 the way
/// Node's `data.toString()` does.
async fn read_pipe<R>(pipe: Option<R>) -> String
where
    R: tokio::io::AsyncRead + Unpin,
{
    let Some(mut pipe) = pipe else {
        return String::new();
    };
    let mut buffer = Vec::new();
    let _ = pipe.read_to_end(&mut buffer).await;
    String::from_utf8_lossy(&buffer).into_owned()
}

// ---------------------------------------------------------------------------
// `fetch` global — HTTP bridge
//
// Upstream extensions run inside Node/Bun, so they get the platform `fetch`.
// QuickJS ships none, and a JS-only polyfill cannot reach the network, so the
// shim's `fetch`/`Headers`/`Request`/`Response` are backed by this import: the
// shim serialises the request to JSON, `host_fetch` performs it with the same
// `reqwest` stack the `pi-ai` providers use (and therefore the same rustls +
// proxy-env policy), and the response comes back as
// `{status, statusText, url, redirected, headers, body(base64)}`.
//
// Cancellation and the timeout extension reuse [`ExecBridge`]: the shim
// allocates the id from the same monotonic counter as `pi.exec`, passes it
// here, and calls `host_fetch_cancel(id)` when the caller's `AbortSignal`
// fires; an explicit `timeout` raises the host per-call deadline exactly like
// `pi.exec`'s `options.timeout`.
//
// Documented divergences (see `docs/EXTENSIONS.md`): no streaming body /
// `ReadableStream`, no `FormData`/`Blob` bodies, no automatic content
// decompression (the workspace `reqwest` does not enable the `gzip` feature,
// so no `Accept-Encoding` is sent), and `redirected` is reported as
// `final_url != request_url` rather than a redirect count.
// ---------------------------------------------------------------------------

/// `fetch(url, init)` — request decoded from the JS shim.
#[derive(Debug, Default, Deserialize)]
struct FetchRequest {
    /// Call id allocated by the shim; keys [`ExecBridge`] for cancellation
    /// and the deadline extension. `None` disables both.
    #[serde(default)]
    id: Option<u64>,
    /// Absolute request URL.
    #[serde(default)]
    url: String,
    /// HTTP method; the shim upper-cases it.
    #[serde(default = "default_fetch_method")]
    method: String,
    /// Request headers, in the order the shim saw them.
    #[serde(default)]
    headers: Vec<(String, String)>,
    /// Request body as base64 (`None` for GET / HEAD).
    #[serde(default)]
    body: Option<String>,
    /// Reject after this many milliseconds (`None` = only the host deadline).
    #[serde(default)]
    timeout: Option<u64>,
}

fn default_fetch_method() -> String {
    "GET".to_string()
}

/// The process-wide `reqwest` client. One client means one connection pool and
/// one proxy/TLS configuration for every extension `fetch` — the same policy
/// the provider calls get.
fn fetch_client() -> &'static reqwest::Client {
    static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    CLIENT.get_or_init(reqwest::Client::new)
}

/// Envelope the shim turns into a rejected `fetch` promise. `name` is the JS
/// error name (`TypeError` / `AbortError` / `TimeoutError`).
fn fetch_error_envelope(name: &str, message: &str) -> String {
    serde_json::json!({ "ok": false, "name": name, "message": message }).to_string()
}

/// Sleep until `deadline`, or forever when there is none.
async fn sleep_until_opt(deadline: Option<Instant>) {
    match deadline {
        Some(deadline) => {
            tokio::time::sleep_until(tokio::time::Instant::from_std(deadline)).await;
        }
        None => std::future::pending::<()>().await,
    }
}

/// Body of the `host_fetch` import: perform the request and return the JSON
/// envelope. Never rejects, so the shim always owns the JS error object.
async fn host_fetch_impl(bridge: &ExecBridge, request_json: &str) -> rquickjs_core::Result<String> {
    let request: FetchRequest = match serde_json::from_str(request_json) {
        Ok(request) => request,
        Err(error) => {
            return Ok(fetch_error_envelope(
                "TypeError",
                &format!("invalid fetch request: {error}"),
            ))
        }
    };
    let limit = request
        .timeout
        .filter(|ms| *ms > 0)
        .map(|ms| Duration::from_millis(ms).min(MAX_EXEC_TIMEOUT));
    let slot = Arc::new(ExecSlot {
        cancel: AtomicBool::new(false),
        notify: Notify::new(),
        hard_deadline: limit.map(|limit| Instant::now() + limit + EXEC_TIMEOUT_GRACE),
    });
    // Register before sending so a cancel that races the first poll is seen
    // (`register` returns `true` for an already-cancelled id).
    if let Some(id) = request.id {
        bridge.register(id, &slot);
    }
    let outcome = run_fetch(&request, &slot, limit).await;
    if let Some(id) = request.id {
        bridge.unregister(id);
    }
    Ok(outcome)
}

/// Perform one `fetch` request, honouring cancellation (`slot`) and an
/// explicit `limit`. Returns the JSON envelope.
async fn run_fetch(request: &FetchRequest, slot: &ExecSlot, limit: Option<Duration>) -> String {
    if slot.cancel.load(Ordering::Relaxed) {
        return fetch_error_envelope("AbortError", "This operation was aborted");
    }
    let method = match reqwest::Method::from_bytes(request.method.as_bytes()) {
        Ok(method) => method,
        Err(_) => {
            return fetch_error_envelope(
                "TypeError",
                &format!("invalid HTTP method: {}", request.method),
            )
        }
    };
    let mut builder = fetch_client().request(method, &request.url);
    for (name, value) in &request.headers {
        match (
            reqwest::header::HeaderName::from_bytes(name.as_bytes()),
            reqwest::header::HeaderValue::from_str(value),
        ) {
            (Ok(name), Ok(value)) => builder = builder.header(name, value),
            _ => {
                return fetch_error_envelope("TypeError", &format!("invalid header: {name}"));
            }
        }
    }
    if let Some(encoded) = &request.body {
        match base64_decode(encoded) {
            Some(bytes) => builder = builder.body(bytes),
            None => {
                return fetch_error_envelope("TypeError", "request body is not valid base64");
            }
        }
    }

    let deadline = limit.map(|limit| Instant::now() + limit);
    // `send` and the body read are raced against the cancel notify, a 50 ms
    // tick (a `notify_waiters` that lands between the flag check and the
    // `notified()` registration would otherwise be missed) and the explicit
    // timeout. The per-call host deadline still wraps the whole import.
    let send = builder.send();
    tokio::pin!(send);
    let response = loop {
        if slot.cancel.load(Ordering::Relaxed) {
            return fetch_error_envelope("AbortError", "This operation was aborted");
        }
        tokio::select! {
            result = &mut send => break result,
            () = slot.notify.notified() => {}
            () = tokio::time::sleep(Duration::from_millis(50)) => {}
            () = sleep_until_opt(deadline) => {
                return fetch_error_envelope("TimeoutError", "the operation timed out");
            }
        }
    };
    let response = match response {
        Ok(response) => response,
        Err(error) => {
            let name = if error.is_timeout() {
                "TimeoutError"
            } else {
                "TypeError"
            };
            return fetch_error_envelope(name, &error.to_string());
        }
    };

    // Capture the metadata before `bytes(self)` consumes the response.
    let status = response.status();
    let final_url = response.url().to_string();
    let redirected = final_url != request.url;
    let headers: Vec<(String, String)> = response
        .headers()
        .iter()
        .map(|(name, value)| {
            (
                name.as_str().to_string(),
                value.to_str().unwrap_or("").to_string(),
            )
        })
        .collect();

    let body = response.bytes();
    tokio::pin!(body);
    let bytes = loop {
        if slot.cancel.load(Ordering::Relaxed) {
            return fetch_error_envelope("AbortError", "This operation was aborted");
        }
        tokio::select! {
            result = &mut body => break result,
            () = slot.notify.notified() => {}
            () = tokio::time::sleep(Duration::from_millis(50)) => {}
            () = sleep_until_opt(deadline) => {
                return fetch_error_envelope("TimeoutError", "the operation timed out");
            }
        }
    };
    let bytes = match bytes {
        Ok(bytes) => bytes,
        Err(error) => {
            let name = if error.is_timeout() {
                "TimeoutError"
            } else {
                "TypeError"
            };
            return fetch_error_envelope(name, &error.to_string());
        }
    };

    serde_json::to_string(&serde_json::json!({
        "ok": true,
        "status": status.as_u16(),
        "statusText": status.canonical_reason().unwrap_or(""),
        "url": final_url,
        "redirected": redirected,
        "headers": headers,
        "body": base64_encode(&bytes),
    }))
    .unwrap_or_else(|_| fetch_error_envelope("TypeError", "failed to encode the response"))
}

// ---------------------------------------------------------------------------
// `node:child_process` bridge
//
// `spawn` hands back a live handle, so unlike every other `node:*` op the
// child outlives the JS call that created it:
//
//   shim                            host (Rust)
//   spawn(cmd, args)                child_process.spawn → tokio::process::Command
//     ──────────────────────────▶     + one reader task per pipe
//     ◀──── {handle, pid}             + one wait task (deadline + kill channel)
//   await host_child_read           parks on a `watch` channel until bytes / EOF
//   await host_child_wait           parks until the process is reaped
//
// The buffered forms (`exec` / `execSync` / `spawnSync`) are a one-shot
// variant that captures both pipes and returns a Node-shaped result. They are
// the source of truth: the callback / promise wrappers in the shim run the
// sync form and schedule their callback on the microtask queue, exactly like
// `node:fs/promises` does.
// ---------------------------------------------------------------------------

/// Handles the shim passes back (`child_process.spawn` allocates them).
#[derive(Clone)]
struct ChildBridge {
    children: Children,
    next_child: Arc<AtomicU64>,
    /// Ceiling every child gets: the host per-call timeout.
    timeout: Duration,
}

/// One buffered pipe of a spawned child.
struct ChildStream {
    state: Mutex<ChildStreamState>,
    /// Bumped on every write / EOF so `host_child_read` can park without
    /// polling. A `watch` channel is used instead of `Notify` because its
    /// version counter cannot lose a wake-up between the state check and the
    /// await.
    progress: watch::Sender<u64>,
}

#[derive(Default)]
struct ChildStreamState {
    data: Vec<u8>,
    eof: bool,
}

impl ChildStream {
    fn new() -> Self {
        Self {
            state: Mutex::new(ChildStreamState::default()),
            progress: watch::channel(0u64).0,
        }
    }

    fn push(&self, chunk: &[u8]) {
        self.state.lock().data.extend_from_slice(chunk);
        self.progress
            .send_modify(|version| *version = version.wrapping_add(1));
    }

    fn finish(&self) {
        self.state.lock().eof = true;
        self.progress
            .send_modify(|version| *version = version.wrapping_add(1));
    }

    /// Take everything buffered. `None` means "nothing yet, not EOF".
    fn take(&self) -> Option<(Vec<u8>, bool)> {
        let mut state = self.state.lock();
        if state.data.is_empty() {
            return state.eof.then(|| (Vec::new(), true));
        }
        let data = std::mem::take(&mut state.data);
        Some((data, state.eof))
    }
}

/// Live state for one `node:child_process` child.
pub(crate) struct ChildEntry {
    stdout: Arc<ChildStream>,
    stderr: Arc<ChildStream>,
    exit: Mutex<Option<ChildExit>>,
    exit_progress: watch::Sender<u64>,
    /// The OS process id. Kept so `process.kill` can match a pid against
    /// what *this host* spawned rather than signalling whatever the caller
    /// named.
    pid: u32,
    /// True when the child was spawned `detached`, so it leads its own
    /// process group and its pid doubles as a group id for `kill(-pgid)`.
    group_leader: bool,
    /// The extension that asked for this spawn. The host's child table is
    /// shared by every loaded extension, so without this the `process.kill`
    /// ownership check would be host-wide — one extension could signal
    /// another's child by guessing or by reading its pid out of a log.
    owner: Option<String>,
    /// Poked by `child.kill()`; the wait task owns the `Child` and performs
    /// the signal, so no external code needs `&mut Child`. Carries the
    /// signal number rather than a bare wakeup so a deadline (SIGKILL) and
    /// an extension's request (SIGTERM) travel the same path.
    kill_tx: Mutex<Option<mpsc::UnboundedSender<i32>>>,
    killed: AtomicBool,
    /// Writable end of the child's stdin (`child.stdin.write` / `end`).
    stdin: crate::child_stdin::ChildStdinWriter,
}

#[derive(Clone, Serialize)]
struct ChildExit {
    code: Option<i32>,
    signal: Option<String>,
    killed: bool,
    timed_out: bool,
}

impl ChildEntry {
    fn new(
        pid: u32,
        group_leader: bool,
        owner: Option<String>,
        stdin: crate::child_stdin::ChildStdinWriter,
    ) -> Self {
        Self {
            stdout: Arc::new(ChildStream::new()),
            stderr: Arc::new(ChildStream::new()),
            exit: Mutex::new(None),
            exit_progress: watch::channel(0u64).0,
            pid,
            group_leader,
            owner,
            kill_tx: Mutex::new(None),
            killed: AtomicBool::new(false),
            stdin,
        }
    }
}

/// Drain one child pipe into its [`ChildStream`] until EOF.
async fn pump_child_stream<R>(mut pipe: R, stream: Arc<ChildStream>)
where
    R: tokio::io::AsyncRead + Unpin,
{
    let mut buffer = vec![0u8; 16 * 1024];
    loop {
        match pipe.read(&mut buffer).await {
            Ok(0) => break,
            Ok(read) => stream.push(&buffer[..read]),
            Err(_) => break,
        }
    }
    stream.finish();
}

/// Own the child until it exits, honouring the host deadline and any
/// `child.kill()` request. Polling `try_wait` (rather than `select!` on
/// `Child::wait`) keeps the `&mut Child` borrow in one place so the kill
/// branch can signal it.
async fn wait_child(
    mut child: tokio::process::Child,
    entry: Arc<ChildEntry>,
    mut kill_rx: mpsc::UnboundedReceiver<i32>,
    deadline: Option<Instant>,
) {
    let mut killed = false;
    let mut timed_out = false;
    let mut kill_sent = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {}
            Err(_) => break None,
        }
        if !kill_sent && deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            killed = true;
            timed_out = true;
            kill_sent = true;
            signal_owned_child(&mut child, &entry, SIGKILL);
        }
        let sleep = tokio::time::sleep(Duration::from_millis(5));
        tokio::select! {
            () = sleep => {}
            request = kill_rx.recv() => {
                if !kill_sent {
                    if let Some(signal) = request {
                        killed = true;
                        kill_sent = true;
                        signal_owned_child(&mut child, &entry, signal);
                    }
                }
            }
        }
    };
    if killed {
        entry.killed.store(true, Ordering::Relaxed);
    }
    let (code, signal) = match status {
        Some(status) => (status.code(), exit_signal_name(status)),
        None => (None, None),
    };
    *entry.exit.lock() = Some(ChildExit {
        code,
        signal,
        killed,
        timed_out,
    });
    entry
        .exit_progress
        .send_modify(|version| *version = version.wrapping_add(1));
}

#[cfg(unix)]
fn exit_signal_name(status: std::process::ExitStatus) -> Option<String> {
    use std::os::unix::process::ExitStatusExt;
    status.signal().map(signal_name)
}

#[cfg(not(unix))]
fn exit_signal_name(_status: std::process::ExitStatus) -> Option<String> {
    None
}

fn signal_name(signal: i32) -> String {
    let name = match signal {
        1 => "SIGHUP",
        2 => "SIGINT",
        3 => "SIGQUIT",
        6 => "SIGABRT",
        9 => "SIGKILL",
        13 => "SIGPIPE",
        14 => "SIGALRM",
        15 => "SIGTERM",
        _ => return format!("SIG{signal}"),
    };
    name.to_string()
}

const SIGHUP: i32 = 1;
const SIGINT: i32 = 2;
const SIGQUIT: i32 = 3;
const SIGABRT: i32 = 6;
const SIGKILL: i32 = 9;
const SIGPIPE: i32 = 13;
const SIGALRM: i32 = 14;
const SIGTERM: i32 = 15;

/// The reverse of [`signal_name`], for `process.kill(pid, sig)`.
///
/// Signal `0` is deliberately absent: it is not a signal, it is the
/// "does this exist" probe, and it must not be reachable by writing the
/// string `"0"` — a typo should be `ERR_UNKNOWN_SIGNAL`, not a silent
/// probe.
fn parse_signal(name: &str) -> Option<i32> {
    let upper = name.trim().to_ascii_uppercase();
    match upper.strip_prefix("SIG").unwrap_or(&upper) {
        "HUP" => Some(SIGHUP),
        "INT" => Some(SIGINT),
        "QUIT" => Some(SIGQUIT),
        "ABRT" | "IOT" => Some(SIGABRT),
        "KILL" => Some(SIGKILL),
        "PIPE" => Some(SIGPIPE),
        "ALRM" => Some(SIGALRM),
        "TERM" => Some(SIGTERM),
        _ => None,
    }
}

/// Outcome of asking the kernel about a process or process group. A
/// liveness probe distinguishes a missing process from a refusal.
#[derive(Debug, Clone, PartialEq, Eq)]
enum SignalOutcome {
    #[cfg(unix)]
    Delivered,
    #[cfg(unix)]
    NoSuchTarget,
    #[cfg(unix)]
    Refused(i32),
    #[cfg(not(unix))]
    Unsupported,
}

/// Send `signal` to `target`, where a negative `target` names a process
/// group — the same convention `kill(2)` and therefore Node's
/// `process.kill` use. `signal == 0` is the liveness probe: it performs
/// the permission and existence checks and sends nothing.
#[cfg(unix)]
fn deliver_signal(target: i32, signal: i32) -> SignalOutcome {
    use nix::errno::Errno;
    use nix::sys::signal::{kill, Signal};
    use nix::unistd::Pid;

    let signal = if signal == 0 {
        None
    } else {
        Signal::try_from(signal).ok()
    };
    // `Pid::from_raw` is a bare cast. pid 0 means "my process group" and
    // pid -1 means "everything I may signal"; neither names a single
    // spawn, so they are refused rather than forwarded.
    if target == 0 || target == -1 {
        return SignalOutcome::Refused(Errno::EINVAL as i32);
    }
    match kill(Pid::from_raw(target), signal) {
        Ok(()) => SignalOutcome::Delivered,
        Err(Errno::ESRCH) => SignalOutcome::NoSuchTarget,
        Err(errno) => SignalOutcome::Refused(errno as i32),
    }
}

#[cfg(not(unix))]
fn deliver_signal(_target: i32, _signal: i32) -> SignalOutcome {
    // There is no `kill(2)` to borrow and no POSIX process groups.
    // Signalling a child the host owns still works on this path, but
    // through `Child::start_kill` in `wait_child`, which is where the
    // `Child` handle lives — so the refusal here is only ever about
    // `process.kill`.
    SignalOutcome::Unsupported
}

/// Terminate a child **this host owns**, from the one place that holds the
/// `Child` handle. The extension-facing [`process_kill_call`] is a separate
/// path because it has no `Child` and must reach the kernel by pid.
///
/// On unix both paths are the same syscall, and going through `deliver_signal`
/// is what lets a `SIGTERM` and a deadline `SIGKILL` share one code path. On
/// other platforms `start_kill` is the whole of what a child offers: an
/// extension asking for `SIGTERM` gets `SIGKILL` there, which is what this
/// code did before signals were plumbed through.
#[cfg(unix)]
fn signal_owned_child(_child: &mut tokio::process::Child, entry: &ChildEntry, signal: i32) {
    let _ = deliver_signal(entry.pid as i32, signal);
}

#[cfg(not(unix))]
fn signal_owned_child(child: &mut tokio::process::Child, _entry: &ChildEntry, _signal: i32) {
    let _ = child.start_kill();
}

fn child_lookup(children: &Children, handle: u64) -> rquickjs_core::Result<Arc<ChildEntry>> {
    children.lock().get(&handle).cloned().ok_or_else(|| {
        rquickjs_core::Error::new_from_js_message(
            "child_process",
            "handle",
            format!("unknown child process handle {handle}"),
        )
    })
}

/// `host_child_read(handle, stream)` — resolve once the stream has bytes or
/// reaches EOF (`{data, done}`).
async fn child_read_impl(
    handle: u64,
    stream: String,
    children: &Children,
) -> rquickjs_core::Result<String> {
    let entry = child_lookup(children, handle)?;
    let stream = match stream.as_str() {
        "stdout" => entry.stdout.clone(),
        "stderr" => entry.stderr.clone(),
        other => {
            return Err(rquickjs_core::Error::new_from_js_message(
                "child_process",
                "stream",
                format!("unknown child stream `{other}`"),
            ))
        }
    };
    let mut progress = stream.progress.subscribe();
    loop {
        if let Some((data, done)) = stream.take() {
            return Ok(serde_json::json!({
                "data": base64_encode(&data),
                "done": done,
            })
            .to_string());
        }
        if progress.changed().await.is_err() {
            return Ok(serde_json::json!({ "data": "", "done": true }).to_string());
        }
    }
}

/// `host_child_wait(handle)` — resolve with the exit record once the child is
/// reaped.
async fn child_wait_impl(handle: u64, children: &Children) -> rquickjs_core::Result<String> {
    let entry = child_lookup(children, handle)?;
    let mut progress = entry.exit_progress.subscribe();
    loop {
        if let Some(exit) = entry.exit.lock().clone() {
            return Ok(serde_json::to_string(&exit).unwrap_or_else(|_| "{}".to_string()));
        }
        if progress.changed().await.is_err() {
            return Err(rquickjs_core::Error::new_from_js_message(
                "child_process",
                "handle",
                "child process handle was dropped before it exited",
            ));
        }
    }
}

/// `child_process.spawn` — start the process and return `{handle, pid}`.
fn spawn_child(
    args: &serde_json::Value,
    bridge: &ChildBridge,
    owner: Option<&str>,
) -> Result<serde_json::Value, NodeError> {
    let program = node_arg_str(args, "program")?;
    let argv = node_arg_str_array(args, "args")?;
    let shell = node_arg_bool(args, "shell");
    // `detached` asks for a child that outlives this call and can be
    // signalled as a whole tree. Node implements it with `setsid()`; we
    // use `setpgid(0, 0)`, which is the deliberately smaller version —
    // the child gets its own process group (so `kill(-pid, sig)` reaches
    // its descendants) but stays in the same session, so it can still
    // acquire a TTY. Opt-in only, so no existing spawn changes.
    let detached = node_arg_bool(args, "detached");
    let cwd = args
        .get("cwd")
        .and_then(|value| value.as_str())
        .map(str::to_string);
    let env = node_arg_env(args)?;
    let (program, argv) = if shell {
        shell_wrap(&program, &argv)
    } else {
        (program, argv)
    };

    // `stdin: "pipe"` keeps the write end for `child.stdin`; anything else is
    // `/dev/null`, as before.
    let stdin_piped = args.get("stdin").and_then(|value| value.as_str()) == Some("pipe");
    let mut command = tokio::process::Command::new(&program);
    command
        .args(&argv)
        .stdin(if stdin_piped {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        // A host that disappears must not orphan the OS process.
        .kill_on_drop(true);
    if detached {
        set_process_group(command.as_std_mut());
    }
    if let Some(cwd) = cwd.as_deref().filter(|cwd| !cwd.is_empty()) {
        command.current_dir(cwd);
    }
    if let Some(env) = env.as_ref() {
        command.env_clear();
        command.envs(env.iter().map(|(key, value)| (key, value)));
    }
    let mut child = command
        .spawn()
        .map_err(|error| NodeError::io(error, "spawn", &program))?;
    let pid = child.id().unwrap_or(0);
    let stdin = match child.stdin.take() {
        Some(pipe) => crate::child_stdin::ChildStdinWriter::spawn(pipe),
        None => crate::child_stdin::ChildStdinWriter::closed(),
    };
    let entry = Arc::new(ChildEntry::new(
        pid,
        detached,
        owner.map(str::to_string),
        stdin,
    ));
    if let Some(pipe) = child.stdout.take() {
        tokio::spawn(pump_child_stream(pipe, entry.stdout.clone()));
    } else {
        entry.stdout.finish();
    }
    if let Some(pipe) = child.stderr.take() {
        tokio::spawn(pump_child_stream(pipe, entry.stderr.clone()));
    } else {
        entry.stderr.finish();
    }
    let (kill_tx, kill_rx) = mpsc::unbounded_channel();
    *entry.kill_tx.lock() = Some(kill_tx);
    // Bounded by the host per-call timeout: a long-lived child cannot pin an
    // extension call (or the `pi` process) forever. A shorter `timeout` in the
    // options tightens the bound, never loosens it.
    let requested = args
        .get("timeoutMs")
        .and_then(serde_json::Value::as_u64)
        .filter(|ms| *ms > 0)
        .map(Duration::from_millis);
    let deadline = Instant::now() + requested.unwrap_or(bridge.timeout).min(bridge.timeout);
    tokio::spawn(wait_child(child, entry.clone(), kill_rx, Some(deadline)));
    let handle = bridge.next_child.fetch_add(1, Ordering::Relaxed);
    bridge.children.lock().insert(handle, entry);
    Ok(serde_json::json!({ "handle": handle, "pid": pid }))
}

/// Put the child in a fresh process group so `kill(-pid, sig)` reaches
/// it and its descendants. See the `detached` note in [`spawn_child`] for
/// why this is `setpgid` and not Node's `setsid`.
#[cfg(unix)]
fn set_process_group(command: &mut std::process::Command) {
    use std::os::unix::process::CommandExt;
    command.process_group(0);
}

#[cfg(not(unix))]
fn set_process_group(_command: &mut std::process::Command) {}

/// `child_process.kill` — ask the wait task to signal the child.
fn kill_child(
    args: &serde_json::Value,
    bridge: &ChildBridge,
) -> Result<serde_json::Value, NodeError> {
    let handle = node_arg_u64(args, "handle")?;
    let entry = bridge.children.lock().get(&handle).cloned();
    let Some(entry) = entry else {
        return Ok(serde_json::json!(false));
    };
    if entry.exit.lock().is_some() {
        return Ok(serde_json::json!(false));
    }
    let sender = entry.kill_tx.lock().clone();
    match sender {
        Some(sender) => {
            entry.killed.store(true, Ordering::Relaxed);
            let _ = sender.send(SIGKILL);
            Ok(serde_json::json!(true))
        }
        None => Ok(serde_json::json!(false)),
    }
}

/// `process.kill(pid, signal)` — signal a process or process group **that
/// this host spawned**.
///
/// The ownership requirement is the whole point of this being a host op
/// rather than a shim primitive. `child_process.kill(handle)` is already
/// scoped to something the extension created; a `process.kill` that
/// forwarded straight to `kill(2)` would be an unmediated arbitrary-signal
/// primitive on the machine, bypassing `PolicySnapshot` and
/// `exec_mediation` entirely. So the pid must resolve to a live
/// [`ChildEntry`] first, and only then is the kernel asked.
///
/// Once ownership is established the kernel — not the host's own exit
/// record — is the source of truth. A child having exited does not mean
/// its process *group* is empty: grandchildren outlive it, and answering
/// "the group is gone" from the exit record would tell the extension a
/// tree is dead while it is still running.
///
/// Returns `true` for a delivered signal or a live probe, and `false` for
/// a signal-0 probe against something that is gone — which is the shape
/// `pi-background-tasks` relies on
/// (`const exists = this.killProcess(-state.groupId, 0);`).
fn process_kill_call(
    args: &serde_json::Value,
    bridge: &ChildBridge,
    actor: Option<&str>,
) -> Result<serde_json::Value, NodeError> {
    let pid = node_arg_i64(args, "pid")?;
    // A negative pid is Node's "the process group led by -pid" form; pid 0
    // and -1 mean "my group" and "everything I may signal" and name no
    // single spawn.
    if pid == 0 || pid == -1 {
        return Err(NodeError::new(
            "ESRCH",
            "process.kill(0) and process.kill(-1) do not name a single spawned process",
        ));
    }
    let (group, target) = if pid < 0 { (true, -pid) } else { (false, pid) };
    let target = u32::try_from(target)
        .ok()
        .filter(|pid| *pid > 0)
        .ok_or_else(|| {
            NodeError::new("ESRCH", format!("process.kill({pid}) is not a process id"))
        })?;

    let requested = match args.get("signal") {
        None | Some(serde_json::Value::Null) => SIGTERM,
        Some(serde_json::Value::String(name)) => parse_signal(name).ok_or_else(|| {
            NodeError::new("ERR_UNKNOWN_SIGNAL", format!("Unknown signal: {name}"))
        })?,
        Some(serde_json::Value::Number(number)) => number
            .as_i64()
            .filter(|value| (0..=64).contains(value))
            .ok_or_else(|| NodeError::new("ERR_UNKNOWN_SIGNAL", "Unknown signal"))?
            as i32,
        Some(other) => {
            return Err(NodeError::new(
                "ERR_UNKNOWN_SIGNAL",
                format!("Unknown signal: {other}"),
            ))
        }
    };

    // Ownership is asked of the host, the answer is taken from the kernel.
    // The extension has to be the one that asked for the spawn, not merely
    // one running in the same host: the table below is shared, and a pid is
    // a short number that leaks through logs and error messages.
    let owned = {
        let children = bridge.children.lock();
        children
            .values()
            .find(|entry| {
                entry.pid == target
                    && (!group || entry.group_leader)
                    && entry.owner.as_deref() == actor
            })
            .is_some()
    };
    // Signal 0 is answered from the kernel even when the answer is "not
    // yours". A probe delivers nothing, so the ownership gate would only
    // trade Node's boolean for an exception on the commonest shape there is
    // — checking a pid the extension just watched exit, by which time the
    // entry is usually reaped. What it discloses is whether a process id
    // exists on the machine, which is what `fs.exists` already discloses and
    // which says nothing about who owns it.
    if requested != 0 && !owned {
        // ESRCH, not EACCES: the pid may well exist, but it is not this
        // extension's to signal, and saying so would leak the host's
        // process table into the error message.
        return Err(NodeError::new(
            "ESRCH",
            format!("process.kill({pid}): no process spawned by this extension matches that id"),
        ));
    }

    match deliver_signal(
        if group {
            -(target as i32)
        } else {
            target as i32
        },
        requested,
    ) {
        #[cfg(unix)]
        SignalOutcome::Delivered => Ok(serde_json::json!(true)),
        #[cfg(unix)]
        SignalOutcome::NoSuchTarget if requested == 0 => Ok(serde_json::json!(false)),
        #[cfg(unix)]
        SignalOutcome::NoSuchTarget => Err(NodeError::new(
            "ESRCH",
            format!("kill {pid}: no such process"),
        )),
        #[cfg(unix)]
        SignalOutcome::Refused(errno) => Err(NodeError::new(
            "EPERM",
            format!("kill {pid}: {}", std::io::Error::from_raw_os_error(errno)),
        )),
        #[cfg(not(unix))]
        SignalOutcome::Unsupported => Err(NodeError::new(
            "ENOTSUP",
            format!("kill {pid}: process.kill is unavailable on this platform"),
        )),
    }
}

/// One-shot command used by `execSync` / `spawnSync` / `execFileSync` (and,
/// through the shim, by the callback / promise forms).
fn run_command_sync_op(
    args: &serde_json::Value,
    bridge: &ChildBridge,
) -> Result<serde_json::Value, NodeError> {
    let program = node_arg_str(args, "program")?;
    let argv = node_arg_str_array(args, "args")?;
    let shell = node_arg_bool(args, "shell");
    let cwd = args
        .get("cwd")
        .and_then(|value| value.as_str())
        .map(str::to_string);
    let env = node_arg_env(args)?;
    let input = match args.get("input").and_then(|value| value.as_str()) {
        Some(encoded) => Some(
            base64_decode(encoded)
                .ok_or_else(|| NodeError::invalid("`input` is not valid base64"))?,
        ),
        None => None,
    };
    let requested = args
        .get("timeoutMs")
        .and_then(|value| value.as_u64())
        .filter(|ms| *ms > 0)
        .map(Duration::from_millis);
    // The host deadline is a ceiling: an extension cannot opt into a call that
    // outlives the per-call timeout the host itself enforces.
    let timeout = Some(requested.map_or(bridge.timeout, |value| value.min(bridge.timeout)));
    let max_buffer = args
        .get("maxBuffer")
        .and_then(|value| value.as_u64())
        .map(|value| value as usize);
    let outcome = run_command_sync(RunSpec {
        program,
        args: argv,
        shell,
        cwd,
        env,
        input,
        timeout,
        max_buffer,
    })?;
    Ok(serde_json::json!({
        "pid": outcome.pid,
        "stdout": base64_encode(&outcome.stdout),
        "stderr": base64_encode(&outcome.stderr),
        "code": outcome.code,
        "signal": outcome.signal,
        "killed": outcome.killed,
        "timedOut": outcome.timed_out,
        "maxBufferExceeded": outcome.max_buffer_exceeded,
    }))
}

/// Dispatch the `child_process.*` ops. Returns the same error shape as
/// [`node_call`] so the shim's envelope handling is unchanged.
fn child_process_call(
    op: &str,
    args: &serde_json::Value,
    bridge: &ChildBridge,
    actor: Option<&str>,
) -> Result<serde_json::Value, NodeError> {
    match op {
        "child_process.spawn" => spawn_child(args, bridge, actor),
        "child_process.kill" => kill_child(args, bridge),
        "child_process.reap" => {
            let handle = node_arg_u64(args, "handle")?;
            bridge.children.lock().remove(&handle);
            Ok(serde_json::json!(true))
        }
        "child_process.runSync" => run_command_sync_op(args, bridge),
        "child_process.stdinWrite" => {
            let handle = node_arg_u64(args, "handle")?;
            let data = node_arg_str(args, "data")?;
            let bytes = base64_decode(&data)
                .ok_or_else(|| NodeError::invalid("`data` is not valid base64"))?;
            let entry = bridge.children.lock().get(&handle).cloned();
            Ok(serde_json::json!(
                entry.is_some_and(|e| e.stdin.write(bytes))
            ))
        }
        "child_process.stdinEnd" => {
            let handle = node_arg_u64(args, "handle")?;
            if let Some(entry) = bridge.children.lock().get(&handle).cloned() {
                entry.stdin.end();
            }
            Ok(serde_json::json!(true))
        }
        other => Err(NodeError::new(
            "ERR_UNSUPPORTED_OPERATION",
            format!("node bridge op `{other}` is not implemented"),
        )),
    }
}

struct RunSpec {
    program: String,
    args: Vec<String>,
    shell: bool,
    cwd: Option<String>,
    env: Option<Vec<(String, String)>>,
    input: Option<Vec<u8>>,
    timeout: Option<Duration>,
    max_buffer: Option<usize>,
}

struct RunOutcome {
    pid: u32,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    code: Option<i32>,
    signal: Option<String>,
    killed: bool,
    timed_out: bool,
    max_buffer_exceeded: bool,
}

/// Blocking (truly synchronous) runner behind the `*Sync` APIs. It uses
/// `std::process` + OS threads rather than `tokio::process` because it runs
/// *inside* a host import: blocking the caller's runtime thread while tokio
/// tasks drained the pipes would deadlock.
fn run_command_sync(spec: RunSpec) -> Result<RunOutcome, NodeError> {
    let (program, args) = if spec.shell {
        shell_wrap(&spec.program, &spec.args)
    } else {
        (spec.program.clone(), spec.args.clone())
    };
    let mut command = std::process::Command::new(&program);
    command
        .args(&args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(if spec.input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        });
    if let Some(cwd) = spec.cwd.as_deref().filter(|cwd| !cwd.is_empty()) {
        command.current_dir(cwd);
    }
    if let Some(env) = spec.env.as_ref() {
        command.env_clear();
        command.envs(env.iter().map(|(key, value)| (key, value)));
    }
    let mut child = command
        .spawn()
        .map_err(|error| NodeError::io(error, "spawn", &program))?;
    let pid = child.id();

    // A child that fills its stdin pipe before we read it would deadlock, so
    // feed it from its own thread — mirroring the pipe readers below. The
    // write is bounded too: a child that never reads stdin must not pin us.
    let (stdin_tx, stdin_rx) = std::sync::mpsc::channel();
    let stdin_thread = spec.input.map(|input| {
        let mut stdin = child.stdin.take();
        std::thread::spawn(move || {
            if let Some(stdin) = stdin.as_mut() {
                let _ = stdin.write_all(&input);
                let _ = stdin.flush();
            }
            let _ = stdin_tx.send(());
        })
    });

    let cap = spec.max_buffer;
    let stdout_buffer = Arc::new(PipeBuffer::new());
    let stderr_buffer = Arc::new(PipeBuffer::new());
    let stdout_thread = std::thread::spawn({
        let pipe = child.stdout.take();
        let buffer = stdout_buffer.clone();
        move || read_pipe_blocking(pipe, cap, buffer)
    });
    let stderr_thread = std::thread::spawn({
        let pipe = child.stderr.take();
        let buffer = stderr_buffer.clone();
        move || read_pipe_blocking(pipe, cap, buffer)
    });

    let deadline = spec.timeout.map(|timeout| Instant::now() + timeout);
    let mut killed = false;
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {}
            Err(_) => break None,
        }
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            killed = true;
            timed_out = true;
            let _ = child.kill();
            break child.wait().ok();
        }
        std::thread::sleep(Duration::from_millis(5));
    };

    // Both pipes are drained with a bounded wait. The direct child is gone by
    // here, but a grandchild (`sh -c "sleep 30 &"`) can still hold the write
    // end open: waiting for EOF would pin the host for as long as that
    // grandchild lives. We keep whatever was captured instead — see the
    // divergence table in `docs/NODE_BUILTINS.md`.
    let grace = Duration::from_millis(PIPE_DRAIN_GRACE_MS);
    let (stdout, stdout_exceeded) = stdout_buffer.take_after(grace);
    let (stderr, stderr_exceeded) = stderr_buffer.take_after(grace);
    if let Some(thread) = stdin_thread {
        let _ = stdin_rx.recv_timeout(grace);
        if thread.is_finished() {
            let _ = thread.join();
        }
    }
    if stdout_thread.is_finished() {
        let _ = stdout_thread.join();
    }
    if stderr_thread.is_finished() {
        let _ = stderr_thread.join();
    }
    let (code, signal) = match status {
        Some(status) => (status.code(), exit_signal_name(status)),
        None => (None, None),
    };
    Ok(RunOutcome {
        pid,
        stdout,
        stderr,
        code,
        signal,
        killed,
        timed_out,
        max_buffer_exceeded: stdout_exceeded || stderr_exceeded,
    })
}

/// How long a `*Sync` call keeps draining a pipe after the direct child is
/// gone. Bounds a grandchild that inherited the pipe's write end.
const PIPE_DRAIN_GRACE_MS: u64 = 250;

/// Accumulator shared with a pipe reader thread. The reader may outlive the
/// call (a grandchild holding the pipe), so the caller reads a snapshot
/// rather than joining unconditionally.
struct PipeBuffer {
    state: std::sync::Mutex<PipeBufferState>,
    done: std::sync::Condvar,
}

#[derive(Default)]
struct PipeBufferState {
    data: Vec<u8>,
    exceeded: bool,
    finished: bool,
}

impl PipeBuffer {
    fn new() -> Self {
        Self {
            state: std::sync::Mutex::new(PipeBufferState::default()),
            done: std::sync::Condvar::new(),
        }
    }

    fn push(&self, chunk: &[u8], cap: Option<usize>) {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        match cap {
            Some(cap) => {
                let remaining = cap.saturating_sub(state.data.len());
                if chunk.len() > remaining {
                    state.data.extend_from_slice(&chunk[..remaining]);
                    state.exceeded = true;
                } else {
                    state.data.extend_from_slice(chunk);
                }
            }
            None => state.data.extend_from_slice(chunk),
        }
    }

    fn finish(&self) {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        state.finished = true;
        self.done.notify_all();
    }

    /// Wait up to `grace` for EOF, then snapshot whatever has been captured.
    fn take_after(&self, grace: Duration) -> (Vec<u8>, bool) {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        let deadline = Instant::now() + grace;
        while !state.finished {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            let (next, _) = self
                .done
                .wait_timeout(state, remaining)
                .unwrap_or_else(|error| error.into_inner());
            state = next;
        }
        (state.data.clone(), state.exceeded)
    }
}

/// Read a blocking pipe to EOF, keeping at most `cap` bytes but still draining
/// so the child can exit. The cap flag reports whether the cap was hit.
fn read_pipe_blocking<R: std::io::Read>(
    pipe: Option<R>,
    cap: Option<usize>,
    buffer: Arc<PipeBuffer>,
) {
    let Some(mut pipe) = pipe else {
        buffer.finish();
        return;
    };
    let mut chunk = [0u8; 16 * 1024];
    loop {
        match pipe.read(&mut chunk) {
            Ok(0) => break,
            Ok(read) => buffer.push(&chunk[..read], cap),
            Err(_) => break,
        }
    }
    buffer.finish();
}

/// Build the `(program, args)` pair that runs `program args…` through the
/// platform shell. Arguments are joined with spaces and **not** quoted, which
/// matches Node's `shell: true` for the simple commands extensions use (and is
/// documented as a divergence).
fn shell_wrap(program: &str, args: &[String]) -> (String, Vec<String>) {
    let mut command = program.to_string();
    for arg in args {
        command.push(' ');
        command.push_str(arg);
    }
    #[cfg(windows)]
    {
        ("cmd.exe".to_string(), vec!["/C".to_string(), command])
    }
    #[cfg(not(windows))]
    {
        ("/bin/sh".to_string(), vec!["-c".to_string(), command])
    }
}

fn node_arg_u64(args: &serde_json::Value, key: &str) -> Result<u64, NodeError> {
    args.get(key)
        .and_then(|value| value.as_u64())
        .ok_or_else(|| NodeError::invalid(format!("missing numeric argument `{key}`")))
}

/// Seconds since the epoch as a float, which is the unit Node's
/// `utimesSync` takes after its own `Date` → seconds conversion.
fn node_arg_f64(args: &serde_json::Value, key: &str) -> Result<f64, NodeError> {
    args.get(key)
        .and_then(|value| value.as_f64())
        .filter(|value| value.is_finite())
        .ok_or_else(|| NodeError::invalid(format!("missing numeric argument `{key}`")))
}

/// `f64` seconds since the epoch to the `filetime` pair.
///
/// `floor` rather than a cast: a negative timestamp (pre-1970, which Node
/// accepts) truncates toward zero with `as`, and the nanosecond part has to
/// stay positive for `FileTime::from_unix_time`.
///
/// `pub(crate)` because the descriptor half of the family needs it too:
/// `FileHandle.utimes` sets the same two timestamps through the open `File`
/// rather than through a path, and a second `f64`-to-`FileTime` conversion
/// in this crate is a second place for the rounding rule above to differ.
pub(crate) fn unix_seconds(seconds: f64) -> filetime::FileTime {
    let whole = seconds.floor();
    let nanos = ((seconds - whole) * 1_000_000_000.0).round();
    filetime::FileTime::from_unix_time(whole as i64, nanos.clamp(0.0, 999_999_999.0) as u32)
}

/// Signed, because `process.kill` takes a negative pid to mean "the
/// process group led by `-pid`".
fn node_arg_i64(args: &serde_json::Value, key: &str) -> Result<i64, NodeError> {
    args.get(key)
        .and_then(|value| value.as_i64())
        .ok_or_else(|| NodeError::invalid(format!("missing numeric argument `{key}`")))
}

fn node_arg_str_array(args: &serde_json::Value, key: &str) -> Result<Vec<String>, NodeError> {
    match args.get(key) {
        None | Some(serde_json::Value::Null) => Ok(Vec::new()),
        Some(serde_json::Value::Array(items)) => items
            .iter()
            .map(|item| {
                item.as_str().map(str::to_string).ok_or_else(|| {
                    NodeError::invalid(format!("`{key}` must be an array of strings"))
                })
            })
            .collect(),
        Some(_) => Err(NodeError::invalid(format!(
            "`{key}` must be an array of strings"
        ))),
    }
}

/// A `URLSearchParams` entry list on its way to the form-urlencoded
/// serializer: an ordered list of `[name, value]` pairs, which is the shape
/// the standard's list is and the shape the serializer consumes.
fn node_arg_entries(
    args: &serde_json::Value,
    key: &str,
) -> Result<Vec<(String, String)>, NodeError> {
    let malformed =
        || NodeError::invalid(format!("`{key}` must be an array of [name, value] pairs"));
    let items = match args.get(key) {
        None | Some(serde_json::Value::Null) => return Ok(Vec::new()),
        Some(serde_json::Value::Array(items)) => items,
        Some(_) => return Err(malformed()),
    };
    items
        .iter()
        .map(|item| {
            let pair = item.as_array().ok_or_else(malformed)?;
            match pair.as_slice() {
                [name, value] => Ok((
                    name.as_str().ok_or_else(malformed)?.to_string(),
                    value.as_str().ok_or_else(malformed)?.to_string(),
                )),
                _ => Err(malformed()),
            }
        })
        .collect()
}

/// Node replaces the whole environment when `options.env` is given; a missing
/// key is removed, and non-string values are coerced. `null` values are
/// skipped, like Node's `undefined`.
fn node_arg_env(args: &serde_json::Value) -> Result<Option<Vec<(String, String)>>, NodeError> {
    match args.get("env") {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::Object(map)) => {
            let mut out = Vec::with_capacity(map.len());
            for (key, value) in map {
                if value.is_null() {
                    continue;
                }
                let value = match value {
                    serde_json::Value::String(text) => text.clone(),
                    other => other.to_string(),
                };
                out.push((key.clone(), value));
            }
            Ok(Some(out))
        }
        Some(_) => Err(NodeError::invalid("`env` must be an object")),
    }
}

/// Install the host imports the shim expects. Each function marshals
/// its arguments as JSON, hands them to the host state, and returns a
/// QuickJS-friendly value (string / Promise).
/// Install the host import bindings + the shim into `ctx`. The shim
/// reaches the host via the global `host_*` functions, so this MUST
/// run before any extension is loaded.
///
/// `pub(crate)` so `extension_isolation` can install the same imports
/// into a freshly allocated `AsyncContext` per isolated extension.
pub(crate) fn install_imports(ctx: &Ctx<'_>, inner: &Arc<Inner>) -> rquickjs_core::Result<()> {
    let globals = ctx.globals();

    // Context tool executions see. Set once here because the host's
    // mode / hasUI / cwd never change mid-session; the shim reads it in
    // `_pi_execute_tool` instead of the host threading it through every
    // `execute_tool` call. The tool-call *id* is per-call, so it travels
    // as an argument instead.
    let tool_ctx_json = serde_json::json!({
        "mode": inner.tool_context.mode,
        "hasUI": inner.tool_context.has_ui,
        "cwd": inner.tool_context.cwd,
        "projectTrusted": inner.tool_context.project_trusted,
    })
    .to_string();
    globals.set("_pi_tool_ctx", tool_ctx_json)?;

    // The shim falls back to this value when a `node:*` module is asked
    // for the working directory (`process.cwd()` / `path.resolve` on a
    // relative path); the host is the only side that knows it.
    globals.set("_pi_cwd", inner.tool_context.cwd.clone())?;
    globals.set("_pi_project_trusted", inner.tool_context.project_trusted)?;

    // host_register_tool(json)
    let state_for_tool = inner.state.clone();
    let tool_fn = Func::from(move |json: String| -> rquickjs_core::Result<()> {
        let def: ToolDefinition = serde_json::from_str(&json).map_err(|e| {
            rquickjs_core::Error::new_from_js_message("register_tool", "protocol", e.to_string())
        })?;
        let mut state = state_for_tool.lock();
        state.log.registration_generation += 1;
        state.log.tools.push(def);
        Ok(())
    });
    globals.set("host_register_tool", tool_fn)?;

    // host_register_command(json)
    let state_for_cmd = inner.state.clone();
    let cmd_fn = Func::from(move |json: String| -> rquickjs_core::Result<()> {
        let cmd: RegisteredCommand = serde_json::from_str(&json).map_err(|e| {
            rquickjs_core::Error::new_from_js_message("register_command", "protocol", e.to_string())
        })?;
        let mut s = state_for_cmd.lock();
        let owner = s.pending_extension.clone().unwrap_or_default();
        s.command_owners.push((cmd.name.clone(), owner));
        s.log.registration_generation += 1;
        s.log.commands.push(cmd);
        Ok(())
    });
    globals.set("host_register_command", cmd_fn)?;

    // host_register_event(name) — records which extension subscribed to
    // an event, so `emit_event` can re-arm the audit actor for the
    // dispatch. Best-effort: the shim guards the call, so an extension
    // running against a shim that predates this import still loads, it
    // is just unaudited.
    let state_for_event = inner.state.clone();
    let event_fn = Func::from(move |name: String| -> rquickjs_core::Result<()> {
        let mut s = state_for_event.lock();
        let owner = s.pending_extension.clone().unwrap_or_default();
        s.event_owners.push((name, owner));
        Ok(())
    });
    globals.set("host_register_event", event_fn)?;

    // host_register_provider(json) — register one provider declared via
    // `pi.registerProvider(name, config)`. Validation failures throw a JS
    // `Error` (the shim lets it propagate) instead of silently dropping the
    // registration, so an extension author sees the bad `api` immediately.
    // A name another extension already holds is a collision and throws for
    // the same reason.
    let state_for_provider = inner.state.clone();
    let provider_fn = Func::from(move |json: String| -> rquickjs_core::Result<()> {
        let config: RegisteredProviderConfig = serde_json::from_str(&json).map_err(|e| {
            rquickjs_core::Error::new_from_js_message(
                "register_provider",
                "protocol",
                e.to_string(),
            )
        })?;
        let mut state = state_for_provider.lock();
        let owner = state.pending_extension.clone();
        state.register_provider(config, owner).map_err(|message| {
            rquickjs_core::Error::new_from_js_message("register_provider", "config", message)
        })?;
        Ok(())
    });
    globals.set("host_register_provider", provider_fn)?;

    // host_unregister_provider(name) — drop a provider registration. A
    // no-op when the name is unknown, matching upstream's
    // `unregisterProvider` contract.
    let state_for_unregister = inner.state.clone();
    let unregister_provider_fn = Func::from(move |name: String| -> rquickjs_core::Result<()> {
        state_for_unregister.lock().unregister_provider(&name);
        Ok(())
    });
    globals.set("host_unregister_provider", unregister_provider_fn)?;

    // host_append_entry(customType, dataJson)
    let state_for_entry = inner.state.clone();
    let entry_fn = Func::from(
        move |custom_type: String, data_json: String| -> rquickjs_core::Result<()> {
            let data: serde_json::Value =
                serde_json::from_str(&data_json).unwrap_or(serde_json::Value::Null);
            let mut state = state_for_entry.lock();
            state.audit_mutation("appendEntry");
            state.log.entries.push(AppendedEntry { custom_type, data });
            Ok(())
        },
    );
    globals.set("host_append_entry", entry_fn)?;

    // host_send_message(json)
    let state_for_msg = inner.state.clone();
    let msg_fn = Func::from(move |json: String| -> rquickjs_core::Result<()> {
        let value: serde_json::Value =
            serde_json::from_str(&json).unwrap_or(serde_json::Value::Null);
        let mut state = state_for_msg.lock();
        state.audit_mutation("sendMessage");
        state.log.messages.push(value);
        Ok(())
    });
    globals.set("host_send_message", msg_fn)?;

    // host_send_user_message(json)
    //
    // The shim is this global's only caller and sends `{text,
    // deliverAs?}`; `parse_user_message` rejects anything else so a
    // malformed call cannot reach the model as prompt text.
    let state_for_user = inner.state.clone();
    let user_msg_fn = Func::from(move |json: String| -> rquickjs_core::Result<()> {
        let value: serde_json::Value =
            serde_json::from_str(&json).unwrap_or(serde_json::Value::Null);
        let parsed = parse_user_message(&value).map_err(|message| {
            rquickjs_core::Error::new_from_js_message("sendUserMessage", "protocol", message)
        })?;
        let mut state = state_for_user.lock();
        state.audit_mutation("sendUserMessage");
        state.log.user_messages.push(parsed);
        Ok(())
    });
    globals.set("host_send_user_message", user_msg_fn)?;

    // host_is_idle() — the answer `ctx.isIdle()` reports.
    //
    // A live global rather than a field on the ctx envelope: mode /
    // hasUI / cwd are fixed for the session, but a turn's busy flag
    // flips many times between two dispatches, and the envelopes that
    // carry `_pi_tool_ctx` are built once at context setup.
    let agent_busy = inner.agent_busy.clone();
    let idle_fn = Func::from(move || -> bool { !agent_busy.load(Ordering::Relaxed) });
    globals.set("host_is_idle", idle_fn)?;

    // host_session_state(op, payloadJson) -> JSON string — the whole
    // synchronous half of the session-level `pi.*` surface.
    //
    // One op-dispatch import rather than seven named ones, for the same
    // reason `host_ui_region` is one: the shim needs three of these per
    // `activate()` and they are all a snapshot read, so seven imports would
    // be seven chances for the answer to be a different frame's. `snapshot`
    // returns the whole struct in one crossing, so `pi.getActiveTools()` and
    // `pi.getThinkingLevel()` in the same expression see one moment.
    //
    // Unlike the region op, the setters are synchronous here. Upstream's
    // `setActiveTools` and `setThinkingLevel` are `void`
    // (`types.ts:1406,1426`), and the only thing a caller can do with the
    // result is read it back — so the value has to be published before the
    // call returns, not queued behind a worker the way a region mutation is.
    let session_state = inner.session_state.clone();
    let session_state_fn = Func::from(move |op: String, payload_json: String| -> String {
        let payload: serde_json::Value =
            serde_json::from_str(&payload_json).unwrap_or(serde_json::Value::Null);
        // No adapter is a real state, not an error: a print-mode or RPC
        // session has no interactive allowlist, and the shim turns this
        // into the empty view such a session genuinely has.
        let Some(state) = session_state.as_ref() else {
            return match op.as_str() {
                "snapshot" => "null".to_string(),
                _ => session_state_unavailable(&op),
            };
        };
        match op.as_str() {
            "snapshot" => match state.snapshot() {
                Some(snapshot) => {
                    serde_json::to_string(&snapshot).unwrap_or_else(|_| "null".to_string())
                }
                None => "null".to_string(),
            },
            "setActiveTools" => {
                let names = payload
                    .get("names")
                    .and_then(|value| value.as_array())
                    .map(|list| {
                        list.iter()
                            .filter_map(|item| item.as_str().map(str::to_string))
                            .collect::<Vec<String>>()
                    })
                    .unwrap_or_default();
                region_envelope(
                    state.set_active_tools(names).is_ok(),
                    serde_json::Value::Null,
                )
            }
            "setThinkingLevel" => {
                let level = payload
                    .get("level")
                    .and_then(|value| value.as_str())
                    .unwrap_or_default()
                    .to_string();
                region_envelope(
                    state.set_thinking_level(level).is_ok(),
                    serde_json::Value::Null,
                )
            }
            // `setLabel` is the one session-state op whose failure the
            // shim raises rather than swallows: upstream throws
            // `Entry <id> not found` (`session-manager.ts:1247`), and an
            // extension that labels an id from before a `/tree` navigation
            // has to be told rather than left watching nothing happen.
            "setLabel" => {
                let entry_id = payload
                    .get("entryId")
                    .and_then(|value| value.as_str())
                    .unwrap_or_default()
                    .to_string();
                let label = payload
                    .get("label")
                    .and_then(|value| value.as_str())
                    .map(str::to_string);
                match state.set_label(&entry_id, label.as_deref()) {
                    Ok(()) => region_envelope(true, serde_json::Value::Null),
                    Err(message) => session_state_error(&message),
                }
            }
            // `ctx.abort()` (`types.ts:338`). Synchronous because the
            // effect has to be *visible to the next statement*: upstream
            // runs installed abort handlers and otherwise aborts the
            // session (`agent-session.ts:2651-2656`), and
            // `pi-background-tasks`' child guard calls this from a
            // `context` handler and documents that the provider call
            // following that handler sees an already-aborted signal. A
            // queued op would let the provider out the door first, which is
            // exactly the race the guard exists to close.
            //
            // `ok:false` is a truthful answer, not a failure the shim
            // raises: upstream returns `void`, so the extension has no
            // channel to read the outcome through, and a host with no turn
            // in flight has nothing to interrupt. What the guard depends on
            // is that the cancellation was *delivered* before this returns,
            // not that it reports back.
            "abort" => match state.abort() {
                Ok(()) => region_envelope(true, serde_json::Value::Null),
                Err(message) => session_state_error(&message),
            },
            // `ctx.hasPendingMessages()` — upstream's
            // `pendingMessageCount > 0` (`agent-session.ts:2658-2660`).
            // Answered here rather than in the shim because the queue is
            // host state: `pending` is the same number the composer's
            // queue depth reads.
            "hasPendingMessages" => region_envelope(
                true,
                serde_json::json!({ "pending": state.has_pending_messages() }),
            ),
            // `ctx.getContextUsage()` — a read, so it rides the synchronous
            // table like `hasPendingMessages`. `null` is upstream's own
            // "not known yet" answer (`types.ts:291`), not a failure: the
            // shim forwards `undefined` and an extension branches on it.
            "contextUsage" => region_envelope(
                true,
                match state.context_usage() {
                    Some(usage) => serde_json::to_value(usage).unwrap_or(serde_json::Value::Null),
                    None => serde_json::Value::Null,
                },
            ),
            other => session_state_unavailable(other),
        }
    });
    globals.set("host_session_state", session_state_fn)?;

    // host_session_set_model(modelJson) -> Promise<boolean> — the one
    // genuinely async member of the group. Upstream's `setModel` returns
    // `Promise<boolean>` because the answer depends on whether the target
    // provider is authenticated (`types.ts:1415-1419`), which takes a round
    // trip this side cannot fake. The envelope carries `ok:false` for
    // upstream's own "not switched" and a rejected promise for a host that
    // could not try at all; the shim keeps those two apart so
    // `if (await pi.setModel(m))` cannot run on a host that never tried.
    let session_model = inner.session_state.clone();
    let session_model_fn = move |model_json: String| {
        let state = session_model.clone();
        async move {
            let model: serde_json::Value =
                serde_json::from_str(&model_json).unwrap_or(serde_json::Value::Null);
            match state {
                Some(state) => match state.set_model(model).await {
                    // `ok` here means "the host tried", `switched` is
                    // upstream's own boolean. Keeping them apart is the
                    // point: a host that declined reports `ok:false` and
                    // rejects, and one that tried and failed reports
                    // `ok:true, switched:false`, so
                    // `if (await pi.setModel(m))` cannot pass on a host
                    // that never attempted the switch.
                    Ok(switched) => {
                        serde_json::json!({"ok": true, "switched": switched}).to_string()
                    }
                    Err(message) => session_state_error(&message),
                },
                None => {
                    session_state_error("the host does not expose model selection to extensions")
                }
            }
        }
    };
    globals.set(
        "host_session_set_model",
        Function::new(ctx.clone(), Async(session_model_fn))?,
    )?;

    // host_session_action(op, payloadJson) -> Promise<value> — the
    // session-lifecycle half of the ctx: `compact`, `newSession`, `fork`,
    // `navigateTree`, `switchSession`, `reload`.
    //
    // One global for the whole group, for the same reason the sync table is
    // one global: six separate async globals would grow the import surface
    // by six names for what is one dispatch entry. The op string is the ctx
    // method's own name, so adding a seventh action later is a match arm
    // here and a key in the shim — not a new import to keep stable.
    let session_action = inner.session_state.clone();
    let session_action_fn = move |op: String, payload_json: String| {
        let state = session_action.clone();
        async move {
            let payload: serde_json::Value =
                serde_json::from_str(&payload_json).unwrap_or_else(|_| serde_json::json!({}));
            match state {
                Some(state) => match state.session_action(&op, payload).await {
                    Ok(value) => serde_json::json!({"ok": true, "value": value}).to_string(),
                    Err(message) => session_state_error(&message),
                },
                None => session_state_error(
                    "the host does not expose the session lifecycle to extensions",
                ),
            }
        }
    };
    globals.set(
        "host_session_action",
        Function::new(ctx.clone(), Async(session_action_fn))?,
    )?;

    // host_session_wait_idle() -> Promise<void> — the second async member,
    // and the only one whose *value* is a moment rather than a fact.
    //
    // `ctx.waitForIdle()` resolves when the agent stops streaming
    // (`types.ts:360`), so it cannot be answered from anything a snapshot
    // carries: the caller has to be handed something that settles later.
    // Upstream declares it command-context only, and that is also why it is
    // async here — a command handler runs *from* the loop, so a shim-level
    // poll of `host_is_idle()` would wait on a frame that is blocked
    // awaiting this very call.
    //
    // A rejected promise is the honest answer for a host with no turn to
    // wait for. Resolving instead would let a command continue as though the
    // agent had finished, which is the one reading of "idle" that is never
    // safe.
    let session_wait = inner.session_state.clone();
    let session_wait_fn = move || {
        let state = session_wait.clone();
        async move {
            match state {
                Some(state) => match state.wait_for_idle().await {
                    Ok(()) => serde_json::json!({ "ok": true }).to_string(),
                    Err(message) => session_state_error(&message),
                },
                None => session_state_error("the host does not track a running turn"),
            }
        }
    };
    globals.set(
        "host_session_wait_idle",
        Function::new(ctx.clone(), Async(session_wait_fn))?,
    )?;

    // host_model_registry(op, payloadJson) -> JSON string — the synchronous
    // half of `ctx.modelRegistry`. One op-dispatch import, for the same
    // reason `host_session_state` is one: `getAll()` and `find()` are plain
    // expression reads upstream, so the answer has to be there when the call
    // returns, and one crossing is one chance for two reads in the same
    // expression to agree.
    //
    // The catalog and the credential store live in `pi-ai`, which this crate
    // does not depend on, so the work happens behind an injected
    // [`crate::model_registry::ModelRegistryHost`]. What this import adds on
    // top of it is the *extension-registered* half: a `pi.registerProvider`
    // config lives in `HostState`, and upstream's registry shows its models
    // in `getAll()`/`getAvailable()`/`find()` too, so the two sources are
    // merged here rather than in the shim.
    let registry_port = inner.model_registry.clone();
    let registry_state = inner.state.clone();
    let model_registry_fn = Func::from(move |op: String, payload_json: String| -> String {
        let payload: serde_json::Value =
            serde_json::from_str(&payload_json).unwrap_or(serde_json::Value::Null);
        let registered = registered_provider_table(&registry_state.lock());
        let registered_for = |provider: &str| {
            registered
                .iter()
                .find(|entry| {
                    entry.get("name").and_then(serde_json::Value::as_str) == Some(provider)
                })
                .cloned()
        };
        let registered_key = |provider: &str| {
            registered_for(provider)
                .and_then(|entry| entry.get("apiKey").cloned())
                .and_then(|key| key.as_str().map(str::to_string))
        };
        let Some(port) = registry_port.as_ref() else {
            // No catalog wired is a real state rather than an error: a
            // print-mode or RPC host without an embedder still has to answer
            // `ctx.modelRegistry.getAll()` with `[]`, because the method
            // exists on the object an extension was written against.
            return match op.as_str() {
                "snapshot" => serde_json::json!({
                    "ok": true,
                    "models": registered_provider_models(&registry_state.lock()),
                    "available": [],
                    "registered": registered,
                })
                .to_string(),
                "configured" => serde_json::json!({"ok": true, "configured": false}).to_string(),
                "authStatus" => serde_json::json!({
                    "ok": true,
                    "status": {"configured": false},
                })
                .to_string(),
                "displayName" => {
                    let provider = payload
                        .get("provider")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or_default();
                    serde_json::json!({
                        "ok": true,
                        "name": registered_for(provider)
                            .and_then(|entry| entry.get("displayName").cloned())
                            .filter(|value| !value.is_null()),
                    })
                    .to_string()
                }
                other => model_registry_unavailable(other),
            };
        };
        match op.as_str() {
            // One read of everything a synchronous `getAll()` / `find()` /
            // `getAvailable()` needs, so two of them in one expression see
            // one moment.
            "snapshot" => {
                let mut models = port.all_models();
                models.extend(registered_provider_models(&registry_state.lock()));
                let mut available: Vec<String> = Vec::new();
                let mut seen: std::collections::BTreeSet<String> =
                    std::collections::BTreeSet::new();
                for model in &models {
                    let Some(provider) = model.get("provider").and_then(serde_json::Value::as_str)
                    else {
                        continue;
                    };
                    if !seen.insert(provider.to_string()) {
                        continue;
                    }
                    if port.is_configured(provider, registered_key(provider).as_deref()) {
                        available.push(provider.to_string());
                    }
                }
                serde_json::json!({
                    "ok": true,
                    "models": models,
                    "available": available,
                    "registered": registered,
                })
                .to_string()
            }
            "configured" => {
                let provider = payload
                    .get("provider")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default();
                serde_json::json!({
                    "ok": true,
                    "configured": port.is_configured(provider, registered_key(provider).as_deref()),
                })
                .to_string()
            }
            "authStatus" => {
                let provider = payload
                    .get("provider")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default();
                let status =
                    port.provider_auth_status(provider, registered_key(provider).as_deref());
                serde_json::json!({"ok": true, "status": status}).to_string()
            }
            "displayName" => {
                let provider = payload
                    .get("provider")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default();
                let name = registered_for(provider)
                    .and_then(|entry| entry.get("displayName").cloned())
                    .filter(|value| !value.is_null())
                    .or_else(|| port.display_name(provider).map(serde_json::Value::String));
                serde_json::json!({"ok": true, "name": name}).to_string()
            }
            other => model_registry_unavailable(other),
        }
    });
    globals.set("host_model_registry", model_registry_fn)?;

    // host_model_registry_call(op, payloadJson) -> Promise<string> — the
    // async half (`getApiKeyAndHeaders`, `getProviderAuth`, `refresh`).
    // Separate from the synchronous import because these read the credential
    // store and can refresh an OAuth token; the shim awaits them exactly the
    // way upstream awaits the same calls.
    let registry_async = inner.model_registry.clone();
    let registry_async_state = inner.state.clone();
    let model_registry_call_fn = move |op: String, payload_json: String| {
        let port = registry_async.clone();
        let state = registry_async_state.clone();
        async move {
            let payload: serde_json::Value =
                serde_json::from_str(&payload_json).unwrap_or(serde_json::Value::Null);
            let registered = registered_provider_table(&state.lock());
            let registered_for = |provider: &str| {
                registered
                    .iter()
                    .find(|entry| {
                        entry.get("name").and_then(serde_json::Value::as_str) == Some(provider)
                    })
                    .cloned()
            };
            let registered_key = |provider: &str| {
                registered_for(provider)
                    .and_then(|entry| entry.get("apiKey").cloned())
                    .and_then(|key| key.as_str().map(str::to_string))
            };
            let registered_base_url = |provider: &str| {
                registered_for(provider)
                    .and_then(|entry| entry.get("baseUrl").cloned())
                    .and_then(|url| url.as_str().map(str::to_string))
            };
            let provider = payload
                .get("provider")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_string();
            let Some(port) = port.as_ref() else {
                return match op.as_str() {
                    "apiKeyAndHeaders" => serde_json::json!({
                        "ok": true,
                        "result": {
                            "ok": false,
                            "error": format!("No API key found for \"{provider}\""),
                        },
                    })
                    .to_string(),
                    "refresh" => serde_json::json!({
                        "ok": true,
                        "result": {"aborted": false, "errors": {}},
                    })
                    .to_string(),
                    "providerAuth" | "apiKeyForProvider" => {
                        serde_json::json!({"ok": true, "result": null}).to_string()
                    }
                    other => model_registry_unavailable(other),
                };
            };
            match op.as_str() {
                "apiKeyAndHeaders" => {
                    let result = port
                        .api_key_and_headers(
                            &provider,
                            registered_key(&provider).as_deref(),
                            registered_base_url(&provider).as_deref(),
                        )
                        .await;
                    serde_json::json!({"ok": true, "result": result}).to_string()
                }
                "providerAuth" => {
                    let result = port
                        .provider_auth(&provider, registered_key(&provider).as_deref())
                        .await;
                    serde_json::json!({"ok": true, "result": result}).to_string()
                }
                "apiKeyForProvider" => {
                    let result = port
                        .api_key_for_provider(&provider, registered_key(&provider).as_deref())
                        .await;
                    serde_json::json!({"ok": true, "result": result}).to_string()
                }
                "refresh" => {
                    let options = payload
                        .get("options")
                        .cloned()
                        .unwrap_or(serde_json::Value::Null);
                    let result = port.refresh(options).await;
                    serde_json::json!({"ok": true, "result": result}).to_string()
                }
                "classify" | "generateImages" => {
                    let field = |name: &str| {
                        payload
                            .get(name)
                            .cloned()
                            .unwrap_or(serde_json::Value::Null)
                    };
                    let (model, context, options) =
                        (field("model"), field("context"), field("options"));
                    let result = if op == "classify" {
                        port.classify(model, context, options).await
                    } else {
                        port.generate_images(model, context, options).await
                    };
                    match result {
                        Some(result) => {
                            serde_json::json!({"ok": true, "result": result}).to_string()
                        }
                        None => model_registry_unavailable(&op),
                    }
                }
                other => model_registry_unavailable(other),
            }
        }
    };
    globals.set(
        "host_model_registry_call",
        Function::new(ctx.clone(), Async(model_registry_call_fn))?,
    )?;

    // `__pi_performance_now()` — the hot path.
    //
    // This is a direct import rather than a `performance.now` op on the
    // JSON envelope, and the reason is measurable: `__pi_now()` sits under
    // every `new Event()`, and the installed corpus calls
    // `performance.now` 162 times on its own. A `host_node_call` would
    // serialise an argument object, cross the boundary, and parse a
    // `{"ok":true,"value":<number>}` envelope to return one `f64` — three
    // allocations and a parse on the most-called host function in the
    // system, to hand back a number the host already had. `host_is_idle`
    // above is the same shape for the same reason.
    //
    // `Arc<Inner>` outlives the closure, so the borrow is sound for as
    // long as the global exists.
    let perf_now_inner = inner.clone();
    let perf_now_fn = Func::from(move || -> f64 { perf_now_inner.performance.now() });
    globals.set("__pi_performance_now", perf_now_fn)?;

    // `__pi_performance_time_origin()` — read once per host at install
    // time rather than per call, so it is a value, not a function.
    let time_origin = inner.performance.time_origin();
    globals.set("__pi_performance_time_origin", time_origin)?;

    // `__pi_navigator_facts()` — the ungated client-identity table.
    //
    // This is a compile-time constant, so it is published once as a JSON
    // string at register time rather than as an op the prelude calls on
    // every read: the prelude parses it exactly once, at install. The
    // gated sibling, `navigator.hardwareConcurrency`, does go through
    // `host_node_call`, because that is the read that has to be checked.
    let navigator_facts_json = crate::web_platform::navigator_facts().to_string();
    globals.set("__pi_navigator_facts", navigator_facts_json)?;

    // host_set_session_name(name)
    let state_for_name = inner.state.clone();
    let name_fn = Func::from(move |name: String| -> rquickjs_core::Result<()> {
        let mut state = state_for_name.lock();
        state.audit_mutation("setSessionName");
        state.log.session_name = Some(name);
        Ok(())
    });
    globals.set("host_set_session_name", name_fn)?;

    // host_ui_notify(message, level) — sync, fire-and-forget.
    let state_for_notify = inner.state.clone();
    let ui_tx_for_notify = inner.ui_tx.clone();
    let notify_fn = Func::from(
        move |message: String, level: String| -> rquickjs_core::Result<()> {
            let ui_level = match level.as_str() {
                "success" => UiLevel::Success,
                "warning" => UiLevel::Warning,
                "error" => UiLevel::Error,
                _ => UiLevel::Info,
            };
            let (tx, _rx) = oneshot::channel();
            let _ = ui_tx_for_notify.send(UiRequestEnvelope {
                request: UiRequest::Notify {
                    message: message.clone(),
                    level: ui_level,
                },
                reply: tx,
            });
            state_for_notify.lock().log.entries.push(AppendedEntry {
                custom_type: "ui_notify".into(),
                data: serde_json::json!({"message": message, "level": level}),
            });
            Ok(())
        },
    );
    globals.set("host_ui_notify", notify_fn)?;

    // host_log(level, message)
    let log_fn = Func::from(
        move |level: String, message: String| -> rquickjs_core::Result<()> {
            match level.as_str() {
                "error" => tracing::error!(target: "pi_extension", "{}", message),
                "warn" => tracing::warn!(target: "pi_extension", "{}", message),
                "debug" => tracing::debug!(target: "pi_extension", "{}", message),
                "trace" => tracing::trace!(target: "pi_extension", "{}", message),
                _ => tracing::info!(target: "pi_extension", "{}", message),
            }
            Ok(())
        },
    );
    globals.set("host_log", log_fn)?;

    // host_node_call(op, argsJson, payload) — the single entry point behind
    // the `node:*` virtual modules (fs / os / process / crypto /
    // child_process). Returns a JSON *envelope* (`{"ok":true,"value":…}` /
    // `{"ok":false,…}`) instead of throwing so the shim can build the
    // `Error` object with the `code` / `syscall` / `path` fields Node
    // extensions branch on. `child_process` needs the live-child bridge, so
    // the import closes over a clone of it.
    //
    // `payload` is the third argument and it is a real `Uint8Array`, read
    // in place rather than serialised. It is optional, so every op that
    // only needs JSON arguments keeps calling this with two. The ops that
    // want it are the byte ones — `string_decoder`, and later `buffer`,
    // `zlib` and `fs` — and for them the difference is not a constant
    // factor: a 4 KiB `write()` costs one `JSON.stringify` of 4096 numbers
    // plus a parse on the way in, where the zero-copy path hands Rust a
    // `&[u8]` pointing straight at the array's storage.
    let bridge = ChildBridge {
        children: inner.children.clone(),
        next_child: inner.next_child.clone(),
        timeout: inner.timeout,
    };
    let node_call_bridge = bridge.clone();
    let node_call_state = inner.state.clone();
    let node_call_policy = inner.policy.clone();
    let node_call_rollout = inner.rollout.clone();
    let node_call_fs = inner.fs.clone();
    // The session's working directory, cloned for the same reason as every
    // dep above: the import closure must not borrow `inner`, because the
    // closure's inferred lifetime is tied to `Ctx<'js>` and `Ctx` is
    // invariant over it. A borrow of `inner` inside the closure makes the
    // whole `install_imports` body fail that check.
    let node_call_cwd = std::path::PathBuf::from(inner.tool_context.cwd.clone());
    let node_call_extension_roots = inner.extension_fs_roots.clone();
    let node_call_risk = inner.runtime_risk.clone();
    let node_call_risk_config = inner.runtime_risk_config.clone();
    let node_call_reactor = inner.reactor.clone();
    let node_call_facts = inner.runtime_facts.clone();
    // `PerformanceState` is neither `Clone` nor `Copy` — it owns a mutex
    // and a clock — so the op table reaches it through a clone of the same
    // `Arc<Inner>` rather than copying it. Two instances would mean two
    // clocks that disagree about when the runtime started, which is the
    // one thing `performance` exists to get right, so the borrow is taken
    // from the shared owner on every call instead.
    let node_call_performance = inner.clone();
    // `'static`, so it outlives the borrow of `inner` and can only hold
    // clones of what `risk` needs — the same shape as the exec gate.
    let node_call_admit = move |actor: Option<&str>| -> Option<String> {
        risk(
            &node_call_risk,
            &node_call_risk_config,
            &node_call_reactor,
            actor,
        )
    };
    let node_call_fn = Func::from(
        move |op: String, args_json: String, payload: Opt<Value<'_>>| -> String {
            let actor = node_call_state.lock().pending_extension.clone();
            // The slice has to outlive the dispatch call, so the
            // `TypedArray` is held in a local and borrowed from: the bytes
            // are a view of the engine's own storage, not a copy of them.
            // The read is delegated to `pi-extensions-ffi` — see the note
            // on `host_http_respond` below. `Opt` holds the array so the
            // borrow below has something to point at.
            let payload = payload.0;
            // Which way the bytes travel is the op's decision, and it has
            // to be made here — this is the one place the live engine
            // value exists, so it is the only place a writable view of the
            // engine's storage can be taken. `fills_payload` answers it
            // from the op name.
            //
            // The parameter is a `Value` rather than a `TypedArray<u8>`
            // because the classification is not the host's to guess.
            // `TypedArray::<u8>::from_object` tests the *element type*, so
            // binding the payload as one would reject an `Int8Array` or a
            // `DataView` in the argument binding itself — before any host
            // code runs, and so with no way to raise the
            // `ERR_INVALID_ARG_TYPE` node raises for them. `view_window`
            // is the classification node's contract actually needs.
            //
            // One `if` rather than two `let`s, and that is a borrow-checker
            // requirement rather than a style choice: an immutable borrow
            // held in a variable that outlives the statement would
            // conflict with the mutable one below even though only one
            // branch ever runs. Inside a single expression the two
            // borrows are created on disjoint paths, so exactly one of
            // `bytes` / `storage` ever exists.
            let mut window = payload.and_then(pi_extensions_ffi::view_window);
            let (bytes, storage) = if crate::fs_descriptors::fills_payload(&op) {
                (None, window.as_mut().and_then(|view| view.write()))
            } else {
                (window.as_ref().and_then(|view| view.read()), None)
            };
            let deps = NodeCallDeps {
                bridge: &node_call_bridge,
                policy: &node_call_policy,
                fs: &node_call_fs,
                extension_fs_roots: &node_call_extension_roots,
                admit: &node_call_admit,
                rollout: &node_call_rollout,
                actor: actor.as_deref(),
                facts: &node_call_facts,
                performance: &node_call_performance.performance,
                binary: &node_call_performance.binary,
                streams: &node_call_performance.streams,
                sqlite: &node_call_performance.sqlite,
                http2: &node_call_performance.http2,
                sockets: &node_call_performance.sockets,
                wasm: &node_call_performance.wasm,
                watches: &node_call_performance.watches,
                descriptors: &node_call_performance.descriptors,
                directories: &node_call_performance.directories,
                cwd: &node_call_cwd,
            };
            host_node_call_dispatch(&deps, &op, &args_json, &mut NodePayload { bytes, storage })
        },
    );
    globals.set("host_node_call", node_call_fn)?;

    // host_child_read(handle, stream) -> Promise<{data, done}> — drains what
    // the reader task has buffered so far. `data` is base64 so arbitrary
    // binary survives the JSON envelope.
    let read_bridge = bridge.clone();
    let child_read_fn = move |handle: u64, stream: String| {
        let children = read_bridge.children.clone();
        async move { child_read_impl(handle, stream, &children).await }
    };
    globals.set(
        "host_child_read",
        Function::new(ctx.clone(), Async(child_read_fn))?,
    )?;

    // host_child_wait(handle) -> Promise<{code, signal, killed, timedOut}>
    let wait_bridge = bridge.clone();
    let child_wait_fn = move |handle: u64| {
        let children = wait_bridge.children.clone();
        async move { child_wait_impl(handle, &children).await }
    };
    globals.set(
        "host_child_wait",
        Function::new(ctx.clone(), Async(child_wait_fn))?,
    )?;

    // Async host imports below return a JS Promise. Each one sends a
    // UiRequest on the channel and awaits the response oneshot. The
    // helper `async fn`s defined above take the channel + state by
    // value; the closures here bind them once at install time so each
    // JS call constructs a fresh Future.
    let ui_tx = inner.ui_tx.clone();
    let state_for_async = inner.state.clone();
    let inner_for_async = inner.clone();
    let confirm_fn = move |title: String, body: String| {
        host_confirm_impl(
            title,
            body,
            ui_tx.clone(),
            state_for_async.clone(),
            inner_for_async.clone(),
        )
    };
    let confirm_function = Function::new(ctx.clone(), Async(confirm_fn))?;
    globals.set("host_ui_confirm", confirm_function)?;

    let ui_tx = inner.ui_tx.clone();
    let state_for_async = inner.state.clone();
    let inner_for_async = inner.clone();
    let input_fn = move |title: String, placeholder: String| {
        host_input_impl(
            title,
            placeholder,
            ui_tx.clone(),
            state_for_async.clone(),
            inner_for_async.clone(),
        )
    };
    let input_function = Function::new(ctx.clone(), Async(input_fn))?;
    globals.set("host_ui_input", input_function)?;

    let ui_tx = inner.ui_tx.clone();
    let state_for_async = inner.state.clone();
    let inner_for_async = inner.clone();
    let select_fn = move |title: String, options_json: String| {
        host_select_impl(
            title,
            options_json,
            ui_tx.clone(),
            state_for_async.clone(),
            inner_for_async.clone(),
        )
    };
    let select_function = Function::new(ctx.clone(), Async(select_fn))?;
    globals.set("host_ui_select", select_function)?;

    // host_exec_cancel(id) — cancel a running `pi.exec`. The shim calls
    // this when the extension's `options.signal` fires; the host kills the
    // child and `host_exec` resolves with `killed: true`.
    let cancel_bridge = inner.execs.clone();
    let cancel_fn = Func::from(move |id: u64| -> rquickjs_core::Result<()> {
        cancel_bridge.cancel(id);
        Ok(())
    });
    globals.set("host_exec_cancel", cancel_fn)?;

    // host_exec(command, argsJson) -> Promise<string> — the `pi.exec`
    // bridge. Resolves with the JSON `ExecResult`
    // (`{stdout, stderr, code, killed}`); never rejects, like upstream.
    //
    // The `exec` capability is checked here rather than in
    // `host_exec_impl` because the check needs the caller's identity and
    // the policy snapshot, and this closure is the first point holding
    // both. A denial is reported as a failed run rather than a rejected
    // promise: the shim and every real extension already branch on
    // `code`, and rejecting would be a new failure shape. `killed: false`
    // because nothing was spawned — the run was refused, not terminated.
    let exec_bridge = inner.execs.clone();
    let exec_state = inner.state.clone();
    let exec_policy = inner.policy.clone();
    let exec_rollout = inner.rollout.clone();
    let exec_tier_policy = inner.exec_policy;
    let exec_ledger = inner.exec_ledger.clone();
    let exec_risk = inner.runtime_risk.clone();
    let exec_risk_config = inner.runtime_risk_config.clone();
    let exec_mesh = inner.reactor.clone();
    let exec_fn = move |command: String, args_json: String| {
        let bridge = exec_bridge.clone();
        let state = exec_state.clone();
        let policy = exec_policy.clone();
        let tier_policy = exec_tier_policy;
        let ledger = exec_ledger.clone();
        let risk_registry = exec_risk.clone();
        let risk_config = exec_risk_config.clone();
        let mesh = exec_mesh.clone();
        let rollout = exec_rollout.clone();
        async move {
            let refused = |message: String| {
                Ok(serde_json::to_string(&ExecOutcome {
                    stdout: String::new(),
                    stderr: message,
                    code: -1,
                    killed: false,
                })
                .unwrap_or_else(|_| {
                    r#"{"stdout":"","stderr":"","code":-1,"killed":false}"#.to_string()
                }))
            };
            let actor = state.lock().pending_extension.clone();
            if let Some(err) =
                check_capability(&policy, &rollout, Capability::Exec, actor.as_deref())
            {
                return refused(err.message);
            }
            // Same two gates as `host_node_call`, in the same order: a
            // spawn is the side effect the risk layer exists to catch.
            if let Some(reason) = risk(&risk_registry, &risk_config, &mesh, actor.as_deref()) {
                return refused(reason);
            }
            // Risk mediation runs on the real argv, never on a
            // reconstructed shell string: `pi.exec` spawns without a
            // shell, so `echo "rm -rf /"` is text and `["rm","-rf","/"]`
            // is a root delete.
            let request: ExecRequest = serde_json::from_str(&args_json).unwrap_or_default();
            let classes = classify_dangerous_argv(&command, &request.args);
            // Two independent signals, whichever is higher: what the
            // program is (`sudo`, `mkfs`, `dd`) and what this specific
            // invocation does (`rm -rf /`). Neither subsumes the other.
            let worst = classes
                .iter()
                .map(|class| class.worst_tier())
                .max()
                .map_or_else(
                    || program_risk_tier(&command, &request.args),
                    |from_class| from_class.max(program_risk_tier(&command, &request.args)),
                );
            let permitted = tier_policy.permits(worst);
            ledger.append(ExecMediationLedgerEntry {
                extension_id: actor.clone().unwrap_or_default(),
                raw: command.clone(),
                argv: redact_argv_for_logging(&request.args),
                tier: worst,
                permitted,
            });
            if !permitted {
                let named: Vec<&str> = classes.iter().map(|class| class.label()).collect();
                let detail = if named.is_empty() {
                    String::new()
                } else {
                    format!(" [{}]", named.join(", "))
                };
                return refused(format!(
                    "exec refused by mediation: `{}` is tier {}{detail}",
                    command,
                    worst.name()
                ));
            }
            host_exec_impl(&bridge, command, args_json).await
        }
    };
    let exec_function = Function::new(ctx.clone(), Async(exec_fn))?;
    globals.set("host_exec", exec_function)?;

    // host_fetch_cancel(id) — cancel a running `fetch`. The shim calls this
    // when the request's `AbortSignal` fires; the host drops the in-flight
    // request and `host_fetch` resolves with the `AbortError` envelope.
    let fetch_cancel_bridge = inner.execs.clone();
    let fetch_cancel_fn = Func::from(move |id: u64| -> rquickjs_core::Result<()> {
        fetch_cancel_bridge.cancel(id);
        Ok(())
    });
    globals.set("host_fetch_cancel", fetch_cancel_fn)?;

    // host_fetch(requestJson) -> Promise<string> — the `fetch` global's
    // transport. `requestJson` is
    // `{id?, url, method?, headers?, body?(base64), timeout?}`; resolves with
    // the JSON `{ok, status, statusText, url, redirected, headers, body}`
    // envelope (or `{ok:false,name,message}`). Never rejects.
    //
    // `fetch` is a network-egress gate in exactly the sense `host_exec` is a
    // process-spawn gate, so it answers to the `http` capability here. Omitting
    // it would leave `deny_caps: [exec]` looking like a network lockdown when
    // it is not.
    let fetch_bridge = inner.execs.clone();
    let fetch_state = inner.state.clone();
    let fetch_policy = inner.policy.clone();
    let fetch_rollout = inner.rollout.clone();
    let fetch_fn = move |request_json: String| {
        let bridge = fetch_bridge.clone();
        let state = fetch_state.clone();
        let policy = fetch_policy.clone();
        let rollout = fetch_rollout.clone();
        async move {
            let actor = state.lock().pending_extension.clone();
            if let Some(err) =
                check_capability(&policy, &rollout, Capability::Http, actor.as_deref())
            {
                return Ok(fetch_error_envelope("TypeError", &err.message));
            }
            host_fetch_impl(&bridge, &request_json).await
        }
    };
    let fetch_function = Function::new(ctx.clone(), Async(fetch_fn))?;
    globals.set("host_fetch", fetch_function)?;

    // host_ws_next(handle) -> Promise<string> — one `webSocket` event, as
    // the JSON `{kind, …}` record [`crate::web_socket::Event`] renders.
    // The prelude runs one `await` loop per socket; this is the await.
    //
    // The gate is `webSocket.open`, not this op: a socket that exists was
    // already admitted under `Capability::Http`, and re-checking here
    // would charge every `onmessage` to the capability budget. A handle
    // the store no longer has answers `{kind:"none"}`, which is exactly
    // what a pump loop reads as "stop" — the released case.
    let ws_next_inner = inner.clone();
    let ws_next_fn = move |handle: u64| {
        let inner = ws_next_inner.clone();
        async move {
            match crate::web_socket::socket_next(&inner.sockets, handle).await {
                Ok(event) => Ok::<String, rquickjs_core::Error>(event.to_string()),
                Err(_) => Ok(serde_json::json!({ "kind": "none" }).to_string()),
            }
        }
    };
    globals.set(
        "host_ws_next",
        Function::new(ctx.clone(), Async(ws_next_fn))?,
    )?;

    // host_fs_watch_next(handle) -> Promise<string> — one `fs.watch`
    // event, as the JSON `{kind, …}` record [`crate::fs_watch::WatchEvent`]
    // renders. The `node:fs` fragment runs one `await` loop per watcher;
    // this is the await, and it is the same shape `host_ws_next` has.
    //
    // The gate is `fs.watch`, not this op: the watcher was already
    // admitted under `Capability::FsRead`, and a handle the store no
    // longer has answers `{kind:"none"}`, which is what the pump loop
    // reads as "stop".
    let watch_next_inner = inner.clone();
    let watch_next_fn = move |handle: u64| {
        let inner = watch_next_inner.clone();
        async move {
            match crate::fs_watch::watch_next(&inner.watches, handle).await {
                Ok(event) => Ok::<String, rquickjs_core::Error>(event.to_string()),
                Err(_) => Ok(serde_json::json!({ "kind": "none" }).to_string()),
            }
        }
    };
    globals.set(
        "host_fs_watch_next",
        Function::new(ctx.clone(), Async(watch_next_fn))?,
    )?;

    // host_fs_cp_sync(source, destination, optionsJson, filter) and
    // host_fs_cp(source, destination, optionsJson, filter) — `fs.cpSync`
    // and `fs.cp` / `fs/promises.cp`, over the one walk in
    // `crate::fs_cp`.
    //
    // Two imports rather than one because one of them has to be
    // synchronous, and the difference is not a detail of plumbing:
    // `fs.cpSync` is a **synchronous** API, so its filter has to have
    // answered by the time the call returns, while `fs.promises.cp` is
    // allowed to await one. Node enforces the same rule from the other
    // side — an `async` filter under `cpSync` is
    // `ERR_INVALID_RETURN_VALUE` — so the two cannot share an adapter.
    //
    // The walk itself is one `async fn` in both cases. `cpSync` drives it
    // with `block_on` over futures that are ready on the first poll, so
    // nothing ever parks and the JavaScript thread is held for exactly as
    // long as the copy takes — which is what a synchronous API means.
    //
    // The predicate arrives **as an argument**. An id, or a slot in a
    // registry the host owns, would add a lookup whose only job is to hand
    // back the function the caller already had; `undefined` is the whole
    // of the "no filter" case and needs no bookkeeping.
    globals.set(
        "host_fs_cp_sync",
        Func::from(fs_cp_sync_import(inner.clone())),
    )?;
    globals.set(
        "host_fs_cp",
        Function::new(ctx.clone(), Async(fs_cp_async_import(inner.clone())))?,
    )?;

    // structuredClone(value, options) — the structured clone algorithm over
    // live values, implemented in `src/structured_clone.rs`. The prelude
    // publishes `__pi_clone_support` (the constructors `rquickjs` cannot
    // build); every step of the algorithm is Rust.
    //
    // `Rest` rather than two typed parameters: node distinguishes a missing
    // argument (a `TypeError` with `ERR_MISSING_ARGS`) from an explicit
    // `undefined` (a legal clone of `undefined`), and a typed parameter
    // cannot tell the two apart.
    globals.set(
        "structuredClone",
        Function::new(ctx.clone(), crate::structured_clone::call)?
            .with_name("structuredClone")?
            .with_length(2)?,
    )?;

    // -- node:http (server half) -------------------------------------------
    //
    // Three synchronous native imports, because the socket is not an
    // `async` job: `tiny_http` blocks on its own thread and the
    // request/response handshake is a channel handoff. Each one returns the
    // `{ok, value}` / `{ok: false, code, message}` envelope rather than
    // throwing, because they are called from inside a `res.end()` deep in an
    // application handler, where a throw would unwind the extension instead
    // of failing the one response.
    //
    // `host_http_listen` is the gate: binding a port is a network side
    // effect, exactly as `fetch` is a network-egress one, so both answer to
    // `Capability::Http`. Omitting it here would leave `deny_caps: [http]`
    // looking like it closed the network when it only closed egress.
    let http_listen_servers = inner.http.clone();
    let http_listen_state = inner.state.clone();
    let http_listen_policy = inner.policy.clone();
    let http_listen_rollout = inner.rollout.clone();
    let http_listen_fn = Func::from(move |values: Rest<Value<'_>>| -> String {
        let values = values.0;
        let port = values
            .first()
            .and_then(Value::as_number)
            .and_then(|number| u16::try_from(number as i64).ok())
            .unwrap_or(0);
        let host = values
            .get(1)
            .and_then(Value::as_string)
            .and_then(|text| text.to_string().ok())
            .unwrap_or_default();
        let Some(on_request) = values.get(2).and_then(Value::as_function).cloned() else {
            return http_error_envelope(
                "ERR_PI_HTTP_LISTEN_FAILED",
                "host_http_listen was called without a request callback",
            );
        };
        let Some(on_closed) = values.get(3).and_then(Value::as_function).cloned() else {
            return http_error_envelope(
                "ERR_PI_HTTP_LISTEN_FAILED",
                "host_http_listen was called without a close callback",
            );
        };

        let actor = http_listen_state.lock().pending_extension.clone();
        if let Some(error) = check_capability(
            &http_listen_policy,
            &http_listen_rollout,
            Capability::Http,
            actor.as_deref(),
        ) {
            return http_error_envelope(&error.code, &error.message);
        }

        // The accept thread talks to this queue, and the task below
        // drains it into the extension's `request` handler. The channel
        // is unbounded because the accept thread is already bounded by
        // one in-flight request at a time per connection, and blocking
        // it on a full queue would stop accepting.
        let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel();
        let (server_id, bound_port) = match http_listen_servers.listen(actor, port, &host, sender) {
            Ok(bound) => bound,
            Err(error) => return http_error_envelope(error.code, &error.message),
        };

        let ctx = on_request.ctx().clone();
        let report_ctx = ctx.clone();
        ctx.spawn(async move {
            while let Some(event) = receiver.recv().await {
                match event {
                    crate::http_server::HttpEvent::Request(descriptor) => {
                        let outcome = on_request.call::<_, ()>((descriptor,));
                        report_host_callback_error(&report_ctx, outcome, "http request handler");
                    }
                    crate::http_server::HttpEvent::Closed => {
                        // The listener is gone, so this task has nothing
                        // left to deliver. Dropping the receiver is what
                        // lets the accept thread's sends fail fast
                        // instead of queueing into nothing.
                        let _ = on_closed.call::<_, ()>(());
                        return;
                    }
                }
            }
        });

        serde_json::json!({
            "ok": true,
            "value": { "id": server_id, "port": bound_port },
        })
        .to_string()
    });
    globals.set("host_http_listen", http_listen_fn)?;

    // host_http_respond(requestId, status, headersJson, body) — answer the
    // request the accept thread is holding. `body` is a `Uint8Array` so a
    // binary body survives the boundary; the length-prefixed `TypedArray`
    // argument is the same one `host_node_call` already takes.
    let http_respond_servers = inner.http.clone();
    let http_respond_fn = Func::from(move |values: Rest<Value<'_>>| -> String {
        let values = values.0;
        let request_id = values
            .first()
            .and_then(Value::as_number)
            .map(|number| number as u64)
            .unwrap_or_default();
        let status = values
            .get(1)
            .and_then(Value::as_number)
            .map(|number| number as u16)
            .unwrap_or(200);
        let headers_json = values
            .get(2)
            .and_then(Value::as_string)
            .and_then(|text| text.to_string().ok())
            .unwrap_or_default();
        // The bytes are a view of the engine's own storage, so the body
        // is copied once — into the `HttpResponse` the channel hands to
        // the accept thread, which has to outlive this call. The read
        // itself lives in `pi-extensions-ffi`, which is the only crate
        // allowed to hold the `unsafe` that `as_bytes` became in
        // rquickjs 0.13; this crate keeps `forbid(unsafe_code)`.
        let body = values
            .get(3)
            .and_then(pi_extensions_ffi::object_bytes)
            .map(<[u8]>::to_vec)
            .unwrap_or_default();

        let headers =
            serde_json::from_str::<Vec<(String, String)>>(&headers_json).unwrap_or_default();
        let response = crate::http_server::HttpResponse {
            status,
            headers,
            body,
        };
        match http_respond_servers.respond(request_id, response) {
            Ok(()) => http_ok_envelope(serde_json::Value::Null),
            Err(error) => http_error_envelope(error.code, &error.message),
        }
    });
    globals.set("host_http_respond", http_respond_fn)?;

    // host_http_close(serverId) — stop accepting and release the port.
    // Reachable from outside a host dispatch (a timer, a promise
    // continuation), which is why the registry -- not the call-time actor --
    // is what says who owns the server.
    let http_close_servers = inner.http.clone();
    let http_close_fn = Func::from(move |server_id: i64| -> String {
        let Ok(server_id) = u64::try_from(server_id) else {
            return http_error_envelope(
                "ERR_PI_HTTP_UNKNOWN_SERVER",
                "no HTTP server with that id is listening",
            );
        };
        match http_close_servers.close(server_id) {
            Ok(()) => http_ok_envelope(serde_json::Value::Null),
            Err(error) => http_error_envelope(error.code, &error.message),
        }
    });
    globals.set("host_http_close", http_close_fn)?;

    // ------------------------------------------------------------------
    // `node:zlib`'s streaming half. Four imports, and the smallest host
    // surface in the tree: a zlib `Transform` is a pure data transform, so
    // unlike `node:net` there is no thread, no event queue and no callback
    // to hand to `ctx.spawn`. The codec state lives in Rust behind a handle
    // (see `src/zlib_stream.rs`), and the `Transform` class body in
    // `runtime/builtins/zlib.rs` is what turns `write` / `end` / `destroy`
    // into these four calls — the same split `node:net` uses, with the same
    // reason: a chunk boundary can land mid-block, so the codec cannot be
    // "called per chunk" and has to be one decoder fed repeatedly.
    //
    // No capability gate, and the reason is that the identical one-shot op
    // has none: `zlib.gunzipSync` is arithmetic over bytes the extension
    // already holds, so refusing the streaming form would only teach an
    // extension to buffer the body and call the sync one instead. The limit
    // that *does* matter — `maxOutputLength` — is a ceiling rather than a
    // capability, and it is enforced in `zlib_stream` where the bytes are.
    // ------------------------------------------------------------------

    /// `{ok, value}` for the zlib stream imports, carrying output as
    /// base64 exactly as the one-shot `zlib.*` ops do, so the shim has one
    /// way to move bytes across the bridge.
    fn zlib_stream_ok(handle: Option<u64>, bytes: &[u8]) -> String {
        let mut value = serde_json::json!({ "base64": base64_encode(bytes) });
        if let Some(handle) = handle {
            value["handle"] = serde_json::json!(handle);
        }
        serde_json::json!({ "ok": true, "value": value }).to_string()
    }

    /// A zlib stream failure, carrying the codec's own `code`. That code is
    /// the whole point of the envelope: `Z_BUF_ERROR` means "feed me more
    /// bytes" and `Z_DATA_ERROR` means "this will never decode", and an
    /// extension tells them apart by branching on `error.code`.
    fn zlib_stream_error(error: &deflate::ZlibError) -> String {
        serde_json::json!({
            "ok": false,
            "code": error.code,
            "message": error.message,
        })
        .to_string()
    }

    /// A handle the host does not know, in the same envelope as a codec
    /// failure. `Z_STREAM_ERROR` is the right code: nothing is wrong with
    /// any bytes, the operation is simply not available on this handle.
    fn zlib_stream_unknown_handle() -> String {
        zlib_stream_error(&deflate::ZlibError::stream("no such zlib stream"))
    }

    // host_zlib_stream_open(optionsJson) — create a codec and return its
    // handle. The name is the constructor the shim called, because the
    // container *and* the direction both come from it: `createGzip` and
    // `createGunzip` differ only in that word.
    let zlib_open_registry = inner.zlib_streams.clone();
    let zlib_open_fn = Func::from(move |options_json: String| -> String {
        let options: serde_json::Value = match serde_json::from_str(&options_json) {
            Ok(value) => value,
            Err(error) => {
                return zlib_stream_error(&deflate::ZlibError::stream(format!(
                    "the host could not read the stream options: {error}"
                )));
            }
        };
        let Some(name) = options.get("name").and_then(serde_json::Value::as_str) else {
            return zlib_stream_error(&deflate::ZlibError::stream(
                "a zlib stream needs the name of the constructor that created it",
            ));
        };
        // `level` and `maxOutputLength` are the two options that change what
        // the codec computes rather than how it is scheduled, so they are
        // the two the host reads. `chunkSize` and `flush` belong to the
        // `Transform` and never reach here.
        let options = crate::zlib_stream::Options {
            level: options
                .get("level")
                .and_then(serde_json::Value::as_i64)
                .map(|level| level as i32),
            max_output: options
                .get("maxOutputLength")
                .and_then(serde_json::Value::as_u64)
                .map(|limit| limit as usize),
        };
        match zlib_open_registry.open(name, options) {
            Ok(handle) => zlib_stream_ok(Some(handle), &[]),
            Err(error) => zlib_stream_error(&error),
        }
    });
    globals.set("host_zlib_stream_open", zlib_open_fn)?;

    // host_zlib_stream_write(handle, base64) — feed one chunk, get back
    // whatever it decoded. Synchronous, and that is the whole design: a
    // `Transform` already runs on the caller's stack, so a round trip
    // through the engine's job queue would only add latency between a chunk
    // arriving and the bytes it produces.
    let zlib_write_registry = inner.zlib_streams.clone();
    let zlib_write_fn = Func::from(move |handle: i64, chunk_base64: String| -> String {
        let Ok(handle) = u64::try_from(handle) else {
            return zlib_stream_unknown_handle();
        };
        let Some(chunk) = base64_decode(&chunk_base64) else {
            return zlib_stream_error(&deflate::ZlibError::stream(
                "the chunk was not valid base64",
            ));
        };
        match zlib_write_registry.write(handle, &chunk) {
            Ok(decoded) => zlib_stream_ok(None, &decoded),
            Err(error) => zlib_stream_error(&error),
        }
    });
    globals.set("host_zlib_stream_write", zlib_write_fn)?;

    // host_zlib_stream_finish(handle) — end the stream. This is where an
    // input that simply stopped short becomes the `Z_BUF_ERROR` a caller
    // expects at `end()`: mid-stream there is no way to tell a pause from a
    // truncation, so the check cannot happen earlier. The handle is spent
    // either way, which is what makes a second `_flush` a `Z_STREAM_ERROR`
    // rather than a silent second answer.
    let zlib_finish_registry = inner.zlib_streams.clone();
    let zlib_finish_fn = Func::from(move |handle: i64| -> String {
        let Ok(handle) = u64::try_from(handle) else {
            return zlib_stream_unknown_handle();
        };
        match zlib_finish_registry.finish(handle) {
            Ok(tail) => zlib_stream_ok(None, &tail),
            Err(error) => zlib_stream_error(&error),
        }
    });
    globals.set("host_zlib_stream_finish", zlib_finish_fn)?;

    // host_zlib_stream_close(handle) — drop a codec without finishing it.
    // A `destroy()` on a half-fed stream has to release the Rust-side
    // state, and the shim calls this on the way out whether or not `_flush`
    // ran, so the registry cannot outlive the `Transform` that owns it.
    let zlib_close_registry = inner.zlib_streams.clone();
    let zlib_close_fn = Func::from(move |handle: i64| -> String {
        let Ok(handle) = u64::try_from(handle) else {
            return zlib_stream_unknown_handle();
        };
        zlib_close_registry.close(handle);
        zlib_stream_ok(None, &[])
    });
    globals.set("host_zlib_stream_close", zlib_close_fn)?;

    // ------------------------------------------------------------------
    // `node:net`'s transport (plan P6k). The five imports below are the
    // whole host surface of `src/net_tcp.rs`, and the shape is the one
    // §5.46.1 of the plan settles on: a **live callback**, not a poll.
    //
    // `host_net_connect` and `host_net_listen` both take the fragment's
    // event dispatcher as a `Function` and hand it to `ctx.spawn`, so the
    // connection thread's events reach JavaScript through the engine's own
    // job queue. That is what `host_http_listen` above already does, and it
    // is the answer to the open question §5.44.7 left: a live object lives
    // on both sides of the JSON bridge by holding a live `Function` on the
    // Rust side and a real class on the JavaScript side, with the bytes
    // crossing as base64 in between.
    //
    // Every one of them answers to `Capability::Http`, the same axis
    // `fetch` and `host_http_listen` use. Omitting the gate would leave
    // `deny_caps: [http]` looking like it closed the network when it only
    // closed egress — and an outbound socket is egress.
    // ------------------------------------------------------------------

    /// `{ok, value}` for the net imports, shaped like the http ones so a
    /// reader of either does not have to learn two envelopes.
    fn net_ok(value: serde_json::Value) -> String {
        serde_json::json!({ "ok": true, "value": value }).to_string()
    }

    /// A net failure, with the four fields node puts on a socket `Error`
    /// and the http envelope does not carry: `errno`, `syscall`,
    /// `address` and `port`. An extension that matches on `error.code` to
    /// tell "this host may not reach there" from "this input was wrong"
    /// needs all of them, and a refusal without them is undiagnosable.
    fn net_error(error: &crate::net_tcp::NetError) -> String {
        serde_json::json!({
            "ok": false,
            "code": error.code,
            "message": error.message,
            "errno": error.errno,
            "syscall": error.syscall,
            "address": error.address,
            "port": error.port,
        })
        .to_string()
    }

    /// The `Capability::Http` refusal, in the same shape as every other
    /// refusal this host raises, so the fragment's `unwrapHost` needs no
    /// second branch.
    ///
    /// `refused: true` is the one field that is not node's, and it is what
    /// lets the fragment tell a *policy* refusal from a *bind* failure
    /// without matching on the code. The codes overlap — a bind on a path
    /// whose parent is missing is `EACCES` on macOS, and a policy denial is
    /// `EACCES` too — so `EACCES` cannot be the test, and guessing wrong in
    /// either direction is bad: swallow the denial and an extension can
    /// carry on with a `try`/`catch`; throw the bind failure and the caller
    /// loses the event node emits.
    fn net_capability_error(error: &NodeError) -> String {
        serde_json::json!({
            "ok": false,
            "code": error.code,
            "message": error.message,
            "refused": true,
        })
        .to_string()
    }

    // host_net_connect(optionsJson, onEvent) — resolve, connect, and start
    // delivering this socket's events to `onEvent`.
    //
    // The `Err` here is a *refused* connect, which node reports as an
    // asynchronous `error` rather than a throw. The fragment turns it back
    // into an emitted `error` on a microtask, so the difference from node
    // is in *when* and not in *what* — recorded in `tests/net_tcp.rs`.
    let net_connect_registry = inner.net.clone();
    let net_connect_state = inner.state.clone();
    let net_connect_policy = inner.policy.clone();
    let net_connect_rollout = inner.rollout.clone();
    let net_connect_fn = Func::from(
        move |options_json: String, on_event: Function<'_>| -> String {
            let actor = net_connect_state.lock().pending_extension.clone();
            if let Some(error) = check_capability(
                &net_connect_policy,
                &net_connect_rollout,
                Capability::Http,
                actor.as_deref(),
            ) {
                return net_capability_error(&error);
            }
            let options = match serde_json::from_str::<serde_json::Value>(&options_json) {
                Ok(value) => value,
                Err(error) => {
                    return net_error(&crate::net_tcp::NetError::new(
                        "ERR_PI_NET_BAD_OPTIONS",
                        "connect",
                        format!("the host could not read the socket options: {error}"),
                    ));
                }
            };
            let parsed = crate::net_tcp::parse_connect_options(&options);
            let (handle, mut receiver) = match net_connect_registry.connect(&parsed) {
                Ok(opened) => opened,
                Err(error) => {
                    // A refused connect is delivered as a value, not a
                    // throw, so the fragment can emit `error` on a
                    // microtask exactly the way node does.
                    return net_ok(serde_json::json!({ "error": serde_json::json!({
                        "code": error.code,
                        "message": error.message,
                        "errno": error.errno,
                        "syscall": error.syscall,
                        "address": error.address,
                        "port": error.port,
                    }) }));
                }
            };

            // The pump. `on_event.ctx().clone()` rather than a captured
            // `Ctx`: a closure that takes `Ctx<'_>` and holds a
            // `Function<'_>` gets two independent lifetimes, and the two
            // then fail to unify — the same constraint `fs.cp`'s
            // `SyncFilter` documents.
            let ctx = on_event.ctx().clone();
            let report_ctx = ctx.clone();
            ctx.spawn(async move {
                while let Some(event) = receiver.recv().await {
                    let payload = crate::net_tcp::event_to_json(&event);
                    let outcome = on_event.call::<_, ()>((payload,));
                    report_host_callback_error(
                        &report_ctx,
                        outcome,
                        "node:net socket event handler",
                    );
                }
            });

            net_ok(serde_json::json!({ "handle": handle }))
        },
    );
    // host_http2_connect(optionsJson, onEvent) -- open an HTTP/2 session and
    // stream its events to the fragment's dispatcher.
    //
    // The same live-callback shape `host_net_connect` uses, for the same
    // reason: a session is a live object on both sides, and the alternative
    // (a poll from JavaScript) would put the connection's progress on the
    // frame loop instead of on the thread that owns it.
    let http2_connect_registry = inner.http2.clone();
    let http2_connect_state = inner.state.clone();
    let http2_connect_policy = inner.policy.clone();
    let http2_connect_rollout = inner.rollout.clone();
    let http2_connect_fn = Func::from(
        move |options_json: String, on_event: Function<'_>| -> String {
            let actor = http2_connect_state.lock().pending_extension.clone();
            if let Some(error) = check_capability(
                &http2_connect_policy,
                &http2_connect_rollout,
                Capability::Http,
                actor.as_deref(),
            ) {
                return net_capability_error(&error);
            }
            let options: serde_json::Value = match serde_json::from_str(&options_json) {
                Ok(value) => value,
                Err(error) => {
                    return http2_error(&crate::http2_client::H2Error::new(format!(
                        "the host could not read the session options: {error}"
                    )))
                }
            };
            let authority = options
                .get("authority")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_string();
            let parsed = crate::http2_client::SessionOptions {
                authority,
                reject_unauthorized: options
                    .get("rejectUnauthorized")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(true),
            };
            // The session's thread pushes into a channel and this task drains
            // it into JavaScript: the callback belongs to the engine, so it
            // cannot be called from the session thread directly.
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let sink: Arc<dyn Fn(crate::http2_client::H2Event) + Send + Sync> =
                Arc::new(move |event| {
                    let _ = tx.send(event);
                });
            let handle = match http2_connect_registry.connect(&parsed, sink) {
                Ok(handle) => handle,
                Err(error) => return http2_error(&error),
            };
            let ctx = on_event.ctx().clone();
            let report_ctx = ctx.clone();
            ctx.spawn(async move {
                while let Some(event) = rx.recv().await {
                    let payload = crate::http2_client::event_to_json(&event);
                    let outcome = on_event.call::<_, ()>((payload,));
                    report_host_callback_error(
                        &report_ctx,
                        outcome,
                        "node:http2 session event handler",
                    );
                }
            });
            net_ok(serde_json::json!({ "handle": handle }))
        },
    );
    globals.set("host_http2_connect", http2_connect_fn)?;
    globals.set("host_net_connect", net_connect_fn)?;

    // host_net_attach(handle, onEvent) -- hand an **accepted** connection's
    // buffered events to the `Function` that now belongs to its `Socket`.
    //
    // This is the mirror image of `host_net_connect`, and it exists because
    // the two connections are built in opposite orders. An outbound socket
    // is created by the `connect` call that also has the dispatcher, so one
    // call can do both. An accepted socket is created *by the event*: the
    // `Accepted` event names a handle, JavaScript builds a `Socket` around
    // it, and only then is there something to deliver to. The alternative
    // -- the server's own channel carrying every accepted connection's
    // bytes -- reaches a `Server` that has no case for them, so the socket
    // never sees the data it was handed.
    let net_attach_registry = inner.net.clone();
    let net_attach_state = inner.state.clone();
    let net_attach_policy = inner.policy.clone();
    let net_attach_rollout = inner.rollout.clone();
    let net_attach_fn = Func::from(move |handle: i64, on_event: Function<'_>| -> String {
        let actor = net_attach_state.lock().pending_extension.clone();
        if let Some(error) = check_capability(
            &net_attach_policy,
            &net_attach_rollout,
            Capability::Http,
            actor.as_deref(),
        ) {
            return net_capability_error(&error);
        }
        let Ok(handle) = u64::try_from(handle) else {
            return net_error(&crate::net_tcp::NetError::new(
                "ERR_PI_NET_UNKNOWN_SOCKET",
                "attach",
                "no socket has that handle".to_string(),
            ));
        };
        let Some(mut receiver) = net_attach_registry.attach(handle) else {
            // Already attached, or already gone. Either way there is no
            // second reader to give, and saying so is better than a pump
            // that silently never fires.
            return net_error(&crate::net_tcp::NetError::new(
                "ERR_PI_NET_UNKNOWN_SOCKET",
                "attach",
                "that socket is not accepting an event handler".to_string(),
            ));
        };
        let ctx = on_event.ctx().clone();
        let report_ctx = ctx.clone();
        ctx.spawn(async move {
            while let Some(event) = receiver.recv().await {
                let payload = crate::net_tcp::event_to_json(&event);
                let outcome = on_event.call::<_, ()>((payload,));
                report_host_callback_error(
                    &report_ctx,
                    outcome,
                    "node:net accepted socket event handler",
                );
            }
        });
        net_ok(serde_json::Value::Null)
    });
    globals.set("host_net_attach", net_attach_fn)?;

    // host_net_listen(optionsJson, onEvent) — bind, and start delivering
    // this server's `accepted` / `closed` events to `onEvent`. The
    // per-connection `Socket` is built by the fragment around the handle
    // this answers with, because only JavaScript can build a `Duplex`.
    let net_listen_registry = inner.net.clone();
    let net_listen_state = inner.state.clone();
    let net_listen_policy = inner.policy.clone();
    let net_listen_rollout = inner.rollout.clone();
    let net_listen_fn = Func::from(
        move |options_json: String, on_event: Function<'_>| -> String {
            let actor = net_listen_state.lock().pending_extension.clone();
            if let Some(error) = check_capability(
                &net_listen_policy,
                &net_listen_rollout,
                Capability::Http,
                actor.as_deref(),
            ) {
                return net_capability_error(&error);
            }
            let options = match serde_json::from_str::<serde_json::Value>(&options_json) {
                Ok(value) => value,
                Err(error) => {
                    return net_error(&crate::net_tcp::NetError::new(
                        "ERR_PI_NET_BAD_OPTIONS",
                        "listen",
                        format!("the host could not read the server options: {error}"),
                    ));
                }
            };
            let parsed = crate::net_tcp::parse_listen_options(&options);
            let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel();
            let (server_id, port) = match net_listen_registry.listen(&parsed, sender) {
                Ok(bound) => bound,
                Err(error) => return net_error(&error),
            };

            let ctx = on_event.ctx().clone();
            let report_ctx = ctx.clone();
            ctx.spawn(async move {
                while let Some(event) = receiver.recv().await {
                    let payload = crate::net_tcp::event_to_json(&event);
                    let outcome = on_event.call::<_, ()>((payload,));
                    report_host_callback_error(
                        &report_ctx,
                        outcome,
                        "node:net server event handler",
                    );
                }
            });

            net_ok(serde_json::json!({ "id": server_id, "port": port }))
        },
    );
    globals.set("host_net_listen", net_listen_fn)?;

    // host_net_info(handle) — the synchronous half. Every getter on
    // `Socket` is built on this one call, which is why §5.46.1's criterion
    // 3 ("a getter cannot await") is satisfiable at all.
    let net_info_registry = inner.net.clone();
    let net_info_fn = Func::from(move |handle: i64| -> String {
        let Ok(handle) = u64::try_from(handle) else {
            return net_error(&crate::net_tcp::NetError::new(
                "ERR_PI_NET_UNKNOWN_SOCKET",
                "read",
                "no socket has that handle".to_string(),
            ));
        };
        match net_info_registry.info(handle) {
            Some(info) => net_ok(info),
            None => net_error(&crate::net_tcp::NetError::new(
                "ERR_PI_NET_UNKNOWN_SOCKET",
                "read",
                "no socket has that handle".to_string(),
            )),
        }
    });
    globals.set("host_net_info", net_info_fn)?;

    // host_net_socket(handle, op, arg) — the one command channel. A single
    // entry point rather than ten because the ten are one enum in Rust and
    // splitting them would mean ten `Func`s with ten identical envelopes.
    //
    // `arg` is `Opt` rather than `String`, and that is not a detail: the
    // engine treats an *absent* argument as absent and an explicit
    // `undefined` as a value to convert, which fails the call. The fragment
    // therefore omits the argument for the ops that take none, and this
    // signature is what makes omitting it possible.
    let net_socket_registry = inner.net.clone();
    let net_socket_fn = Func::from(move |handle: i64, op: String, arg: Opt<String>| -> String {
        let Ok(handle) = u64::try_from(handle) else {
            return net_error(&crate::net_tcp::NetError::new(
                "ERR_PI_NET_UNKNOWN_SOCKET",
                "socket",
                "no socket has that handle".to_string(),
            ));
        };
        let payload = arg.0.unwrap_or_default();
        let outcome = crate::net_tcp::socket_command(&net_socket_registry, handle, &op, &payload);
        match outcome {
            Ok(()) => net_ok(serde_json::Value::Null),
            Err(error) => net_error(&error),
        }
    });
    globals.set("host_net_socket", net_socket_fn)?;

    // host_net_server(id, op) — `address` / `connections` / `close`.
    let net_server_registry = inner.net.clone();
    let net_server_fn = Func::from(move |server_id: i64, op: String| -> String {
        let Ok(server_id) = u64::try_from(server_id) else {
            return net_error(&crate::net_tcp::NetError::new(
                "ERR_PI_NET_UNKNOWN_SERVER",
                "server",
                "no server has that id".to_string(),
            ));
        };
        let outcome = match op.as_str() {
            // `listener_address` already answers a `Value` -- a string for
            // a pipe and `{address, family, port}` for a port -- so there
            // is nothing to convert here.
            "address" => net_server_registry
                .listener_address(server_id)
                .ok_or_else(|| {
                    crate::net_tcp::NetError::new(
                        "ERR_PI_NET_UNKNOWN_SERVER",
                        "server",
                        "no server has that id".to_string(),
                    )
                }),
            "connections" => net_server_registry
                .connection_count(server_id)
                .map(|count| serde_json::json!(count))
                .ok_or_else(|| {
                    crate::net_tcp::NetError::new(
                        "ERR_PI_NET_UNKNOWN_SERVER",
                        "server",
                        "no server has that id".to_string(),
                    )
                }),
            "close" => net_server_registry
                .close_server(server_id)
                .map(|()| serde_json::Value::Null),
            other => Err(crate::net_tcp::NetError::new(
                "ERR_PI_NET_UNKNOWN_SERVER_OP",
                "server",
                format!("the host does not implement a net server op named `{other}`"),
            )),
        };
        match outcome {
            Ok(value) => net_ok(value),
            Err(error) => net_error(&error),
        }
    });
    globals.set("host_net_server", net_server_fn)?;

    // host_builtin_tool_definition(name) -> JSON string — synchronous,
    // because a JS `create*Tool` factory hands out `parameters` the
    // moment it is called. Resolves to
    // `{"ok":true,"definition":{name,label,description,parameters}}` /
    // `{"ok":false,"error":"…"}`. The shim never rejects on this; it
    // falls back to a permissive schema when the runner is missing.
    let definition_runner = inner.builtin_tool_runner.clone();
    let builtin_tool_definition_fn = Func::from(move |name: String| -> String {
        match definition_runner
            .as_ref()
            .and_then(|runner| runner.definition(&name))
        {
            Some(definition) => {
                serde_json::json!({"ok": true, "definition": definition}).to_string()
            }
            None => serde_json::json!({
                "ok": false,
                "error": format!(
                    "built-in tool `{name}` is not available (no runner installed or unknown name)"
                ),
            })
            .to_string(),
        }
    });
    globals.set("host_builtin_tool_definition", builtin_tool_definition_fn)?;

    // host_builtin_models(provider) -> JSON string — synchronous, because
    // an extension reads the catalog while its module body is still
    // evaluating (`getModels("anthropic").map(...)` at top level is what
    // the gateway providers do). Resolves to
    // `{"ok":true,"models":[…]}` / `{"ok":false,"error":"…"}`. The shim
    // turns the failure into an empty list, which is what upstream
    // `getBuiltinModels` returns for a provider it has no models for.
    //
    // An empty provider asks for the provider *list* rather than one
    // provider's models, which is upstream's `getBuiltinProviders` and
    // needs no second import.
    let catalog = inner.builtin_model_catalog.clone();
    let builtin_models_fn = Func::from(move |provider: String| -> String {
        let Some(catalog) = catalog.as_ref() else {
            return serde_json::json!({
                "ok": false,
                "error": "no built-in model catalog is installed in this host",
            })
            .to_string();
        };
        if provider.is_empty() {
            return serde_json::json!({
                "ok": true,
                "providers": catalog.provider_ids(),
            })
            .to_string();
        }
        match catalog.models(&provider) {
            Some(models) => serde_json::json!({"ok": true, "models": models}).to_string(),
            None => serde_json::json!({
                "ok": false,
                "error": format!("no built-in models for provider `{provider}`"),
            })
            .to_string(),
        }
    });
    globals.set("host_builtin_models", builtin_models_fn)?;

    // host_builtin_tool(name, argsJson, cwd) -> Promise<string> — the
    // bridge behind the JS `create*Tool` factories' `execute`. Resolves
    // with a JSON envelope (`{"ok":true,"content":[…],"isError":…,
    // "details":…}` / `{"ok":false,"error":"…"}`); never rejects, like
    // `host_exec`, so the shim owns the JS `Error` shape.
    let builtin_runner = inner.builtin_tool_runner.clone();
    let builtin_tool_fn = move |name: String, args_json: String, cwd: Option<String>| {
        let runner = builtin_runner.clone();
        async move { host_builtin_tool_impl(runner, name, args_json, cwd).await }
    };
    let builtin_tool_function = Function::new(ctx.clone(), Async(builtin_tool_fn))?;
    globals.set("host_builtin_tool", builtin_tool_function)?;

    // host_nested_tools() -> string — JSON list of the tools
    // `ctx.executeTool()` can call (`ctx.tools`). Synchronous: `ctx.tools` is
    // a plain property read upstream.
    let nested_list_runner = inner.nested_tool_runner.clone();
    let nested_tools_fn = Func::from(move || -> String {
        let tools = nested_list_runner
            .as_ref()
            .map(|runner| runner.tools())
            .unwrap_or_default();
        serde_json::to_string(&tools).unwrap_or_else(|_| "[]".to_string())
    });
    globals.set("host_nested_tools", nested_tools_fn)?;

    // host_nested_tool_execute(callerId, name, argsJson) -> Promise<string> —
    // one nested call through the host's tool pipeline. Never rejects.
    let nested_runner = inner.nested_tool_runner.clone();
    let nested_exec_fn = move |caller_id: String, name: String, args_json: String| {
        let runner = nested_runner.clone();
        async move { host_nested_tool_execute_impl(runner, caller_id, name, args_json).await }
    };
    globals.set(
        "host_nested_tool_execute",
        Function::new(ctx.clone(), Async(nested_exec_fn))?,
    )?;

    // host_current_extension() -> string — the extension whose code is on the
    // stack (`""` when the host cannot attribute the call). The shim uses it
    // for the `extensionPath` of MCP servers and virtual models.
    let state_for_current = inner.state.clone();
    let current_extension_fn = Func::from(move || -> String {
        state_for_current
            .lock()
            .pending_extension
            .clone()
            .unwrap_or_default()
    });
    globals.set("host_current_extension", current_extension_fn)?;

    // host_pi_ai_stream_start(requestJson) -> Promise<string> — opens one
    // built-in provider stream (`@earendil-works/pi-ai/compat`). Resolves
    // with `{"ok":true,"id":N}` / `{"ok":false,"error":"…"}`; never
    // rejects, so the shim owns the JS error shape and can surface it as an
    // `error` event on the `AssistantMessageEventStream`.
    let pi_ai_start_bridge = inner.pi_ai.clone();
    let pi_ai_runner = inner.pi_ai_stream_runner.clone();
    let pi_ai_stream_start_fn = move |request_json: String| {
        let bridge = pi_ai_start_bridge.clone();
        let runner = pi_ai_runner.clone();
        async move { bridge.start(runner, &request_json).await }
    };
    globals.set(
        "host_pi_ai_stream_start",
        Function::new(ctx.clone(), Async(pi_ai_stream_start_fn))?,
    )?;

    // host_pi_ai_stream_next(id) -> Promise<string> — pulls the next
    // upstream-shaped `AssistantMessageEvent`
    // (`{"ok":true,"done":false,"event":…}` /
    // `{"ok":true,"done":true}`), honouring the stream's cancel token.
    let pi_ai_next_bridge = inner.pi_ai.clone();
    let pi_ai_stream_next_fn = move |id: u64| {
        let bridge = pi_ai_next_bridge.clone();
        async move { bridge.next(id).await }
    };
    globals.set(
        "host_pi_ai_stream_next",
        Function::new(ctx.clone(), Async(pi_ai_stream_next_fn))?,
    )?;

    // host_pi_ai_stream_cancel(id) — synchronous, like `host_exec_cancel`:
    // the shim calls it from an `AbortSignal` listener and from a `finally`,
    // so it must not allocate a promise. Drops the provider stream and trips
    // the runner's cancel token.
    let pi_ai_cancel_bridge = inner.pi_ai.clone();
    let pi_ai_stream_cancel_fn = Func::from(move |id: u64| -> rquickjs_core::Result<()> {
        pi_ai_cancel_bridge.cancel(id);
        Ok(())
    });
    globals.set("host_pi_ai_stream_cancel", pi_ai_stream_cancel_fn)?;

    // -- `@earendil-works/pi-agent-core`'s `Agent` ------------------------
    //
    // Seven imports, and the split between them is load-bearing rather than
    // tidy: `create` / `reply` / `abort` are synchronous, and `start` /
    // `next` / `queue` / `reset` are promises. The asynchronous ones are the
    // ones that touch the loop's own lock, which a run holds for a whole
    // turn. A run is unbounded in time, so nothing
    // synchronous could answer it; and a promise that settles only at the
    // end would leave the loop with no way to ask for the tool calls in the
    // middle. That split is what makes "the loop is in Rust, the driver is
    // in JS" possible at all. See `crate::sdk_agent`.
    let agent_bridge = inner.sdk_agent.clone();
    let agent_create_fn = Func::from(move |options_json: String| -> String {
        let answer = serde_json::from_str::<serde_json::Value>(&options_json)
            .map_err(|error| error.to_string())
            .and_then(|options| agent_bridge.create(&options));
        sdk_agent_envelope(answer)
    });
    globals.set("host_sdk_agent_create", agent_create_fn)?;

    let agent_start_bridge = inner.sdk_agent.clone();
    let agent_start_fn = move |handle_json: String, input_json: String| {
        let bridge = agent_start_bridge.clone();
        async move {
            let handle = agent_number(&handle_json, "handle");
            let input = serde_json::from_str::<serde_json::Value>(&input_json)
                .unwrap_or(serde_json::Value::String(String::new()));
            sdk_agent_envelope(bridge.start(handle, &input))
        }
    };
    globals.set(
        "host_sdk_agent_start",
        Function::new(ctx.clone(), Async(agent_start_fn))?,
    )?;

    let agent_next_bridge = inner.sdk_agent.clone();
    let agent_next_fn = move |run_json: String| {
        let bridge = agent_next_bridge.clone();
        async move {
            let run = agent_number(&run_json, "run");
            // A live step is `{kind: …}`; a dead run is `{ok: false}`.
            // The two shapes never collide, so the shim can tell them apart
            // with one property check.
            sdk_agent_envelope(bridge.next(run).await)
        }
    };
    globals.set(
        "host_sdk_agent_next",
        Function::new(ctx.clone(), Async(agent_next_fn))?,
    )?;

    let agent_reply_bridge = inner.sdk_agent.clone();
    let agent_reply_fn = Func::from(
        move |run_json: String, id_json: String, result_json: String| -> String {
            let run = agent_number(&run_json, "run");
            let id = agent_number(&id_json, "id");
            let result = serde_json::from_str::<serde_json::Value>(&result_json)
                .unwrap_or(serde_json::Value::Null);
            sdk_agent_envelope(agent_reply_bridge.reply(run, id, &result))
        },
    );
    globals.set("host_sdk_agent_reply", agent_reply_fn)?;

    let agent_abort_bridge = inner.sdk_agent.clone();
    let agent_abort_fn = Func::from(move |handle_json: String| -> String {
        let handle = agent_number(&handle_json, "handle");
        sdk_agent_envelope(agent_abort_bridge.abort(handle))
    });
    globals.set("host_sdk_agent_abort", agent_abort_fn)?;

    let agent_queue_bridge = inner.sdk_agent.clone();
    let agent_queue_fn = move |handle_json: String, op: String, payload_json: String| {
        let bridge = agent_queue_bridge.clone();
        async move {
            let handle = agent_number(&handle_json, "handle");
            let payload = serde_json::from_str::<serde_json::Value>(&payload_json)
                .unwrap_or(serde_json::Value::Null);
            sdk_agent_envelope(bridge.queue(handle, &op, &payload).await)
        }
    };
    globals.set(
        "host_sdk_agent_queue",
        Function::new(ctx.clone(), Async(agent_queue_fn))?,
    )?;

    let agent_reset_bridge = inner.sdk_agent.clone();
    let agent_reset_fn = move |handle_json: String| {
        let bridge = agent_reset_bridge.clone();
        async move {
            let handle = agent_number(&handle_json, "handle");
            sdk_agent_envelope(bridge.reset(handle).await)
        }
    };
    globals.set(
        "host_sdk_agent_reset",
        Function::new(ctx.clone(), Async(agent_reset_fn))?,
    )?;

    // host_ui_region(op, payloadJson) -> JSON string — the one
    // *synchronous* bridge behind `ctx.ui.setWidget` / `setHeader` /
    // `setFooter` / `setEditorComponent` / `custom`. Synchronous because the
    // shim needs the `custom` session token before it can hand the handle
    // back to the extension; the actual region mutation is forwarded to the
    // [`UiRegionHost`] on [`region_worker`].
    let region_tx = inner.region_tx.clone();
    let region_inner = inner.clone();
    let region_fn = Func::from(
        move |ctx: Ctx<'_>, op: String, payload_json: String| -> String {
            let reply = handle_region_call(&op, &payload_json, region_tx.as_ref(), &region_inner);
            if op == "wake" {
                wake_async_driver(&ctx);
            }
            reply
        },
    );
    globals.set("host_ui_region", region_fn)?;

    // host_ui_autocomplete(op, payloadJson) -> JSON string — the synchronous
    // bridge behind `ctx.ui.addAutocompleteProvider`. Synchronous because the
    // wrapper chain calls `current.getSuggestions(...)` from inside a plain
    // function call; nothing in the path can await.
    let autocomplete_base = inner.autocomplete_base.clone();
    let autocomplete_generation = inner.autocomplete_generation.clone();
    let autocomplete_fn = Func::from(move |op: String, payload_json: String| -> String {
        handle_autocomplete_call(
            &op,
            &payload_json,
            autocomplete_base.as_ref(),
            &autocomplete_generation,
        )
    });
    globals.set("host_ui_autocomplete", autocomplete_fn)?;

    // host_keybinding_keys(name) -> JSON string — the synchronous bridge
    // behind the SDK's `keyText` / `keyHint` / `rawKeyHint`. Synchronous for
    // the same reason as the two bridges above: the caller is a plain
    // `keyText("app.tools.expand")` inside a string template.
    let keybinding_resolver = inner.keybinding_resolver.clone();
    let keybinding_fn = Func::from(move |keybinding: String| -> String {
        handle_keybinding_call(&keybinding, keybinding_resolver.as_ref())
    });
    globals.set("host_keybinding_keys", keybinding_fn)?;

    // The `pi-tui` text surface: `host_tui_visible_width` /
    // `host_tui_strip_sequences` / `host_tui_truncate` / `host_tui_wrap`.
    //
    // Native functions rather than an op through `host_node_call`, because a
    // component calls `visibleWidth` from inside its own `render(width)` and
    // a JSON round trip per line is a cost the measurement does not need:
    // the argument is a string and the answer is a number, which rquickjs
    // marshals without serializing anything. `host_tui_wrap` is the one that
    // returns a list, and a list is the one shape rquickjs' `Func` closure
    // cannot name, so it goes back as JSON like every other list on this
    // boundary (`host_keybinding_keys`, `host_ui_region`).
    //
    // The rules themselves are in `crate::tui`, which imports no JS at all —
    // this is only the transport.
    let visible_width_fn = Func::from(|text: String| -> i64 { tui::visible_width(&text) as i64 });
    globals.set("host_tui_visible_width", visible_width_fn)?;

    let strip_sequences_fn =
        Func::from(|text: String| -> String { tui::strip_terminal_sequences(&text) });
    globals.set("host_tui_strip_sequences", strip_sequences_fn)?;

    let truncate_fn = Func::from(
        |text: String, max_width: i64, ellipsis: String, pad: bool| -> String {
            // A negative budget is JavaScript's `NaN`-free way of saying
            // "none", and the shim normalises it before it gets here; the
            // clamp is so a caller that does not cannot ask for a line of
            // `usize::MAX` spaces.
            let max_width = max_width.max(0) as usize;
            tui::truncate_to_width(&text, max_width, &ellipsis, pad)
        },
    );
    globals.set("host_tui_truncate", truncate_fn)?;

    let wrap_fn = Func::from(|text: String, width: i64| -> String {
        let width = width.max(0) as usize;
        serde_json::to_string(&tui::wrap_text(&text, width)).unwrap_or_else(|_| "[]".to_string())
    });
    globals.set("host_tui_wrap", wrap_fn)?;

    // The SDK text / render surface: `host_sdk_*`. Unlike every block above,
    // the globals are installed *conditionally* — only when an embedder
    // injected a `SdkToolkit`. The shim reads `typeof globalThis.host_sdk_x`
    // to decide whether the matching SDK export exists at all, and throws the
    // upstream `ERR_PI_SDK_UNIMPLEMENTED` error when it does not. Installing
    // a stub that returned `""` instead would be worse than the error: an
    // extension that highlights source would render it unstyled and blame the
    // theme.
    //
    // Synchronous for the same reason as `host_tui_*`: every caller is a plain
    // function call in a template literal, with nothing in the path that could
    // await. See `crate::sdk_toolkit` for the dependency-inversion argument.
    if let Some(toolkit) = inner.sdk_toolkit.clone() {
        let slice_toolkit = toolkit.clone();
        let slice_fn = Func::from(
            move |line: String, start_col: i64, length: i64, strict: bool| -> String {
                // A negative column is the JavaScript-shaped "none" a caller
                // can produce with `sliceByColumn(line, -1, 0)`; upstream
                // treats it as an empty range, and the clamp keeps a
                // negative reaching `usize` from wrapping to a huge value.
                let start_col = start_col.max(0) as usize;
                let length = length.max(0) as usize;
                slice_toolkit.slice_by_column(&line, start_col, length, strict)
            },
        );
        globals.set("host_sdk_slice_by_column", slice_fn)?;

        let language_toolkit = toolkit.clone();
        let language_fn = Func::from(move |file_path: String| -> Option<String> {
            language_toolkit.get_language_from_path(&file_path)
        });
        globals.set("host_sdk_get_language_from_path", language_fn)?;

        let highlight_toolkit = toolkit.clone();
        let highlight_fn = Func::from(
            move |code: String, language: Option<String>, base_slot: String| -> String {
                highlight_toolkit.highlight_code(&code, language.as_deref(), &base_slot)
            },
        );
        globals.set("host_sdk_highlight_code", highlight_fn)?;

        let diff_toolkit = toolkit.clone();
        let diff_fn =
            Func::from(move |diff_text: String| -> String { diff_toolkit.render_diff(&diff_text) });
        globals.set("host_sdk_render_diff", diff_fn)?;

        // host_sdk_copy_to_clipboard(text) -> Promise<boolean>
        //
        // The one `host_sdk_*` import that is async, because the only one
        // that can block: a `wl-copy` against a dead X connection sits on its
        // timeout, and upstream's `copyToClipboard` is a Promise for the same
        // reason. Making it synchronous would hand that stall to the
        // JavaScript thread, which is the one thread that has to stay
        // responsive for the TUI to keep drawing.
        let clipboard_toolkit = toolkit.clone();
        let clipboard_fn = move |text: String| {
            let toolkit = clipboard_toolkit.clone();
            async move {
                // `spawn_blocking` rather than a bare call: the platform tool
                // is a child process, and the async worker pool is for
                // futures, not for five seconds of waiting on a pipe.
                // A panic inside the toolkit is a bug, not a clipboard
                // problem, but the caller still needs an answer it can
                // act on. `false` makes the shim throw upstream's
                // "Failed to copy to clipboard", which is the honest
                // report.
                tokio::task::spawn_blocking(move || toolkit.copy_to_clipboard(&text))
                    .await
                    .unwrap_or(false)
            }
        };
        let clipboard_function = Function::new(ctx.clone(), Async(clipboard_fn))?;
        globals.set("host_sdk_copy_to_clipboard", clipboard_function)?;
    }

    // Timing lives in the host because sleeping is a host capability: a
    // timer built from `__pi_schedule` would be a microtask, and a
    // microtask runs before the I/O it is waiting on.
    let timers = TimerRegistry::default();
    let timers_for_after = timers.clone();
    let timer_after_fn = Func::from(move |repeat: bool, values: Rest<Value<'_>>| -> i64 {
        // One `Rest` rather than named parameters, because a closure
        // gives every parameter its own anonymous lifetime while
        // `Function` and `Value` are invariant in theirs: the context
        // `spawn` needs has to be the callback's own, so all of them
        // must arrive under a single lifetime. `Rest` also has to come
        // last — it claims every remaining argument, so anything after
        // it would read past the end. The shim is the only caller, so
        // the positions are a closed contract.
        let mut values = values.0;
        let Some(callback) = values.first().and_then(Value::as_function).cloned() else {
            return -1;
        };
        let delay_ms = values.get(1).and_then(Value::as_number).unwrap_or(0.0);
        let args = values.drain(2..).collect();
        let ctx = callback.ctx().clone();
        timers_for_after.arm(&ctx, callback, delay_ms, args, repeat) as i64
    });
    globals.set("host_timer_after", timer_after_fn)?;

    let timer_clear_fn = Func::from(move |id: i64| {
        if id >= 0 {
            timers.cancel(id as u64);
        }
    });
    globals.set("host_timer_clear", timer_clear_fn)?;

    Ok(())
}

/// Pending timer ids for one JS runtime.
///
/// A timer is cancelled by *removing* its id, so an entry never outlives
/// its own callback: the future finds its id gone, skips the call, and
/// leaves nothing behind. A one-shot id is therefore removed whether it
/// fires or is cleared, and the map cannot grow without bound.
///
/// The consequence worth stating: an interval nobody clears keeps one
/// parked task alive for the life of the process, because `drive()` is a
/// fire-and-forget pump that stays non-empty while a future is pending.
/// That is a parked task, not a hang — nothing waits on it.
#[derive(Clone, Default)]
struct TimerRegistry {
    next_id: Arc<AtomicU64>,
    pending: Arc<Mutex<HashSet<u64>>>,
}

impl TimerRegistry {
    /// Schedule `callback` and return the id `host_timer_clear` addresses.
    fn arm<'js>(
        &self,
        ctx: &Ctx<'js>,
        callback: Function<'js>,
        delay_ms: f64,
        args: Vec<Value<'js>>,
        repeat: bool,
    ) -> u64 {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        self.pending.lock().insert(id);

        let pending = self.pending.clone();
        // Node clamps a negative or non-finite delay to 1ms, and treats a
        // missing delay as 1. A NaN reaching `Duration::from_millis`
        // would panic inside the runtime pump, taking every later
        // promise down with it, so the conversion is total.
        let delay = Duration::from_millis(if delay_ms.is_finite() && delay_ms > 0.0 {
            delay_ms.ceil() as u64
        } else {
            1
        });
        let report_ctx = ctx.clone();

        ctx.spawn(async move {
            if !repeat {
                tokio::time::sleep(delay).await;
                if pending.lock().remove(&id) {
                    report_timer_error(&report_ctx, callback.call::<_, ()>((Rest(args),)));
                }
                return;
            }
            loop {
                tokio::time::sleep(delay).await;
                // Still armed? Checked without removing, because the
                // entry has to still be there *after* the callback for
                // the clear the callback itself performs to be seen.
                if !pending.lock().contains(&id) {
                    return;
                }
                // A throwing interval callback stops the interval, as it
                // does in Node: an uncaught exception unwinds the timer
                // that raised it.
                if report_timer_error(&report_ctx, callback.call::<_, ()>((Rest(args.clone()),))) {
                    pending.lock().remove(&id);
                    return;
                }
                // Re-arm under one lock. A `clearInterval` from inside
                // the callback removed the entry, so this sees it; two
                // separate lock acquisitions would let a clear land
                // between them and be silently undone.
                let rearm = {
                    let mut armed = pending.lock();
                    if armed.remove(&id) {
                        armed.insert(id);
                        true
                    } else {
                        false
                    }
                };
                if !rearm {
                    return;
                }
            }
        });

        id
    }

    fn cancel(&self, id: u64) {
        self.pending.lock().remove(&id);
    }
}

/// Report a throwing timer callback without killing the runtime pump.
///
/// Panicking here would unwind out of `drive()` and take the persistent
/// pump with it, so every later promise and timer in the process would
/// stop resolving. Node turns this into an uncaught exception; the
/// closest honest equivalent is the extension's own log channel. Reports
/// `true` when the callback threw, which is what ends an interval.
/// Report a throwing host callback without killing the runtime pump.
///
/// Same reasoning as [`report_timer_error`]: panicking would unwind out of
/// `drive()` and take the persistent pump with it, so every later promise in
/// the process would stop resolving. Node turns this into an uncaught
/// exception, and the closest honest equivalent is the extension's log
/// channel. `what` names the callback so the log says which one threw.
fn report_host_callback_error(
    ctx: &Ctx<'_>,
    outcome: rquickjs_core::Result<()>,
    what: &str,
) -> bool {
    let Err(error) = outcome else {
        return false;
    };
    if let Ok(log) = ctx.globals().get::<_, Function<'_>>("host_log") {
        let _ = log.call::<_, ()>(("error", format!("uncaught exception in {what}: {error}")));
    }
    true
}

/// The success side of the `node:http` native envelope.
fn http_ok_envelope(value: serde_json::Value) -> String {
    serde_json::json!({ "ok": true, "value": value }).to_string()
}

/// The failure side of the `node:http` native envelope. `code` is the
/// Node-shaped code the fragment puts on the thrown `Error`, which is what
/// makes `err.code === "EADDRINUSE"` work in an extension's `error`
/// handler.
fn http_error_envelope(code: &str, message: &str) -> String {
    serde_json::json!({ "ok": false, "code": code, "message": message }).to_string()
}

fn report_timer_error(ctx: &Ctx<'_>, outcome: rquickjs_core::Result<()>) -> bool {
    let Err(error) = outcome else {
        return false;
    };
    if let Ok(log) = ctx.globals().get::<_, Function<'_>>("host_log") {
        let _ = log.call::<_, ()>((
            "error",
            format!("uncaught exception in timer callback: {error}"),
        ));
    }
    true
}

/// The directory a relative import is allowed to reach, and what to call
/// that directory in the error message.
///
/// The wording is part of the contract: a package extension that reaches
/// too far and a loose script that reaches too far fail for different
/// reasons, and an author told "outside the extension directory" when the
/// real boundary was the package root goes looking in the wrong place.
///
/// Derived from the identity the load armed rather than from anything
/// the extension passes in: the shim supplies `importer`, so a shim that
/// could name the root would be a shim that could name anywhere. The
/// registry entry is the host's own record of where this extension
/// lives, and it is the unit upstream treats as one extension
/// (`load_manifest` reads `<dir>/manifest.json`).
///
/// Two roots, in order of preference. An extension that came from an
/// installed package is bounded by the *package* root, because that is
/// the unit it ships as: `pi-background-tasks` puts its entries in
/// `dist/extensions/` and imports its own helpers from `dist/src/`, which
/// is above the entry's directory and inside the package. An extension the
/// user placed as a loose file has no package, so it keeps the tighter
/// entry-directory boundary — widening it would let one loose script in
/// `~/.pi/agent/extensions/` reach `../auth.json` because some unrelated
/// file happened to sit next to it.
///
/// This is the boundary for the *entry's own* files.
/// {@link relative_import_root} consults it only after asking which
/// package the importing file belongs to.
fn extension_module_root(state: &HostState) -> Result<(std::path::PathBuf, &'static str), String> {
    let actor = state.pending_extension.as_deref().ok_or_else(|| {
        "relative import outside an extension: there is no extension to resolve it against"
            .to_string()
    })?;
    let entry = state
        .registry
        .extensions()
        .find(|entry| entry.id == actor)
        .ok_or_else(|| format!("relative import: extension `{actor}` is not in the registry"))?;
    if let Some(root) = entry.package_root.clone() {
        return Ok((root, "package"));
    }
    entry
        .source
        .parent()
        .map(|dir| (dir.to_path_buf(), "extension"))
        .ok_or_else(|| format!("extension `{actor}` has no containing directory to import from"))
}

/// The directory one relative import is confined to, which depends on
/// *which file asked* rather than only on which extension is loading.
///
/// A file inside an installed package is confined to that package,
/// because that is the unit it ships as and the unit its own helpers
/// live in. Only a file that is not in a package — a loose extension the
/// user dropped somewhere — falls back to the loading extension's
/// boundary.
///
/// The distinction is not cosmetic. A dependency imports its own
/// helpers: `@juicesharp/rpiv-ask-user-question` loads
/// `@juicesharp/rpiv-config`, whose `index.ts` then imports
/// `./config.js`. Judged against the *extension's* package root, that
/// import lands in a different package and is refused — a call Node
/// performs and the author cannot rewrite, since the import is in the
/// dependency's code. Judged against the package the importing file
/// actually belongs to, it resolves, and a genuine escape still does
/// not: a file in `node_modules/a` cannot reach `node_modules/b` by a
/// relative path, which is exactly the confinement npm installs give.
/// Turn an rquickjs error into one that names the actual failure.
///
/// `rquickjs` collapses a thrown JS value into the literal text
/// "Exception generated by QuickJS" unless the caller reads it back off the
/// context. That message names neither the file nor the cause, so a
/// `SyntaxError` in a generated facade and a missing binding both look
/// identical — which is exactly the failure mode the shim's own load path
/// was fixed for. Reading the exception out is what makes the error usable.
fn extension_error_from(
    ctx: &rquickjs_core::Ctx<'_>,
    err: rquickjs_core::Error,
    label: &str,
) -> ExtensionError {
    match &err {
        rquickjs_core::Error::Exception => {
            let thrown = ctx.catch();
            let text = thrown
                .as_exception()
                .map(|exception| exception.message().unwrap_or_default())
                .or_else(|| thrown.as_string().and_then(|value| value.to_string().ok()))
                .unwrap_or_else(|| err.to_string());
            ExtensionError::Runtime(format!("{label}: {text}"))
        }
        _ => ExtensionError::Runtime(format!("{label}: {err}")),
    }
}

/// A value the engine caught, named by the dispatch that caught it.
///
/// `rquickjs_core::Error`'s own `Display` for a thrown value is the
/// constant string "Exception generated by QuickJS" — the message lives in
/// the context's pending exception, which is why a bare `?` on a `catch`
/// site produced an error an author could not act on. A
/// [`rquickjs_core::CaughtError`] carries the value itself and prints it, so
/// the fix is to read the `CaughtError` rather than the error it rethrows.
///
/// It also stays clear of the context on purpose. `AsyncContext::async_with`
/// hands its closure a `Ctx<'js>` for *every* `'js` and requires the
/// returned future to be `Send` for all of them; a `map_err` that borrows
/// `&ctx` is a higher-ranked borrow the compiler cannot resolve, and taking
/// one made `emit_event` uncompilable downstream. Passing the caught value
/// by reference has no such lifetime.
fn dispatch_error(label: &str, caught: &rquickjs_core::CaughtError<'_>) -> ExtensionError {
    ExtensionError::Runtime(format!("{label}: {caught}"))
}

/// One virtual module's export table, as the shim reports it.
#[derive(serde::Deserialize)]
struct VirtualExports {
    implemented: Vec<String>,
    /// Names the module *declares* but cannot answer, each with the reason
    /// the module gives. Empty for every module that has no gap list
    /// (`node:*`).
    #[serde(default)]
    declared: Vec<VirtualGap>,
    /// Implemented names that are accessor properties. Their value must
    /// not be read while the facade evaluates, so the facade hands out a
    /// lazy proxy instead of a snapshot.
    #[serde(default)]
    accessors: Vec<String>,
}

/// One name a virtual module declares but cannot answer.
#[derive(serde::Deserialize)]
struct VirtualGap {
    name: String,
    reason: String,
}

impl VirtualExports {
    /// The loader-facing view of this module's exports.
    fn export_table(&self) -> crate::runtime::VirtualExportTable {
        crate::runtime::VirtualExportTable {
            implemented: self.implemented.clone(),
            gaps: self
                .declared
                .iter()
                .map(|gap| (gap.name.clone(), gap.reason.clone()))
                .collect(),
        }
    }
}

/// The module inventory one shim boot produced.
///
/// Read out of a live context right after [`install_prelude_and_boot`], because
/// the shim is the place the virtual modules are *built* (their values are
/// JS objects with host-call closures over them) and the Rust loader is the
/// place they are *resolved*. Copying the inventory into Rust once, at boot,
/// is what lets the loader answer an `import` without calling back into the
/// runtime it is mid-resolution inside.
pub(crate) struct VirtualBridge {
    /// Every specifier the shim registered, with all its aliases.
    pub specifiers: std::collections::HashSet<String>,
    /// One generated ESM facade body per specifier, keyed by specifier.
    pub facades: std::collections::HashMap<String, String>,
    /// The link-time export table per specifier.
    pub tables: std::collections::HashMap<String, crate::runtime::VirtualExportTable>,
}

impl VirtualBridge {
    /// Hand the inventory to one loader handle.
    pub(crate) fn install(&self, host: &HostModuleHost) {
        host.set_virtual_specifiers(self.specifiers.clone());
        host.set_virtual_facades(self.facades.clone());
        host.set_virtual_exports(self.tables.clone());
    }
}

/// Install the host imports and the JavaScript prelude into `ctx`, then
/// read the module inventory back.
///
/// One boot step serves both hosts: the shared host evaluates the prelude
/// once for every extension, and an isolated host evaluates it once per
/// extension. Either way the same two things have to happen — the globals
/// the extension calls (`pi`, `__pi_*`) come from the prelude, and the
/// specifier list, facades and export tables come back to Rust — so the
/// step lives in one place rather than being restated per host.
/// Hand the command line's extension flag values to the shim
/// (`_pi_set_cli_flag_values`), so `pi.getFlag` answers them. See
/// [`crate::cli_flags`].
fn install_cli_flag_values(ctx: &Ctx<'_>) -> Result<(), ExtensionError> {
    let func: Function = ctx
        .globals()
        .get("_pi_set_cli_flag_values")
        .map_err(ExtensionError::from)?;
    func.call::<_, ()>((crate::cli_flags::cli_flag_values_json(),))
        .map_err(ExtensionError::from)
}

pub(crate) fn install_prelude_and_boot(
    ctx: &Ctx<'_>,
    inner: &Arc<Inner>,
) -> Result<VirtualBridge, ExtensionError> {
    install_imports(ctx, inner).map_err(ExtensionError::from)?;
    // Load the prelude. Failures here are fatal — the host cannot serve
    // any extension without the globals it publishes.
    ctx.eval::<(), _>(PRELUDE_SOURCE)
        .catch(ctx)
        .map_err(ExtensionError::from)?;

    // The ambient Web-platform globals (`Blob`/`File`, `WebSocket`, `fetch`,
    // the stream pair, `Intl`, `structuredClone`, `WebAssembly`,
    // `Performance`) are Rust-assembled fragments, evaluated one by one in
    // the order `web_globals::registry` fixes. They come before the virtual
    // modules because a virtual module's install script may read one of them,
    // and after the prelude because several read its helpers.
    for global in crate::runtime::web_globals::registry() {
        if let Err(error) = ctx.eval::<(), _>(global.installer).catch(ctx) {
            return Err(ExtensionError::Runtime(format!(
                "web global {} failed to install: {error}",
                global.name
            )));
        }
    }

    // Rust-owned virtual modules (`runtime::builtins`) publish into the same
    // registry the prelude just built, and the registry is sealed afterwards
    // so nothing the extension runs can swap a module out.
    for module in crate::runtime::builtins::registry() {
        // A script that fails here used to surface as a bare engine error with
        // no indication of which module broke the boot, which is the worst
        // possible shape for a failure that stops every extension loading.
        // The specifier is prepended so the message names the owner.
        if let Err(error) = ctx.eval::<(), _>(module.install_script).catch(ctx) {
            return Err(ExtensionError::Runtime(format!(
                "virtual module {} failed to install: {error}",
                module.specifier
            )));
        }
    }
    ctx.eval::<(), _>("Object.freeze(globalThis.__pi_virtual_modules)")
        .catch(ctx)
        .map_err(ExtensionError::from)?;

    // Read the shim's specifier list while the context is still borrowed.
    // The Rust loader consults this set on the engine's module-resolution
    // path, where calling back into JS would re-enter the runtime mid-
    // resolution.
    let list: rquickjs_core::Function = ctx
        .globals()
        .get("__pi_virtual_specifier_list")
        .map_err(ExtensionError::from)?;
    let json: String = list.call(()).map_err(ExtensionError::from)?;
    let names: Vec<String> = serde_json::from_str(&json).map_err(ExtensionError::from)?;

    // Build one ESM facade per virtual specifier. The facade re-exports the
    // live object's keys, so QuickJS can satisfy a named import at link time
    // while the value a module receives stays the shim's own object — which
    // is what the object-identity tests assert.
    let table: rquickjs_core::Function = ctx
        .globals()
        .get("__pi_virtual_export_table")
        .map_err(ExtensionError::from)?;
    let mut facades = std::collections::HashMap::new();
    let mut tables = std::collections::HashMap::new();
    for name in &names {
        let raw: String = table.call((name.as_str(),)).map_err(ExtensionError::from)?;
        if raw == "null" {
            continue;
        }
        let mut exports: VirtualExports =
            serde_json::from_str(&raw).map_err(ExtensionError::from)?;
        if let Some(module) = crate::runtime::builtins::module_for(name) {
            // Rust owns this module, so its declared list is the contract
            // and the script's published keys are checked against it now:
            // a family that grows a function and forgets the list fails the
            // boot, and one that publishes nothing fails just as loudly.
            let mut published = exports.implemented.clone();
            published.sort();
            let mut declared: Vec<String> =
                module.exports.iter().map(|name| name.to_string()).collect();
            declared.sort();
            if published != declared {
                return Err(ExtensionError::Runtime(format!(
                    "virtual module {name} published {published:?} but Rust declares {declared:?}"
                )));
            }
            exports.implemented = module.exports.iter().map(|name| name.to_string()).collect();
        }
        facades.insert(name.clone(), virtual_facade_body(name, &exports));
        tables.insert(name.clone(), exports.export_table());
    }

    Ok(VirtualBridge {
        specifiers: names.into_iter().collect(),
        facades,
        tables,
    })
}

/// Build the ESM facade for one virtual module.
///
/// A virtual module is a live JS *object* — `node:path` is
/// `globalThis.__pi_virtual_modules["node:path"]` — while a real ES module
/// has a static, link-time export list. QuickJS checks a named import
/// against that list when it links, so an object alone cannot satisfy
/// `import { dirname } from "node:path"`.
///
/// The facade bridges the two, and the shape is deliberately import-free:
///
/// ```js
/// const __pi_virtual = globalThis.__pi_virtual_modules["node:path"];
/// export default __pi_virtual;
/// export const dirname = __pi_virtual.dirname;
/// ```
///
/// It reads the registry through the global rather than importing the
/// specifier, because importing it would be an import of *this same
/// module* — the facade is registered under that specifier — and the cycle
/// leaves the binding uninitialised at exactly the moment the `export
/// const` lines run.
///
/// Re-exporting the *object* as `default` (rather than a copy) is what
/// preserves object identity: an extension that compares the class it
/// imported against the class the host renders with still sees one object.
/// The named re-exports are snapshots taken when the facade evaluates,
/// which is the same thing for every one of these modules — all of them are
/// built once at boot and never reassigned.
fn virtual_facade_body(specifier: &str, exports: &VirtualExports) -> String {
    let literal = serde_json::to_string(specifier).unwrap_or_else(|_| "\"\"".to_string());
    let mut body = String::new();
    body.push_str(&format!(
        "const __pi_virtual = globalThis.__pi_virtual_modules[{literal}];\n"
    ));
    body.push_str("export default __pi_virtual;\n");
    // A declared *gap* is deliberately not a facade export. In the shim a
    // module namespace was a Proxy, so reading a gap could throw the
    // module's own `ERR_PI_SDK_UNIMPLEMENTED`; a real ESM namespace has
    // static bindings and every one of them is evaluated when the facade
    // runs, so declaring a gap would make `import * as coding from
    // "@earendil-works/pi-coding-agent"` throw for an extension that never
    // touches the gap. A *named* import of a gap therefore fails at link
    // time the way any unknown export does, which is what
    // `top_level_gap_import_fails_the_load` pins.
    let _ = &exports.declared;
    for name in &exports.implemented {
        // A name that is not a JavaScript identifier cannot be a binding.
        // `@earendil-works/pi-tui` exports a few `$`-prefixed internals and
        // the protocol names; those stay reachable through the default
        // export, which is where the shim's own proxy documents them.
        if !is_js_identifier(name) {
            continue;
        }
        if exports.accessors.iter().any(|accessor| accessor == name) {
            // An accessor must not be read here. `process.env`'s getter
            // runs a host call, and the capability policy judges that call
            // against the extension — so evaluating the facade would make
            // `import { env } from "node:process"` itself a denied
            // capability, which is not what importing means in Node. The
            // name is still a real export; the *value* is a proxy whose
            // first property read goes through the getter.
            // Every trap forwards to the getter, so a read, a write and
            // an enumeration all behave as if the extension had held the
            // live object all along. The traps are what defer the *read*
            // until the extension actually asks.
            body.push_str(&format!(
                "export const {name} = new Proxy({{}}, {{\n                 \x20 get: (_t, key) => __pi_virtual.{name}[key],\n                 \x20 set: (_t, key, value) => {{ __pi_virtual.{name}[key] = value; return true; }},\n                 \x20 has: (_t, key) => key in __pi_virtual.{name},\n                 \x20 deleteProperty: (_t, key) => delete __pi_virtual.{name}[key],\n                 \x20 ownKeys: () => Reflect.ownKeys(__pi_virtual.{name}),\n                 \x20 getOwnPropertyDescriptor: (_t, key) =>\n                 \x20   Reflect.getOwnPropertyDescriptor(__pi_virtual.{name}, key),\n                 }});\n"
            ));
            continue;
        }
        body.push_str(&format!("export const {name} = __pi_virtual.{name};\n"));
    }
    body
}

/// Whether `name` can be declared by `export const <name>`.
fn is_js_identifier(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() || c == '_' || c == '$' => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
}

/// Compile the body `JsExtensionHost::load` was handed into a module body.
///
/// The caller's source is *not* re-read from disk: tests pass an inline
/// string and a caller that already holds the text passes that, so the
/// argument is authoritative.
///
/// This is a naming shim over [`crate::runtime::compile_entry`], not a
/// pipeline of its own. The extension decides how it is compiled —
/// TypeScript is stripped, a CommonJS marker routes it through the
/// real-ESM transform, JSON becomes a default export — and the entry is
/// the one lenient spelling of that pipeline, because the author is
/// already looking at this file.
pub(crate) fn compile_entry(
    source: &str,
    path: &std::path::Path,
) -> Result<String, ExtensionError> {
    use crate::ts_transpiler::SourceKind;

    let name = path.display().to_string();
    // A name that is not one of the module extensions is an inline
    // extension the caller wrote by hand: there is no suffix to read a
    // language from, and JavaScript is what the host is handed.
    let kind = SourceKind::for_path(path).unwrap_or(SourceKind::JavaScript);
    crate::runtime::compile_entry_cached(
        source,
        &name,
        kind,
        crate::runtime::default_cache_dir().as_deref(),
    )
    .map(|module| module.source)
    // The pipeline already names the file in every message it builds.
    .map_err(|err| ExtensionError::Load(err.0))
}

/// Declare and evaluate one pure module, publish its namespace, and report
/// the names it exports.
///
/// A pure module is not an extension: nothing calls its `default`, and the
/// answer is the module *namespace* — the same object a real ES module hands
/// an importer. That is also why the name list comes from the namespace's own
/// keys rather than from a scan of the source: `export * from "node:path"`
/// has no written-down name list at all, and a re-export list has to publish
/// the name it *renames to* (`export { basename as basenameOf }` exports
/// `basenameOf`, not `basename`). The engine already computed both.
///
/// The namespace is published into the JS-side registry, because the exports
/// are JS functions: Rust holds no handle to them across calls, and the
/// registry is what `invoke_pure` reads back.
async fn evaluate_pure_module(
    ctx: &rquickjs_core::Ctx<'_>,
    name: &str,
    body: &str,
    id: &str,
) -> Result<Vec<String>, ExtensionError> {
    let module = rquickjs_core::Module::declare(ctx.clone(), name.to_string(), body)
        .map_err(|err| extension_error_from(ctx, err, name))?;
    let (evaluated, promise) = module
        .eval()
        .map_err(|err| extension_error_from(ctx, err, name))?;
    promise
        .into_future::<()>()
        .await
        .map_err(|err| extension_error_from(ctx, err, name))?;
    let namespace = evaluated
        .namespace()
        .map_err(|err| extension_error_from(ctx, err, name))?;

    let registry: rquickjs_core::Object = ctx
        .globals()
        .get("_pi_pure_registry")
        .map_err(ExtensionError::from)?;
    registry
        .set(id, namespace.clone())
        .map_err(ExtensionError::from)?;

    let mut names = Vec::new();
    for key in namespace.keys::<String>() {
        names.push(key.map_err(ExtensionError::from)?);
    }
    Ok(names)
}

/// Declare and evaluate one extension's entry module, then run its factory.
///
/// Four steps, and every one of them was previously the shim's job:
///
/// 1. the module is *declared* under its own path, so the loader's
///    `import.meta.url` prefix names the right file and a relative import
///    in the entry resolves against the entry's directory;
/// 2. it is evaluated and the engine's evaluation promise is awaited, which
///    is also what drains the QuickJS job queue — a module with a
///    top-level `await` finishes here rather than at the next host call;
/// 3. `export default` is read off the module namespace and called with the
///    host's `pi` object, because upstream's contract is a factory rather
///    than a side effect;
/// 4. an async factory's promise is awaited, so an extension that does its
///    setup asynchronously counts as loaded only once it is done.
///
/// The error strings are deliberately the shim's, down to the wording: they
/// are what extension authors already match on.
pub(crate) async fn evaluate_entry_module(
    ctx: &rquickjs_core::Ctx<'_>,
    source_path: &str,
    body: &str,
) -> Result<(), ExtensionError> {
    let label = if source_path.is_empty() {
        "<inline extension>"
    } else {
        source_path
    };

    // `Module::declare` itself compiles this body; the installed loader is
    // consulted only for the `import`s the body makes. So the entry is
    // declared from the compiled text directly, and the copy deposited in
    // the module host is what answers an extension that imports its own
    // entry by path.
    let module = rquickjs_core::Module::declare(ctx.clone(), source_path.to_string(), body)
        .map_err(|err| extension_error_from(ctx, err, label))?;
    let (evaluated, promise) = module
        .eval()
        .map_err(|err| extension_error_from(ctx, err, label))?;
    promise
        .into_future::<()>()
        .await
        .map_err(|err| extension_error_from(ctx, err, label))?;

    let namespace = evaluated
        .namespace()
        .map_err(|err| extension_error_from(ctx, err, label))?;
    let default_export: rquickjs_core::Value<'_> = namespace
        .get("default")
        .map_err(|err| extension_error_from(ctx, err, label))?;

    if default_export.is_undefined() {
        return Err(ExtensionError::Runtime(format!(
            "{label}: ESM extension must `export default` a factory function, e.g. \
             `export default function (pi) {{ ... }}`"
        )));
    }
    let factory = default_export.into_function().ok_or_else(|| {
        ExtensionError::Runtime(format!(
            "{label}: extension did not export a factory function"
        ))
    })?;

    // `pi` is a shim global rather than a parameter now: the body is a real
    // module, so there is no wrapper argument list to thread it through.
    let pi: rquickjs_core::Value<'_> = ctx
        .globals()
        .get("pi")
        .map_err(|err| ExtensionError::Runtime(err.to_string()))?;

    let pending: MaybePromise<'_> = factory
        .call((pi,))
        .map_err(|err| extension_error_from(ctx, err, label))?;
    pending
        .into_future::<()>()
        .await
        .map_err(|err| extension_error_from(ctx, err, label))?;

    Ok(())
}

/// The Rust ESM loader's view of the host.
///
/// The loader ([`crate::runtime`]) is installed on the QuickJS runtime and
/// answers `import` for every module the engine evaluates. It needs
/// exactly two things from the host, and this is the whole of that
/// interface: where the loading extension is allowed to import from, and
/// which specifiers the shim has already registered as module objects.
///
/// The virtual-specifier set is a plain `HashSet<String>` rather than a
/// call back into JS. The resolver runs on QuickJS's module-resolution
/// path — once per import, inside the engine's own recursion — and a JS
/// call there would re-enter the runtime that is mid-resolution. The set
/// is read once at boot from `__pi_virtual_specifier_list`, which is why
/// the shim publishes that list at all.
pub(crate) struct HostModuleHost {
    state: Arc<Mutex<HostState>>,
    /// Filled once, at boot, from the shim's `__pi_virtual_specifier_list`.
    /// Behind a lock rather than passed to the constructor because the
    /// shim has to run before the list exists, and the shim needs the
    /// `Inner` that owns this handle.
    virtual_specifiers: std::sync::Mutex<std::collections::HashSet<String>>,
    /// ESM facades for the shim's virtual modules, keyed by specifier.
    ///
    /// A virtual module is a JS *object*, and a real ES module has a static
    /// export list. The facade is a generated module body that re-exports
    /// the object's keys, so QuickJS can satisfy a named import at link
    /// time while the value a module gets stays the shim's object.
    virtual_facades: std::sync::Mutex<std::collections::HashMap<String, String>>,
    /// The link-time export table for each virtual specifier, read once at
    /// boot from `__pi_virtual_export_table`.
    ///
    /// The facade body is what the engine links against; this table is what
    /// the *loader* consults before the engine ever sees the import, so a
    /// named import of a documented gap (or of a name the module never
    /// declared) fails with the module's own explanation instead of a bare
    /// "Could not find export".
    virtual_exports:
        std::sync::Mutex<std::collections::HashMap<String, crate::runtime::VirtualExportTable>>,
    /// Entry sources the host was handed rather than read from disk.
    ///
    /// `JsExtensionHost::load` takes the source as an argument, and its
    /// callers do not always have it on disk in a form the loader could
    /// read — the CLI transpiles first, tests pass an inline string. The
    /// compiled entry body is deposited here so the loader declares the
    /// module the host was actually given.
    entry_sources: std::sync::Mutex<std::collections::HashMap<std::path::PathBuf, String>>,
}

impl HostModuleHost {
    /// A handle with no state and no specifiers.
    ///
    /// Used by isolated mode, where each extension owns its own runtime and
    /// the shared loader is never installed: the `Inner` type still needs
    /// the field, and a handle that answers "no roots, nothing virtual" is
    /// the honest empty value.
    pub(crate) fn empty() -> Self {
        Self::for_state(Arc::new(Mutex::new(HostState::default())))
    }

    /// A handle that reads its import roots from `state` and owns its own
    /// virtual-module tables.
    ///
    /// The isolated host needs exactly this: one loader per extension, each
    /// with its own entry-source table, but all of them reading the same
    /// registry that says which directory the current extension may import
    /// from.
    pub(crate) fn for_state(state: Arc<Mutex<HostState>>) -> Self {
        Self {
            state,
            virtual_specifiers: std::sync::Mutex::new(std::collections::HashSet::new()),
            virtual_facades: std::sync::Mutex::new(std::collections::HashMap::new()),
            virtual_exports: std::sync::Mutex::new(std::collections::HashMap::new()),
            entry_sources: std::sync::Mutex::new(std::collections::HashMap::new()),
        }
    }

    /// Deposit the compiled body for one entry path.
    pub(crate) fn put_entry_source(&self, path: std::path::PathBuf, body: String) {
        if let Ok(mut sources) = self.entry_sources.lock() {
            sources.insert(path, body);
        }
    }

    /// Drop an entry body once its module has been declared, so a second
    /// load of the same path reads the real file.
    pub(crate) fn take_entry_source(&self, path: &std::path::Path) -> Option<String> {
        self.entry_sources
            .lock()
            .ok()
            .and_then(|mut sources| sources.remove(path))
    }

    /// Record the specifiers the shim registered as module objects.
    fn set_virtual_specifiers(&self, specifiers: std::collections::HashSet<String>) {
        if let Ok(mut guard) = self.virtual_specifiers.lock() {
            *guard = specifiers;
        }
    }

    /// Record the generated ESM facade for each virtual specifier.
    fn set_virtual_facades(&self, facades: std::collections::HashMap<String, String>) {
        if let Ok(mut guard) = self.virtual_facades.lock() {
            *guard = facades;
        }
    }

    /// Record the link-time export table for each virtual specifier.
    fn set_virtual_exports(
        &self,
        tables: std::collections::HashMap<String, crate::runtime::VirtualExportTable>,
    ) {
        if let Ok(mut guard) = self.virtual_exports.lock() {
            *guard = tables;
        }
    }
}

impl crate::runtime::ModuleHost for HostModuleHost {
    fn import_roots(&self) -> Vec<std::path::PathBuf> {
        let state = self.state.lock();
        let mut roots = Vec::new();
        if let Ok((root, _kind)) = extension_module_root(&state) {
            roots.push(root);
        }
        roots
    }

    fn is_virtual_specifier(&self, specifier: &str) -> bool {
        self.virtual_specifiers
            .lock()
            .map(|set| set.contains(specifier))
            .unwrap_or(false)
    }

    fn virtual_export_table(&self, specifier: &str) -> Option<crate::runtime::VirtualExportTable> {
        self.virtual_exports
            .lock()
            .ok()
            .and_then(|tables| tables.get(specifier).cloned())
    }

    fn unsupported_virtual_error(&self, specifier: &str) -> Option<String> {
        if self.is_virtual_specifier(specifier) {
            // Registered, so the loader's facade table answers it.
            return None;
        }
        if !(specifier.starts_with("node:") || specifier.starts_with("@earendil-works/")) {
            return None;
        }
        let available: Vec<String> = self
            .virtual_specifiers
            .lock()
            .map(|set| {
                let mut names: Vec<String> = set.iter().cloned().collect();
                names.sort();
                names
            })
            .unwrap_or_default();
        Some(format!(
            "unsupported import \"{specifier}\" in pi extension: this host has no \
             implementation for it. Available virtual modules are {}",
            available.join(", ")
        ))
    }

    fn boundary_label(&self, importer: &std::path::Path) -> &'static str {
        let state = self.state.lock();
        relative_import_root(&state, importer)
            .map(|(_root, kind)| kind)
            .unwrap_or("extension")
    }

    fn in_memory_source(&self, path: &std::path::Path) -> Option<String> {
        let name = path.to_string_lossy();
        // A virtual specifier is a module the shim owns, so the loader has
        // to answer it in memory rather than look for a file of that name.
        if self.is_virtual_specifier(&name) {
            return self
                .virtual_facades
                .lock()
                .ok()
                .and_then(|facades| facades.get(name.as_ref()).cloned());
        }
        self.entry_sources
            .lock()
            .ok()
            .and_then(|sources| sources.get(path).cloned())
    }
}

fn relative_import_root(
    state: &HostState,
    importer_path: &std::path::Path,
) -> Result<(std::path::PathBuf, &'static str), String> {
    if let Some(pkg) = crate::package_resolver::owning_package_dir(importer_path) {
        return Ok((pkg, "package"));
    }
    extension_module_root(state)
}

/// Body of the `host_builtin_tool` import.
///
/// Returns a JSON envelope and never rejects: `{"ok":false,"error":…}`
/// covers a missing runner, malformed arguments and a runner-level
/// failure alike, so the shim can construct the JS `Error` with a stable
/// code. A tool that ran but failed is still `ok:true` with `isError`
/// set, matching how [`ToolExecutionOutcome`] reports tool errors.
async fn host_builtin_tool_impl(
    runner: Option<Arc<dyn BuiltinToolRunner>>,
    name: String,
    args_json: String,
    cwd: Option<String>,
) -> rquickjs_core::Result<String> {
    let Some(runner) = runner else {
        return Ok(serde_json::json!({
            "ok": false,
            "error": "the extension host has no built-in tool runner; `create*Tool` factories cannot execute here",
        })
        .to_string());
    };
    let args: serde_json::Value = match serde_json::from_str(&args_json) {
        Ok(args) => args,
        Err(err) => {
            return Ok(serde_json::json!({
                "ok": false,
                "error": format!("invalid tool arguments: {err}"),
            })
            .to_string())
        }
    };
    let cwd = cwd.filter(|value| !value.is_empty());
    match runner.run(name, args, cwd).await {
        Ok(outcome) => Ok(serde_json::json!({
            "ok": true,
            "content": outcome.content,
            "isError": outcome.is_error,
            "details": outcome.details,
        })
        .to_string()),
        Err(err) => Ok(serde_json::json!({"ok": false, "error": err}).to_string()),
    }
}

/// Body of the `host_nested_tool_execute` import.
///
/// Answers `{"ok":true,"outcome":…}`; `{"ok":false,"error":…}` only when the
/// host has no runner or the arguments are not JSON. The shim turns both into
/// an `isError` outcome, because `ctx.executeTool()` never rejects.
async fn host_nested_tool_execute_impl(
    runner: Option<Arc<dyn NestedToolRunner>>,
    caller_id: String,
    name: String,
    args_json: String,
) -> rquickjs_core::Result<String> {
    let Some(runner) = runner else {
        return Ok(serde_json::json!({
            "ok": false,
            "error": "the extension host has no nested tool runner; `ctx.executeTool` cannot run here",
        })
        .to_string());
    };
    let args: serde_json::Value = match serde_json::from_str(&args_json) {
        Ok(args) => args,
        Err(err) => {
            return Ok(serde_json::json!({
                "ok": false,
                "error": format!("invalid tool arguments: {err}"),
            })
            .to_string())
        }
    };
    // The nested pipeline may call back into this very JS context (a nested call
    // of another extension tool, a `tool_call` hook). The future of an async host
    // import is polled *inside* the context's lock, so awaiting such a call here
    // would wait for a lock this poll holds: a deadlock. Running it on its own
    // task and awaiting only the result leaves the lock free while the script is
    // parked, which is the same split `host_sdk_agent_*` uses.
    let task = tokio::spawn(async move { runner.run(caller_id, name, args).await });
    match task.await {
        Ok(outcome) => Ok(serde_json::json!({"ok": true, "outcome": outcome}).to_string()),
        Err(error) => Ok(serde_json::json!({
            "ok": false,
            "error": format!("nested tool call did not complete: {error}"),
        })
        .to_string()),
    }
}

/// Convert an [`Instant`] to a wall-clock nanos-since-epoch value
/// matching what [`SystemTime`] would produce. Used by the JS
/// interrupt handler so a deadline set from `Instant::now() + Duration`
/// can be compared against `SystemTime::now()`.
fn system_time_nanos(target: Instant) -> u64 {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let delta = target.saturating_duration_since(Instant::now()).as_nanos() as u64;
    now.saturating_add(delta)
}

/// Drain UI requests from JS extensions, dispatch them through the
/// host-supplied [`UiHandler`], and reply on the oneshot the JS side
/// is awaiting.
async fn ui_worker(
    mut rx: mpsc::UnboundedReceiver<UiRequestEnvelope>,
    handler: Option<Arc<dyn UiHandler>>,
    state: Arc<Mutex<HostState>>,
) {
    while let Some(env) = rx.recv().await {
        let request = env.request.clone();
        let Some(handler) = handler.clone() else {
            // No handler installed — Notify acks, others resolve None.
            let response = match request {
                UiRequest::Notify { .. } => Some(UiResponse::NotifyAck),
                _ => None,
            };
            let _ = env.reply.send(response);
            continue;
        };
        let response = match &request {
            UiRequest::Notify { message, level } => {
                handler.notify(message, *level).await;
                Some(UiResponse::NotifyAck)
            }
            UiRequest::Confirm { title, body } => {
                let accepted = handler.confirm(title, body).await;
                Some(UiResponse::Confirm { accepted })
            }
            UiRequest::Input { title, placeholder } => {
                let value = handler.input(title, placeholder.as_deref()).await;
                value.map(|v| UiResponse::Input { value: v })
            }
            UiRequest::Select { title, options } => {
                let value = handler.select(title, options).await;
                value.map(|v| UiResponse::Select { value: v })
            }
        };
        // Record the UI answer in the log so tests can introspect.
        if let Some(ref resp) = response {
            let entry = match (request, resp.clone()) {
                (UiRequest::Confirm { title, .. }, UiResponse::Confirm { accepted }) => {
                    AppendedEntry {
                        custom_type: "ui_answer_confirm".into(),
                        data: serde_json::json!({"title": title, "accepted": accepted}),
                    }
                }
                (UiRequest::Input { title, .. }, UiResponse::Input { value }) => AppendedEntry {
                    custom_type: "ui_answer_input".into(),
                    data: serde_json::json!({"title": title, "value": value}),
                },
                (UiRequest::Select { title, .. }, UiResponse::Select { value }) => AppendedEntry {
                    custom_type: "ui_answer_select".into(),
                    data: serde_json::json!({"title": title, "value": value}),
                },
                _ => AppendedEntry {
                    custom_type: "ui_answer_notify".into(),
                    data: serde_json::Value::Null,
                },
            };
            state.lock().log.entries.push(entry);
        }
        let _ = env.reply.send(response);
    }
}

// ---------------------------------------------------------------------------
// `node:*` builtin bridge
//
// Upstream extension hosts run on Node/Bun, so the extension ecosystem
// imports `node:fs`, `node:fs/promises`, `node:os`, `node:buffer` and
// `node:crypto` directly (`packages/coding-agent/examples/extensions/*`
// does across ~15 of its examples). The embedded QuickJS runtime has no
// filesystem of its own, so the shim's virtual modules are backed by the
// `host_node_call` import installed above: one JSON-in / JSON-out
// function keeps the Rust surface small and makes every op unit
// testable.
//
// The protocol is deliberately boring:
//
//   host_node_call("fs.readFile", "{\"path\":\"/x\"}")
//     => {"ok":true,"value":{"base64":"aGk="}}
//   host_node_call("fs.readFile", "{\"path\":\"/missing\"}")
//     => {"ok":false,"code":"ENOENT","message":"…","syscall":"open","path":"/missing"}
//
// Errors are *values*, not QuickJS exceptions: Node extensions branch on
// `err.code` (`ENOENT` / `EEXIST` / …) and turning that into a stringly
// typed JS exception in Rust would lose the shape.
// ---------------------------------------------------------------------------

/// The capability a `node_call` op needs, or `None` when the op has no
/// side effect worth gating.
///
/// The match is **total**: every op any caller below implements has an
/// arm. An op that arrives here unrecognised is a bug in the shim or in
/// one of the dispatchers, and answering it with "no capability" would
/// make that bug a silent hole — a new op added to `node_call` and
/// forgotten here would be reachable by any extension, under any policy,
/// with nothing to tell anyone. The cost of the total match is that
/// adding an op now fails to compile rather than shipping ungated, which
/// is the entire point.
///
/// `child_process.*` belongs here, not "over at the `host_exec` gate".
/// It used to carry a comment saying so, and the premise was false:
/// `Capability::Exec` is checked in exactly one place for that path
/// (`host_exec`, the `pi.exec` tool), `child_process_call` contains no
/// capability check of its own, and the shim's `child_process` module
/// never calls `host_exec` — every one of its four ops arrives through
/// `host_node_call`. A policy that denied `exec` was therefore not
/// enforced against `require("node:child_process").execSync(...)`.
fn op_capability(op: &str, args: &serde_json::Value) -> Result<Option<Capability>, NodeError> {
    Ok(match op {
        "fs.readFile" | "fs.readdir" | "fs.stat" | "fs.lstat" | "fs.realpath" | "fs.glob"
        // `readlink` is a read: it returns a string out of an inode and
        // touches nothing. It is on this arm rather than left unmapped
        // because an unmapped op reaches the kernel as a
        // capability-free primitive.
        | "fs.readlink" => {
            Some(Capability::FsRead)
        }
        // `fs.open` is the one op whose capability depends on its
        // arguments rather than its name: `openSync(p, "r")` reads and
        // `openSync(p, "w")` creates or truncates, so a name-only table
        // has to answer `FsRead` (refusing a legitimate read under a
        // write-only policy) or `FsWrite` (letting a create through under
        // a read-only policy). The flag grammar is the same one the
        // descriptor table parses, and an unparseable one is refused
        // rather than guessed at — a bad flag string must not resolve to
        // the read axis by default.
        "fs.open" => match crate::fs_descriptors::parse_opening_flags(args) {
            Some(mode) if mode.mutates() => Some(Capability::FsWrite),
            Some(_) => Some(Capability::FsRead),
            // The gate refuses an unparseable `flags` rather than
            // guessing an axis for it, and the refusal it returns is the
            // same one `fs_descriptor_failure` would have produced — one
            // builder, so an extension sees one message whether the
            // refusal came from the gate or from the open.
            None => return Err(invalid_flags_error(args)),
        },
        // The rest of the lifecycle touches only a handle this host
        // issued under the axis the `open` above was charged to, so they
        // are unmapped for the reason `fs.watch.close` is: charging a
        // second time would let a policy that permits an open refuse to
        // close one. `ftruncate` is the exception — it changes the file's
        // length, which is a write, and it is charged as one.
        "fs.close" | "fs.fstat" | "fs.fsync" | "fs.fdatasync" => None,
        "fs.ftruncate" => Some(Capability::FsWrite),
        // The same reasoning as `ftruncate`, and the same reason it is not
        // a blanket `None`: each of these three changes what the *file*
        // says, so each is a write. `fchmod` is the one that is easiest to
        // get wrong — a mode change is metadata rather than content, so an
        // axis that only thinks about content would let it through under a
        // read-only policy.
        "fs.fchmod" | "fs.futimes" | "fs.fchown" => Some(Capability::FsWrite),
        // `fs.link` creates a second name for a file this scope already
        // reaches, and `fs.truncate` rewrites one in place. Both are
        // `FsWrite`: a link is a create (it can fail `EEXIST`, so the
        // destination is checked with the create rules), and a truncate
        // can extend a file with zero bytes as well as shrink it.
        "fs.link" | "fs.truncate" => Some(Capability::FsWrite),
        // Unlike the handle-only ops above, these two move **file
        // content** across the boundary, so they are charged for what
        // they actually do rather than inheriting the `open`'s axis.
        // `closeSync` and `fsyncSync` are unmapped because neither
        // changes what the file *says*; `readSync` puts bytes the
        // extension could not otherwise see into its hands, and
        // `writeSync` puts bytes the policy may have forbidden into the
        // filesystem. Charging the descriptor's own open instead would
        // let a read-only policy receive a file's contents through a
        // descriptor opened before the policy tightened.
        "fs.read" | "fs.readSync" => Some(Capability::FsRead),
        "fs.write" | "fs.writeSync" => Some(Capability::FsWrite),
        // Opening a watcher is reading: it observes a path the caller
        // could already `stat`, and the events it delivers name entries
        // inside that path. The `.close` / `.release` ops under the same
        // prefix are unmapped on purpose — they drop a watcher that was
        // already admitted, and charging them again would let a policy
        // that allows `fs.watch` refuse to close one.
        "fs.watch" => Some(Capability::FsRead),
        // Opening a directory is reading, and is charged as one for the
        // reason `fs.watch` is: it names entries inside a path the caller
        // could already `readdir`, and the walk it enables reaches no
        // further than that `readdir` would have. The two handle ops are
        // unmapped for the reason `fs.watch.close` is — they move no path
        // and charge nothing a policy could have been counting on.
        "fs.opendir" => Some(Capability::FsRead),
        "fs.dirread" | "fs.dirclose" => None,
        // The two ops that drain and drop a watcher the gate above already
        // admitted. Unmapped rather than under `FsRead`: a policy that
        // allows `fs.watch` must also allow closing one, and a host that
        // refused the second event of a watch it permitted would be
        // charging the capability budget for something it already said
        // yes to.
        "fs.watch.close" | "fs.watch.release" => None,
        // `rename` / `copyFile` take two paths and mutate the source as
        // well as the destination, so both are governed by the write
        // axis rather than half under each.
        "fs.writeFile" | "fs.appendFile" | "fs.mkdir" | "fs.unlink" | "fs.rmdir" | "fs.rm"
        | "fs.rename" | "fs.copyFile" | "fs.chmod" | "fs.utimes" | "fs.mkdtemp"
        // `symlink` creates a directory entry, so it is a write. Note
        // what it does *not* need: the target is never resolved, so a
        // link pointing outside the scope is still creatable — the scope
        // governs where an entry may be *made*, not what it may point at,
        // and refusing the latter would make a dangling link impossible.
        | "fs.symlink" => {
            Some(Capability::FsWrite)
        }
        // Signalling a process is process control, so it answers to the
        // same axis as spawning one. Left unmapped it would reach the
        // kernel as a capability-free primitive.
        "process.kill" => Some(Capability::Exec),
        // Spawning a child *is* the side effect the exec axis exists to
        // withhold, and these arrive through `host_node_call` rather than
        // `host_exec` — so this is the only gate they ever meet. `reap`
        // only drops a handle from a map once the child has already been
        // reaped, so it has nothing left to withhold.
        "child_process.spawn" | "child_process.runSync" | "child_process.kill" => {
            Some(Capability::Exec)
        }
        // Reading the environment hands over every variable the host
        // process was started with, which in practice means every
        // credential the user has exported. `Capability::Env` exists
        // precisely for this and was declared from the start, but nothing
        // ever routed the op to it, so a policy that denied `env` was
        // still answered with the whole environment.
        // A constant table has nothing to withhold, so `http.constants` is
        // unmapped on purpose -- unlike the `host_http_listen` import, which
        // binds a port and is gated there. Without that split a policy
        // denying `http` would also break `STATUS_CODES`, which no handler
        // would expect.
        "http.constants" => None,
        // `typebox.*` is pure computation over the caller's own values: no
        // host fact, no syscall, no I/O. There is nothing for a policy to
        // withhold, so leaving it unmapped is the honest arm rather than a
        // missed one -- the same treatment `http.constants` gets.
        "typebox.enum" | "typebox.recordKeys" => None,
        // `performance` is a monotonic clock plus a buffer of marks the
        // extension made itself. Every op here is a pure function of the
        // host's own state: no host fact, no syscall, no I/O, nothing to
        // read or withhold. `performance.now()` in particular is the one
        // call an extension makes more than any other host op (162
        // references in the installed corpus, and it sits under every
        // `new Event()`), and putting a JSON round trip on that path
        // would be a cost paid for a capability that does not exist.
        "performance.now" | "performance.timeOrigin" | "performance.mark"
        | "performance.measure" | "performance.getEntries"
        | "performance.getEntriesByName" | "performance.getEntriesByType"
        | "performance.clearMarks" | "performance.clearMeasures" => None,
        // `navigator.facts` is the client-identity half: a user agent
        // string this host chose, a platform label, and a locale. None of
        // them describe the machine, the account or the user's browser, so
        // there is nothing to withhold — the same treatment
        // `http.constants` gets. Its sibling `navigator.hardwareConcurrency`
        // is mapped above to `Env` precisely because that one *is* a
        // machine fact, which is why the two are separate ops rather than
        // one gated object.
        "navigator.facts" => None,
        // The `webBinary.` prefix is the `Blob` / `File` byte store, and
        // every op under it is arithmetic over bytes the extension itself
        // just handed over: concatenate, normalise a media type, copy a
        // range, decode as UTF-8. No host fact, no syscall, no I/O — the
        // same reasoning that leaves `performance.*` unmapped. Matching
        // the whole prefix rather than listing the six ops is deliberate:
        // a new blob op should be ungated by default, and adding it to a
        // list would make "ungated" the thing someone has to remember.
        op if op.starts_with("webBinary.") => None,
        // `webStream.` is `webBinary.`'s twin in the only sense that
        // matters here: pure bookkeeping over values the caller already
        // holds. The queue, the counters and the status all live in this
        // host, and none of them can reach outside the process. Matching
        // the prefix keeps a newly added stream op ungated by default,
        // which is the property that made `webBinary.` the right shape.
        op if op.starts_with("webStream.") => None,
        // Opening a `WebSocket` is network egress, the same side effect
        // `fetch` and `http.listen` are gated for, so the whole prefix
        // answers to `Http`. `release` rides along: it closes a
        // connection the extension already had permission to open, so
        // refusing it would only leak a descriptor in a host that
        // already said yes to the socket.
        op if op.starts_with("webSocket.") => Some(Capability::Http),
        // `dns.lookup` is `getaddrinfo` — it reaches the resolver, which is
        // network egress, so it answers to the same `Http` axis `fetch` and
        // the socket ops do. A host that denied `http` and allowed DNS
        // lookups would let an extension map a network through the resolver
        // without ever opening a socket.
        "dns.lookup" => Some(Capability::Http),
        // Compiling and instantiating a WebAssembly module is running
        // code the extension brought with it, which is what `Exec` means
        // everywhere else in this table. The whole prefix answers to it,
        // `validate` included: a policy that permits `WebAssembly.validate`
        // but refuses `WebAssembly.instantiate` would make the
        // feature-detection branches in `@shikijs/engine-oniguruma` and
        // `web-tree-sitter` answer differently under the same policy,
        // which is a worse outcome than a refusal.
        op if op.starts_with("wasm.") => Some(Capability::Exec),
        "process.env" => Some(Capability::Env),
        // The account ids and the executable path are host identity, the
        // same class as `os.homedir` / `os.hostname` above: they name the
        // account this host runs as and where its binary lives, which is
        // enough to fingerprint it. They answer to `Env` for the reason the
        // `os.*` block gives — the manifest cannot currently express a
        // narrower axis, and a variant nothing can select is worse than a
        // slightly coarse existing one.
        "process.exec" | "process.getuid" | "process.geteuid" | "process.getgid"
        | "process.getegid" | "process.getgroups" => Some(Capability::Env),
        // The host identity. `os.homedir` names the account the host runs
        // as, `os.hostname` the machine, `os.release` the kernel build —
        // together they are enough to fingerprint a host and to aim at it,
        // and an extension that can read all three can say more about
        // where it is than the workspace path it was handed already says.
        //
        // These answer to `Env` rather than to a new variant on purpose.
        // The distinction between "the variables I was started with" and
        // "the identity I run under" is not one the manifest can currently
        // express anyway — `FsRead` and `FsWrite` both serialise to `"fs"`
        // — so a new variant would be a variant nothing could select,
        // which is a worse answer than a slightly coarse existing one.
        "os.homedir" | "os.hostname" | "os.release" | "os.version" | "os.userInfo" => {
            Some(Capability::Env)
        }
        // `os.cpus` / `os.totalmem` / `os.freemem` / `os.uptime` / `os.loadavg`
        // / `os.machine` read the machine the extension is already running
        // inside — the same disclosure as `os.hostname` one line above, and
        // an extension that can read the hostname can read the core count.
        // Split out so a policy that wants to refuse machine facts can name
        // them without also refusing `os.homedir`.
        //
        // `os.availableParallelism` is not in this group on purpose: it is a
        // scheduling hint, it discloses no identity, and refusing it would
        // push every extension back to `cpus().length` — a strictly more
        // disclosing way to ask the same question.
        "os.cpus" | "os.totalmem" | "os.freemem" | "os.uptime" | "os.loadavg" | "os.machine" => {
            Some(Capability::Env)
        }
        // The same machine fact as `os.hostname`, reached through the Web
        // API instead of `node:os`. Split from `navigator.facts` so that
        // gating this one field does not also refuse the 37-corpus-hit
        // `userAgent` read that sits next to it.
        "navigator.hardwareConcurrency" => Some(Capability::Env),

        // ---- Operations with no side effect to withhold -------------
        //
        // Listed rather than left to the fallthrough, because the
        // fallthrough is now a refusal and "it still works" has to be a
        // claim somebody checked. Each line says why there is nothing here
        // worth gating.
        //
        // `fs.exists` neither reads content nor mutates. Gating it would
        // gate `readFile` itself, since every `readFile` implementation
        // probes before opening — the denial would arrive as a *write*
        // refusal at the first `exists`, which is a worse diagnostic and
        // no more restrictive.
        "fs.exists" => None,
        // `fs.constants` is a table of numbers the platform defines; it
        // reads nothing and mutates nothing, so there is nothing to gate.
        "fs.constants" => None,
        // Paths the extension was already given. `ToolContext.cwd` hands
        // over the working directory as a field on the context object
        // every extension can read without asking, so denying `process.cwd`
        // withholds a copy of a value that is already on the table, and
        // the temp directory is a fixed string that says nothing about
        // the host. Gating these would refuse 190-odd files in the
        // installed corpus for no reduction in what is disclosed.
        "os.tmpdir" | "process.cwd" => None,
        // Build-time constants. They describe the interpreter, not the
        // machine: no account, no hostname, no kernel, no workspace.
        "os.platform" | "os.arch" | "os.type" | "os.eol" | "process.platform" | "process.arch" => None,
        // A scheduling hint, and nothing else: how many cores this process
        // may spread work across. It names no account, no host, no path,
        // and an extension that wants the number for any purpose other than
        // sizing a pool can get it from `cpus().length` — which *is* gated,
        // so refusing this would not stop the disclosure, only the honest
        // way of asking for it.
        "os.availableParallelism" => None,
        // A pid. It is not a secret, it is not stable, and it is not a
        // capability: it discloses no path, no environment, no host
        // identity, and the extension could learn the same thing by
        // spawning a process if it could spawn one.
        "process.pid" => None,
        // Diagnostics over this host's own counters: elapsed monotonic time,
        // CPU microseconds, page faults and the engine's own allocator
        // total. None of them reads a file, spawns anything or names the
        // host, and the numbers describe the daemon rather than the
        // extension — an extension can already learn the same class of
        // thing by spawning a process, if it may spawn one.
        "process.ppid" | "process.uptime" | "process.hrtime" | "process.cpuUsage"
        | "process.resourceUsage" | "process.memoryUsage" | "process.availableMemory" => None,
        // Pure functions over the bytes the caller handed in. The
        // extension chooses the algorithm and the input, so the output
        // tells it nothing it did not already have.
        "crypto.randomBytes" | "crypto.digest" | "crypto.hmac" | "crypto.randomInt"
        | "crypto.randomUUID" | "crypto.params" | "crypto.pbkdf2" | "crypto.hkdf"
        | "crypto.scrypt" | "crypto.checkPrime" | "crypto.randomUUIDv7" | "crypto.sign"
        | "crypto.verify" | "crypto.cipher" => None,
        // Pure computation over the caller's own value: no filesystem, no
        // network, no process. `typebox/value`'s `Check` reaches it on every
        // call, so a capability here would be a prompt on every validation.
        "schema.validate" =>
            None,
        // Parsing a certificate the caller handed over: no file, no network,
        // no process.
        "crypto.x509" =>
            None,
        // Naming the suites this build can negotiate: no socket, no
        // certificate, no peer.
        "tls.ciphers" =>
            None,
        // Opening a session is egress, exactly as `net.connect` is; the four
        // stream ops only touch a session that was already admitted.
        "http2.request" =>
            Some(Capability::Http),
        "http2.write" | "http2.end" | "http2.reset" | "http2.close" =>
            None,
        // SQLite opens the caller's own database file, and `open` may create
        // it. The gate is `FsWrite` rather than `FsRead` because that is the
        // stricter of the two the `fs` family already splits between, and an
        // op that can write must not be admitted by a read grant: a handle
        // is a file handle with a query language, and the query language can
        // `DELETE`.
        "sqlite.open" | "sqlite.exec" | "sqlite.prepare" | "sqlite.query" | "sqlite.close" => {
            Some(Capability::FsWrite)
        }
        "zlib.brotliCompress" | "zlib.brotliDecompress" =>
            None,
        "zlib.zstdCompress" | "zlib.zstdDecompress" | "zlib.deflate" | "zlib.inflate"
        | "zlib.deflateRaw" | "zlib.inflateRaw" | "zlib.gzip" | "zlib.gunzip"
        | "zlib.crc32" | "zlib.params" => None,
        // Segmentation of a string the caller supplied. Pure in the input,
        // and the boundaries it returns reveal nothing about the host.
        "intl.segment" => None,
        // CLDR plural selection over a number the caller supplied. Same
        // shape as segmentation: a pure function of its arguments, with no
        // capability to withhold and nothing about the host to leak.
        "intl.plural" => None,
        // CLDR number formatting over a number the caller supplied. The same
        // shape again: a pure function of the locale, the options and the
        // value, with no capability to withhold.
        "intl.number" | "intl.number.resolve" => None,
        // UTS #35 canonicalization and the `Intl.Locale` getters. The same
        // pure-function shape: a language tag in, canonical strings out, with
        // nothing about the host in either direction.
        "intl.locale" => None,
        // CLDR list formatting over strings the caller supplied. Same shape
        // again — locale, options and items in, a string and its parts out.
        "intl.list" => None,
        // `node:path` maths over the caller's own arguments. Nothing here
        // touches the filesystem: `resolve` reads the working directory,
        // which the extension already has as `ToolContext.cwd`, and every
        // other op is a string function.
        "path.join" | "path.normalize" | "path.resolve" | "path.dirname" | "path.basename"
        | "path.extname" | "path.isAbsolute" | "path.relative" | "path.parse"
        | "path.format" => None,
        // The Windows half of the same module. `toNamespacedPath` reads
        // the working directory for the same reason `resolve` does, and
        // it is the extension's own directory.
        "path.win32.join" | "path.win32.normalize" | "path.win32.resolve"
        | "path.win32.dirname" | "path.win32.basename" | "path.win32.extname"
        | "path.win32.isAbsolute" | "path.win32.relative" | "path.win32.parse"
        | "path.win32.format" | "path.win32.toNamespacedPath" => None,
        // `node:url` is string maths over the caller's own arguments too:
        // `fileURLToPath` needs nothing from the host, and
        // `pathToFileURL` reads `node:path`'s resolver, which is already
        // `Capability::Fs`-free.
        "url.fileURLToPath" | "url.pathToFileURL" => None,
        // The WHATWG `URL` half is the same argument: a URL is parsed,
        // re-serialised or form-encoded entirely from strings the extension
        // itself wrote, and the state never leaves the runtime. Nothing here
        // reads a file, resolves a name or opens a socket.
        "url.whatwg.parse" | "url.whatwg.set" | "url.whatwg.paramsParse"
        | "url.whatwg.paramsSerialize" => None,
        // The `node:constants` table is data the host owns, not a way to
        // reach anything: reading it reveals no more than the constants
        // themselves.
        "constants.table" => None,
        // `node:net` is string maths over the caller's own arguments
        // too: an address is parsed and compared, a prefix is
        // contained in. Nothing here opens a socket — `createConnection`
        // and `connect` are deliberate gaps — and an address an
        // extension holds is one it was given.
        "net.isIP" | "net.addRule" | "net.check" | "net.rulesText" | "net.fromJSON" => None,
        // `node:string_decoder` is a text transform over the caller's own
        // bytes: a hold-back rule, the encodings, and an encoding table. It
        // reads no file, spawns nothing and learns nothing about the host,
        // and the bytes it decodes are the bytes the extension already has.
        "string_decoder.encodings" | "string_decoder.write" | "string_decoder.end"
        | "string_decoder.reset" => None,
        // `node:util`'s two ops are pure functions of the caller's own data:
        // a regex over a string the extension handed in, and a static table.
        // Neither reads a file, spawns anything, or reveals host state, so
        // there is no capability to withhold.
        //
        // `util.signalExitCode`, `util.errnoException`,
        // `util.hostPortException` and the three `util.mime*` ops are in the
        // same class: a table lookup or a string scan over the caller's own
        // arguments. None of them reads a file, spawns anything, or reveals
        // anything about the host, so there is no capability to withhold.
        "util.stripVT" | "util.params" | "util.signalExitCode" | "util.errnoException"
        | "util.hostPortException" | "util.mimeParse" | "util.mimeToken"
        | "util.mimeParams" | "util.mimeQuoted" | "util.mimeEncode" | "util.mimeUnescape"
        | "util.asciiLower" => None,
        // `assert.errDiff` is a pure string function and there is nothing
        // behind it to withhold: it is handed two already-rendered values and
        // returns the text of a diff. It reads no file, opens no socket,
        // spawns nothing and learns nothing about the host — the arguments
        // are the assertion's own values, which the caller already has. Gating
        // it would charge an extension its risk budget for computing an
        // error message about its own data.
        "assert.errDiff" => None,
        // `node:buffer` is the same kind of op with nothing behind it: a
        // codec, a byte order, a search, and two validity predicates, all
        // pure functions of bytes the extension already holds. There is
        // nothing here to withhold, so every arm is unmapped.
        "buffer.params" | "buffer.encode" | "buffer.decode" | "buffer.byteLength"
        | "buffer.compare" | "buffer.indexOf" | "buffer.isAscii" | "buffer.isUtf8" => None,
        // Drops a handle once the child has already been reaped. Whatever
        // it could have done, `spawn` already did, under `Exec`.
        "child_process.reap" => None,
        // Feeding bytes to / closing the pipe of a child `spawn` already
        // started under `Exec`; they add no capability of their own.
        "child_process.stdinWrite" | "child_process.stdinEnd" => None,

        // An op nobody claims. Refusing is what makes the table total in
        // any way that matters: a new op added to `node_call` and
        // forgotten here would otherwise be reachable by every extension
        // under every policy, silently. `node_call` and
        // `child_process_call` already answer an unknown op with
        // `ERR_UNSUPPORTED_OPERATION`, so reaching this arm means the
        // dispatchers and this table have drifted apart — a build-time
        // bug worth surfacing under its own code rather than letting it
        // read as "no capability applies".
        _ => {
            return Err(NodeError::new(
                "ERR_PI_OP_NOT_DECLARED",
                format!(
                    "host op '{op}' has no entry in op_capability, so it cannot be \
                     gated; refusing it until it is declared. This is a host bug, \
                     not a policy decision."
                ),
            ))
        }
    })
}

/// Ask the compiled policy whether the calling extension may perform
/// `cap`. Returns `None` to proceed, or a [`NodeError`] describing the
/// denial.
///
/// `Prompt` degrades to `Deny`: every hostcall here is synchronous or
/// awaited with no way to surface a confirmation prompt, so honouring
/// it would leave the extension waiting rather than refused.
fn check_capability(
    policy: &PolicySnapshot,
    rollout: &crate::policy_rollout::PolicyRollout,
    cap: Capability,
    actor: Option<&str>,
) -> Option<NodeError> {
    let entry = policy.lookup(cap, actor);
    // The rollout sees every decision, including the allowed ones — that
    // is what makes the observed baseline a measurement rather than a
    // list of the things that were already broken. It returns `Some`
    // only when the stage says this call must actually be refused.
    let detail = rollout.admit(cap, actor, entry)?;
    let code = if entry.decision() == PolicyDecision::Prompt {
        "EPROMPT"
    } else {
        "EACCES"
    };
    Some(NodeError::new(code, detail))
}

/// The binary payload a `host_node_call` invocation carried next to its
/// JSON arguments.
///
/// The bridge takes the payload as a third argument — a real `Uint8Array`,
/// borrowed in place — so the byte-oriented ops (`string_decoder` today,
/// `buffer` / `zlib` / `fs` as they move) read the caller's storage
/// directly instead of receiving a re-encoded copy of it. An empty payload
/// and an absent one are deliberately *not* the same thing: [`Self::bytes`]
/// answers `None` only when the caller sent nothing, so an op that needs
/// bytes cannot silently run against an empty slice.
///
/// The `storage` half is the same bytes in the other direction, and it
/// exists because `fs.readSync` / `fs.read` have to write *into* the
/// caller's `Buffer` rather than read a copy out of it. Which one an op
/// gets is decided by the op name at the import boundary — see
/// [`crate::fs_descriptors::fills_payload`] — so a given call fills exactly
/// one of the two and the other stays `None`.
#[derive(Debug)]
pub(crate) struct NodePayload<'a> {
    bytes: Option<&'a [u8]>,
    storage: Option<&'a mut [u8]>,
}

impl<'a> NodePayload<'a> {
    /// The payload in whichever direction `op` needs it.
    ///
    /// The direction is a property of the op, not of the call site, so
    /// this is where the two are reconciled: a `None` / `Some` pair that
    /// does not match what the op asked for becomes a `Payload` refusal
    /// rather than an empty read or a silent no-op write.
    pub(crate) fn for_descriptor(
        &mut self,
        op: &str,
    ) -> crate::fs_descriptors::DescriptorPayload<'_> {
        if crate::fs_descriptors::fills_payload(op) {
            match self.storage.take() {
                Some(storage) => crate::fs_descriptors::DescriptorPayload::Storage(storage),
                None => crate::fs_descriptors::DescriptorPayload::None,
            }
        } else {
            match self.bytes {
                Some(bytes) => crate::fs_descriptors::DescriptorPayload::Source(bytes),
                None => crate::fs_descriptors::DescriptorPayload::None,
            }
        }
    }

    /// The payload, or a named failure when the caller sent none.
    ///
    /// An op that reads bytes asks for them this way rather than through
    /// [`Self::bytes`], so a script that forgets the third argument gets an
    /// `ERR_INVALID_ARG_TYPE` instead of an empty result that looks like a
    /// legitimately empty buffer.
    pub(crate) fn require(&self, op: &str) -> Result<&'a [u8], NodeError> {
        self.bytes.ok_or_else(|| {
            NodeError::invalid(format!("`{op}` requires a Uint8Array payload argument"))
        })
    }
}

/// Everything [`host_node_call_dispatch`] needs from the host, borrowed.
///
/// The dispatcher used to take these as eleven positional parameters, which
/// made the call site a wall of clones with no way to see which of them any
/// given gate actually reads. Bundling them names the dependency set once:
/// adding a host service to the op table is a field here rather than another
/// argument threaded through the `Func` closure.
///
/// Every field is a borrow. The bundle is built per call inside the closure
/// that owns the clones, so it costs nothing and outlives nothing.
struct NodeCallDeps<'a> {
    /// Live child handles; only `child_process.*` and `process.kill` read it.
    bridge: &'a ChildBridge,
    /// Capability snapshot the op is checked against.
    policy: &'a PolicySnapshot,
    /// Filesystem connector behind the `fs.*` ops.
    fs: &'a FsConnector,
    /// Per-extension path scopes; empty means "no extension scoping".
    extension_fs_roots: &'a HashMap<String, Vec<PathBuf>>,
    /// Runtime-risk admission: `Some(reason)` refuses the call outright.
    admit: &'a dyn Fn(Option<&str>) -> Option<String>,
    /// Staged policy rollout, consulted after the capability check.
    rollout: &'a crate::policy_rollout::PolicyRollout,
    /// Extension the call is attributed to, for policy and audit records.
    actor: Option<&'a str>,
    /// Facts the `node:*` families report in their envelopes.
    facts: &'a RuntimeFacts,
    /// `performance`'s clock and User Timing buffer. Borrowed rather than
    /// owned so the state stays in one place — [`Inner::performance`] —
    /// and the table below cannot grow a second clock.
    performance: &'a crate::web_platform::PerformanceState,
    /// The `Blob` / `File` byte store. Borrowed for the same reason as
    /// `performance` above: one owner, so the op table cannot grow a
    /// second store that outlives the runtime it belongs to.
    binary: &'a crate::web_binary::BinaryStore,
    /// Web Streams handles. Borrowed for the same reason as `binary`
    /// above: the store is the capability, and the op table must not be
    /// able to reach past it.
    streams: &'a crate::web_streams::StreamStore,
    /// The `node:sqlite` connection and statement tables. Borrowed for the
    /// same reason as `binary` above: one owner, so the op table cannot grow
    /// a second database registry that outlives its runtime.
    sqlite: &'a crate::sqlite::DatabaseRegistry,
    /// The `node:http2` session table. Borrowed like the rest.
    http2: &'a crate::http2_client::H2Registry,
    /// Live `WebSocket` connections, for the `webSocket.*` ops.
    sockets: &'a crate::web_socket::SocketStore,
    /// The `WebAssembly` engine, for the `wasm.*` ops. Borrowed for the
    /// same reason as `binary` above: the handle *is* the capability, and
    /// the op table must not be able to reach a second engine.
    wasm: &'a crate::webassembly::WasmHandle,
    /// Live `fs.watch` watchers, for the `fs.watch.*` ops.
    watches: &'a crate::fs_watch::WatchStore,
    /// Live `node:fs` descriptors, for the `fs.open` / `fs.close` family.
    /// Borrowed for the same reason as `watches` above: one owner, so the
    /// op table cannot grow a second table whose `File`s outlive it.
    descriptors: &'a crate::fs_descriptors::DescriptorStore,
    /// Live `node:fs` directory handles, for the `fs.opendir` family.
    /// Borrowed for the same reason as `descriptors` above.
    directories: &'a crate::fs_dir::DirStore,
    /// The session's working directory, for anchoring relative `fs.*`
    /// paths.
    ///
    /// This is the same string `process.cwd()` and `path.resolve` report
    /// to the extension (`ToolContext::cwd`, published as `_pi_cwd`), and
    /// it is a field rather than a fresh `current_dir()` call for two
    /// reasons. One is agreement: a relative path must name the file
    /// `path.resolve` says it names, not whatever directory the host
    /// process happens to be in. The other is that the ownership
    /// pre-check and the connector call have to agree with each other,
    /// and they are checked in two different places.
    cwd: &'a std::path::Path,
}

/// Run one `webBinary.*` op and fold it into the same envelope every other
/// op answers with.
///
/// No gate runs, and that is the whole argument rather than an omission.
/// Every op here is arithmetic over bytes the extension itself just handed
/// the host: concatenate them, normalise a media type, copy a range. There
/// is nothing to withhold, because none of it can read, write, spawn or
/// signal anything — the same reasoning that leaves `performance.*` and
/// `intl.segment` ungated. `op_capability` returns `None` for the whole
/// `webBinary.` prefix so that the exemption is recorded in the table
/// rather than left to be read as an oversight.
fn web_binary_call(
    op: &str,
    args: &serde_json::Value,
    store: &crate::web_binary::BinaryStore,
) -> Result<serde_json::Value, NodeError> {
    crate::web_binary::binary_call(op, args, store).map_err(|error| {
        // The module answers a throwable as JSON because it has no error
        // type to hand back across the boundary; here it becomes the
        // `NodeError` the envelope is built from. A `Blob` refusal is a
        // named `TypeError` on node, so the name travels in its own
        // field for the same reason `performance.measure`'s does.
        let message = error
            .get("message")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("blob call failed")
            .to_string();
        let mut err = NodeError::new("ERR_PI_BINARY", message);
        err.js_error_name = throwable_name(error.get("name").and_then(serde_json::Value::as_str));
        err
    })
}

/// Run one `webStream.*` op and fold it into the same envelope every other
/// op answers with.
///
/// No gate runs, for the reason the dispatch arm above records: a stream
/// op only ever moves values the calling extension already holds between
/// queues it already owns. `op_capability` returns `None` for the whole
/// `webStream.` prefix so the exemption is *in* the table rather than
/// left to be inferred from this comment.
///
/// The refusal mapping is [`crate::web_binary::binary_call`]'s, unchanged
/// and for the same reason: the module reports a throwable as JSON
/// because it has no error type to hand across the boundary, and the name
/// has to survive as its own field so a `TypeError` stays a `TypeError`
/// and a `RangeError` stays a `RangeError`.
fn web_stream_call(
    op: &str,
    args: &serde_json::Value,
    store: &crate::web_streams::StreamStore,
) -> Result<serde_json::Value, NodeError> {
    crate::web_streams::stream_call(op, args, store).map_err(|error| {
        let message = error
            .get("message")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("stream call failed")
            .to_string();
        let mut err = NodeError::new("ERR_PI_STREAM", message);
        err.js_error_name = throwable_name(error.get("name").and_then(serde_json::Value::as_str));
        err
    })
}

/// Run one `webSocket.*` op and fold it into the same envelope every
/// other op answers with.
///
/// The one gate is the whole `webSocket.` prefix, mapped to
/// [`Capability::Http`] in `op_capability`: opening a socket is network
/// egress, exactly as `fetch` is, so a policy that denies `http` has to
/// refuse it or `deny_caps: [http]` would be a egress lockdown with a
/// hole in it. The `release` op is under the same prefix and therefore
/// also gated — closing a connection the extension already owns needs
/// the same permission that opened it, and the cost of that choice is
/// zero because a host that refused `open` has no socket to release.
fn fs_watch_call(
    op: &str,
    args: &serde_json::Value,
    store: &crate::fs_watch::WatchStore,
    cwd: &std::path::Path,
) -> Result<serde_json::Value, NodeError> {
    if op == "fs.watch" {
        // The open arm is here rather than in `crate::fs_watch` because
        // it is the one op of the three with a `path`, and decoding a
        // `file://` URL into a path is what `node_arg_path` is for. Doing
        // it here also means the path the scope check saw
        // (`check_extension_fs_ownership` calls the same helper) is the
        // path the watcher is opened on.
        let path = crate::fs_paths::node_arg_path(cwd, args, "path")?;
        let recursive = args
            .get("recursive")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        return crate::fs_watch::open(store, &path, recursive)
            .map(|handle| serde_json::json!({ "handle": handle }))
            .map_err(|error| fs_watch_failure(&error));
    }
    crate::fs_watch::watch_call(op, args, store).map_err(|error| fs_watch_failure(&error))
}

/// `openSync`'s bad-`flags` refusal, in node's words.
///
/// `ERR_INVALID_ARG_VALUE` is a `TypeError` on node, and an extension
/// catching it by constructor would see `Error` here. `throwable_name`
/// only maps names that arrived *from* JavaScript, so a host-raised error
/// has to set the field itself.
fn invalid_flags_error(args: &serde_json::Value) -> NodeError {
    let received = match args.get("flags") {
        None => "undefined".to_string(),
        Some(value) => value.to_string(),
    };
    let mut err = NodeError::new(
        "ERR_INVALID_ARG_VALUE",
        format!(
            "The argument 'flags' is invalid. Received '{received}', Expected one of: \
             'r', 'rs', 'r+', 'rs+', 'sr+', 'w', 'wx', 'w+', 'wx+', 'a', 'ax', 'a+', \
             'ax+', 'as', 'as+'"
        ),
    );
    err.js_error_name = Some("TypeError");
    err
}

/// The reason half of node's `{CODE}: {reason}, {syscall}` errno message.
///
/// `std`'s `io::Error` renders an OS failure as `strerror` plus an
/// ` (os error 9)` suffix, and `strerror` capitalises: `Bad file
/// descriptor`. Node's own table is lower-case and carries no number, so
/// `EBADF: Bad file descriptor (os error 9), write` and
/// `EBADF: bad file descriptor, write` are the same failure in two
/// spellings, and an extension that matches on the message — or a
/// differential gate that records it — sees the difference.
///
/// The rewrite is applied **only** to a real OS error. An `io::Error`
/// `std` built itself has no `strerror` behind it, its `Display` is
/// something this host wrote, and lower-casing the first letter of one of
//  those would be inventing a sentence rather than normalising one.
fn node_io_reason(err: &std::io::Error) -> String {
    let text = err.to_string();
    if err.raw_os_error().is_none() {
        return text;
    }
    let trimmed = match text.rfind(" (os error ") {
        Some(index) if text.ends_with(')') => &text[..index],
        _ => text.as_str(),
    };
    let mut chars = trimmed.chars();
    match chars.next() {
        Some(first) => first.to_lowercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

/// The syscall node names in an errno message for one of this host's
/// descriptor ops.
///
/// Node's messages come from libuv, and libuv names the C function rather
/// than the JavaScript method: `fs.writeSync(fd, ...)` on a read-only
/// descriptor reports syscall `write`, not `writeSync`, and `fs.readSync`
/// reports `read`. So the op name loses its `fs.` prefix *and* a trailing
/// `Sync` — the two spellings are one syscall, and a gate that recorded
/// `writeSync` where node says `write` would be failing on our own
/// bookkeeping.
fn descriptor_syscall(op: &str) -> &str {
    op.trim_start_matches("fs.")
        .strip_suffix("Sync")
        .unwrap_or_else(|| op.trim_start_matches("fs."))
}

/// A `node:fs` directory refusal as the node error it is.
///
/// Two shapes, and which one applies is decided by whether the path
/// reached the filesystem at all:
///
/// * a **connector** refusal reuses [`fs_error`], so a scope denial reads
///   the same whether it came from `fs.readFile` or `fs.opendirSync` —
///   an extension author should not have to learn two spellings of "the
///   sandbox said no", and this one names the path because the path is
///   what was refused;
/// * an **errno** from the open itself carries no path at all. Node prints
///   `ENOTDIR: not a directory, opendir` — measured, not assumed: the
///   `opendir` refusals in `libuv` name the syscall and stop, while
///   `scandir`'s (which is what `readdirSync` reaches) name the path. The
///   difference is a libuv detail, and a host that appended a path to an
///   `opendir` message would be disagreeing with node in a way no caller
///   could act on.
fn fs_dir_failure(error: crate::fs_dir::DirError, spelled: &std::path::Path) -> NodeError {
    use crate::fs_dir::DirError;
    match error {
        DirError::Connector(inner) => fs_error(inner, "opendir", &spelled.to_string_lossy()),
        DirError::Io(inner) => {
            let code = errno_code(&inner);
            let mut err = NodeError::new(
                &code,
                format!("{code}: {}, opendir", node_io_reason(&inner)),
            );
            err.syscall = Some("opendir".to_string());
            err
        }
        // The fragment catches this itself for every path a caller can
        // reach, because node's `Dir` tracks its own closed flag in
        // JavaScript. Reaching the host arm means a number that was never
        // issued, and node has no message for one — so it gets the message
        // node prints for a handle it *did* issue, which is the only thing
        // a caller reading the `code` can do anything with.
        DirError::Closed => {
            let mut err = NodeError::new("ERR_DIR_CLOSED", "Directory handle was closed");
            err.js_error_name = Some("Error");
            err
        }
    }
}

/// A descriptor refusal as the node error it is.
///
/// The connector rejection reuses [`fs_error`] so a scope denial reads the
/// same whether it came from `fs.readFile` or `fs.openSync` — an extension
/// author should not have to learn two spellings of "the sandbox said no".
/// The two cases with no `fs_error` arm are spelled out here because node
/// has a precise message for each and a generic one would lose it: a bad
/// descriptor is `EBADF` naming the syscall, and a flag string node does
/// not accept is an `ERR_INVALID_ARG_VALUE` that lists the set.
fn fs_descriptor_failure(
    error: crate::fs_descriptors::DescriptorError,
    op: &str,
    args: &serde_json::Value,
    path: Option<&std::path::Path>,
) -> NodeError {
    use crate::fs_descriptors::DescriptorError;
    let syscall = descriptor_syscall(op);
    // The caller's spelling, not the raw argument string: the two differ
    // for a `file:` URL, where node names the decoded path in `err.path`
    // and this used to name the href. `None` for the handle-only ops,
    // which carry no path at all.
    let path = path
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_default();
    match error {
        DescriptorError::Connector(inner) => fs_error(inner, syscall, &path),
        // A descriptor op has no path, and node's message for one has
        // none either: `EBADF: bad file descriptor, write`. `NodeError::io`
        // renders `{code}: {err}, {syscall} '{path}'`, so handing it an
        // empty path would append `''` and make the string differ from
        // node's for no reason. The same rule the `BadFd` arm below
        // follows, for the same reason.
        DescriptorError::Io(inner) if path.is_empty() => {
            let code = errno_code(&inner);
            let mut err = NodeError::new(
                &code,
                format!("{code}: {}, {syscall}", node_io_reason(&inner)),
            );
            err.syscall = Some(syscall.to_string());
            err
        }
        DescriptorError::Io(inner) => NodeError::io(inner, syscall, &path),
        // Node renders a bad descriptor without a path, because there is
        // no path involved: `EBADF: bad file descriptor, close`. Passing
        // an empty one would render a trailing `''`, which is a different
        // string and would fail a differential gate for no reason.
        DescriptorError::BadFd => {
            let mut err = NodeError::new("EBADF", format!("EBADF: bad file descriptor, {syscall}"));
            err.syscall = Some(syscall.to_string());
            err
        }
        // The gate can reach this one too, and both call sites render it
        // through the same builder.
        DescriptorError::InvalidFlags(_) if op == "fs.open" => invalid_flags_error(args),
        DescriptorError::InvalidLength => {
            let mut err = NodeError::new(
                "ERR_OUT_OF_RANGE",
                "The value of \"length\" is out of range. It must be a non-negative integer.",
            );
            err.syscall = Some(syscall.to_string());
            err.js_error_name = Some("RangeError");
            err
        }
        // The window is the one `fs.*` refusal whose message names a
        // number the caller supplied *and* a number node derived, so both
        // are carried on the variant. `available` is negative in exactly
        // the case that throws — node prints `buffer.length - offset`
        // verbatim, and `must be <= -4` is what an extension sees.
        DescriptorError::Window { available, length } => {
            let mut err = NodeError::new(
                "ERR_OUT_OF_RANGE",
                format!(
                    "The value of \"length\" is out of range. It must be <= {available}. Received {length}"
                ),
            );
            err.syscall = Some(syscall.to_string());
            err.js_error_name = Some("RangeError");
            err
        }
        // `FileHandle.utimes` takes two timestamps and node has no
        // half-specified form, so a missing one is a caller mistake with a
        // node answer: an `ERR_INVALID_ARG_TYPE` naming the argument. The
        // fragment normally catches it first — it is the side that can tell
        // `undefined` from `0` — and this arm is what a forged call gets.
        DescriptorError::InvalidTimestamps => {
            let mut err = NodeError::new(
                "ERR_INVALID_ARG_TYPE",
                "The \"atime\" argument must be a number or a Date. Received undefined",
            );
            err.syscall = Some(syscall.to_string());
            err.js_error_name = Some("TypeError");
            err
        }
        // A missing or wrongly-directed payload is the shim's mistake, not
        // the extension's, and node's own wording for "you gave me
        // something that is not a buffer" is the closest true statement
        // available — so it borrows that code and constructor.
        DescriptorError::Payload(op) => {
            let mut err = NodeError::invalid(format!(
                "The \"buffer\" argument must be an instance of Buffer, TypedArray, or DataView. \
                 (pi-extensions: `{op}` received no buffer payload)"
            ));
            err.syscall = Some(syscall.to_string());
            err.js_error_name = Some("TypeError");
            err
        }
        DescriptorError::InvalidFlags(op) => NodeError::new(
            "ERR_PI_OP_NOT_DECLARED",
            format!("pi-extensions: undeclared fs descriptor op {op}"),
        ),
    }
}

/// A `fs.watch` refusal as the node error it is.
///
/// The refusal travels as a JSON envelope rather than a Rust error type
/// for the same reason `webSocket`'s does: `fs.watch`'s failures *are*
/// node errno errors (`ENOENT` for a missing path, `ENOSPC` for the
/// watcher limit), and the `code` / `syscall` / `path` triple is what an
/// extension matches on — so all three travel, not just the message.
fn fs_watch_failure(error: &serde_json::Value) -> NodeError {
    let message = error
        .get("message")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("fs.watch call failed")
        .to_string();
    let code = error
        .get("code")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("EIO");
    let mut err = NodeError::new(code, message);
    err.syscall = error
        .get("syscall")
        .and_then(serde_json::Value::as_str)
        .map(str::to_string);
    err.path = error
        .get("path")
        .and_then(serde_json::Value::as_str)
        .map(str::to_string);
    err
}

/// Dispatch a `wasm.*` op and turn the module's structured failure into the
/// `NodeError` the envelope is built from.
///
/// The `js_error_name` is the load-bearing part: the prelude throws
/// `WebAssembly.CompileError` / `LinkError` / `RuntimeError` /
/// `TypeError` / `RangeError` based on it, and a consumer that writes
/// `catch (e) { if (e instanceof WebAssembly.LinkError) ... }` gets the
/// wrong branch for anything else.
fn wasm_call(
    op: &str,
    args: &serde_json::Value,
    handle: &crate::webassembly::WasmHandle,
) -> Result<serde_json::Value, NodeError> {
    crate::webassembly::wasm_call(handle, op, args).map_err(|error| {
        let mut err = NodeError::new("ERR_PI_WEBASSEMBLY", &error.message);
        err.js_error_name = throwable_name(Some(error.kind));
        err
    })
}

/// Serialise one `host_sdk_agent_*` answer.
///
/// Two shapes, and the shim relies on them not overlapping: a success is the
/// value the bridge produced (a `{handle}`, a `{run}`, a `{kind}` step, a
/// state snapshot), a failure is `{"ok": false, "error": …}`. A step never
/// carries `ok`, and a handle never carries `kind`, so one property read
/// tells the shim which it has.
fn sdk_agent_envelope(answer: Result<serde_json::Value, String>) -> String {
    match answer {
        Ok(value) => serde_json::to_string(&value).unwrap_or_else(|_| "{}".to_string()),
        Err(message) => {
            serde_json::to_string(&serde_json::json!({ "ok": false, "error": message }))
                .unwrap_or_else(|_| "{\"ok\":false}".to_string())
        }
    }
}

/// One integer field out of a JSON argument object.
///
/// `0` for a malformed or absent field, which every caller then rejects with
/// its own error: the handle and run spaces both start at 1, so `0` is
/// never a live one and a bad argument can never address someone else's
/// agent.
fn agent_number(raw: &str, key: &str) -> u64 {
    serde_json::from_str::<serde_json::Value>(raw)
        .ok()
        .and_then(|value| value.get(key).and_then(serde_json::Value::as_u64))
        .unwrap_or(0)
}

fn web_socket_call(
    op: &str,
    args: &serde_json::Value,
    store: &crate::web_socket::SocketStore,
) -> Result<serde_json::Value, NodeError> {
    crate::web_socket::socket_call(op, args, store).map_err(|error| {
        // The module answers a throwable as JSON because it has no error
        // type to hand back across the boundary; here it becomes the
        // `NodeError` the envelope is built from. A `WebSocket` refusal
        // is a `DOMException` whose `name` *and* legacy numeric `code`
        // are both observable, so both travel.
        let message = error
            .get("message")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("websocket call failed")
            .to_string();
        let mut err = NodeError::new("ERR_PI_WEBSOCKET", &message);
        err.js_error_name = throwable_name(error.get("name").and_then(serde_json::Value::as_str));
        if let Some(code) = error.get("code").and_then(serde_json::Value::as_u64) {
            err.dom_code = code as u32;
        }
        err
    })
}

/// Run one `performance.*` / `navigator.*` op and fold it into the same
/// envelope every other op answers with.
///
/// The one gate here is `navigator.facts`, and it is split rather than
/// blanket-applied for a reason the corpus makes concrete: of the 48
/// `navigator` property reads in the installed npm corpus, 37 are
/// `userAgent` and exactly 1 is `hardwareConcurrency`. Gating the whole
/// object would throw on the 37 to withhold the 1, and an extension whose
/// only mistake was not declaring `env` would fail to load rather than
/// lose a field it probably never reads.
///
/// So the client-identity strings are ungated — they name this runtime and
/// disclose nothing about the machine, the same treatment
/// `http.constants` gets — and the one machine fact is its own op behind
/// [`Capability::Env`], for the same reason `os.hostname` is.
fn web_platform_call(
    op: &str,
    args: &serde_json::Value,
    performance: &crate::web_platform::PerformanceState,
    actor: Option<&str>,
    policy: &PolicySnapshot,
    rollout: &crate::policy_rollout::PolicyRollout,
) -> Result<serde_json::Value, NodeError> {
    if op == "navigator.hardwareConcurrency" {
        if let Some(err) = check_capability(policy, rollout, Capability::Env, actor) {
            return Err(err);
        }
        // `num_cpus` is a unix-only dependency (see Cargo.toml); Windows
        // answers the same question — how many cores may this process use —
        // from the standard library.
        #[cfg(unix)]
        let cores = num_cpus::get();
        #[cfg(not(unix))]
        let cores = std::thread::available_parallelism()
            .map(|count| count.get())
            .unwrap_or(1);
        return Ok(serde_json::json!(cores));
    }
    if op == "navigator.facts" {
        return Ok(crate::web_platform::navigator_facts());
    }
    crate::web_platform::performance_call(op, args, performance).map_err(|error| {
        // The module answers a throwable as JSON because it has no error
        // type to hand back across the boundary; here it becomes the
        // `NodeError` the envelope is built from, so the prelude's throw
        // carries the same `name` the module recorded.
        let code = error
            .get("code")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("ERR_PI_PERFORMANCE")
            .to_string();
        let message = error
            .get("message")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("performance call failed")
            .to_string();
        let mut err = NodeError::new(&code, &message);
        // `SyntaxError` and `TypeError` are distinguished by `name`, not
        // `code`, on node. The prelude reads this field to pick the
        // constructor, so the distinction has to survive the JSON trip.
        // A *numeric* `code` in the module's envelope is what makes this a
        // `DOMException` rather than a named `Error`.
        // `performance.mark()` with no name is the case that is not one,
        // and it answers with a string code instead.
        err.js_error_name = throwable_name(error.get("name").and_then(serde_json::Value::as_str));
        if let Some(code) = error.get("code").and_then(serde_json::Value::as_u64) {
            err.dom_code = code as u32;
        }
        err
    })
}

/// Decode the `args_json` payload, run the requested op and encode the
/// result envelope. Never panics: malformed JSON is reported as
/// `EINVAL` so a bad shim call surfaces as a normal JS error instead of
/// taking the host down.
///
/// `child_process.*` ops carry live handles and so need the bridge; every
/// other `node:*` op goes to the stateless [`node_call`] table.
fn host_node_call_dispatch(
    deps: &NodeCallDeps<'_>,
    op: &str,
    args_json: &str,
    payload: &mut NodePayload<'_>,
) -> String {
    let NodeCallDeps {
        bridge,
        policy,
        fs,
        extension_fs_roots,
        admit,
        rollout,
        actor,
        facts,
        performance,
        binary,
        sqlite,
        http2,
        streams,
        sockets,
        wasm,
        watches,
        descriptors,
        directories,
        cwd,
    } = *deps;
    // Parsed before the gates rather than after them because
    // `op_capability` now takes the args: `fs.open`'s axis is decided by
    // its flag string, and a gate that cannot see the arguments would
    // have to guess. Parsing JSON has no side effect, so hoisting it
    // changes nothing about the order the *gates* run in — the property
    // the next comment is about.
    let args: serde_json::Value =
        serde_json::from_str(args_json).unwrap_or(serde_json::Value::Null);
    // Policy first, then the risk layer and the kill switch. Both gates
    // are about whether this call may happen at all; running them before
    // `op_capability` would charge a request that was going to be
    // refused on capability grounds to the extension's risk budget.
    if let Some(reason) = admit(actor) {
        return serde_json::json!({
            "ok": false,
            "code": "EACCES",
            "message": reason,
            "syscall": op.trim_start_matches("fs."),
            "path": serde_json::Value::Null,
        })
        .to_string();
    }
    match op_capability(op, &args) {
        Ok(Some(cap)) => {
            if let Some(err) = check_capability(policy, rollout, cap, actor) {
                return serde_json::json!({
                    "ok": false,
                    "code": err.code,
                    "message": err.message,
                    "syscall": err.syscall,
                    "path": err.path,
                    "name": err.js_error_name,
                    "domCode": (err.dom_code != 0).then_some(err.dom_code),
                })
                .to_string();
            }
        }
        // An op with no declared capability is ungated, and the comment
        // on the arm says which ops those are and why.
        Ok(None) => {}
        Err(err) => {
            return serde_json::json!({
                "ok": false,
                "code": err.code,
                "message": err.message,
                "syscall": err.syscall,
                "path": err.path,
                "name": err.js_error_name,
                "domCode": (err.dom_code != 0).then_some(err.dom_code),
            })
            .to_string();
        }
    }
    if !extension_fs_roots.is_empty() {
        if let Some(err) = check_extension_fs_ownership(op, &args, extension_fs_roots, actor, cwd) {
            return serde_json::json!({
                "ok": false,
                "code": err.code,
                "message": err.message,
                "syscall": err.syscall,
                "path": err.path,
                "name": err.js_error_name,
                "domCode": (err.dom_code != 0).then_some(err.dom_code),
            })
            .to_string();
        }
    }
    let result = if op.starts_with("child_process.") {
        child_process_call(op, &args, bridge, actor)
    } else if op == "process.kill" {
        process_kill_call(&args, bridge, actor)
    } else if op == "intl.plural" {
        // Same two skipped gates as `intl.segment`, for the same reasons;
        // see the arm below.
        intl_plural_call(&args)
    } else if op == "intl.number" {
        // And again for number formatting: a pure function of the locale,
        // the resolved options and the value. It reads no host state at all,
        // so there is nothing for `check_capability` to withhold.
        intl_number_call(&args)
    } else if op == "intl.number.resolve" {
        // The constructor's half of the same op: two CLDR answers, no value
        // to format. Same two skipped gates, same reasons.
        intl_number_resolve_call(&args)
    } else if op == "intl.locale" {
        // Language-tag canonicalization and the `Intl.Locale` getters. Same
        // two skipped gates: a tag in, canonical strings out, and no host
        // state on either side of the call.
        intl_locale_call(&args)
    } else if op == "intl.list" {
        // List formatting. The same shape once more — locale, options and
        // items in; a string and its annotated parts out.
        intl_list_call(&args)
    } else if op.starts_with("webBinary.") {
        web_binary_call(op, &args, binary)
    } else if op.starts_with("webStream.") {
        // No gate, for the reason `webBinary.` above gives and with the
        // same prefix-matching discipline: a stream op moves chunks the
        // extension itself is holding between queues it itself owns. It
        // reads no host fact, opens nothing and signals nothing, so there
        // is nothing for a capability to withhold. The handle in the
        // payload is the isolation boundary instead — a handle from
        // another host instance is simply not in this table.
        web_stream_call(op, &args, streams)
    } else if op.starts_with("webSocket.") {
        // The capability gate above maps this prefix to `Http`; skipping
        // `check_extension_fs_ownership` is safe because it early-returns
        // on any op that is not `fs.`-prefixed and no path reaches these
        // args.
        web_socket_call(op, &args, sockets)
    } else if op.starts_with("wasm.") {
        // The capability gate above maps this prefix to `Exec`, because
        // instantiating a module and calling into it is running the
        // extension's own code, which is the same act `pi.exec` gates and
        // the same blast radius. Reading the bytes out of the argument is
        // not gated: the caller already holds them, and a `validate` that
        // a policy could refuse would make the feature-detection branch in
        // `@shikijs/engine-oniguruma` answer differently under the same
        // policy, which is worse than a compile that fails.
        wasm_call(op, &args, wasm)
    } else if crate::fs_descriptors::is_descriptor_op(op) {
        // Two gates apply, and both are the `fs.` ones. The capability
        // axis above is decided per flags (`fs.open` only), and
        // `check_extension_fs_ownership` runs because the op is
        // `fs.`-prefixed, so a descriptor cannot be opened inside another
        // extension's declared root. The handle-only ops carry no path,
        // and `check_extension_fs_ownership` early-returns on those for
        // the same reason it does for `fs.watch.close`.
        //
        // `fs.open` is the only op with a path, so it is also the only
        // one that decodes one: `file://` handling belongs to
        // `node_arg_path` and must not be re-implemented for the
        // descriptor family.
        // The payload arrives in the direction `fills_payload` named, and
        // this is where that becomes the enum the descriptor table reads.
        let mut bytes = payload.for_descriptor(op);
        let outcome = if op == "fs.open" {
            match crate::fs_paths::node_arg_path(cwd, &args, "path") {
                Ok(path) => {
                    // Kept alive across the call so the refusal can name
                    // the caller's spelling; the connector still gets the
                    // anchored form through `Deref`.
                    let spelled = path.spelled().to_path_buf();
                    crate::fs_descriptors::descriptor_call(
                        op,
                        &args,
                        descriptors,
                        fs,
                        &path,
                        &mut bytes,
                    )
                    .map_err(|error| fs_descriptor_failure(error, op, &args, Some(&spelled)))
                }
                Err(error) => Err(error),
            }
        } else {
            crate::fs_descriptors::descriptor_call(
                op,
                &args,
                descriptors,
                fs,
                Path::new(""),
                &mut bytes,
            )
            .map_err(|error| fs_descriptor_failure(error, op, &args, None))
        };
        return match outcome {
            Ok(value) => serde_json::json!({ "ok": true, "value": value }).to_string(),
            Err(err) => serde_json::json!({
                "ok": false,
                "code": err.code,
                "message": err.message,
                "syscall": err.syscall,
                "path": err.path,
                "name": err.js_error_name,
                "domCode": (err.dom_code != 0).then_some(err.dom_code),
            })
            .to_string(),
        };
    } else if crate::fs_dir::is_dir_op(op) {
        // Three gates, and all three are the `fs.` ones: the capability
        // axis above maps `fs.opendir` to a read, and
        // `check_extension_fs_ownership` runs because the op is
        // `fs.`-prefixed, so a directory cannot be walked inside another
        // extension's declared root. `fs.dirread` / `fs.dirclose` carry no
        // path and the ownership check early-returns on those for the same
        // reason it does for `fs.watch.close`.
        //
        // `fs.opendir` is the only op of the three with a path, so it is
        // also the only one that decodes a `file://` URL and the only one
        // that keeps the caller's spelling: node reports `dir.path` and
        // every entry's `parentPath` as the argument *was written*, which
        // on macOS is a different string from the one the connector
        // resolved (`/var/...` against `/private/var/...`).
        let outcome = if op == "fs.opendir" {
            match crate::fs_paths::node_arg_path(cwd, &args, "path") {
                Ok(path) => {
                    let spelled = path.spelled().to_path_buf();
                    crate::fs_dir::dir_call(op, &args, directories, fs, &path, &spelled)
                        .map_err(|error| fs_dir_failure(error, &spelled))
                }
                Err(error) => Err(error),
            }
        } else {
            crate::fs_dir::dir_call(op, &args, directories, fs, Path::new(""), Path::new(""))
                .map_err(|error| fs_dir_failure(error, Path::new("")))
        };
        return match outcome {
            Ok(value) => serde_json::json!({ "ok": true, "value": value }).to_string(),
            Err(err) => serde_json::json!({
                "ok": false,
                "code": err.code,
                "message": err.message,
                "syscall": err.syscall,
                "path": err.path,
                "name": err.js_error_name,
                "domCode": (err.dom_code != 0).then_some(err.dom_code),
            })
            .to_string(),
        };
    } else if op.starts_with("fs.watch") {
        // The capability gate above maps `fs.watch` to `FsRead`; the
        // `fs.`-prefixed name is also what routes `fs.watch` through
        // `check_extension_fs_ownership`, so a watcher cannot be opened
        // inside another extension's declared root. `close` / `release`
        // and the async pump carry no path and early-return there.
        fs_watch_call(op, &args, watches, cwd)
    } else if op.starts_with("performance.") || op.starts_with("navigator.") {
        // Two gates are deliberately skipped here, both because every op
        // below is a pure function of state this host already owns:
        //   * `op_capability` returns `None` for all but `navigator.facts`,
        //     so `check_capability` never runs for the rest — none of them
        //     can read, write, spawn or signal anything.
        //   * `check_extension_fs_ownership` early-returns on any op that
        //     is not `fs.`-prefixed, and no path reaches these args.
        // The unmapped capabilities are recorded in `op_capability` rather
        // than left to be read as an oversight.
        web_platform_call(op, &args, performance, actor, policy, rollout)
    } else if op == "intl.segment" {
        // Two gates are deliberately skipped here, both because this op is
        // a pure function over a string it was handed:
        //   * `op_capability` returns `None` for it, so `check_capability`
        //     never runs — there is no capability to withhold, since the
        //     op cannot read, write, spawn or signal anything.
        //   * `check_extension_fs_ownership` early-returns on any op that
        //     is not `fs.`-prefixed, and there is no path in the
        //     arguments to check.
        // The unmapped capability is recorded here rather than left to be
        // read as an oversight by the next person to extend the match in
        // `op_capability`.
        intl_segment_call(&args)
    } else {
        node_call(op, &args, fs, payload, facts, cwd, sqlite, http2)
    };
    match result {
        Ok(value) => serde_json::json!({ "ok": true, "value": value }).to_string(),
        Err(err) => serde_json::json!({
            "ok": false,
            "code": err.code,
            "message": err.message,
            "syscall": err.syscall,
            "path": err.path,
            "name": err.js_error_name,
            "domCode": (err.dom_code != 0).then_some(err.dom_code),
        })
        .to_string(),
    }
}

/// UAX #29 segmentation for `Intl.Segmenter`.
///
/// The boundaries themselves live in [`intl`] rather than here, and the
/// reason is architectural rather than tidiness: QuickJS has no `Intl`
/// intrinsic at all, so this is the only place the computation can
/// happen outside the shim — and the shim is code an extension can
/// modify. See the `intl` module docs for the full argument.
///
/// `text` and `granularity` are both read with the strict helpers the
/// rest of this file uses: the shim has already coerced the argument
/// the way Node does (`segment(12345)` is a valid call, and the shim
/// stringifies before it gets here), so a value that is not the type
/// the wire contract promises is a bug in the shim and is reported as
/// one rather than being silently coerced again.
fn intl_segment_call(args: &serde_json::Value) -> Result<serde_json::Value, NodeError> {
    let text = node_arg_str(args, "text")?;
    let granularity = node_arg_str(args, "granularity")?;
    let granularity = intl::Granularity::parse(&granularity).ok_or_else(|| {
        // Unreachable through the shim, which rejects an unsupported
        // granularity with Node's own RangeError before it gets here.
        // Named rather than defaulted because silently substituting a
        // granularity would produce a plausible-looking segmentation
        // that no one asked for.
        NodeError::new(
            "ERR_INVALID_ARG_VALUE",
            format!("unsupported Intl.Segmenter granularity `{granularity}`"),
        )
    })?;
    let data = intl::segment(&text, granularity);
    serde_json::to_value(data)
        .map_err(|err| NodeError::new("ERR_INTERNAL", format!("intl.segment: {err}")))
}

/// CLDR plural selection for `Intl.PluralRules`.
///
/// One op for both halves the constructor needs: `kind` is absent for a
/// `select` call and present for a `categories` call, so the shim does not
/// have to make two round trips to build a `resolvedOptions()`.
///
/// The payload is a JSON object rather than positional arguments because
/// `value` is a number that may be `NaN` or ±`Infinity`; `serde_json` has
/// no representation for those, and stringifying them on the way in would
/// make `select(NaN)` and `select("NaN")` indistinguishable. The shim
/// therefore encodes the non-finite cases as the strings `"NaN"`,
/// `"Infinity"` and `"-Infinity"`, which is the one place a string is a
/// *value* rather than a number's text form.
fn intl_plural_call(args: &serde_json::Value) -> Result<serde_json::Value, NodeError> {
    let locale = node_arg_str(args, "locale")?;
    let kind = match args.get("kind") {
        Some(_) => intl::PluralKind::parse(&node_arg_str(args, "kind")?).ok_or_else(|| {
            NodeError::new(
                "ERR_INVALID_ARG_VALUE",
                format!(
                    "unsupported Intl.PluralRules type `{}`",
                    node_arg_str(args, "kind").unwrap_or_default()
                ),
            )
        })?,
        // Absent means "the shim is asking for the category list", which is
        // the only request that has no `select` value attached.
        None => intl::PluralKind::Cardinal,
    };
    let Some(value) = args.get("value") else {
        return Ok(serde_json::json!(intl::plural_categories(&locale, kind)));
    };
    let value = match value {
        serde_json::Value::String(text) => match text.as_str() {
            "NaN" => f64::NAN,
            "Infinity" => f64::INFINITY,
            "-Infinity" => f64::NEG_INFINITY,
            other => other.parse::<f64>().map_err(|_| {
                NodeError::new(
                    "ERR_INVALID_ARG_VALUE",
                    format!("Intl.PluralRules: `{other}` is not a number"),
                )
            })?,
        },
        serde_json::Value::Number(number) => number.as_f64().ok_or_else(|| {
            NodeError::new(
                "ERR_INVALID_ARG_VALUE",
                "Intl.PluralRules: the value is not representable as a double",
            )
        })?,
        other => {
            return Err(NodeError::new(
                "ERR_INVALID_ARG_VALUE",
                format!("Intl.PluralRules: expected a number, got {other}"),
            ))
        }
    };
    Ok(serde_json::json!(intl::plural_select(&locale, kind, value)))
}

/// Read the wire value for `Intl.NumberFormat`.
///
/// The non-finite cases arrive as the strings `"NaN"`, `"Infinity"` and
/// `"-Infinity"` for the same reason `intl.plural` uses them:
/// `serde_json` has no representation for them and `JSON.stringify` would
/// turn them into `null`, which is indistinguishable from a real `null`
/// argument.
fn intl_number_value(args: &serde_json::Value) -> Result<f64, NodeError> {
    let Some(value) = args.get("value") else {
        return Err(NodeError::new(
            "ERR_INVALID_ARG_VALUE",
            "Intl.NumberFormat: the value is missing",
        ));
    };
    match value {
        serde_json::Value::String(text) => match text.as_str() {
            "NaN" => Ok(f64::NAN),
            "Infinity" => Ok(f64::INFINITY),
            "-Infinity" => Ok(f64::NEG_INFINITY),
            // `JSON.stringify(-0)` is `"0"`, so negative zero cannot travel
            // as a number and the shim spells it. Without this, `-0` reaches
            // the formatter as `0` and `format(-0)` answers `"0"` where Node
            // answers `"-0"` — a sign that is the whole of the difference.
            "-0" => Ok(-0.0f64),
            other => other.parse::<f64>().map_err(|_| {
                NodeError::new(
                    "ERR_INVALID_ARG_VALUE",
                    format!("Intl.NumberFormat: `{other}` is not a number"),
                )
            }),
        },
        serde_json::Value::Number(number) => number.as_f64().ok_or_else(|| {
            NodeError::new(
                "ERR_INVALID_ARG_VALUE",
                "Intl.NumberFormat: the value is not representable as a double",
            )
        }),
        other => Err(NodeError::new(
            "ERR_INVALID_ARG_VALUE",
            format!("Intl.NumberFormat: expected a number, got {other}"),
        )),
    }
}

/// A required wire field, read as a `u8` digit count or increment.
fn intl_number_u8(args: &serde_json::Value, key: &str, fallback: u8) -> Result<u8, NodeError> {
    match args.get(key) {
        None | Some(serde_json::Value::Null) => Ok(fallback),
        Some(value) => {
            let number = value.as_f64().ok_or_else(|| {
                NodeError::new(
                    "ERR_INVALID_ARG_VALUE",
                    format!("Intl.NumberFormat: `{key}` is not a number"),
                )
            })?;
            u8::try_from(number as i64).map_err(|_| {
                NodeError::new(
                    "ERR_INVALID_ARG_VALUE",
                    format!("Intl.NumberFormat: `{key}` is out of range"),
                )
            })
        }
    }
}

/// `roundingIncrement`, which ECMA-402 allows up to 5000 and so does not fit
/// the `u8` the digit counts use.
fn intl_number_rounding_increment(args: &serde_json::Value) -> Result<u32, NodeError> {
    match args.get("roundingIncrement") {
        None | Some(serde_json::Value::Null) => Ok(1),
        Some(value) => {
            let number = value.as_f64().ok_or_else(|| {
                NodeError::new(
                    "ERR_INVALID_ARG_VALUE",
                    "Intl.NumberFormat: `roundingIncrement` is not a number",
                )
            })?;
            u32::try_from(number as i64).map_err(|_| {
                NodeError::new(
                    "ERR_INVALID_ARG_VALUE",
                    "Intl.NumberFormat: `roundingIncrement` is out of range",
                )
            })
        }
    }
}

/// A wire field the shim may omit, read as an optional digit count.
///
/// The significant-digit options are genuinely optional in ECMA-402 — their
/// absence is what selects the fraction-digit path — so they are `Option`
/// here rather than a sentinel value.
fn intl_number_optional_u8(args: &serde_json::Value, key: &str) -> Result<Option<u8>, NodeError> {
    match args.get(key) {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(_) => intl_number_u8(args, key, 0).map(Some),
    }
}

/// A required wire enum field, parsed by the owning module's `parse`.
fn intl_number_wire_enum<T: Copy>(
    args: &serde_json::Value,
    key: &str,
    parse: impl Fn(&str) -> Option<T>,
) -> Result<T, NodeError> {
    let raw = node_arg_str(args, key)?;
    parse(&raw).ok_or_else(|| {
        NodeError::new(
            "ERR_INVALID_ARG_VALUE",
            format!("Intl.NumberFormat: unsupported `{key}` value `{raw}`"),
        )
    })
}

/// Format one number with the resolved options the shim sent.
///
/// Every option arrives already resolved, because resolving them *is*
/// ECMA-402's `SetNumberFormatDigitOptions` and its read order, and both are
/// observable through `resolvedOptions()`. This function therefore never
/// re-derives a default and never re-validates a range the shim has already
/// validated — it turns a request into parts and nothing else.
fn intl_number_call(args: &serde_json::Value) -> Result<serde_json::Value, NodeError> {
    let mut options = intl::NumberFormatOptions {
        locale: node_arg_str(args, "locale")?,
        style: intl_number_wire_enum(args, "style", intl::NumberStyle::parse)?,
        notation: intl_number_wire_enum(args, "notation", intl::Notation::parse)?,
        sign_display: intl_number_wire_enum(args, "signDisplay", intl::SignDisplay::parse)?,
        use_grouping: intl_number_wire_enum(args, "useGrouping", intl::UseGrouping::parse)?,
        min_fraction_digits: intl_number_u8(args, "minFractionDigits", 0)?,
        max_fraction_digits: intl_number_u8(args, "maxFractionDigits", 3)?,
        min_integer_digits: intl_number_u8(args, "minIntegerDigits", 1)?,
        min_significant_digits: intl_number_optional_u8(args, "minSignificantDigits")?,
        max_significant_digits: intl_number_optional_u8(args, "maxSignificantDigits")?,
        rounding_mode: intl_number_wire_enum(args, "roundingMode", intl::RoundingMode::parse)?,
        rounding_increment: intl_number_rounding_increment(args)?,
        rounding_priority: intl_number_wire_enum(
            args,
            "roundingPriority",
            intl::RoundingPriority::parse,
        )?,
        trim_trailing_zeros: args
            .get("trimTrailingZeros")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false),
        currency: args
            .get("currency")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string),
        unit: args
            .get("unit")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string),
        display: args
            .get("display")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("short")
            .to_string(),
        currency_accounting: args.get("currencySign").and_then(serde_json::Value::as_str)
            == Some("accounting"),
    };
    if options.currency.is_some() {
        options.currency = options
            .currency
            .as_deref()
            .map(|code| code.to_ascii_uppercase());
    }
    if let Some(error) = intl_number_unit_error(&options) {
        return Ok(error);
    }
    let value = intl_number_value(args)?;
    match intl::number_format(&options, value) {
        Ok(parts) => Ok(serde_json::to_value(parts).unwrap_or(serde_json::Value::Null)),
        // A named gap is not a `NodeError`: the shim raises the same
        // `intlUnsupported` error it raises for the other `Intl` surfaces, so
        // an extension sees one message rather than a capability denial.
        Err(error) => Ok(serde_json::json!({ "__pi_unsupported": error.to_string() })),
    }
}

/// What `new Intl.NumberFormat(...)` has to learn from the host before it
/// can resolve any option by itself.
///
/// Two answers, both CLDR data the shim has no other way to reach:
/// the locale's numbering system, which is not always `latn` and is the
/// default `resolvedOptions()` would otherwise have to invent, and the ISO
/// 4217 exponent, which is `0` for `JPY`, `3` for `KWD` and `4` for `UYW` —
/// so a shim that answered `2` for a currency would print `¥1.00` where Node
/// prints `¥1`. The unit identifier is validated here too, because the
/// sanctioned list is the host's and asking the host is cheaper than keeping
/// a second copy of it in the shim.
fn intl_number_resolve_call(args: &serde_json::Value) -> Result<serde_json::Value, NodeError> {
    // Only the four answers-relevant keys are read. The shim sends exactly
    // these, and a full options bag here would make the constructor depend on
    // options that have no bearing on what the host is being asked.
    let style = intl_number_wire_enum(args, "style", intl::NumberStyle::parse)?;
    let mut options = intl::NumberFormatOptions {
        locale: node_arg_str(args, "locale")?,
        style,
        notation: intl::Notation::Standard,
        sign_display: intl::SignDisplay::Auto,
        use_grouping: intl::UseGrouping::Auto,
        min_fraction_digits: 0,
        max_fraction_digits: 3,
        min_integer_digits: 1,
        min_significant_digits: None,
        max_significant_digits: None,
        rounding_mode: intl::RoundingMode::HalfExpand,
        rounding_increment: 1,
        rounding_priority: intl::RoundingPriority::Auto,
        trim_trailing_zeros: false,
        currency: args
            .get("currency")
            .and_then(serde_json::Value::as_str)
            .map(str::to_ascii_uppercase),
        unit: args
            .get("unit")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string),
        display: args
            .get("display")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("short")
            .to_string(),
        // The host is only asked which ISO 4217 exponent a currency has, and
        // the sign it would be written with changes neither answer, so the
        // wire value is a constant here.
        currency_accounting: false,
    };
    if let Some(notation) = args.get("notation").and_then(serde_json::Value::as_str) {
        // The compact currency constructors take a different formatter type,
        // and the compact patterns are what decide the exponent, so the
        // notation has to reach the formatter rather than sit beside it.
        options.notation = intl::Notation::parse(notation)
            .ok_or_else(|| NodeError::new("ERR_INTERNAL", "unknown notation"))?;
    }
    if let Some(error) = intl_number_unit_error(&options) {
        return Ok(error);
    }
    let locale = intl::locale_of(&options.locale);
    let digits = match options.style {
        intl::NumberStyle::Currency => intl::currency_fraction_digits(&options, &locale).ok(),
        _ => None,
    };
    Ok(serde_json::json!({
        "numberingSystem": intl::numbering_system(&locale),
        "currencyFractionDigits": digits,
    }))
}

/// UTS #35 canonicalization and the `Intl.Locale` getters.
///
/// One op for both because `getCanonicalLocales` and `new Intl.Locale(tag)`
/// are the same computation over the same string, and an extension that calls
/// one and then the other should not pay for the parse twice. `op` is
/// `"canonical"` for a bare canonical string (what `getCanonicalLocales`
/// returns) and `"info"` / `"maximize"` / `"minimize"` for the getter bag
/// (`Intl.Locale`).
///
/// The two V8 refusals are answers, not capability denials: an extension that
/// branches on `RangeError` vs `TypeError` from `Intl.getCanonicalLocales`
/// has to keep branching the same way here, so the refusal goes back as a
/// typed value for the shim to raise verbatim. `__pi_range_error` carries the
/// message; the shim raises `RangeError` with it.
fn intl_locale_call(args: &serde_json::Value) -> Result<serde_json::Value, NodeError> {
    let tag = node_arg_str(args, "tag")?;
    let op = node_arg_str(args, "op")?;
    let refusal =
        |error: intl::LocaleError| Ok(serde_json::json!({ "__pi_range_error": error.message() }));
    match op.as_str() {
        "canonical" => match intl::canonicalize(&tag) {
            Ok(value) => Ok(serde_json::json!(value)),
            Err(error) => refusal(error),
        },
        "info" => match intl::info(&tag) {
            Ok(value) => serde_json::to_value(value)
                .map_err(|err| NodeError::new("ERR_INTERNAL", format!("intl.locale: {err}"))),
            Err(error) => refusal(error),
        },
        "maximize" => match intl::maximize(&tag) {
            Ok(value) => serde_json::to_value(value)
                .map_err(|err| NodeError::new("ERR_INTERNAL", format!("intl.locale: {err}"))),
            Err(error) => refusal(error),
        },
        "minimize" => match intl::minimize(&tag) {
            Ok(value) => serde_json::to_value(value)
                .map_err(|err| NodeError::new("ERR_INTERNAL", format!("intl.locale: {err}"))),
            Err(error) => refusal(error),
        },
        other => Err(NodeError::new(
            "ERR_INTERNAL",
            format!("intl.locale: unknown op `{other}`"),
        )),
    }
}

/// CLDR list formatting for `Intl.ListFormat`.
///
/// One op for `format` and `formatToParts` because both are the same
/// annotated write — the string is the parts joined, so there is no reason for
/// the shim to make two round trips (see [`intl::list_format_parts`] for why
/// the parts are not recovered by splitting the string). `parts` is absent for
/// `format` and present for `formatToParts`.
///
/// The option validation is the shim's, exactly as for `intl.plural`: the shim
/// has already rejected an unknown `type` / `style` with Node's `RangeError`,
/// so an unparseable value here is a two-sided bug.
fn intl_list_call(args: &serde_json::Value) -> Result<serde_json::Value, NodeError> {
    let locale = node_arg_str(args, "locale")?;
    let list_type = intl::ListType::parse(&node_arg_str(args, "type")?).ok_or_else(|| {
        NodeError::new(
            "ERR_INTERNAL",
            format!(
                "intl.list: unknown type `{}`",
                node_arg_str(args, "type").unwrap_or_default()
            ),
        )
    })?;
    let length =
        intl::ListLength::parse(&node_arg_str(args, "style")?).unwrap_or(intl::ListLength::Long);
    let items: Vec<String> = match args.get("items") {
        Some(serde_json::Value::Array(values)) => values
            .iter()
            .filter_map(serde_json::Value::as_str)
            .map(str::to_string)
            .collect(),
        _ => Vec::new(),
    };
    let options = intl::ListFormatOptions {
        locale: intl::locale_of(&locale).to_string(),
        list_type,
        length,
    };
    let wants_parts = args.get("parts").is_some();
    // A language with no CLDR list patterns is a named gap, not a capability
    // denial, so both arms report it the way the other `Intl` gaps do.
    let unsupported =
        |error: intl::ListError| Ok(serde_json::json!({ "__pi_unsupported": error.message() }));
    if wants_parts {
        match intl::list_format_parts(&options, &items) {
            Ok(parts) => serde_json::to_value(parts)
                .map_err(|err| NodeError::new("ERR_INTERNAL", format!("intl.list: {err}"))),
            Err(error) => unsupported(error),
        }
    } else {
        match intl::format_list(&options, &items) {
            Ok(value) => Ok(serde_json::json!(value)),
            Err(error) => unsupported(error),
        }
    }
}

/// The two errors ECMA-402 raises for a `style: "unit"` that names nothing.
///
/// They are answers rather than gaps, so they go back as a *typed* error for
/// the shim to raise verbatim instead of as a capability denial — a caller
/// that catches `RangeError` from a bad unit identifier has to keep catching
/// it. The sanctioned list is [`intl::SANCTIONED_UNITS`] rather than a shim
/// constant because the shim has no way to ask the host "is this identifier
/// real" and no business keeping a second copy of the answer.
fn intl_number_unit_error(options: &intl::NumberFormatOptions) -> Option<serde_json::Value> {
    if options.style != intl::NumberStyle::Unit {
        return None;
    }
    let unit = options.unit.as_deref().unwrap_or("");
    let rejected = |name: &str| {
        Some(serde_json::json!({
            "__pi_intl_error": {
                "name": name,
                "message": format!("Invalid unit argument for Intl.NumberFormat() '{unit}'"),
            }
        }))
    };
    if unit.is_empty() {
        return rejected("TypeError");
    }
    if !intl::SANCTIONED_UNITS.contains(&unit) {
        return rejected("RangeError");
    }
    None
}

/// Refuse a path that sits under a *deeper* extension's root than the
/// caller's own. Per-extension scopes are individually correct and still
/// leak into each other: A scoped to `/w` passes the prefix test for
/// `/w/b/secret` even though only B, scoped to `/w/b`, was granted it.
///
/// Runs before [`node_call`] so the refusal never depends on whether the
/// connector's own scope check happened to run first — and so the caller
/// learns the path is not theirs rather than that it does not exist.
///
/// Decodes a `file:` URL through the same [`crate::fs_paths::node_arg_path`] the fs arms
/// use. Skipping that here would not be a missed convenience: a
/// `file:`-prefixed string matches no extension root prefix, so the
/// pre-check would refuse an extension's *own* file as living inside
/// another extension's root. A wrong refusal is worse than a missed one.
fn check_extension_fs_ownership(
    op: &str,
    args: &serde_json::Value,
    extension_fs_roots: &HashMap<String, Vec<PathBuf>>,
    actor: Option<&str>,
    cwd: &std::path::Path,
) -> Option<NodeError> {
    if !op.starts_with("fs.") {
        return None;
    }
    // The *anchored* path is what the prefix test runs on, and it has to
    // be: the connector will open the anchored path, so testing the
    // spelled one would compare `"src/x.ts"` against a list of absolute
    // roots and match nothing. The consequence of getting this wrong is
    // a false refusal, not a bypass — this function returns `Some` when
    // the path is *not* in the caller's own root — so the failure mode
    // is every relative `fs.*` call being rejected with `EACCES` the
    // moment an extension ships a scoped manifest. That is loud, which
    // is how it was found.
    // `fs.link` names its two ends rather than naming one of them `path`,
    // and a gate that reads a single key stops looking there. It used to:
    // a scoped extension could make a second name for a file inside
    // another extension's declared root, which is the sharpest thing a
    // link can be used for and the one op where a second name is the whole
    // point. Both ends are checked, and the refusal names whichever one
    // was refused.
    if op == "fs.link" {
        for key in ["existingPath", "newPath"] {
            let Ok(path) = crate::fs_paths::node_arg_path(cwd, args, key) else {
                return None;
            };
            if let Some(err) = check_owned_path(
                extension_fs_roots,
                actor,
                path.resolved(),
                path.spelled(),
                op,
            ) {
                return Some(err);
            }
        }
        return None;
    }
    let Ok(path) = crate::fs_paths::node_arg_path(cwd, args, "path") else {
        return None;
    };
    check_owned_path(
        extension_fs_roots,
        actor,
        path.resolved(),
        path.spelled(),
        op,
    )
}

/// The ownership gate for **one** path, for the ops that do not name it
/// `path`.
///
/// Split out because two thirds of the family do not: `fs.link` spells its
/// ends `existingPath` / `newPath`, and `host_fs_cp` is not an op at all.
/// The wrapper above reads the `path` key and stops there, so every one of
/// those silently skipped the gate — a scoped extension could hard-link a
/// name into another extension's declared root, because the check never
/// looked at either of the two paths it was given. An import that is not
/// an op needs the same gate for the same reason, and one function both
/// can call is the only shape where the second one cannot be forgotten.
fn check_owned_path(
    extension_fs_roots: &HashMap<String, Vec<PathBuf>>,
    actor: Option<&str>,
    resolved: &std::path::Path,
    spelled: &std::path::Path,
    syscall: &str,
) -> Option<NodeError> {
    if path_is_in_owned_extension_root(resolved, actor, extension_fs_roots) {
        return None;
    }
    // …but the refusal names the path the caller wrote, like every other
    // `fs.` error.
    let path = spelled.to_string_lossy();
    Some(NodeError {
        code: "EACCES".to_string(),
        message: format!(
            "path '{path}' is inside another extension's declared root, not '{actor:?}'s"
        ),
        syscall: Some(syscall.trim_start_matches("fs.").to_string()),
        path: Some(path.to_string()),
        js_error_name: None,
        dom_code: 0,
    })
}

/// `fs.cp`'s `filter`, for the synchronous form.
///
/// Two measured facts decide this body, and the first one corrected the
/// design it was first written against.
///
/// **The answer is a truthiness test, not a `boolean` test.** Node copies
/// when the predicate's return is *truthy*, so `42`, `"yes"`, `{}` and
/// `[]` all copy, while `undefined`, `null`, `0` and `""` all skip — and
/// none of the six is an error (v24.16.0). Reading it as "must be a
/// `boolean`" would have rejected `() => 42`, which node accepts, and
/// would have been wrong in both directions at once. The test itself is
/// the engine's — [`pi_extensions_ffi::value_truthy`] is `JS_ToBool`, so
/// `[]` and `{}` are truthy because the engine says so and not because
/// this file enumerated the falsy set.
///
/// **A `Promise` is the one value that is refused, and it is refused by
/// name.** `cpSync` cannot wait, so a promise is
/// `ERR_INVALID_RETURN_VALUE`, and the name in the message is the
/// promise's *constructor* name, so a subclass reports `an instance of
/// MyPromise` (measured). A thenable is **not** a promise to node:
/// `{ then() {} }` copies. [`Value::is_promise`] is the engine's own
/// promise test and agrees on every value that can exist in this single
/// realm.
struct SyncFilter<'js> {
    ctx: Ctx<'js>,
    func: Function<'js>,
}

impl<'js> crate::fs_cp::Filter for SyncFilter<'js> {
    fn keep<'a>(
        &'a mut self,
        source: &'a str,
        destination: &'a str,
    ) -> futures::future::LocalBoxFuture<'a, Result<bool, crate::fs_cp::PredicateFailure>> {
        Box::pin(async move {
            let value: Value = match self
                .func
                .call::<_, Value>((source, destination))
                .catch(&self.ctx)
            {
                Ok(value) => value,
                Err(thrown) => {
                    return Err(crate::fs_cp::PredicateFailure::Threw(thrown_message(
                        thrown,
                    )))
                }
            };
            if value.is_promise() {
                return Err(crate::fs_cp::PredicateFailure::NotABoolean {
                    got: format!("an instance of {}", constructor_name(&value, "Promise")),
                });
            }
            Ok(pi_extensions_ffi::value_truthy(&value))
        })
    }
}

/// The same question for the promise form, which **awaits** the answer and
/// then applies the identical truthiness test.
///
/// It cannot be [`SyncFilter`] with the promise check removed: an `async`
/// filter that answers `false` has to keep its entry out, and under
/// `cpSync` the same filter is `ERR_INVALID_RETURN_VALUE` (measured). One
/// trait, two adapters, and the walk in `fs_cp.rs` is written once.
struct AsyncFilter<'js> {
    ctx: Ctx<'js>,
    func: Function<'js>,
}

impl<'js> crate::fs_cp::Filter for AsyncFilter<'js> {
    fn keep<'a>(
        &'a mut self,
        source: &'a str,
        destination: &'a str,
    ) -> futures::future::LocalBoxFuture<'a, Result<bool, crate::fs_cp::PredicateFailure>> {
        Box::pin(async move {
            let answer: MaybePromise = match self
                .func
                .call::<_, MaybePromise>((source, destination))
                .catch(&self.ctx)
            {
                Ok(answer) => answer,
                Err(thrown) => {
                    return Err(crate::fs_cp::PredicateFailure::Threw(thrown_message(
                        thrown,
                    )))
                }
            };
            let value: Value = match answer.into_future().await.catch(&self.ctx) {
                Ok(value) => value,
                Err(thrown) => {
                    return Err(crate::fs_cp::PredicateFailure::Threw(thrown_message(
                        thrown,
                    )))
                }
            };
            Ok(pi_extensions_ffi::value_truthy(&value))
        })
    }
}

/// The two ends of a copy, anchored and scope-checked, as the walk's
/// starting pair.
///
/// Both arguments are checked **before** the walk starts, and this is the
/// only place their pair is checked together: `fs.cp` is the one `fs`
/// member that invents a path per entry, and the walk below checks every
/// path it builds while this checks the two the caller wrote. The
/// syscall is `cp` for both, which is what node puts in `err.syscall`.
fn fs_cp_paths(
    extension_fs_roots: &HashMap<String, Vec<PathBuf>>,
    cwd: &std::path::Path,
    actor: Option<&str>,
    source: &str,
    destination: &str,
) -> Result<(PathBuf, PathBuf), NodeError> {
    // `node_arg_path` reads its argument out of a named object, because
    // every other `fs` caller has one: the op envelope. `fs.cp` has no
    // envelope — its two paths arrive as separate parameters so the walk
    // can be told which is which — so the names are supplied here rather
    // than by the caller. They are node's own (`src` / `dest`), which is
    // what makes the refusal name the argument the caller wrote.
    let source = crate::fs_paths::node_arg_path(cwd, &serde_json::json!({ "src": source }), "src")?;
    let destination =
        crate::fs_paths::node_arg_path(cwd, &serde_json::json!({ "dest": destination }), "dest")?;
    for path in [&source, &destination] {
        if let Some(err) = check_owned_path(
            extension_fs_roots,
            actor,
            path.resolved(),
            path.spelled(),
            "cp",
        ) {
            return Err(err);
        }
    }
    Ok((
        source.resolved().to_path_buf(),
        destination.resolved().to_path_buf(),
    ))
}

/// The `host_fs_cp_sync` import, as a closure `Func::from` accepts.
///
/// `block_on` over a walk whose every step is ready on the first poll: the
/// predicate is a plain call, and nothing in the walk awaits a Rust-side
/// I/O future — the connector's work is synchronous. So this parks never,
/// and the JavaScript thread is held for exactly as long as the copy
/// takes, which is what "synchronous" means to the caller.
///
/// Returned from a function rather than written inline so its return type
/// can spell the `for<'a>` that a live `Function` argument needs; see
/// [`fs_cp_async_import`] for why that is a compiler requirement and not a
/// style choice.
fn fs_cp_sync_import(
    inner: Arc<Inner>,
) -> impl for<'a> Fn(String, String, String, Opt<Function<'a>>) -> String {
    move |source, destination, options_json, filter| {
        let actor = inner.state.lock().pending_extension.clone();
        let actor = actor.as_deref();
        if let Some(reason) = risk(
            &inner.runtime_risk,
            &inner.runtime_risk_config,
            &inner.reactor,
            actor,
        ) {
            return node_error_envelope(NodeError::new("EACCES", reason));
        }
        let (source, destination) = match fs_cp_paths(
            &inner.extension_fs_roots,
            std::path::Path::new(&inner.tool_context.cwd),
            actor,
            &source,
            &destination,
        ) {
            Ok(pair) => pair,
            Err(error) => return node_error_envelope(error),
        };
        let mut filter: Box<dyn crate::fs_cp::Filter> = match filter.0 {
            Some(function) => Box::new(SyncFilter {
                ctx: function.ctx().clone(),
                func: function,
            }),
            None => Box::new(crate::fs_cp::KeepAll),
        };
        let result = futures::executor::block_on(crate::fs_cp::run(
            &inner.fs,
            &source,
            &destination,
            &fs_cp_options(&options_json),
            filter.as_mut(),
        ));
        cp_failure_envelope(result, CpForm::Sync)
    }
}

/// The `host_fs_cp` import: a **higher-ranked** closure over the live
/// `Function` its fourth argument is.
///
/// A closure written inline cannot be higher-ranked —
/// `|f: Opt<Function<'_>>|` gives every `'_` its own inference variable,
/// and the `async move` body that has to hold the function alongside the
/// walk's futures forces the compiler to pick one lifetime, which then
/// fails to satisfy `for<'js> Fn(… Function<'js> …) -> …`. Spelling the
/// `for<'a>` in this function's return type fixes it, and boxing the
/// future is what lets the body name `'a` at all.
///
/// The alternative — an import that takes no live value — is not
/// available: the walk's entire reason for being in Rust is that it asks
/// the caller's predicate a question between entries. See `src/fs_cp.rs`
/// for why that cannot be a `node_call` op.
fn fs_cp_async_import(
    inner: Arc<Inner>,
) -> impl for<'a> Fn(
    String,
    String,
    String,
    Opt<Function<'a>>,
) -> crate::fs_cp::Boxed<'a, rquickjs_core::Result<String>> {
    move |source, destination, options_json, filter| {
        let inner = inner.clone();
        Box::pin(async move {
            let actor = inner.state.lock().pending_extension.clone();
            let actor = actor.as_deref();
            if let Some(reason) = risk(
                &inner.runtime_risk,
                &inner.runtime_risk_config,
                &inner.reactor,
                actor,
            ) {
                return Ok(node_error_envelope(NodeError::new("EACCES", reason)));
            }
            let (source, destination) = match fs_cp_paths(
                &inner.extension_fs_roots,
                std::path::Path::new(&inner.tool_context.cwd),
                actor,
                &source,
                &destination,
            ) {
                Ok(pair) => pair,
                Err(error) => return Ok(node_error_envelope(error)),
            };
            let mut filter: Box<dyn crate::fs_cp::Filter> = match filter.0 {
                Some(function) => Box::new(AsyncFilter {
                    ctx: function.ctx().clone(),
                    func: function,
                }),
                None => Box::new(crate::fs_cp::KeepAll),
            };
            let result = crate::fs_cp::run(
                &inner.fs,
                &source,
                &destination,
                &fs_cp_options(&options_json),
                filter.as_mut(),
            )
            .await;
            Ok(cp_failure_envelope(result, CpForm::Promise))
        })
    }
}

/// The `name` node prints for a rejected value: the **constructor** name,
/// so a `Promise` subclass reports `MyPromise` and not `Promise`.
///
/// Read from the value rather than hardcoded because it is measured to
/// vary — `fs.cpSync`'s own text is `Expected boolean to be returned from
/// the "filter" function but got an instance of MyPromise.` for a
/// subclass, and an extension that matched on that string would be wrong
/// about one and right about the other. `fallback` covers the values that
/// have no reachable constructor: `Object.create(null)`, and anything a
/// hostile `constructor` property has replaced.
fn constructor_name(value: &Value<'_>, fallback: &str) -> String {
    value
        .as_object()
        .and_then(|object| object.get::<_, rquickjs_core::String>("constructor").ok())
        .and_then(|constructor| constructor.as_object().cloned())
        .and_then(|constructor| constructor.get::<_, rquickjs_core::String>("name").ok())
        .map(|name| name.to_string().unwrap_or_default())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| fallback.to_string())
}

/// The message of whatever a JavaScript call threw, as node would render
/// it onto an `Error`.
///
/// `CaughtError` is the three-way split `rquickjs` already has — a
/// thrown `Error`, a thrown non-`Error` value, and a failure that was
/// never a throw at all — and each arm wants a different rendering. The
/// third is the one that is not a predicate's fault: it is the engine
/// reporting that the call could not be made, and its own `Display` is
/// the most honest text available.
///
/// The predicate's own value is not carried across, only its message:
/// `fs_cp.rs` is deliberately free of `rquickjs` (that is what lets the
/// same walk serve a live `net.Socket` later), so a thrown object cannot
/// travel as itself through the walk's error type. What survives is the
/// sentence an extension actually reads — measured, `filter() { throw new
/// Error("boom") }` surfaces `Error: boom` and *no* `cp` code — and the
/// loss of the thrown value's identity is a registered divergence.
fn thrown_message(thrown: rquickjs_core::CaughtError<'_>) -> String {
    match thrown {
        rquickjs_core::CaughtError::Exception(exception) => exception.message().unwrap_or_default(),
        rquickjs_core::CaughtError::Value(value) => {
            match value.as_string() {
                Some(text) => text.to_string().unwrap_or_default(),
                // A thrown object is not a string and has no `message`;
                // node would propagate the object itself, and the closest
                // honest text is its class name.
                None => constructor_name(&value, "Object"),
            }
        }
        rquickjs_core::CaughtError::Error(error) => error.to_string(),
    }
}

/// The six `fs.cp` option flags, read from the JSON the fragment sends.
///
/// Defaults are spelled out rather than taken from
/// [`crate::fs_cp::CpOptions::default`] so the two halves of the contract
/// are visible in one place: `force` is the only option whose default is
/// not `false` (v24.16.0), and a `Default` impl on the Rust side would
/// have made the one that matters the least visible of the six.
///
/// Unparseable JSON is all-`false` rather than an error. The fragment
/// builds this object itself from six booleans it has already coerced,
/// so a parse failure would be a bug in the fragment, and answering it
/// with a `cp` error would blame the caller's copy for it.
fn fs_cp_options(json: &str) -> crate::fs_cp::CpOptions {
    let parsed: serde_json::Value = serde_json::from_str(json).unwrap_or(serde_json::Value::Null);
    let flag = |key: &str| parsed.get(key).and_then(serde_json::Value::as_bool);
    crate::fs_cp::CpOptions {
        recursive: flag("recursive").unwrap_or(false),
        force: flag("force").unwrap_or(true),
        error_on_exist: flag("errorOnExist").unwrap_or(false),
        preserve_timestamps: flag("preserveTimestamps").unwrap_or(false),
        dereference: flag("dereference").unwrap_or(false),
        verbatim_symlinks: flag("verbatimSymlinks").unwrap_or(false),
    }
}

/// Which of node's two `fs.cp` implementations is being answered for.
///
/// The two are separate files inside node (`cp-sync.js` and `cp.js`) and
/// they do not agree on much; [`crate::fs_cp::NodeShape`] records the
/// part of that which is an error. `Sync` is `fs.cpSync`, `Promise` is
/// both `fs.cp` and `fs/promises.cp`.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum CpForm {
    Sync,
    Promise,
}

/// One `fs.cp` walk's outcome as the JSON the fragment reads.
///
/// The `ok` envelope rather than a thrown `rquickjs` exception, because
/// the walk's failures are **node's** errors — a `code`, a `syscall`, a
/// `path`, a constructor name — and rquickjs's `Error` can carry none of
/// those. It is the same shape [`host_node_call`] answers with, so the
/// fragment reuses the one converter it already has for every other `fs`
/// member.
///
/// A `null` `syscall` is meaningful and is not omitted: node leaves
/// `syscall` null for its own `ERR_FS_CP_*` codes under `cpSync` and
/// always fills it under the promise form, and an extension reading
/// `err.syscall` sees both. The same goes for `name`, which is
/// `NodeError` under the promise form and `Error` or `TypeError` under the
/// synchronous one.
fn cp_failure_envelope(result: Result<(), crate::fs_cp::CpError>, form: CpForm) -> String {
    let error = match result {
        Ok(()) => return serde_json::json!({ "ok": true }).to_string(),
        Err(error) => error,
    };
    let (message, syscall, path, name) = match (form, &error.node) {
        // The promise form's `NodeError` spelling of one of node's own
        // refusals. The sentence is assembled here rather than in
        // `fs_cp.rs` because the *shape* is node's and the assembly is
        // this bridge's: four measured parts, one `format!`.
        //
        // The synchronous form joins it for exactly **one** condition:
        // the root `ERR_FS_CP_EEXIST` is already a `NodeError` with this
        // exact sentence under `cpSync` (measured), so a rule of "the
        // promise form only" would report a plain `Error` for the one
        // case where node raises its internal class either way. The
        // condition is identified by the syscall node already filled in
        // — `cp` — rather than by a flag, so it cannot drift.
        (_, Some(shape)) if form == CpForm::Promise || error.syscall == Some("cp") => (
            format!(
                "{}: cp returned {} ({}) {}",
                shape.reason, shape.errno, shape.detail, shape.path
            ),
            Some("cp".to_string()),
            Some(shape.path.clone()),
            Some("NodeError".to_string()),
        ),
        _ => (
            error.message.clone(),
            error.syscall.map(str::to_string),
            error.path.clone(),
            cp_error_name(&error.code).map(str::to_string),
        ),
    };
    serde_json::json!({
        "ok": false,
        "code": error.code,
        "message": message,
        "syscall": syscall,
        "path": path,
        "name": name,
    })
    .to_string()
}

/// The constructor node raises a `cp` refusal with, when it is not the
/// default `Error`.
///
/// One code is not an `Error`: a predicate that answered a `cpSync` with
/// a `Promise` is `ERR_INVALID_RETURN_VALUE`, and node raises that as a
/// `TypeError` — a predicate that returns the wrong *type* of thing is a
/// type error, not a filesystem one. Reported as a plain `Error` it would
/// still carry the right `code`, and an extension checking `err.code`
/// would never notice; one branching on `instanceof TypeError` would.
///
/// The other `TypeError` in this family, `ERR_INVALID_ARG_TYPE`, is never
/// built here — the argument grammar is JavaScript's, because `undefined`
/// is not a JSON value — so it is not listed here.
fn cp_error_name(code: &str) -> Option<&'static str> {
    match code {
        "ERR_INVALID_RETURN_VALUE" => Some("TypeError"),
        _ => None,
    }
}

/// A gate refusal — `risk`, an owned-root violation, a bad argument — in
/// the same envelope [`cp_failure_envelope`] writes, so the fragment has
/// exactly one `cp` error converter rather than one per refusal site.
///
/// The `domCode` half is carried because [`NodeError`] can ask for a
/// `DOMException` and dropping it would silently downgrade one. No `fs.cp`
/// path produces one today; the field is here so the two envelopes stay
/// the same shape as `host_node_call`'s rather than drifting apart.
fn node_error_envelope(error: NodeError) -> String {
    serde_json::json!({
        "ok": false,
        "code": error.code,
        "message": error.message,
        "syscall": error.syscall,
        "path": error.path,
        "name": error.js_error_name,
        "domCode": (error.dom_code != 0).then_some(error.dom_code),
    })
    .to_string()
}

/// A Node-shaped filesystem / OS error (`code` + human message).
///
/// `Debug` is derived so a `Result` carrying one can be unwrapped in a
/// test with `expect`, which is how the `fs_paths` decoder tests read
/// their refusals. The derive costs nothing at runtime and does not
/// change the layout, which matters because of the
/// `clippy::result_large_err` note on `js_error_name` below.
#[derive(Debug)]
pub(crate) struct NodeError {
    code: String,
    message: String,
    syscall: Option<String>,
    path: Option<String>,
    /// The constructor the prelude should throw, when the failure is not
    /// a plain `Error`.
    ///
    /// Separate from `code` because node distinguishes these two ways: an
    /// `ERR_MISSING_ARGS` *is* a `TypeError` with a string `code`, while
    /// the `DOMException` `performance.measure` raises for an unknown mark
    /// has no string `code` and a numeric `code` of 12. Collapsing them
    /// into one field would make one of the two observations wrong, and
    /// `tests/web_platform.rs` asserts both.
    ///
    /// `&'static str` rather than `String` because the set of names an op
    /// can ask for is closed — see [`throwable_name`]. `NodeError` is what
    /// every `fs.` and `child_process.` refusal returns, and one extra
    /// heap-allocated string is what pushes it to the 128 bytes where
    /// `clippy::result_large_err` fires on 37 functions at once.
    js_error_name: Option<&'static str>,
    /// The legacy `DOMException` code, or 0 when this is not a
    /// `DOMException`.
    ///
    /// 0 as the sentinel because the table in the HTML standard starts at
    /// 1 (`INDEX_SIZE_ERR`), so no real entry collides with it, and a
    /// `u32` with a niche-free layout is 4 bytes where `Option<u32>` is 8.
    /// It is also what tells the prelude to build a `DOMException` at all:
    /// `performance.mark()` with no name is a `TypeError` and leaves this
    /// at 0.
    dom_code: u32,
}

/// The constructors a host op may ask the prelude to throw.
///
/// Interned rather than carried as a string so [`NodeError`] stays small
/// enough not to trip `result_large_err` everywhere. A name outside the
/// set is a bug in whichever op sent it, and is dropped rather than
/// reached for: the prelude's fallback for a name it does not know is a
/// plain `Error`, which is a smaller lie than reaching through
/// `globalThis` for a constructor that may not exist. The two names here
/// are the two the Web-platform ops actually raise, and
/// `tests/web_platform.rs` pins both by recording them on node.
fn throwable_name(name: Option<&str>) -> Option<&'static str> {
    match name {
        Some("TypeError") => Some("TypeError"),
        // The `DOMException` names a host module can raise. The prelude
        // only reaches for them through the numeric `domCode` beside this
        // field — `globalThis.InvalidStateError` does not exist — so
        // naming them here cannot turn a `DOMException` into a
        // constructor call. They are listed rather than passed through
        // because the field is `&'static str`.
        Some("SyntaxError") => Some("SyntaxError"),
        // `RangeError` is what node raises for `ERR_OUT_OF_RANGE`, which
        // the descriptor family's `ftruncate` produces.
        Some("RangeError") => Some("RangeError"),
        Some("InvalidStateError") => Some("InvalidStateError"),
        Some("InvalidAccessError") => Some("InvalidAccessError"),
        // The `WebAssembly` error classes. They are not globals in node —
        // they hang off `WebAssembly` — so the prelude resolves them
        // through `__pi_error_constructors` rather than `globalThis[name]`,
        // and `throwable_name` is what puts the name into the envelope.
        Some("CompileError") => Some("CompileError"),
        Some("LinkError") => Some("LinkError"),
        Some("RuntimeError") => Some("RuntimeError"),
        _ => None,
    }
}

impl NodeError {
    /// `pub(crate)` rather than private because `crate::fs_paths` builds
    /// the same two error shapes (`ERR_INVALID_FILE_URL_HOST` and the
    /// `EINVAL` pair) from its own decoder, and duplicating the
    /// constructors to keep them module-private would be worse than
    /// widening them inside the crate.
    pub(crate) fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.to_string(),
            message: message.into(),
            syscall: None,
            path: None,
            js_error_name: None,
            dom_code: 0,
        }
    }

    /// Map a Rust `io::Error` onto the Node errno string extensions
    /// check (`ENOENT` for a missing file, `EEXIST` for an occupied
    /// path, …) plus Node's `CODE: message, syscall 'path'` rendering.
    fn io(err: std::io::Error, syscall: &str, path: &str) -> Self {
        Self::io_ref(&err, syscall, path, None)
    }

    /// The borrowing form, for callers that still need the error.
    ///
    /// Ownership would be the shorter signature, and it is the wrong one:
    /// the `fs` ops get their error **out of** an enum variant rather than
    /// out of a local, so they have a `&io::Error` and would have to
    /// reconstruct one to hand it over.
    ///
    /// `second` renders node's two-path envelope — `link '<a>' -> '<b>'`
    /// — and is `None` for every syscall node reports one end of. The
    /// `-> '<b>'` tail is not decoration: an extension that reads only the
    /// message to learn *which* of its two paths was wrong would
    /// otherwise be told the destination is at fault when the source is
    /// the one that does not exist, and `err.path` — which names the
    /// source, matching this field — would contradict the message it is
    /// printed next to.
    pub(crate) fn io_ref(
        err: &std::io::Error,
        syscall: &str,
        path: &str,
        second: Option<&str>,
    ) -> Self {
        let code = errno_code(err);
        let detail = match second {
            Some(second) => format!("{syscall} '{path}' -> '{second}'"),
            None => format!("{syscall} '{path}'"),
        };
        Self {
            message: format!("{code}: {}, {detail}", errno_message(err)),
            code,
            syscall: Some(syscall.to_string()),
            path: Some(path.to_string()),
            js_error_name: None,
            dom_code: 0,
        }
    }

    /// The form node uses for the syscalls that have no path to name.
    ///
    /// `ftruncate(2)` takes a descriptor, not a name: node's own
    /// `ftruncateSync` failures read `EBADF: bad file descriptor,
    /// ftruncate`, with no quoted path and `err.path` undefined. A path
    /// here would name a file the failing call never touched.
    pub(crate) fn io_ref_without_path(err: &std::io::Error, syscall: &str) -> Self {
        let code = errno_code(err);
        Self {
            message: format!("{code}: {}, {syscall}", errno_message(err)),
            code,
            syscall: Some(syscall.to_string()),
            path: None,
            js_error_name: None,
            dom_code: 0,
        }
    }

    /// `pub(crate)` for the same reason as [`Self::new`].
    pub(crate) fn invalid(message: impl Into<String>) -> Self {
        Self::new("EINVAL", message)
    }
}

/// `io::Error` → POSIX errno name. The raw OS code is preferred (it is
/// what Node reports); `ErrorKind` is the fallback for errors without
/// one (e.g. custom `io::Error`s built by `std`).
pub(crate) fn errno_code(err: &std::io::Error) -> String {
    if let Some(raw) = err.raw_os_error() {
        // The numbers are the ones Linux and macOS **agree** on. They are
        // not the same table: `EDEADLK` is 35 on Linux and 11 on macOS,
        // and `ENOTEMPTY` is 39 on both while `ENOTTY` is 25 and 6. Only
        // the shared values are listed, because a value that differs by
        // platform would report a confidently wrong errno name, which is
        // worse than falling through to the `ErrorKind` answer below.
        //
        // `EBADF` is here because its absence was a real bug: writing
        // through a descriptor opened read-only produces errno 9, which
        // fell through to `ErrorKind::Uncategorized` and was reported as
        // `EIO` — a plausible-looking answer that is simply wrong, and
        // that node reports as `EBADF`.
        let name = match raw {
            1 => "EPERM",
            2 => "ENOENT",
            5 => "EIO",
            9 => "EBADF",
            13 => "EACCES",
            16 => "EBUSY",
            17 => "EEXIST",
            18 => "EXDEV",
            20 => "ENOTDIR",
            21 => "EISDIR",
            22 => "EINVAL",
            23 => "ENFILE",
            24 => "EMFILE",
            27 => "EFBIG",
            28 => "ENOSPC",
            30 => "EROFS",
            31 => "EMLINK",
            32 => "EPIPE",
            36 => "ENAMETOOLONG",
            39 => "ENOTEMPTY",
            _ => "",
        };
        if !name.is_empty() {
            return name.to_string();
        }
    }
    let name = match err.kind() {
        std::io::ErrorKind::NotFound => "ENOENT",
        std::io::ErrorKind::PermissionDenied => "EACCES",
        std::io::ErrorKind::AlreadyExists => "EEXIST",
        std::io::ErrorKind::InvalidInput => "EINVAL",
        std::io::ErrorKind::InvalidData => "EINVAL",
        std::io::ErrorKind::UnexpectedEof => "EIO",
        _ => "EIO",
    };
    name.to_string()
}

/// `io::Error` → the human text Node puts between the errno name and the
/// syscall, e.g. `no such file or directory`.
///
/// This is **not** `std`'s `Display` for the error. `std` renders
/// `No such file or directory (os error 2)` — capitalised, and with the
/// numeric code appended — because it is a diagnostic for a Rust
/// programmer. Node renders libuv's `uv_strerror`, which is lowercase and
/// carries no number, because it is a diagnostic for the person who wrote
/// the extension. An extension author's first move on a rejected read is to
/// match the message, and the two texts share no substring past the third
/// character.
///
/// The table is keyed by the same raw errno numbers as [`errno_code`] and
/// covers the same set, for the same reason: a number whose meaning differs
/// between Linux and macOS would report a confidently wrong sentence.
pub(crate) fn errno_message(err: &std::io::Error) -> &'static str {
    if let Some(raw) = err.raw_os_error() {
        let text = match raw {
            1 => "operation not permitted",
            2 => "no such file or directory",
            5 => "i/o error",
            9 => "bad file descriptor",
            13 => "permission denied",
            16 => "resource busy or locked",
            17 => "file already exists",
            18 => "cross-device link not permitted",
            20 => "not a directory",
            21 => "illegal operation on a directory",
            22 => "invalid argument",
            23 => "file table overflow",
            24 => "too many open files",
            27 => "file too large",
            28 => "no space left on device",
            30 => "read-only file system",
            31 => "too many links",
            32 => "broken pipe",
            36 => "name too long",
            39 => "directory not empty",
            _ => "",
        };
        if !text.is_empty() {
            return text;
        }
    }
    match err.kind() {
        std::io::ErrorKind::NotFound => "no such file or directory",
        std::io::ErrorKind::PermissionDenied => "permission denied",
        std::io::ErrorKind::AlreadyExists => "file already exists",
        std::io::ErrorKind::InvalidInput | std::io::ErrorKind::InvalidData => "invalid argument",
        std::io::ErrorKind::UnexpectedEof => "unexpected end of file",
        _ => "i/o error",
    }
}

/// Read a required string argument.
/// A whole JSON value out of an op's arguments, for the ops whose
/// argument is a structure rather than a scalar. `key` is named in the
/// failure because an absent one is a bridge bug and the reader should
/// say which key was missing.
fn node_arg_value(args: &serde_json::Value, key: &str) -> Result<serde_json::Value, NodeError> {
    args.get(key)
        .cloned()
        .ok_or_else(|| NodeError::invalid(format!("`{key}` is required")))
}

fn node_arg_str(args: &serde_json::Value, key: &str) -> Result<String, NodeError> {
    args.get(key)
        .and_then(|value| value.as_str())
        .map(|value| value.to_string())
        .ok_or_else(|| NodeError::invalid(format!("missing string argument `{key}`")))
}

/// Read a string argument, falling back to `fallback` when it is absent.
///
/// Used only where Node itself documents a default: `pbkdf2`'s digest and
/// `hkdf`'s key length are both "optional with a defined value", and an
/// absent argument must produce that value rather than an error. Everywhere
/// else a missing argument is a caller bug and gets a message.
fn node_arg_str_or(args: &serde_json::Value, key: &str, fallback: &str) -> String {
    args.get(key)
        .and_then(|value| value.as_str())
        .unwrap_or(fallback)
        .to_string()
}

/// Read an optional string argument.
///
/// Absent and `null` are the same answer, which is what the callers that use
/// it mean: `util._errnoException`'s `original` is "print this after the
/// code" and omitting it is spelled `null` on the JavaScript side, and
/// `undefined` reaching Rust through JSON *is* `null` — a JSON value cannot
/// distinguish them. Both spellings mean "no original", so collapsing them
/// here is the correct reading rather than a limitation.
fn node_arg_opt_str(args: &serde_json::Value, key: &str) -> Option<String> {
    args.get(key)
        .and_then(|value| value.as_str())
        .map(|value| value.to_string())
}

/// Read an optional integer argument, answering `None` when it is absent,
/// `null` or not a number.
///
/// Used by `util._exceptionWithHostPort`, where the port is genuinely
/// optional and — the reason it cannot be a plain `0` — where Node's own rule
/// is `port && port > 0`: a port of `0` renders the same as no port at all,
/// because `listen EADDRINUSE ::` is what Node prints for a wildcard address
/// regardless. A default would have to be a value Node cannot produce.
fn node_arg_opt_i64(args: &serde_json::Value, key: &str) -> Option<i64> {
    args.get(key).and_then(|value| value.as_i64())
}

/// Read a string argument, answering `""` when it is absent or not a
/// string. Used where the caller builds the object field by field and
/// "missing" and "empty" mean the same thing (`path.format`).
fn node_arg_str_or_empty(args: &serde_json::Value, key: &str) -> String {
    args.get(key)
        .and_then(|value| value.as_str())
        .unwrap_or("")
        .to_string()
}

/// Read a required base64-encoded byte argument. The shim sends binary
/// payloads as base64 so the op table stays JSON-in / JSON-out.
fn node_arg_bytes(args: &serde_json::Value, key: &str) -> Result<Vec<u8>, NodeError> {
    let encoded = node_arg_str(args, key)?;
    base64_decode(&encoded)
        .ok_or_else(|| NodeError::invalid(format!("`{key}` argument is not valid base64")))
}

/// Read a `node:string_decoder` decoder state.
///
/// A missing `state` is a decoder that has read nothing, not an error: the
/// install script only sends one back from the second `write` onwards, and a
/// malformed one is refused rather than silently reset, because silently
/// resetting would turn a corrupt stream into plausible-looking text.
fn node_arg_state(
    args: &serde_json::Value,
) -> Result<crate::runtime::builtins::string_decoder::DecoderState, NodeError> {
    match args.get("state") {
        None | Some(serde_json::Value::Null) => {
            Ok(crate::runtime::builtins::string_decoder::DecoderState::empty())
        }
        Some(value) => serde_json::from_value(value.clone())
            .map_err(|error| NodeError::invalid(format!("`state` argument is not valid: {error}"))),
    }
}

fn node_arg_bool(args: &serde_json::Value, key: &str) -> bool {
    args.get(key)
        .and_then(|value| value.as_bool())
        .unwrap_or(false)
}

/// Map a cipher refusal to the Node error a caller would see. Every code and
/// message here is measured on Node v24 (see `tests/fixtures/cipher_…` and the
/// probe that produced the strings), because a caller branches on the `code`
/// and reads the prose. The two GCM tag failures carry Node's code
/// `ERR_CRYPTO_INVALID_AUTH_TAG` as the *transport* so the crypto shim can
/// recognise them; the shim drops it and re-throws Node's code-less `Error`,
/// because that is the error Node actually raises for a tag that does not
/// verify.
/// A Brotli refusal, as Node reports it.
///
/// The decoder answers a bare `io::Error` whose message is the library's
/// ("corrupt input" / "unexpected EOF"), and Node's own message for a body
/// that will not decode is a fixed sentence — so the text is replaced rather
/// than passed through, while the *class* stays the library's.
fn brotli_error(error: &std::io::Error) -> NodeError {
    let mut mapped = NodeError::invalid(format!("Decompression failed: {error}"));
    mapped.js_error_name = Some("Error");
    mapped
}

/// A SQLite handle argument, as a number.
fn sqlite_handle(args: &serde_json::Value, key: &str) -> Result<u64, NodeError> {
    args.get(key)
        .and_then(serde_json::Value::as_u64)
        .ok_or_else(|| NodeError::invalid(format!("missing numeric argument `{key}`")))
}

/// A `node:sqlite` failure, carrying node's `code` when there is one.
/// An HTTP/2 failure, in the envelope the fragment reads.
fn http2_error(error: &crate::http2_client::H2Error) -> String {
    serde_json::json!({
        "ok": false,
        "code": error.code,
        "message": error.message,
    })
    .to_string()
}

fn sqlite_error(error: crate::sqlite::SqliteError) -> NodeError {
    match error.code {
        Some(code) => NodeError::new(code, error.message),
        None => NodeError::invalid(error.message),
    }
}

fn cipher_error(error: crate::cipher::CipherError) -> NodeError {
    match error {
        crate::cipher::CipherError::BadKeyLength => {
            let mut err = NodeError::new("ERR_CRYPTO_INVALID_KEYLEN", "Invalid key length");
            err.js_error_name = Some("RangeError");
            err
        }
        crate::cipher::CipherError::BadIvLength => {
            let mut err = NodeError::new("ERR_CRYPTO_INVALID_IV", "Invalid initialization vector");
            err.js_error_name = Some("TypeError");
            err
        }
        crate::cipher::CipherError::BadTagLength
        | crate::cipher::CipherError::AuthenticationFailed => NodeError::new(
            "ERR_CRYPTO_INVALID_AUTH_TAG",
            "Unsupported state or unable to authenticate data",
        ),
        crate::cipher::CipherError::BadBlockLength => NodeError::new(
            "ERR_OSSL_WRONG_FINAL_BLOCK_LENGTH",
            "error:1C80006B:Provider routines::wrong final block length",
        ),
        crate::cipher::CipherError::BadPadding => NodeError::new(
            "ERR_OSSL_BAD_DECRYPT",
            "error:1C800064:Provider routines::bad decrypt",
        ),
    }
}

/// `dns.lookup`'s failure, worded the way Node words it: `getaddrinfo
/// ENOTFOUND <name>` with code `ENOTFOUND`. The system resolver the host
/// uses has one failure a caller acts on — the name did not resolve — so the
/// transient `EAI_AGAIN` collapses here rather than being guessed at from an
/// opaque `io::Error` errno.
fn dns_not_found(hostname: &str) -> NodeError {
    NodeError::new("ENOTFOUND", format!("getaddrinfo ENOTFOUND {hostname}"))
}

/// The literal directory prefix of a glob pattern.
///
/// `fs.globSync("sub/*.js")` only ever looks inside `sub`, so the walk
/// starts there instead of at `cwd`. A relative pattern walks from `cwd`;
/// an absolute one walks from the filesystem root, which is why the root
/// component is pushed for an absolute pattern and skipped for a relative
/// one.
fn glob_base(pattern: &str, cwd: &std::path::Path) -> PathBuf {
    let mut base = if std::path::Path::new(pattern).is_absolute() {
        PathBuf::from(std::path::MAIN_SEPARATOR.to_string())
    } else {
        cwd.to_path_buf()
    };
    for part in std::path::Path::new(pattern).components() {
        if matches!(part, std::path::Component::RootDir) {
            continue;
        }
        let text = part.as_os_str().to_string_lossy();
        if text.contains(['*', '?', '[', '{', '!']) {
            break;
        }
        base.push(part.as_os_str());
    }
    base
}

/// `fs.glob` / `fs.globSync` — the walk behind the op.
///
/// `globset` supplies the pattern language and `walkdir` the traversal, the
/// same pair `node:path`'s callers already pull in. Three Node rules are
/// layered on top and each is a documented divergence where it cannot be
/// expressed with the library:
///
/// * **dotfiles.** minimatch's `dot: false` (what `fs.glob` uses) refuses to
///   match a path segment that starts with `.`, and refuses to walk into a
///   dot directory. `globset` matches dotfiles unconditionally, so a
///   candidate with a dot-prefixed segment is dropped unless the pattern
///   itself spells a dot segment (`.*`, `**/.foo/*.js`). The recorded
///   behaviour is Node v24.16.0's for every pattern in
///   `tests/node_builtins.rs`; the divergence is a pattern like
///   `**/.*.js`, where Node would match a dot *directory* the host skips.
/// * **order.** The result is sorted by the returned path. Node's order is
///   the traversal order, which on APFS is lexical and on other filesystems
///   is not; sorting makes the answer deterministic instead of
///   filesystem-dependent.
/// * **the base itself.** minimatch's `**` matches zero segments, so
///   `globSync("**")` reports `.`; `globset` has no zero-segment match for
///   `.`, so the base directory is added for that one spelling.
///
/// Scope is enforced per pattern: the literal prefix is resolved through
/// [`FsConnector::resolve`], so a pattern pointing outside the extension's
/// roots matches nothing rather than reading the filesystem.
fn fs_glob(
    fs: &FsConnector,
    patterns: &[String],
    cwd: &std::path::Path,
) -> Result<Vec<String>, NodeError> {
    let mut out: Vec<String> = Vec::new();
    // Results are reported relative to the caller's `cwd`, so a caller that
    // hands in a symlinked spelling (`/var/...` on macOS) must not see
    // absolute paths whenever the connector resolved the prefix to the
    // real path (`/private/var/...`). Both sides are canonicalised here and
    // only the *relative* tail is handed back.
    let resolved_cwd = fs.resolve(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    for pattern in patterns {
        if pattern.is_empty() {
            return Err(NodeError::invalid("`pattern` must not be empty"));
        }
        let absolute = std::path::Path::new(pattern).is_absolute();
        // The literal prefix in the caller's own spelling, which is what an
        // absolute pattern is matched and reported against.
        let literal_base = glob_base(pattern, cwd);
        let resolved_base = match fs.resolve(&literal_base) {
            Ok(base) => base,
            // A pattern whose literal prefix does not exist matches
            // nothing; Node returns an empty array rather than throwing.
            Err(_) => continue,
        };
        let base_rel = resolved_base
            .strip_prefix(&resolved_cwd)
            .map(std::path::Path::to_path_buf)
            .unwrap_or_else(|_| resolved_base.clone());
        let mut builder = globset::GlobSetBuilder::new();
        let mut glob = globset::GlobBuilder::new(pattern);
        // minimatch's `*` never crosses a path separator; `**` does.
        glob.literal_separator(true);
        let compiled = glob
            .build()
            .map_err(|e| NodeError::invalid(format!("invalid glob pattern `{pattern}`: {e}")))?;
        builder.add(compiled);
        let set = builder
            .build()
            .map_err(|e| NodeError::invalid(format!("invalid glob pattern `{pattern}`: {e}")))?;
        let dot_mentioned = pattern.starts_with('.') || pattern.contains("/.");
        let add_base = matches!(pattern.trim_end_matches('/'), "**" | "**/**");
        for entry in walkdir::WalkDir::new(&resolved_base)
            .follow_links(false)
            .into_iter()
            .filter_map(Result::ok)
        {
            let path = entry.path();
            let relative = path.strip_prefix(&resolved_base).unwrap_or(path);
            if !dot_mentioned
                && relative
                    .components()
                    .any(|part| part.as_os_str().to_string_lossy().starts_with('.'))
            {
                continue;
            }
            // `Path::join("")` is not a no-op: it appends a separator, so
            // joining the empty tail would turn `notes.txt` into
            // `notes.txt/` and the pattern would never match the one file
            // it names. A literal pattern walks *from* the file it names,
            // so the empty tail is the common case, not the corner one —
            // and it is what made every relative glob pattern answer `[]`.
            let candidate = match path.strip_prefix(&resolved_base) {
                Ok(tail) if tail.as_os_str().is_empty() => {
                    if absolute {
                        literal_base.clone()
                    } else {
                        base_rel.clone()
                    }
                }
                Ok(tail) if absolute => literal_base.join(tail),
                Ok(tail) => base_rel.join(tail),
                Err(_) => path.to_path_buf(),
            };
            let text = if candidate.as_os_str().is_empty() {
                ".".to_string()
            } else {
                candidate.to_string_lossy().replace('\\', "/")
            };
            if set.is_match(&text) {
                out.push(text);
            }
        }
        if add_base {
            let base_text = if absolute {
                resolved_base.to_string_lossy().replace('\\', "/")
            } else {
                ".".to_string()
            };
            if !out.contains(&base_text) {
                out.push(base_text);
            }
        }
    }
    out.sort();
    out.dedup();
    Ok(out)
}

/// `fs.constants`, read off the platform rather than transcribed — with one
/// deliberate exception.
///
/// Node computes this table from libuv, which is itself a thin skin over the
/// platform's `fcntl.h` / `sys/stat.h`; the host reads the same headers
/// through `libc` (re-exported by `nix`, so it adds no dependency and no
/// `unsafe`), and only the libuv-defined names — the `UV_*` family and the
/// `COPYFILE_*` bits — are written out, because those are libuv ABI numbers
/// no system header has. The macOS recording in
/// `tests/fixtures/fs_constants_node.json` is the differential gate: a
/// transcription error in one of the shared names fails the test, and a
/// platform difference (Linux has no `O_SYMLINK`, macOS has no `O_NOATIME`)
/// is expressed by the `cfg` split rather than by a wrong number.
///
/// **The exception: the four flags the host acts on.** `O_CREAT`, `O_EXCL`,
/// `O_TRUNC` and `O_APPEND` are published with node's numbers — 512, 2048,
/// 1024 and 8 — on every platform, because a numeric `flags` word carrying
/// them is *interpreted* by the host, and a flag word that means `O_TRUNC`
/// on one machine and `O_APPEND` on another is a bug waiting for the second
/// machine. Node's own numbers are platform-dependent (Linux publishes 64,
/// 128, 512 and 1024 for these four), but the recording in
/// `tests/fixtures/fs_descriptors_node.json` is the port's definition of
/// node's behaviour and it carries node's macOS numbers, so those are the
/// numbers the host publishes everywhere. They are transcribed once, in
/// [`crate::fs_descriptors`], and translated onto the platform's own
/// `open(2)` bits when the file is opened. The flags the host refuses to
/// honour keep the platform's values, because nothing here interprets them
/// and the header is the honest source for them.
pub(crate) fn fs_constants_json() -> serde_json::Value {
    let mut map = serde_json::Map::new();
    #[cfg(unix)]
    {
        use nix::libc as c;
        macro_rules! constants {
            ($($name:literal => $value:expr),* $(,)?) => {
                $( map.insert($name.to_string(), serde_json::json!($value as i64)); )*
            };
        }
        constants!(
            // libuv's dirent types and symlink modes: ABI numbers with no
            // header, from `uv.h`.
            "UV_FS_SYMLINK_DIR" => 1i64,
            "UV_FS_SYMLINK_JUNCTION" => 2i64,
            "O_RDONLY" => c::O_RDONLY,
            "O_WRONLY" => c::O_WRONLY,
            "O_RDWR" => c::O_RDWR,
            "UV_DIRENT_UNKNOWN" => 0i64,
            "UV_DIRENT_FILE" => 1i64,
            "UV_DIRENT_DIR" => 2i64,
            "UV_DIRENT_LINK" => 3i64,
            "UV_DIRENT_FIFO" => 4i64,
            "UV_DIRENT_SOCKET" => 5i64,
            "UV_DIRENT_CHAR" => 6i64,
            "UV_DIRENT_BLOCK" => 7i64,
            "S_IFMT" => c::S_IFMT,
            "S_IFREG" => c::S_IFREG,
            "S_IFDIR" => c::S_IFDIR,
            "S_IFCHR" => c::S_IFCHR,
            "S_IFBLK" => c::S_IFBLK,
            "S_IFIFO" => c::S_IFIFO,
            "S_IFLNK" => c::S_IFLNK,
            "S_IFSOCK" => c::S_IFSOCK,
            "O_CREAT" => crate::fs_descriptors::O_CREAT,
            "O_EXCL" => crate::fs_descriptors::O_EXCL,
            // libuv defines `UV_FS_O_FILEMAP` only for Windows' memory-mapped
            // file flag and reports 0 everywhere else, which is this host.
            "UV_FS_O_FILEMAP" => 0i64,
            "O_NOCTTY" => c::O_NOCTTY,
            "O_TRUNC" => crate::fs_descriptors::O_TRUNC,
            "O_APPEND" => crate::fs_descriptors::O_APPEND,
            "O_DIRECTORY" => c::O_DIRECTORY,
            "O_NOFOLLOW" => c::O_NOFOLLOW,
            "O_SYNC" => c::O_SYNC,
            "O_DSYNC" => c::O_DSYNC,
            "O_NONBLOCK" => c::O_NONBLOCK,
            "S_IRWXU" => c::S_IRWXU,
            "S_IRUSR" => c::S_IRUSR,
            "S_IWUSR" => c::S_IWUSR,
            "S_IXUSR" => c::S_IXUSR,
            "S_IRWXG" => c::S_IRWXG,
            "S_IRGRP" => c::S_IRGRP,
            "S_IWGRP" => c::S_IWGRP,
            "S_IXGRP" => c::S_IXGRP,
            "S_IRWXO" => c::S_IRWXO,
            "S_IROTH" => c::S_IROTH,
            "S_IWOTH" => c::S_IWOTH,
            "S_IXOTH" => c::S_IXOTH,
            "F_OK" => c::F_OK,
            "R_OK" => c::R_OK,
            "W_OK" => c::W_OK,
            "X_OK" => c::X_OK,
            "UV_FS_COPYFILE_EXCL" => 1i64,
            "COPYFILE_EXCL" => 1i64,
            "UV_FS_COPYFILE_FICLONE" => 2i64,
            "COPYFILE_FICLONE" => 2i64,
            "UV_FS_COPYFILE_FICLONE_FORCE" => 4i64,
            "COPYFILE_FICLONE_FORCE" => 4i64,
        );
        // macOS-only flag. Linux has no `O_SYMLINK`, and Node on Linux does
        // not publish the name at all, so neither does this table.
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        map.insert(
            "O_SYMLINK".to_string(),
            serde_json::json!(c::O_SYMLINK as i64),
        );
        // Linux-only flag, same reasoning in the other direction.
        #[cfg(any(target_os = "linux", target_os = "android"))]
        map.insert(
            "O_NOATIME".to_string(),
            serde_json::json!(c::O_NOATIME as i64),
        );
    }
    #[cfg(not(unix))]
    {
        // The values Windows reports; the host does not build there today,
        // but the table has to be total rather than empty.
        macro_rules! constants {
            ($($name:literal => $value:expr),* $(,)?) => {
                $( map.insert($name.to_string(), serde_json::json!($value as i64)); )*
            };
        }
        constants!(
            "UV_FS_SYMLINK_DIR" => 1i64,
            "UV_FS_SYMLINK_JUNCTION" => 2i64,
            "O_RDONLY" => 0i64,
            "O_WRONLY" => 1i64,
            "O_RDWR" => 2i64,
            "UV_DIRENT_UNKNOWN" => 0i64,
            "UV_DIRENT_FILE" => 1i64,
            "UV_DIRENT_DIR" => 2i64,
            "UV_DIRENT_LINK" => 3i64,
            "UV_DIRENT_FIFO" => 4i64,
            "UV_DIRENT_SOCKET" => 5i64,
            "UV_DIRENT_CHAR" => 6i64,
            "UV_DIRENT_BLOCK" => 7i64,
            "S_IFMT" => 0o170000i64,
            "S_IFREG" => 0o100000i64,
            "S_IFDIR" => 0o040000i64,
            "S_IFCHR" => 0o020000i64,
            "S_IFBLK" => 0o060000i64,
            "S_IFIFO" => 0o010000i64,
            "S_IFLNK" => 0o120000i64,
            "S_IFSOCK" => 0o140000i64,
            "O_CREAT" => 0x100i64,
            "O_EXCL" => 0x400i64,
            "UV_FS_O_FILEMAP" => 0i64,
            "O_NOCTTY" => 0i64,
            "O_TRUNC" => 0x200i64,
            "O_APPEND" => 0x8i64,
            "O_DIRECTORY" => 0i64,
            "O_NOFOLLOW" => 0i64,
            "O_SYNC" => 0x08000000i64,
            "O_DSYNC" => 0x04000000i64,
            "O_NONBLOCK" => 0i64,
            "S_IRWXU" => 0o700i64,
            "S_IRUSR" => 0o400i64,
            "S_IWUSR" => 0o200i64,
            "S_IXUSR" => 0o100i64,
            "S_IRWXG" => 0o070i64,
            "S_IRGRP" => 0o040i64,
            "S_IWGRP" => 0o020i64,
            "S_IXGRP" => 0o010i64,
            "S_IRWXO" => 0o007i64,
            "S_IROTH" => 0o004i64,
            "S_IWOTH" => 0o002i64,
            "S_IXOTH" => 0o001i64,
            "F_OK" => 0i64,
            "R_OK" => 4i64,
            "W_OK" => 2i64,
            "X_OK" => 1i64,
            "UV_FS_COPYFILE_EXCL" => 1i64,
            "COPYFILE_EXCL" => 1i64,
            "UV_FS_COPYFILE_FICLONE" => 2i64,
            "COPYFILE_FICLONE" => 2i64,
            "UV_FS_COPYFILE_FICLONE_FORCE" => 4i64,
            "COPYFILE_FICLONE_FORCE" => 4i64,
        );
    }
    serde_json::Value::Object(map)
}

/// Node's fourteen `Stats` fields for one [`std::fs::Metadata`].
///
/// The derivation itself moved to [`crate::fs_stats`]; what is left here is
/// the name the op table already called. The old body answered eight keys
/// with three predicates mixed in and used the creation time for
/// `ctimeMs`, which made a `chmod` invisible — the module documentation
/// there records all three differences and why the timestamp arithmetic
/// cannot be folded into one division.
pub(crate) fn stat_json(meta: &std::fs::Metadata) -> serde_json::Value {
    crate::fs_stats::stats_json(meta)
}

/// Map a connector rejection onto the Node error shape.
///
/// The scope rejections get `EACCES` and keep the connector's own
/// message, which names the roots — a bare `EACCES` would leave an
/// extension author with no way to tell "the sandbox said no" from "the
/// file mode said no". The io-backed variants render exactly as
/// [`NodeError::io`] does, so a missing file still reads
/// `ENOENT: ..., open '/x'` and existing JS error handling keeps working.
fn fs_error(err: FsConnectorError, syscall: &str, path: &str) -> NodeError {
    fs_error_with(err, syscall, path, None)
}

/// `fs_error` for the one syscall whose envelope names both of its
/// arguments. See [`NodeError::io_ref`] for why the tail is load-bearing.
fn fs_error_pair(err: FsConnectorError, syscall: &str, path: &str, second: &str) -> NodeError {
    fs_error_with(err, syscall, path, Some(second))
}

fn fs_error_with(
    err: FsConnectorError,
    syscall: &str,
    path: &str,
    second: Option<&str>,
) -> NodeError {
    let source = match &err {
        FsConnectorError::Canonicalize { source, .. }
        | FsConnectorError::ReadOpen { source, .. }
        | FsConnectorError::ReadIo { source, .. }
        | FsConnectorError::Rename { source, .. }
        | FsConnectorError::WriteTmp { source, .. }
        | FsConnectorError::ReadDir { source, .. }
        | FsConnectorError::Stat { source, .. }
        | FsConnectorError::Mkdir { source, .. }
        | FsConnectorError::Delete { source, .. }
        | FsConnectorError::Open { source, .. }
        | FsConnectorError::Truncate { source, .. }
        | FsConnectorError::Link { source, .. } => Some(source),
        FsConnectorError::OutsideScope { .. }
        | FsConnectorError::SymlinkTraversal { .. }
        | FsConnectorError::WriteTooLarge { .. }
        | FsConnectorError::AtomicUnsupported => None,
    };
    match source {
        // The **original** error goes through, not a reconstruction. The
        // reconstruction — `io::Error::new(err.kind(), err.to_string())` —
        // was losing `raw_os_error()`: `Error::new` builds a custom error
        // that carries a `kind` and a string and no OS code, so every
        // errno outside `kind`'s coarse buckets fell through to the `EIO`
        // default. Opening a directory is errno 21, which has no
        // `ErrorKind`, so `fs.truncate` on a directory answered `EIO`
        // where node answers `EISDIR`. Rebuilding also meant printing the
        // connector's own diagnostic — `host_fs_open \`/private/var/...\`:
        // Is a directory (os error 21)` — as the message, which is a
        // sentence about this host's internals sitting where the
        // extension expects its own path and errno.
        Some(source) => NodeError::io_ref(source, syscall, path, second),
        None => {
            // A refused path is `EACCES`; a refused *size* is not an
            // access error, and reporting it as one would tell an
            // extension author to fix permissions when the fix is to
            // write less. `EFBIG` is what Node uses for the same case.
            let code = match err {
                FsConnectorError::WriteTooLarge { .. } => "EFBIG",
                _ => "EACCES",
            };
            NodeError {
                code: code.to_string(),
                message: err.to_string(),
                syscall: Some(syscall.to_string()),
                path: Some(path.to_string()),
                js_error_name: None,
                dom_code: 0,
            }
        }
    }
}

/// The process-level facts a `process.*` op answers from.
///
/// Only `uptime` and the engine half of `memoryUsage` need anything the op
/// cannot read for itself. `uptime` starts when this host was built, and the
/// engine's allocator numbers come from a snapshot maintained by a background
/// task — see [`crate::runtime::builtins::process::EngineMemory`] for why the
/// op cannot ask QuickJS directly.
#[derive(Debug, Clone)]
pub(crate) struct RuntimeFacts {
    /// When this host's runtime was constructed.
    pub(crate) started: Instant,
    /// The engine allocator snapshot `process.memoryUsage()` reads.
    pub(crate) memory: std::sync::Arc<crate::runtime::builtins::process::EngineMemory>,
}

/// `process.execPath` / `process.argv0`.
///
/// Read lazily by the install script because this answers to
/// [`Capability::Env`]: the executable path can name an install directory
/// the same way `os.homedir` names an account.
fn process_exec_identity() -> serde_json::Value {
    let exec_path = std::env::current_exe()
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_default();
    let argv0 = std::env::args().next().unwrap_or_else(|| {
        std::path::Path::new(&exec_path)
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
    });
    serde_json::json!({ "execPath": exec_path, "argv0": argv0 })
}

/// `process.ppid`.
#[cfg(unix)]
fn process_ppid() -> i64 {
    i64::from(nix::unistd::getppid().as_raw())
}

/// `process.ppid` where there is no unix parent id to read.
#[cfg(not(unix))]
fn process_ppid() -> i64 {
    0
}

/// The five account ids `process` publishes, from `getuid`'s family.
#[cfg(unix)]
fn process_credential(op: &str) -> Result<serde_json::Value, NodeError> {
    use nix::unistd;
    match op {
        "process.getuid" => Ok(serde_json::json!(unistd::getuid().as_raw())),
        "process.geteuid" => Ok(serde_json::json!(unistd::geteuid().as_raw())),
        "process.getgid" => Ok(serde_json::json!(unistd::getgid().as_raw())),
        "process.getegid" => Ok(serde_json::json!(unistd::getegid().as_raw())),
        "process.getgroups" => getgroups().map(|groups| serde_json::json!(groups)),
        other => Err(NodeError::new(
            "ERR_PI_OP_NOT_DECLARED",
            format!("unknown credential op '{other}'"),
        )),
    }
}

/// The supplementary group list, as raw gids.
///
/// Linux and the BSDs answer through `getgroups(2)`, which `nix` exposes
/// safely. macOS does not: `nix` compiles both `getgroups` and `getgrouplist`
/// out for Apple targets — the documented reason is that group membership
/// lives in `opendirectoryd` there — so the list this host can read without
/// an `unsafe` `libc` call is the primary group alone. The primary group is
/// always a member, so the answer is a subset of Node's rather than a wrong
/// answer; the divergence is registered in `tests/node_process.rs`.
#[cfg(unix)]
fn getgroups() -> Result<Vec<u32>, NodeError> {
    #[cfg(not(target_os = "macos"))]
    {
        nix::unistd::getgroups()
            .map(|groups| groups.iter().map(|group| group.as_raw()).collect())
            .map_err(|err| NodeError::new("ERR_PI_PROCESS_GETGROUPS", err.to_string()))
    }
    #[cfg(target_os = "macos")]
    {
        Ok(vec![nix::unistd::getgid().as_raw()])
    }
}

/// The account ids on platforms without a unix account interface.
#[cfg(not(unix))]
fn process_credential(op: &str) -> Result<serde_json::Value, NodeError> {
    Err(NodeError::new(
        "ERR_PI_PROCESS_UNSUPPORTED",
        format!("{op} needs a unix account interface this host build does not have"),
    ))
}

/// Dispatch one `node:*` op. Kept as a single table so the shim has one
/// import to talk to and the ops can be unit-tested directly.
///
/// Every `fs.*` arm goes through `fs` ([`FsConnector`]) rather than
/// calling `std::fs` itself, so the traversal, symlink and write-cap
/// rules are enforced in Rust — outside the trust domain of the shim
/// that is being checked. See [`crate::fs_connector`].
#[allow(clippy::too_many_arguments)]
fn node_call(
    op: &str,
    args: &serde_json::Value,
    fs: &FsConnector,
    payload: &NodePayload<'_>,
    facts: &RuntimeFacts,
    cwd: &std::path::Path,
    sqlite: &crate::sqlite::DatabaseRegistry,
    http2: &crate::http2_client::H2Registry,
) -> Result<serde_json::Value, NodeError> {
    match op {
        // -- fs ------------------------------------------------------------
        "fs.readFile" => {
            let path = crate::fs_paths::node_arg_path(cwd, args, "path")?;
            let bytes = fs
                .read(&path)
                .map_err(|e| fs_error(e, "open", &path.spelled().to_string_lossy()))?;
            Ok(serde_json::json!({ "base64": base64_encode(&bytes) }))
        }
        "fs.writeFile" | "fs.appendFile" => {
            let path = crate::fs_paths::node_arg_path(cwd, args, "path")?;
            // `text` is the UTF-8 fast path the prelude takes for a string
            // write, so the common case is one hostcall instead of a
            // `buffer.encode` / `buffer.decode` / write round trip. It
            // carries the same bytes `base64` would have: a Rust `str` is
            // UTF-8, and an ill-formed string never reaches here because
            // `__pi_file_payload` sends code units for that instead.
            let bytes = match args.get("text").and_then(|value| value.as_str()) {
                Some(text) => Cow::Borrowed(text.as_bytes()),
                None => {
                    let encoded = node_arg_str(args, "base64")?;
                    Cow::Owned(base64_decode(&encoded).ok_or_else(|| {
                        NodeError::invalid("`base64` argument is not valid base64")
                    })?)
                }
            };
            let append = op == "fs.appendFile" || node_arg_bool(args, "append");
            if append {
                fs.append(&path, &bytes)
                    .map_err(|e| fs_error(e, "write", &path.spelled().to_string_lossy()))?;
            } else {
                fs.write(&path, &bytes)
                    .map_err(|e| fs_error(e, "open", &path.spelled().to_string_lossy()))?;
            }
            Ok(serde_json::Value::Null)
        }
        "fs.exists" => {
            let path = crate::fs_paths::node_arg_path(cwd, args, "path")?;
            // `existsSync` follows symlinks (a dangling link is "missing")
            // and never throws — an out-of-scope path is "not there", not
            // an error, or the boolean would leak the scope boundary.
            Ok(serde_json::json!(fs.exists(&path)))
        }
        "fs.readdir" => {
            let path = crate::fs_paths::node_arg_path(cwd, args, "path")?;
            let entries = fs
                .list(&path)
                .map_err(|e| fs_error(e, "scandir", &path.spelled().to_string_lossy()))?;
            // Through `crate::fs_dir::Dirent` rather than a JSON literal
            // of its own, because `opendir(path).read()` and
            // `readdirSync(path, { withFileTypes: true })` return the same
            // class on node and an extension is entitled to compare them.
            // Two literals would agree until someone added a field to one.
            // The parent is the *spelled* path for the same reason
            // `fs.opendir` stores it: node reports the argument as it was
            // written.
            let spelled = path.spelled().to_string_lossy().into_owned();
            let mut out: Vec<serde_json::Value> = entries
                .into_iter()
                .map(|entry| {
                    crate::fs_dir::Dirent {
                        name: entry.name,
                        parent: spelled.clone(),
                        is_file: entry.is_file,
                        is_directory: entry.is_dir,
                        is_symbolic_link: entry.is_symlink,
                    }
                    .to_json()
                })
                .collect();
            // Node returns entries in readdir order, which is unspecified
            // but stable per filesystem; sort by name so JS-visible order
            // does not depend on inode layout (matches `readdirSync` on
            // ext4 in practice and keeps tests deterministic).
            out.sort_by(|a, b| {
                a["name"]
                    .as_str()
                    .unwrap_or_default()
                    .cmp(b["name"].as_str().unwrap_or_default())
            });
            Ok(serde_json::Value::Array(out))
        }
        "fs.stat" | "fs.lstat" => {
            let path = crate::fs_paths::node_arg_path(cwd, args, "path")?;
            let meta = if op == "fs.lstat" {
                fs.lstat_meta(&path)
            } else {
                fs.stat_meta(&path)
            }
            .map_err(|e| fs_error(e, "stat", &path.spelled().to_string_lossy()))?;
            Ok(stat_json(&meta))
        }
        "fs.symlink" => {
            // `target` is read as a *string* and never as a path: it is
            // what goes in the inode, and resolving it would refuse both
            // a dangling link and a link out of scope — two things node
            // creates without complaint. Nor is it *anchored*: a
            // relative target is resolved by the kernel against the
            // link's own directory, so rewriting it against the session
            // cwd would produce a link that means something else from
            // anywhere but here. `node_arg_path_unanchored` decodes a
            // `file:` URL and stops there.
            let target = crate::fs_paths::node_arg_path_unanchored(args, "target")?;
            let path = crate::fs_paths::node_arg_path(cwd, args, "path")?;
            let link_type = args.get("type").and_then(serde_json::Value::as_str);
            fs.symlink(&target, &path, link_type)
                .map_err(|e| fs_error(e, "symlink", &path.spelled().to_string_lossy()))?;
            Ok(serde_json::Value::Null)
        }
        "fs.readlink" => {
            let path = crate::fs_paths::node_arg_path(cwd, args, "path")?;
            // The answer is the string in the inode. It is sent as a
            // string rather than resolved, because `readlinkSync` on a
            // link made with a relative target returns that relative
            // target unchanged, and resolving it here would answer a
            // question nobody asked.
            let target = fs
                .readlink(&path)
                .map_err(|e| fs_error(e, "readlink", &path.spelled().to_string_lossy()))?;
            Ok(serde_json::Value::String(
                target.to_string_lossy().into_owned(),
            ))
        }
        "fs.link" => {
            // The two ends are decoded by name, not positionally: node's
            // error envelope puts the **source** in `err.path` for this
            // syscall (`ENOENT … link '<src>' -> '<dst>'`), and reading
            // them in the wrong order would name the destination for a
            // missing source — a path the caller never mistyped.
            let existing = crate::fs_paths::node_arg_path(cwd, args, "existingPath")?;
            let new_path = crate::fs_paths::node_arg_path(cwd, args, "newPath")?;
            fs.link(&existing, &new_path).map_err(|e| {
                fs_error_pair(
                    e,
                    "link",
                    &existing.spelled().to_string_lossy(),
                    &new_path.spelled().to_string_lossy(),
                )
            })?;
            Ok(serde_json::Value::Null)
        }
        "fs.truncate" => {
            let path = crate::fs_paths::node_arg_path(cwd, args, "path")?;
            // The length is validated in the fragment, against node's own
            // grammar, and arrives here already an integer. The `as u64`
            // is therefore a narrowing that cannot lose anything — the
            // fragment is what refuses a negative or a float, because
            // `ERR_OUT_OF_RANGE` is an argument error and this channel
            // has no way to raise one.
            let length = args
                .get("length")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0);
            // Syscall `open`, not `truncate`: see
            // `fs_connector::truncate`'s doc comment. Node's own
            // `truncateSync(missing)` says `ENOENT … open`, and a
            // differently-named syscall here would be a divergence a
            // caller branching on `err.syscall` could act on.
            //
            // The `ftruncate(2)` half is a different syscall and node
            // names it as such: `err.syscall` is `ftruncate` and `err.path`
            // is undefined, because that call had a descriptor and not a
            // path. It is the half that fails when the filesystem refuses
            // the length — a truncation past the filesystem's maximum, say.
            fs.truncate(&path, length).map_err(|e| match &e {
                FsConnectorError::Truncate { source, .. } => {
                    NodeError::io_ref_without_path(source, "ftruncate")
                }
                _ => fs_error(e, "open", &path.spelled().to_string_lossy()),
            })?;
            Ok(serde_json::Value::Null)
        }
        "fs.mkdir" => {
            let path = crate::fs_paths::node_arg_path(cwd, args, "path")?;
            if node_arg_bool(args, "recursive") {
                fs.mkdir(&path)
                    .map_err(|e| fs_error(e, "mkdir", &path.spelled().to_string_lossy()))?;
            } else {
                // Node's non-recursive mkdir is `create_dir`: it fails
                // with EEXIST rather than succeeding quietly.
                let resolved = fs
                    .resolve_for_create(&path)
                    .map_err(|e| fs_error(e, "mkdir", &path.spelled().to_string_lossy()))?;
                std::fs::create_dir(&resolved)
                    .map_err(|e| NodeError::io(e, "mkdir", &path.spelled().to_string_lossy()))?;
            }
            Ok(serde_json::Value::Null)
        }
        "fs.unlink" => {
            let path = crate::fs_paths::node_arg_path(cwd, args, "path")?;
            fs.unlink(&path)
                .map_err(|e| fs_error(e, "unlink", &path.spelled().to_string_lossy()))?;
            Ok(serde_json::Value::Null)
        }
        "fs.rmdir" => {
            let path = crate::fs_paths::node_arg_path(cwd, args, "path")?;
            fs.rmdir(&path)
                .map_err(|e| fs_error(e, "rmdir", &path.spelled().to_string_lossy()))?;
            Ok(serde_json::Value::Null)
        }
        "fs.rm" => {
            let path = crate::fs_paths::node_arg_path(cwd, args, "path")?;
            let force = node_arg_bool(args, "force");
            let recursive = node_arg_bool(args, "recursive");
            // Resolve first so an out-of-scope rm is refused before any
            // metadata lookup tells the caller whether it exists.
            let resolved = match fs.resolve(&path) {
                Ok(resolved) => resolved,
                Err(e) => {
                    if force {
                        return Ok(serde_json::Value::Null);
                    }
                    // Node's `rm` reaches the path through `lstat` first, so
                    // a path that is not there at all is reported as the
                    // stat that failed — `ENOENT … lstat 'nope.txt'`. This
                    // arm is reached *before* the `symlink_metadata` below,
                    // which is why the `lstat` label has to be chosen here
                    // and not there.
                    //
                    // A scope refusal keeps `rm`: it has no node equivalent
                    // to match, and naming the syscall the caller actually
                    // asked for is the more useful of the two. The resolve
                    // still runs first either way, so an out-of-scope `rm`
                    // is refused before any metadata lookup can tell the
                    // caller whether the path exists.
                    let syscall = match &e {
                        FsConnectorError::Canonicalize { .. } => "lstat",
                        _ => "rm",
                    };
                    return Err(fs_error(e, syscall, &path.spelled().to_string_lossy()));
                }
            };
            let meta = std::fs::symlink_metadata(&resolved);
            match meta {
                Ok(meta) if meta.is_dir() => {
                    if recursive {
                        std::fs::remove_dir_all(&resolved).map_err(|e| {
                            NodeError::io(e, "rm", &path.spelled().to_string_lossy())
                        })?;
                    } else {
                        std::fs::remove_dir(&resolved).map_err(|e| {
                            NodeError::io(e, "rm", &path.spelled().to_string_lossy())
                        })?;
                    }
                }
                Ok(_) => {
                    std::fs::remove_file(&resolved)
                        .map_err(|e| NodeError::io(e, "rm", &path.spelled().to_string_lossy()))?;
                }
                Err(e) if force && e.kind() == std::io::ErrorKind::NotFound => {}
                // `lstat`, not `rm`: node's `rm` stats the entry before
                // deciding between `unlink` and `rmdir`, so a missing path
                // surfaces as the stat that failed. The removal failures
                // above keep `rm`, which is what node reports for those
                // (a non-recursive `rm` of a populated directory is
                // `ERR_FS_EISDIR` with `syscall: 'rm'`).
                Err(e) => return Err(NodeError::io(e, "lstat", &path.spelled().to_string_lossy())),
            }
            Ok(serde_json::Value::Null)
        }
        "fs.rename" => {
            let from = crate::fs_paths::node_arg_path(cwd, args, "from")?;
            let to = crate::fs_paths::node_arg_path(cwd, args, "to")?;
            fs.rename(&from, &to)
                .map_err(|e| fs_error(e, "rename", &from.spelled().to_string_lossy()))?;
            Ok(serde_json::Value::Null)
        }
        "fs.copyFile" => {
            let from = crate::fs_paths::node_arg_path(cwd, args, "from")?;
            let to = crate::fs_paths::node_arg_path(cwd, args, "to")?;
            fs.copy(&from, &to)
                .map_err(|e| fs_error(e, "copyfile", &from.spelled().to_string_lossy()))?;
            Ok(serde_json::Value::Null)
        }
        "fs.realpath" => {
            let path = crate::fs_paths::node_arg_path(cwd, args, "path")?;
            let resolved = fs
                .realpath(&path)
                .map_err(|e| fs_error(e, "realpath", &path.spelled().to_string_lossy()))?;
            Ok(serde_json::json!(resolved.to_string_lossy()))
        }
        "fs.chmod" => {
            let path = crate::fs_paths::node_arg_path(cwd, args, "path")?;
            let mode = node_arg_i64(args, "mode")?;
            // Node accepts any 32-bit int for the mode and lets the kernel
            // mask it; the file-type bits are what `chmod` must not carry
            // through, so the range is the permission bits Node's own
            // `parseFileMode` produces.
            if !(0..=0o7777).contains(&mode) {
                return Err(NodeError::invalid(
                    "`mode` must be an integer in the range 0..0o7777",
                ));
            }
            let resolved = fs
                .resolve(&path)
                .map_err(|e| fs_error(e, "chmod", &path.spelled().to_string_lossy()))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&resolved, std::fs::Permissions::from_mode(mode as u32))
                    .map_err(|e| NodeError::io(e, "chmod", &path.spelled().to_string_lossy()))?;
            }
            #[cfg(not(unix))]
            {
                // Windows has no mode bits; Node's chmod is a no-op there
                // except for the read-only bit, which `set_permissions`
                // cannot express either way, so the resolved path is only
                // here to keep the scope check honest.
                let _ = resolved;
            }
            Ok(serde_json::Value::Null)
        }
        "fs.utimes" => {
            let path = crate::fs_paths::node_arg_path(cwd, args, "path")?;
            let atime = node_arg_f64(args, "atime")?;
            let mtime = node_arg_f64(args, "mtime")?;
            let resolved = fs
                .resolve(&path)
                .map_err(|e| fs_error(e, "utime", &path.spelled().to_string_lossy()))?;
            filetime::set_file_times(&resolved, unix_seconds(atime), unix_seconds(mtime))
                .map_err(|e| NodeError::io(e, "utime", &path.spelled().to_string_lossy()))?;
            Ok(serde_json::Value::Null)
        }
        "fs.mkdtemp" => {
            let prefix = node_arg_str(args, "prefix")?;
            // `uv_fs_mkdtemp` appends six random characters to the *string*
            // it is handed and `mkdir`s the result, so the split is textual:
            // the parent is everything up to and including the last
            // separator, and the name prefix is what follows it (empty when
            // the prefix ends in a separator).
            let (parent, name) = match prefix.rfind(std::path::is_separator) {
                Some(index) => (&prefix[..=index], &prefix[index + 1..]),
                None => ("", prefix.as_str()),
            };
            // A bare prefix (`mkdtempSync("tmp-")`) has no parent text at
            // all, and the old `"."` fallback resolved it through
            // `resolve_for_create` — i.e. against the *host process's*
            // directory, not the session's, so the temporary landed
            // somewhere `process.cwd()` does not name. Both the empty
            // case and a relative parent are anchored here.
            let parent = if parent.is_empty() {
                cwd.to_path_buf()
            } else {
                crate::fs_paths::anchor(cwd, std::path::Path::new(parent))
            };
            let resolved_parent = fs
                .resolve_for_create(&parent)
                .map_err(|e| fs_error(e, "mkdtemp", &prefix))?;
            let mut builder = tempfile::Builder::new();
            builder.prefix(name);
            // `uv_fs_mkdtemp` creates the directory with mode 0700, not the
            // process umask's idea of a directory, so the builder has to be
            // told explicitly on the platforms that have mode bits.
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                builder.permissions(std::fs::Permissions::from_mode(0o700));
            }
            let dir = builder
                .tempdir_in(&resolved_parent)
                .map_err(|e| NodeError::io(e, "mkdtemp", &prefix))?;
            let kept = dir.keep();
            let generated = kept
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            let suffix = generated.get(name.len()..).unwrap_or("");
            // Node hands back the caller's own spelling with the random
            // suffix appended — no `realpath`, so `/var/...` stays `/var/...`
            // even where the connector resolved it to `/private/var/...`.
            Ok(serde_json::json!(format!("{prefix}{suffix}")))
        }
        "fs.glob" => {
            let patterns: Vec<String> = match args.get("pattern") {
                Some(serde_json::Value::String(one)) => vec![one.clone()],
                Some(serde_json::Value::Array(items)) => items
                    .iter()
                    .map(|item| {
                        item.as_str().map(str::to_string).ok_or_else(|| {
                            NodeError::invalid("`pattern` must be a string or an array of strings")
                        })
                    })
                    .collect::<Result<_, _>>()?,
                _ => {
                    return Err(NodeError::invalid(
                        "`pattern` must be a string or an array of strings",
                    ))
                }
            };
            // The `cwd` option is itself a path argument, so it is
            // anchored the same way. The no-option fallback is the
            // session's directory because that is what `process.cwd()`
            // reports to this extension — the old fallback was
            // `std::env::current_dir()`, the *host process's* directory,
            // which is how a glob could walk a different tree than
            // `path.resolve` named.
            let glob_cwd: PathBuf = match args.get("cwd").and_then(|value| value.as_str()) {
                Some(_) => crate::fs_paths::node_arg_path(cwd, args, "cwd")?
                    .resolved()
                    .to_path_buf(),
                None => cwd.to_path_buf(),
            };
            let matches = fs_glob(fs, &patterns, &glob_cwd)?;
            Ok(serde_json::Value::Array(
                matches.into_iter().map(serde_json::Value::String).collect(),
            ))
        }
        "fs.constants" => Ok(fs_constants_json()),

        // The `node:http` constant tables. Pure data, no host fact in it,
        // so it is served straight from the op table -- the same treatment
        // `fs.constants` gets. The listener half is not here: it is the
        // `host_http_*` imports, gated on `Capability::Http` at the call.
        "http.constants" => Ok(crate::runtime::builtins::http::constants_json()),

        // -- typebox ---------------------------------------------------------
        //
        // The two derivations in the schema builder that are rules rather
        // than object literals. `typebox.enum` is handed the caller's own
        // `Object.keys` order beside the map, because `serde_json::Map` is
        // sorted and a sorted enum is a different schema -- see
        // `src/runtime/builtins/typebox.rs`.
        "typebox.enum" => {
            let order = args["order"]
                .as_array()
                .map(|values| {
                    values
                        .iter()
                        .filter_map(|value| value.as_str().map(str::to_string))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let members = crate::runtime::builtins::typebox::enum_members(
                &order,
                args.get("values").unwrap_or(&serde_json::Value::Null),
            );
            Ok(serde_json::json!(members))
        }
        "typebox.recordKeys" => {
            // `null` is the answer, not an empty list: an empty list would be
            // `Record(Type.Literal(""), …)`, a one-key record, and the
            // fragment has to tell "no literal keys" from "a literal key set
            // that happens to be empty".
            Ok(serde_json::json!(
                crate::runtime::builtins::typebox::literal_keys_of(
                    args.get("schema").unwrap_or(&serde_json::Value::Null)
                )
            ))
        }

        // -- os ------------------------------------------------------------
        "os.homedir" => Ok(serde_json::json!(home_dir())),
        // `os.userInfo()` — the account the host runs as. Same disclosure
        // class as `os.homedir` (gated with it above): the uid/gid come from
        // `getuid`'s family, which `process.getuid` already publishes, and
        // the two strings are the environment's own account variables.
        "os.userInfo" => {
            #[cfg(unix)]
            let (username, uid, gid, shell) = (
                std::env::var("USER")
                    .or_else(|_| std::env::var("LOGNAME"))
                    .unwrap_or_default(),
                i64::from(nix::unistd::getuid().as_raw()),
                i64::from(nix::unistd::getgid().as_raw()),
                std::env::var("SHELL").ok(),
            );
            #[cfg(not(unix))]
            let (username, uid, gid, shell) = (
                std::env::var("USERNAME").unwrap_or_default(),
                -1i64,
                -1i64,
                None::<String>,
            );
            Ok(serde_json::json!({
                "username": username,
                "uid": uid,
                "gid": gid,
                "shell": shell,
                "homedir": home_dir(),
            }))
        }
        "os.tmpdir" => Ok(serde_json::json!(tmp_dir())),
        "os.platform" => Ok(serde_json::json!(host_platform())),
        "os.arch" => Ok(serde_json::json!(std::env::consts::ARCH)),
        "os.type" => Ok(serde_json::json!(host_os_type())),
        "os.eol" => Ok(serde_json::json!(host_eol())),
        "os.hostname" => Ok(serde_json::json!(host_name())),
        "os.release" => Ok(serde_json::json!(uname_release())),
        "os.version" => Ok(serde_json::json!(uname_version())),
        // Machine facts an extension reads to size its own work: how much
        // memory there is, how long the machine has been up, how loaded it
        // is, how many cores to spread across. Every one of these is a
        // reading of the host the extension is already running inside — the
        // same disclosure class as `os.hostname` and `os.release`, so they
        // are gated together with those rather than waved through.
        "os.totalmem" => Ok(serde_json::json!(os_total_memory())),
        "os.freemem" => Ok(serde_json::json!(os_available_memory())),
        "os.uptime" => Ok(serde_json::json!(os_uptime_seconds())),
        "os.loadavg" => Ok(serde_json::json!(os_load_average())),
        "os.availableParallelism" => Ok(serde_json::json!(os_available_parallelism())),
        "os.machine" => Ok(serde_json::json!(os_machine())),
        "os.cpus" => Ok(serde_json::json!(os_cpus())),

        // -- dns -----------------------------------------------------------
        // `lookup` is `getaddrinfo`, the system resolver — the same call
        // `node:net`'s dial makes. The host deduplicates and family-filters;
        // the fragment decides `all`-vs-first. Every failure is Node's
        // `getaddrinfo ENOTFOUND <name>` with code `ENOTFOUND`, because a
        // name that does not resolve is the only failure this resolver
        // produces that a caller can act on.
        "dns.lookup" => {
            let hostname = node_arg_str(args, "hostname")?;
            let requested_family = args
                .get("family")
                .and_then(|value| value.as_i64())
                .unwrap_or(0);
            let resolved = std::net::ToSocketAddrs::to_socket_addrs(&(hostname.as_str(), 0u16))
                .map_err(|_| dns_not_found(&hostname))?;
            let mut seen: Vec<(String, u32)> = Vec::new();
            for address in resolved {
                let family: u32 = if address.is_ipv4() { 4 } else { 6 };
                if requested_family != 0 && requested_family as u32 != family {
                    continue;
                }
                let address = address.ip().to_string();
                if !seen.iter().any(|(known, _)| *known == address) {
                    seen.push((address, family));
                }
            }
            if seen.is_empty() {
                return Err(dns_not_found(&hostname));
            }
            let addresses: Vec<serde_json::Value> = seen
                .into_iter()
                .map(
                    |(address, family)| serde_json::json!({ "address": address, "family": family }),
                )
                .collect();
            Ok(serde_json::json!({ "addresses": addresses }))
        }

        // -- process -------------------------------------------------------
        "process.env" => {
            let mut map = serde_json::Map::new();
            for (key, value) in std::env::vars() {
                map.insert(key, serde_json::Value::String(value));
            }
            Ok(serde_json::Value::Object(map))
        }
        "process.cwd" => Ok(serde_json::json!(std::env::current_dir()
            .map(|dir| dir.to_string_lossy().to_string())
            .unwrap_or_else(|_| "/".to_string()))),
        "process.platform" => Ok(serde_json::json!(host_platform())),
        "process.arch" => Ok(serde_json::json!(std::env::consts::ARCH)),
        "process.pid" => Ok(serde_json::json!(std::process::id())),
        "process.ppid" => Ok(serde_json::json!(process_ppid())),
        // The clocks. `uptime` counts from this host's construction and
        // `hrtime` is `CLOCK_MONOTONIC`, which is the clock Node's
        // `uv_hrtime` reads, so the two runtimes' values are comparable.
        "process.uptime" => Ok(serde_json::json!(host_process::uptime(facts.started))),
        "process.hrtime" => {
            let (sec, nsec) = host_process::hrtime();
            Ok(serde_json::json!({ "sec": sec, "nsec": nsec }))
        }
        // `getrusage(RUSAGE_SELF)` is the same source Node's `uv_getrusage`
        // reads, so a caller that diffs two readings gets the interval Node
        // would report.
        "process.cpuUsage" => Ok(host_process::cpu_usage()),
        "process.resourceUsage" => Ok(host_process::resource_usage()),
        // `rss` is the live resident set (`sysinfo`), and the four engine
        // fields are QuickJS's allocator accounting.
        "process.memoryUsage" => Ok(host_process::memory_usage(&facts.memory)),
        "process.availableMemory" => Ok(serde_json::json!(host_process::available_memory())),
        // The executable path is host identity, so it answers to `Env` the
        // way `os.homedir` does. The install script reads it lazily, so a
        // host that withholds `env` still boots.
        "process.exec" => Ok(process_exec_identity()),
        "process.getuid" | "process.geteuid" | "process.getgid" | "process.getegid"
        | "process.getgroups" => process_credential(op),

        // -- crypto --------------------------------------------------------
        "crypto.randomBytes" => {
            let count = args
                .get("count")
                .and_then(|value| value.as_u64())
                .ok_or_else(|| NodeError::invalid("missing numeric argument `count`"))?;
            let mut bytes = vec![0u8; count as usize];
            getrandom_fill(&mut bytes)?;
            Ok(serde_json::json!({ "base64": base64_encode(&bytes) }))
        }

        // -- node:sqlite -----------------------------------------------------
        //
        // Five ops over one registry: open / exec / prepare / run-all-get /
        // close. The statements carry their SQL rather than a prepared
        // handle (see `crate::sqlite` for why), so `sqlite.query` is the
        // one op behind all three of node's statement methods.
        "sqlite.open" => {
            let path = node_arg_str(args, "path")?;
            let handle = sqlite.open(&path).map_err(sqlite_error)?;
            Ok(serde_json::json!({ "handle": handle }))
        }
        "sqlite.exec" => {
            let handle = sqlite_handle(args, "handle")?;
            let sql = node_arg_str(args, "sql")?;
            sqlite.exec(handle, &sql).map_err(sqlite_error)?;
            Ok(serde_json::Value::Null)
        }
        "sqlite.prepare" => {
            let handle = sqlite_handle(args, "handle")?;
            let sql = node_arg_str(args, "sql")?;
            let statement = sqlite.prepare(handle, &sql).map_err(sqlite_error)?;
            Ok(serde_json::json!({ "statement": statement }))
        }
        "sqlite.query" => {
            let handle = sqlite_handle(args, "handle")?;
            let statement = sqlite_handle(args, "statement")?;
            let params = args
                .get("params")
                .cloned()
                .unwrap_or(serde_json::Value::Null);
            let mode = match node_arg_str(args, "mode")?.as_str() {
                "all" => crate::sqlite::StatementMode::All,
                "get" => crate::sqlite::StatementMode::Get,
                "run" => crate::sqlite::StatementMode::Run,
                other => {
                    return Err(NodeError::invalid(format!(
                        "`mode` must be run, all or get, not `{other}`"
                    )))
                }
            };
            sqlite
                .execute(handle, statement, &params, mode)
                .map_err(sqlite_error)
        }
        "sqlite.close" => {
            let handle = sqlite_handle(args, "handle")?;
            sqlite.close(handle).map_err(sqlite_error)?;
            Ok(serde_json::Value::Null)
        }
        "crypto.x509" => {
            // `crypto.X509Certificate`'s parser. The DER walk is
            // `crate::x509` over `x509-cert`; this op is the JSON face of it.
            let bytes = node_arg_bytes(args, "base64")?;
            let info = crate::x509::parse(&bytes)
                .map_err(|error| NodeError::new("ERR_CRYPTO_INVALID_CERT", error.0))?;
            let alt_names: Vec<serde_json::Value> = info
                .alt_names
                .iter()
                .map(|name| match name {
                    crate::x509::AltName::Dns(value) => {
                        serde_json::json!({ "kind": "dns", "value": value })
                    }
                    crate::x509::AltName::Email(value) => {
                        serde_json::json!({ "kind": "email", "value": value })
                    }
                    crate::x509::AltName::Ip(value) => {
                        serde_json::json!({ "kind": "ip", "value": value })
                    }
                })
                .collect();
            Ok(serde_json::json!({
                "subject": info.subject,
                "issuer": info.issuer,
                "validFrom": info.valid_from,
                "validTo": info.valid_to,
                "serialNumber": info.serial_number,
                "fingerprint": info.fingerprint,
                "fingerprint256": info.fingerprint256,
                "fingerprint512": info.fingerprint512,
                "ca": info.ca,
                "subjectAltName": info.subject_alt_name,
                "altNames": alt_names,
                "rawBase64": base64_encode(&info.raw),
            }))
        }
        // -- node:http2 ------------------------------------------------------
        //
        // Five ops over one registry. The session's own events travel the
        // other way, through `host_http2_connect`'s callback, because a
        // session is a live object rather than a request/response pair.
        "http2.request" => {
            let session = sqlite_handle(args, "session")?;
            let headers: Vec<(String, String)> = args
                .get("headers")
                .and_then(serde_json::Value::as_array)
                .map(|pairs| {
                    pairs
                        .iter()
                        .filter_map(|pair| {
                            let name = pair.get("name")?.as_str()?;
                            let value = pair.get("value")?.as_str()?;
                            Some((name.to_string(), value.to_string()))
                        })
                        .collect()
                })
                .unwrap_or_default();
            let end_stream = args
                .get("endStream")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);
            let stream = http2
                .request(session, headers, end_stream)
                .map_err(|error| {
                    NodeError::new(error.code.unwrap_or("ERR_HTTP2_ERROR"), error.message)
                })?;
            Ok(serde_json::json!({ "stream": stream }))
        }
        "http2.write" => {
            let session = sqlite_handle(args, "session")?;
            let stream = sqlite_handle(args, "stream")?;
            let bytes = node_arg_bytes(args, "base64")?;
            http2.write(session, stream, bytes).map_err(|error| {
                NodeError::new(error.code.unwrap_or("ERR_HTTP2_ERROR"), error.message)
            })?;
            Ok(serde_json::Value::Null)
        }
        "http2.end" => {
            let session = sqlite_handle(args, "session")?;
            let stream = sqlite_handle(args, "stream")?;
            http2.end(session, stream).map_err(|error| {
                NodeError::new(error.code.unwrap_or("ERR_HTTP2_ERROR"), error.message)
            })?;
            Ok(serde_json::Value::Null)
        }
        "http2.reset" => {
            let session = sqlite_handle(args, "session")?;
            let stream = sqlite_handle(args, "stream")?;
            let code = args
                .get("code")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(8) as u32;
            http2.reset(session, stream, code).map_err(|error| {
                NodeError::new(error.code.unwrap_or("ERR_HTTP2_ERROR"), error.message)
            })?;
            Ok(serde_json::Value::Null)
        }
        "http2.close" => {
            let session = sqlite_handle(args, "session")?;
            http2.close(session).map_err(|error| {
                NodeError::new(error.code.unwrap_or("ERR_HTTP2_ERROR"), error.message)
            })?;
            Ok(serde_json::Value::Null)
        }
        "tls.ciphers" => {
            // `tls.getCiphers()`. The names come from rustls's own provider
            // rather than a list typed into the fragment, so the answer is a
            // fact about this build instead of a claim about it.
            let provider = rustls::crypto::ring::default_provider();
            let ciphers: Vec<serde_json::Value> = provider
                .cipher_suites
                .iter()
                .map(|suite| serde_json::Value::String(format!("{:?}", suite.suite())))
                .collect();
            Ok(serde_json::json!({ "ciphers": ciphers }))
        }
        "schema.validate" => {
            // `typebox/value`'s `Check` / `Errors` and `typebox/compile`'s
            // `Compile` — the same JSON Schema validation the tool-parameter
            // path needs, reached from JavaScript. The validator is the
            // `jsonschema` crate (a workspace dependency that had been
            // declared and unused), so the dialect is a library's and not a
            // subset this host invented.
            //
            // The schema crosses as JSON and is compiled per call. That is
            // the honest shape for an op that cannot cache: a schema is a
            // live JavaScript object on the caller's side, and caching by
            // JSON text would need a key this side has no way to invalidate.
            // `typebox/compile`'s `Compile(schema)` is the caller-facing
            // cache — it closes over the schema once — so the repeated work
            // is paid once per `Compile`, not once per `Check`.
            let schema = node_arg_value(args, "schema")?;
            let value = args
                .get("value")
                .cloned()
                .unwrap_or(serde_json::Value::Null);
            // `jsonschema` 0.18's entry point — the crate the workspace
            // already pins. Compiling per call is what `Compile` amortises.
            let compiled = jsonschema::JSONSchema::compile(&schema).map_err(|error| {
                NodeError::invalid(format!("the schema could not be compiled: {error}"))
            })?;
            let mut errors: Vec<serde_json::Value> = Vec::new();
            if let Err(iterator) = compiled.validate(&value) {
                for error in iterator {
                    errors.push(serde_json::json!({
                        "instancePath": error.instance_path.to_string(),
                        "message": error.to_string(),
                    }));
                }
            }
            Ok(serde_json::json!({
                "valid": errors.is_empty(),
                "errors": errors,
            }))
        }
        "crypto.digest" => {
            // `crypto.subtle.digest` / `createHash` symmetric backing: the
            // shim buffers the message and asks for one digest. The digest
            // itself is the RustCrypto `sha1` / `sha2` crates; only the
            // Node/WebCrypto name mapping lives in `crate::digest`.
            //
            // `outputLength` is the XOF's only parameter, and the shim has
            // already refused a non-XOF that names one (Node's refusal is an
            // OpenSSL error at *construction*, before any message exists, so
            // it cannot be raised from here). Its absence means the
            // algorithm's own default, which for an XOF is Node's 16 / 32 and
            // for everything else the digest itself.
            let argument = node_arg_str(args, "algorithm")?;
            let algorithm = crate::digest::Algorithm::parse(&argument).ok_or_else(|| {
                NodeError::invalid(format!("unsupported digest algorithm `{argument}`"))
            })?;
            let bytes = node_arg_bytes(args, "base64")?;
            let digested = match args.get("outputLength").and_then(|value| value.as_u64()) {
                Some(length) => crate::digest::digest_xof(
                    algorithm,
                    &bytes,
                    usize::try_from(length).map_err(|_| {
                        NodeError::invalid("`outputLength` exceeds this host's address space")
                    })?,
                ),
                None => crate::digest::digest(algorithm, &bytes),
            };
            Ok(serde_json::json!({ "base64": base64_encode(&digested) }))
        }

        "crypto.pbkdf2" => {
            // PBKDF2 (RFC 8018). The digest defaults to SHA-1 because that
            // is Node's default, and the four-argument
            // `pbkdf2(password, salt, iterations, keylen)` form — which never
            // names a digest at all — is the call every corpus makes, so the
            // default is load-bearing rather than cosmetic.
            let digest = node_arg_str_or(args, "digest", crate::kdf::PBKDF2_DEFAULT_DIGEST);
            let algorithm = crate::digest::Algorithm::parse(&digest).ok_or_else(|| {
                NodeError::invalid(format!("unsupported PBKDF2 digest `{digest}`"))
            })?;
            let password = node_arg_bytes(args, "passwordBase64")?;
            let salt = node_arg_bytes(args, "saltBase64")?;
            let iterations = u32::try_from(node_arg_u64(args, "iterations")?)
                .map_err(|_| NodeError::invalid("`iterations` exceeds the PBKDF2 ceiling"))?;
            let keylen = node_arg_u64(args, "keylen")? as usize;
            let mut out = vec![0u8; keylen];
            // A SHAKE PRF is refused here rather than above: the shim answers
            // `Deriving bits failed` before reaching the op, so this is the
            // backstop for any future caller that does not.
            crate::kdf::pbkdf2(algorithm, &password, &salt, iterations, &mut out)
                .map_err(|_| NodeError::invalid("an extendable-output function has no PRF"))?;
            Ok(serde_json::json!({ "base64": base64_encode(&out) }))
        }

        "crypto.hkdf" => {
            // HKDF (RFC 5869). `keylen` is required in Node's signature but
            // RFC 5869 makes it optional ("L = HashLen"), so the shim fills
            // the default and this op never has to guess.
            let digest = node_arg_str(args, "digest")?;
            let algorithm = crate::digest::Algorithm::parse(&digest)
                .ok_or_else(|| NodeError::invalid(format!("unsupported HKDF digest `{digest}`")))?;
            let ikm = node_arg_bytes(args, "ikmBase64")?;
            let salt = node_arg_bytes(args, "saltBase64")?;
            let info = node_arg_bytes(args, "infoBase64")?;
            let keylen = node_arg_u64(args, "keylen")? as usize;
            let mut out = vec![0u8; keylen];
            crate::kdf::hkdf(algorithm, &ikm, &salt, &info, &mut out).map_err(
                |error| match error {
                    crate::kdf::DeriveError::OutputTooLong => {
                        NodeError::invalid("HKDF output longer than 255 blocks of the digest")
                    }
                    crate::kdf::DeriveError::NeedsFixedLength => {
                        NodeError::invalid("an extendable-output function has no HashLen")
                    }
                },
            )?;
            Ok(serde_json::json!({ "base64": base64_encode(&out) }))
        }

        "crypto.scrypt" => {
            // scrypt (RFC 7914). `maxmem` is checked against the RFC's own
            // memory formula *before* `Params::new`, because the formula is
            // what bounds the request — a limit checked after allocation
            // bounds nothing. Node's default is 32 MiB and its default
            // parameters need 16 MiB, so the default call is legal.
            let rejected =
                || NodeError::new("ERR_CRYPTO_INVALID_SCRYPT_PARAMS", "Invalid scrypt params");
            let password = node_arg_bytes(args, "passwordBase64")?;
            let salt = node_arg_bytes(args, "saltBase64")?;
            let keylen = node_arg_u64(args, "keylen")? as usize;
            let (log_n, r, p) = scrypt_params(args)?;
            if crate::kdf::scrypt_memory(log_n, r, p) > u128::from(maxmem(args)) {
                return Err(rejected());
            }
            let mut out = vec![0u8; keylen];
            crate::kdf::scrypt(&password, &salt, log_n, r, p, &mut out).map_err(|_| rejected())?;
            Ok(serde_json::json!({ "base64": base64_encode(&out) }))
        }

        "crypto.checkPrime" => {
            // Node's `checkPrime` takes a **bigint** or a byte buffer, not a
            // number — `checkPrimeSync(0)` is `ERR_INVALID_ARG_TYPE` in v24.
            // The shim folds both forms to a decimal string, because a
            // JavaScript bigint has no JSON representation and JSON is the
            // only thing that crosses this boundary. Arbitrary precision is
            // the whole reason that string is not a `u64`: Node answers
            // `true` for `2^521 - 1`, so there is no ceiling to truncate at.
            let text = node_arg_str(args, "candidate")?;
            let candidate = text
                .parse::<num_bigint::BigUint>()
                .map_err(|_| NodeError::invalid("`candidate` is not a non-negative integer"))?;
            Ok(serde_json::json!({ "prime": crate::kdf::check_prime(&candidate) }))
        }

        "crypto.randomUUIDv7" => {
            // RFC 9562 version 7: 48 bits of Unix milliseconds, a version
            // nibble, 62 random bits and the RFC 4122 variant bits. The
            // timestamp is what distinguishes it from `randomUUID`, so it is
            // read from the system clock here rather than assembled in
            // JavaScript from a separate op.
            let mut bytes = [0u8; 16];
            getrandom_fill(&mut bytes[6..])?;
            let millis = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|elapsed| elapsed.as_millis() as u64)
                .unwrap_or_default();
            crate::runtime::builtins::crypto::fix_uuid_v7_bits(&mut bytes, millis);
            Ok(serde_json::json!({
                "uuid": crate::runtime::builtins::crypto::uuid_text(&bytes)
            }))
        }

        "crypto.params" => Ok(crate::runtime::builtins::crypto::params()),

        "crypto.randomUUID" => {
            // RFC 4122 version 4. The entropy is the OS's, and the bit
            // fixing, the hex and the hyphenation are
            // `builtins::crypto`'s, so the text `randomUUID` returns is not
            // assembled a second time in the install script.
            let mut bytes = [0u8; 16];
            getrandom_fill(&mut bytes)?;
            crate::runtime::builtins::crypto::fix_uuid_v4_bits(&mut bytes);
            Ok(serde_json::json!({
                "uuid": crate::runtime::builtins::crypto::uuid_text(&bytes)
            }))
        }

        "crypto.randomInt" => {
            // Node's `randomInt` sampling rather than a second uniform
            // draw: `RAND_MAX` is `2^48 - 1`, six bytes are read as one
            // 48-bit integer, and a draw at or above the largest multiple
            // of the range is rejected, which is what keeps `% range` from
            // favouring the low end. The install script owns the argument
            // contract; this owns the distribution.
            let min = node_arg_i64(args, "min")?;
            let range = node_arg_i64(args, "range")?;
            if range <= 0 || range > crate::runtime::builtins::crypto::RANDOM_INT_MAX {
                return Err(NodeError::invalid(
                    "crypto.randomInt needs a positive range within Node's RAND_MAX",
                ));
            }
            let span = range as u64;
            let rand_max = crate::runtime::builtins::crypto::RANDOM_INT_MAX as u64;
            let limit = rand_max - (rand_max % span);
            loop {
                let mut bytes = [0u8; 6];
                getrandom_fill(&mut bytes)?;
                let draw = bytes.iter().fold(0u64, |accumulated, byte| {
                    (accumulated << 8) | u64::from(*byte)
                });
                if draw < limit {
                    return Ok(serde_json::json!({ "value": min + (draw % span) as i64 }));
                }
            }
        }

        "crypto.hmac" => {
            // `crypto.createHmac` backing: the shim buffers the message and
            // the key, the host computes one RFC 2104 HMAC with the
            // RustCrypto `hmac` crate over the same SHA-1 / SHA-256
            // primitives `crypto.digest` uses.
            let argument = node_arg_str(args, "algorithm")?;
            let algorithm = crate::digest::Algorithm::parse(&argument).ok_or_else(|| {
                NodeError::invalid(format!("unsupported hmac algorithm `{argument}`"))
            })?;
            let key = node_arg_bytes(args, "keyBase64")?;
            let bytes = node_arg_bytes(args, "base64")?;
            Ok(serde_json::json!({
                "base64": base64_encode(&crate::digest::hmac(algorithm, &key, &bytes).map_err(
                    |_| NodeError::invalid("an extendable-output function has no fixed-length MAC"),
                )?)
            }))
        }

        "crypto.sign" => {
            // `createSign` / the top-level `sign`: RSA PKCS#1 v1.5 over the
            // RustCrypto `rsa` crate (`crate::signing`). A PKCS#1 v1.5
            // signature is a function of the *whole* message, so the shim
            // buffers every `update` and calls this once — the op is handed
            // the message, not a stream. The key arrives as bytes (PEM or
            // DER); `signing` detects the format the way Node does.
            let algorithm = node_arg_str(args, "algorithm")?;
            let digest = crate::signing::Digest::parse(&algorithm).ok_or_else(|| {
                let mut err = NodeError::new("ERR_CRYPTO_INVALID_DIGEST", "Invalid digest");
                err.js_error_name = Some("TypeError");
                err
            })?;
            let key = node_arg_bytes(args, "keyBase64")?;
            let bytes = node_arg_bytes(args, "base64")?;
            let signature = crate::signing::sign(digest, &key, &bytes).map_err(|_| {
                NodeError::new(
                    "ERR_OSSL_UNSUPPORTED",
                    "error:1E08010C:DECODER routines::unsupported",
                )
            })?;
            Ok(serde_json::json!({ "base64": base64_encode(&signature) }))
        }

        "crypto.verify" => {
            // `createVerify` / the top-level `verify`. A signature that does
            // not verify is `{ ok: false }`, not an error — Node's `verify`
            // returns a boolean and only throws when the key itself is
            // unusable, which is the one error path here.
            let algorithm = node_arg_str(args, "algorithm")?;
            let digest = crate::signing::Digest::parse(&algorithm).ok_or_else(|| {
                let mut err = NodeError::new("ERR_CRYPTO_INVALID_DIGEST", "Invalid digest");
                err.js_error_name = Some("TypeError");
                err
            })?;
            let key = node_arg_bytes(args, "keyBase64")?;
            let bytes = node_arg_bytes(args, "base64")?;
            let signature = node_arg_bytes(args, "signatureBase64")?;
            let ok = crate::signing::verify(digest, &key, &bytes, &signature).map_err(|_| {
                NodeError::new(
                    "ERR_OSSL_UNSUPPORTED",
                    "error:1E08010C:DECODER routines::unsupported",
                )
            })?;
            Ok(serde_json::json!({ "ok": ok }))
        }

        "crypto.cipher" => {
            // `createCipheriv` / `createDecipheriv`. The shim feeds the whole
            // input so far and slices the answer, so this op is a pure
            // function of `(algorithm, encrypt, key, iv, input, aad, tag,
            // final, autoPadding)` — see `crate::cipher`. An unknown cipher
            // name is refused here rather than approximated.
            let argument = node_arg_str(args, "algorithm")?;
            let spec = crate::cipher::Spec::parse(&argument)
                .ok_or_else(|| NodeError::new("ERR_CRYPTO_UNKNOWN_CIPHER", "Unknown cipher"))?;
            let encrypt = node_arg_bool(args, "encrypt");
            let key = node_arg_bytes(args, "keyBase64")?;
            let iv = node_arg_bytes(args, "ivBase64")?;
            let data = node_arg_bytes(args, "base64")?;
            let aad = node_arg_bytes(args, "aadBase64")?;
            let final_pass = node_arg_bool(args, "final");
            let auto_padding = node_arg_bool(args, "autoPadding");
            let tag = match args.get("tagBase64") {
                Some(_) => Some(node_arg_bytes(args, "tagBase64")?),
                None => None,
            };
            let output = crate::cipher::run(
                spec,
                encrypt,
                &key,
                &iv,
                &data,
                &aad,
                tag.as_deref(),
                final_pass,
                auto_padding,
            )
            .map_err(cipher_error)?;
            let mut result = serde_json::json!({ "base64": base64_encode(&output.bytes) });
            if let Some(tag) = output.tag {
                result["tagBase64"] = serde_json::Value::String(base64_encode(&tag));
            }
            Ok(result)
        }

        // -- zlib ------------------------------------------------------------
        //
        // Two compression backends: the zstd family (the workspace already
        // bundles `zstd = 0.13` for `pi-session`) and the gzip/deflate
        // family (`crate::deflate`, which is `flate2` + `crc32fast` behind
        // Node's container staging and error codes). `crc32` is shared by
        // the shim and the gzip trailer.
        "zlib.brotliCompress" => {
            // `node:zlib`'s Brotli encoder. The crate was already a
            // workspace dependency with no code behind it, while the module
            // published 63 `BROTLI_*` constants — so a caller could name a
            // quality and had nothing to pass it to.
            //
            // Node's two knobs are `quality` (0-11) and `lgwin` (10-24),
            // which is exactly what `BrotliEncoderParams` carries; the
            // third, `BROTLI_PARAM_MODE`, has no equivalent here and is
            // ignored rather than guessed at (the shim refuses it by name).
            let bytes = node_arg_bytes(args, "base64")?;
            let mut params = brotli::enc::BrotliEncoderParams::default();
            if let Some(quality) = args.get("quality").and_then(serde_json::Value::as_i64) {
                params.quality = quality as i32;
            }
            if let Some(lgwin) = args.get("lgwin").and_then(serde_json::Value::as_i64) {
                params.lgwin = lgwin as i32;
            }
            let mut compressed = Vec::new();
            brotli::BrotliCompress(
                &mut std::io::Cursor::new(&bytes[..]),
                &mut compressed,
                &params,
            )
            .map_err(|error| brotli_error(&error))?;
            Ok(serde_json::json!({ "base64": base64_encode(&compressed) }))
        }
        "zlib.brotliDecompress" => {
            let bytes = node_arg_bytes(args, "base64")?;
            let mut decompressed = Vec::new();
            // The decoder is the `brotli-decompressor` crate brotli re-exports,
            // so a body encoded by any conformant encoder reads back — the
            // same property the zstd family has over its frame format.
            brotli::BrotliDecompress(&mut std::io::Cursor::new(&bytes[..]), &mut decompressed)
                .map_err(|error| brotli_error(&error))?;
            Ok(serde_json::json!({ "base64": base64_encode(&decompressed) }))
        }
        "zlib.zstdCompress" => {
            let bytes = node_arg_bytes(args, "base64")?;
            // Node's default for `zstdCompressSync` is zstd's default (3).
            let level = match args.get("level") {
                Some(value) => value
                    .as_i64()
                    .and_then(|value| i32::try_from(value).ok())
                    .ok_or_else(|| NodeError::invalid("`level` argument is out of range"))?,
                None => zstd::DEFAULT_COMPRESSION_LEVEL,
            };
            let compressed = zstd::stream::encode_all(std::io::Cursor::new(bytes), level)
                .map_err(|e| zstd_error(&e))?;
            Ok(serde_json::json!({ "base64": base64_encode(&compressed) }))
        }
        "zlib.zstdDecompress" => {
            let bytes = node_arg_bytes(args, "base64")?;
            // A streaming decoder, not `zstd::bulk::decompress`, for two
            // reasons. It reads the frame header before it trusts the
            // declared content size, so input that is not a zstd frame
            // fails as `ZSTD_error_prefix_unknown` — which is what Node
            // reports and what a caller branching on `err.code` expects;
            // `bulk::decompress` instead answers `ZSTD_error_srcSize_wrong`
            // for the same bytes. And `zstd::stream::decode_all` is
            // unbounded, so the ceiling is applied by reading through
            // `take(MAX + 1)` and refusing a byte beyond it, rather than
            // allocating whatever a small frame claims.
            // An empty input decodes to an empty buffer rather than
            // failing: `Decoder::new` refuses a frame that is not there,
            // but Node answers `zstdDecompressSync(Buffer.alloc(0))` with
            // a zero-length buffer, and "nothing to decode" is not a
            // malformed frame.
            if bytes.is_empty() {
                return Ok(serde_json::json!({ "base64": "" }));
            }
            let mut decoder = zstd::stream::Decoder::new(std::io::Cursor::new(&bytes))
                .map_err(|e| zstd_error(&e))?;
            let mut decoded = Vec::new();
            // Fully qualified on both counts: `tokio::io::AsyncReadExt`
            // is in scope in this file, so both the method and the
            // function an unqualified call would resolve to are tokio's.
            let mut capped =
                std::io::Read::take(&mut decoder, (deflate::MAX_DECOMPRESSED_SIZE + 1) as u64);
            std::io::Read::read_to_end(&mut capped, &mut decoded).map_err(|e| zstd_error(&e))?;
            if decoded.len() > deflate::MAX_DECOMPRESSED_SIZE {
                return Err(NodeError::new(
                    "Z_BUF_ERROR",
                    format!(
                        "ZSTD: decoded size exceeds the {} byte ceiling",
                        deflate::MAX_DECOMPRESSED_SIZE
                    ),
                ));
            }
            Ok(serde_json::json!({ "base64": base64_encode(&decoded) }))
        }
        "zlib.deflate" => {
            let bytes = node_arg_bytes(args, "base64")?;
            let level = node_arg_level(args)?;
            let compressed = deflate::zlib_compress(&bytes, level);
            Ok(serde_json::json!({ "base64": base64_encode(&compressed) }))
        }
        "zlib.inflate" => {
            let bytes = node_arg_bytes(args, "base64")?;
            let decoded = deflate::zlib_decompress(&bytes, deflate::MAX_DECOMPRESSED_SIZE)
                .map_err(zlib_error)?;
            Ok(serde_json::json!({ "base64": base64_encode(&decoded) }))
        }
        "zlib.deflateRaw" => {
            let bytes = node_arg_bytes(args, "base64")?;
            let level = node_arg_level(args)?;
            let compressed = deflate::deflate_raw(&bytes, level);
            Ok(serde_json::json!({ "base64": base64_encode(&compressed) }))
        }
        "zlib.inflateRaw" => {
            let bytes = node_arg_bytes(args, "base64")?;
            let decoded =
                deflate::inflate_raw(&bytes, deflate::MAX_DECOMPRESSED_SIZE).map_err(zlib_error)?;
            Ok(serde_json::json!({ "base64": base64_encode(&decoded) }))
        }
        "zlib.gzip" => {
            let bytes = node_arg_bytes(args, "base64")?;
            let level = node_arg_level(args)?;
            let compressed = deflate::gzip_compress(&bytes, level);
            Ok(serde_json::json!({ "base64": base64_encode(&compressed) }))
        }
        "zlib.gunzip" => {
            let bytes = node_arg_bytes(args, "base64")?;
            let decoded = deflate::gzip_decompress(&bytes, deflate::MAX_DECOMPRESSED_SIZE)
                .map_err(zlib_error)?;
            Ok(serde_json::json!({ "base64": base64_encode(&decoded) }))
        }
        // The data `zlib`'s install script needs once, at boot: the
        // compression-level and CRC bounds it validates against, the
        // `options.params` id set, and the whole `constants` table with
        // every zstd value read off the library's own enums. Fetched once
        // so a per-call bridge round-trip to learn "the level bound is 9"
        // is not something anyone has to pay.
        "zlib.params" => Ok(crate::runtime::builtins::zlib::params()),
        // -- path (POSIX) ---------------------------------------------------
        //
        // The module object is published by `runtime::builtins`; these arms
        // are the behaviour behind it. The algorithms are ports of Node's
        // own `lib/path.js` posix half, verified against a differential
        // fixture (`tests/node_path.rs`).
        "path.join" => {
            let parts = node_arg_str_array(args, "parts")?;
            Ok(serde_json::json!(crate::runtime::builtins::path::join(
                &parts
            )))
        }
        "path.normalize" => {
            let path = node_arg_str(args, "path")?;
            Ok(serde_json::json!(
                crate::runtime::builtins::path::normalize(&path)
            ))
        }
        "path.resolve" => {
            let parts = node_arg_str_array(args, "parts")?;
            let cwd = args.get("cwd").and_then(|value| value.as_str());
            Ok(serde_json::json!(crate::runtime::builtins::path::resolve(
                &parts, cwd
            )))
        }
        "path.dirname" => {
            let path = node_arg_str(args, "path")?;
            Ok(serde_json::json!(crate::runtime::builtins::path::dirname(
                &path
            )))
        }
        "path.basename" => {
            let path = node_arg_str(args, "path")?;
            let suffix = args.get("suffix").and_then(|value| value.as_str());
            Ok(serde_json::json!(crate::runtime::builtins::path::basename(
                &path, suffix
            )))
        }
        "path.extname" => {
            let path = node_arg_str(args, "path")?;
            Ok(serde_json::json!(crate::runtime::builtins::path::extname(
                &path
            )))
        }
        "path.isAbsolute" => {
            let path = node_arg_str(args, "path")?;
            Ok(serde_json::json!(
                crate::runtime::builtins::path::is_absolute(&path)
            ))
        }
        "path.relative" => {
            let from = node_arg_str(args, "from")?;
            let to = node_arg_str(args, "to")?;
            let cwd = args.get("cwd").and_then(|value| value.as_str());
            Ok(serde_json::json!(crate::runtime::builtins::path::relative(
                &from, &to, cwd
            )))
        }
        "path.parse" => {
            let path = node_arg_str(args, "path")?;
            let parsed = crate::runtime::builtins::path::parse(&path);
            Ok(serde_json::json!({
                "root": parsed.root,
                "dir": parsed.dir,
                "base": parsed.base,
                "ext": parsed.ext,
                "name": parsed.name,
            }))
        }
        "path.format" => {
            let root = node_arg_str_or_empty(args, "root");
            let dir = node_arg_str_or_empty(args, "dir");
            let base = node_arg_str_or_empty(args, "base");
            let ext = node_arg_str_or_empty(args, "ext");
            let name = node_arg_str_or_empty(args, "name");
            Ok(serde_json::json!(crate::runtime::builtins::path::format(
                &root, &dir, &base, &ext, &name
            )))
        }

        // -- path (Windows) -------------------------------------------------
        //
        // The same twelve functions over Windows rules, reached through
        // `path.win32.*`. They are separate arms rather than a flag on
        // the ones above because node's are separate arms too: the
        // algorithms are ports of the `win32` object literal in
        // `lib/path.js`, which does not share a body with `posix`.
        // Verified against a differential fixture (`tests/path_win32.rs`).
        "path.win32.join" => {
            let parts = node_arg_str_array(args, "parts")?;
            Ok(serde_json::json!(
                crate::runtime::builtins::path_win32::join(&parts)
            ))
        }
        "path.win32.normalize" => {
            let path = node_arg_str(args, "path")?;
            Ok(serde_json::json!(
                crate::runtime::builtins::path_win32::normalize(&path)
            ))
        }
        "path.win32.resolve" => {
            let parts = node_arg_str_array(args, "parts")?;
            let cwd = args.get("cwd").and_then(|value| value.as_str());
            Ok(serde_json::json!(
                crate::runtime::builtins::path_win32::resolve(&parts, cwd)
            ))
        }
        "path.win32.dirname" => {
            let path = node_arg_str(args, "path")?;
            Ok(serde_json::json!(
                crate::runtime::builtins::path_win32::dirname(&path)
            ))
        }
        "path.win32.basename" => {
            let path = node_arg_str(args, "path")?;
            let suffix = args.get("suffix").and_then(|value| value.as_str());
            Ok(serde_json::json!(
                crate::runtime::builtins::path_win32::basename(&path, suffix)
            ))
        }
        "path.win32.extname" => {
            let path = node_arg_str(args, "path")?;
            Ok(serde_json::json!(
                crate::runtime::builtins::path_win32::extname(&path)
            ))
        }
        "path.win32.isAbsolute" => {
            let path = node_arg_str(args, "path")?;
            Ok(serde_json::json!(
                crate::runtime::builtins::path_win32::is_absolute(&path)
            ))
        }
        "path.win32.relative" => {
            let from = node_arg_str(args, "from")?;
            let to = node_arg_str(args, "to")?;
            let cwd = args.get("cwd").and_then(|value| value.as_str());
            Ok(serde_json::json!(
                crate::runtime::builtins::path_win32::relative(&from, &to, cwd)
            ))
        }
        "path.win32.parse" => {
            let path = node_arg_str(args, "path")?;
            let parsed = crate::runtime::builtins::path_win32::parse(&path);
            Ok(serde_json::json!({
                "root": parsed.root,
                "dir": parsed.dir,
                "base": parsed.base,
                "ext": parsed.ext,
                "name": parsed.name,
            }))
        }
        "path.win32.format" => {
            let root = node_arg_str_or_empty(args, "root");
            let dir = node_arg_str_or_empty(args, "dir");
            let base = node_arg_str_or_empty(args, "base");
            let ext = node_arg_str_or_empty(args, "ext");
            let name = node_arg_str_or_empty(args, "name");
            Ok(serde_json::json!(
                crate::runtime::builtins::path_win32::format(&root, &dir, &base, &ext, &name)
            ))
        }
        "path.win32.toNamespacedPath" => {
            let path = node_arg_str(args, "path")?;
            let cwd = args.get("cwd").and_then(|value| value.as_str());
            Ok(serde_json::json!(
                crate::runtime::builtins::path_win32::to_namespaced_path(&path, cwd)
            ))
        }

        // -- url (POSIX) ----------------------------------------------------
        //
        // The module object is published by `runtime::builtins::url`; these
        // arms are the behaviour, reached through the same `host_node_call`
        // every other builtin uses. The install script rebuilds Node's
        // error constructors from the `code` these carry.
        // `node:constants` publishes no behaviour, so this is the whole
        // module: the table as `[name, value]` pairs, in the order the Rust
        // table declares them.
        "constants.table" => Ok(serde_json::json!(
            crate::runtime::builtins::constants::table()
        )),

        // -- node:util -------------------------------------------------------
        // The escape grammar is `regex` compiled from Node's own pattern; the
        // tables are `runtime::builtins::util`'s. The argument contract stays
        // in the install script, because a JSON argument has already lost the
        // type the error message has to name.
        "util.stripVT" => {
            let text = node_arg_str(args, "text")?;
            Ok(serde_json::json!(
                crate::runtime::builtins::util::strip_vt_control_characters(&text)
            ))
        }
        "util.params" => Ok(crate::runtime::builtins::util::params()),

        // `convertProcessSignalToExitCode`. The caller has already checked
        // that the argument is a string, because `ERR_INVALID_ARG_VALUE`'s
        // "Received …" half renders the *value* and a JSON argument has lost
        // the type that decides how. What arrives here is a name; Rust
        // answers `128 + signals[name]` or `None` for a name Node does not
        // know, and the fragment builds the message — which needs the full
        // name list, from `util.params.signals`, to be Node's exact wording.
        "util.signalExitCode" => {
            let name = node_arg_str(args, "name")?;
            Ok(serde_json::json!(
                crate::runtime::builtins::util::signal_exit_code(&name)
            ))
        }

        // `_errnoException` / `_exceptionWithHostPort`. Both are a lookup in
        // the errno table plus a message template, and the errno table is
        // Rust's — so the `code`, and the `Unknown system error <n>` a
        // caller gets for an errno the table does not hold, are decided here
        // rather than re-derived in the fragment.
        "util.errnoException" => {
            let errno = node_arg_i64(args, "errno")?;
            let syscall = node_arg_str(args, "syscall")?;
            let original = node_arg_opt_str(args, "original");
            Ok(crate::runtime::builtins::util::errno_exception(
                errno,
                &syscall,
                original.as_deref(),
            ))
        }
        "util.hostPortException" => {
            let errno = node_arg_i64(args, "errno")?;
            let syscall = node_arg_str(args, "syscall")?;
            let address = node_arg_str(args, "address")?;
            let port = node_arg_opt_i64(args, "port");
            Ok(crate::runtime::builtins::util::host_port_exception(
                errno, &syscall, &address, port,
            ))
        }

        // The MIME grammar. Node's `internal/mime.js` is a hand-written
        // scanner over a string, and so is `runtime::builtins::util`'s
        // `mime_parse`; the two character classes it leans on are compiled by
        // `regex`. `MIMEType` and `MIMEParams` stay in the fragment because
        // `params` is a live `Map` the caller mutates and a `Map` is not
        // JSON — but every *decision* they make about a string is made here.
        // A `MIMEType` parses its type, subtype and parameters in one call;
        // a standalone `MIMEParams` only has parameters, so it asks for those
        // alone. Both return `{ok, value|reason}` rather than raising through
        // the bridge, because the error is a *value* Node constructs — a
        // `TypeError` with `code` and a message naming a production, a source
        // string and an index — and `__pi_node_call`'s envelope can only
        // carry a message and a code.
        "util.mimeParse" | "util.mimeParams" => {
            let text = node_arg_str(args, "text")?;
            if op == "util.mimeParse" {
                // A `MIMEType` constructor: the type, the subtype and the
                // **unparsed** remainder. The result carries `{ok, value}` or
                // `{ok: false, reason}` because the failure is a value Node
                // constructs — a `TypeError` naming a production, the source
                // string and a UTF-16 index — and `__pi_node_call`'s error
                // envelope can only carry a message and a code.
                match crate::runtime::builtins::util::mime_parse(&text) {
                    Ok(value) => Ok(serde_json::json!({ "ok": true, "value": value })),
                    Err(reason) => Ok(serde_json::json!({ "ok": false, "reason": reason })),
                }
            } else {
                // A `MIMEParams` parse: the parameter list, and it cannot
                // fail, so there is no envelope to unwrap.
                Ok(crate::runtime::builtins::util::mime_parse_params(&text))
            }
        }
        "util.mimeToken" | "util.mimeQuoted" => {
            let text = node_arg_str(args, "text")?;
            let index = if op == "util.mimeToken" {
                crate::runtime::builtins::util::mime_token_index(&text)
            } else {
                crate::runtime::builtins::util::mime_quoted_index(&text)
            };
            Ok(serde_json::json!(index))
        }
        "util.mimeEncode" => {
            let value = node_arg_str(args, "value")?;
            Ok(serde_json::json!(
                crate::runtime::builtins::util::mime_encode_value(&value)
            ))
        }
        "util.mimeUnescape" => {
            let text = node_arg_str(args, "text")?;
            Ok(serde_json::json!(
                crate::runtime::builtins::util::mime_unescape(&text)
            ))
        }
        "util.asciiLower" => {
            let text = node_arg_str(args, "text")?;
            Ok(serde_json::json!(
                crate::runtime::builtins::util::ascii_lower(&text)
            ))
        }

        // -- node:assert -----------------------------------------------------
        // One op for the whole message pipeline: Myers' shortest-edit-script
        // search, the unified-diff renderer, the inline-vs-block decision, the
        // caret indicator and the `kReadableOperator` sentences are
        // `diff::error_diff` in `runtime::builtins::assert.rs`, and they are
        // pure string work with no live value in it — which is the only shape
        // that crosses this bridge well. The two `*Kind` tags are what Rust
        // cannot see: `actual` and `expected` arrive here already rendered,
        // and four of Node's rules ask about the *value* rather than the
        // rendering (is it an object, is it a string, is it a function, is it
        // literally `0`).
        "assert.errDiff" => {
            use crate::runtime::builtins::assert::diff::ValueKind;
            let kind = |raw: &str| -> Result<ValueKind, NodeError> {
                // The tag is written by `runtime/assert-module.js`, not by an
                // extension, so an unknown one is this host and its own
                // fragment having drifted — the same class of bug as an
                // export list that disagrees, and it should read as one.
                ValueKind::parse(raw).ok_or_else(|| {
                    NodeError::new(
                        "ERR_ASSERT_INTERNAL",
                        format!("assert.errDiff: unknown value kind `{raw}`"),
                    )
                })
            };
            let operator = node_arg_str(args, "operator")?;
            let actual = node_arg_str(args, "actual")?;
            let expected = node_arg_str(args, "expected")?;
            let actual_kind = kind(&node_arg_str(args, "actualKind")?)?;
            let expected_kind = kind(&node_arg_str(args, "expectedKind")?)?;
            let custom_message = node_arg_opt_str(args, "customMessage");
            let diff_type = node_arg_str_or_empty(args, "diffType");
            let has_colors = node_arg_bool(args, "hasColors");
            use crate::runtime::builtins::assert::diff::Side;
            Ok(serde_json::json!(
                crate::runtime::builtins::assert::diff::error_diff(
                    &operator,
                    Side {
                        text: &actual,
                        kind: actual_kind
                    },
                    Side {
                        text: &expected,
                        kind: expected_kind
                    },
                    custom_message.as_deref(),
                    &diff_type,
                    has_colors,
                )
            ))
        }

        // -- node:net --------------------------------------------------------
        // Parsing, ordering and rendering are `std::net`'s and prefix
        // containment is `ipnet`'s (see `runtime::builtins::net`), so
        // what is left to answer here is the module's own contract: the
        // order the arguments are rejected in, the text of the
        // rejections, and the rule list as Node spells it.
        "net.isIP" => {
            let address = node_arg_str(args, "address")?;
            Ok(serde_json::json!(
                crate::runtime::builtins::net::ip_version(&address)
            ))
        }

        "net.addRule" => {
            let request: crate::runtime::builtins::net::AddRequest =
                serde_json::from_value(args.clone()).map_err(|error| {
                    NodeError::invalid(format!("`net.addRule` arguments are not valid: {error}"))
                })?;
            let rule = crate::runtime::builtins::net::add(&request)
                .map_err(|error| NodeError::new(error.code, error.message))?;
            serde_json::to_value(rule).map_err(|error| {
                NodeError::invalid(format!("`net.addRule` rule is not valid: {error}"))
            })
        }

        "net.check" => {
            let request: crate::runtime::builtins::net::CheckRequest =
                serde_json::from_value(args.clone()).map_err(|error| {
                    NodeError::invalid(format!("`net.check` arguments are not valid: {error}"))
                })?;
            crate::runtime::builtins::net::check_request(&request)
                .map(|matched| serde_json::json!(matched))
                .map_err(|error| NodeError::new(error.code, error.message))
        }

        "net.rulesText" => {
            let rules: Vec<crate::runtime::builtins::net::Rule> =
                serde_json::from_value(node_arg_value(args, "rules")?).map_err(|error| {
                    NodeError::invalid(format!("`net.rulesText` `rules` is not valid: {error}"))
                })?;
            Ok(serde_json::json!(
                crate::runtime::builtins::net::rules_text(&rules)
            ))
        }

        "net.fromJSON" => {
            let entries: Vec<String> = serde_json::from_value(node_arg_value(args, "entries")?)
                .map_err(|error| {
                    NodeError::invalid(format!("`net.fromJSON` `entries` is not valid: {error}"))
                })?;
            crate::runtime::builtins::net::from_json(&entries)
                .map(|rules| serde_json::json!(rules))
                .map_err(|error| NodeError::new(error.code, error.message))
        }

        // -- node:buffer ----------------------------------------------------
        // A codec, a byte order, a search and two validity predicates. The
        // bytes cross as a borrowed payload where they already exist and as
        // a latin1 string where they are being made; nothing here reads the
        // host, so there is no capability to gate.
        "buffer.params" => Ok(crate::runtime::builtins::buffer::params()),

        "buffer.encode" => {
            let buffer_error = |error: crate::runtime::builtins::buffer::BufferError| {
                NodeError::new(error.code, error.message)
            };
            let op_encoding =
                crate::runtime::builtins::buffer::encoding_arg(args).map_err(buffer_error)?;
            let text = crate::runtime::builtins::buffer::text_arg(args).map_err(buffer_error)?;
            let max = crate::runtime::builtins::buffer::max_arg(args).map_err(buffer_error)?;
            let bytes = crate::runtime::builtins::buffer::encode(op_encoding, &text, max)
                .map_err(|error| NodeError::new(error.code, error.message))?;
            // A latin1 string is the only JSON shape that carries all 256
            // byte values: `serde_json` escapes 0x00 and encodes 0x80..0xFF
            // as two-byte UTF-8, and the script's `charCodeAt` loop reads
            // both back as the byte they were.
            Ok(serde_json::json!({ "bytes": crate::runtime::builtins::buffer::latin1(&bytes) }))
        }

        "buffer.decode" => {
            let op_encoding = crate::runtime::builtins::buffer::encoding_arg(args).map_err(
                |error: crate::runtime::builtins::buffer::BufferError| {
                    NodeError::new(error.code, error.message)
                },
            )?;
            let decoded =
                crate::runtime::builtins::buffer::decode(op_encoding, payload.require(op)?)
                    .map_err(|error| NodeError::new(error.code, error.message))?;
            serde_json::to_value(decoded)
                .map_err(|error| NodeError::invalid(format!("decode result is not valid: {error}")))
        }

        "buffer.byteLength" => {
            let buffer_error = |error: crate::runtime::builtins::buffer::BufferError| {
                NodeError::new(error.code, error.message)
            };
            let op_encoding =
                crate::runtime::builtins::buffer::encoding_arg(args).map_err(buffer_error)?;
            let text = crate::runtime::builtins::buffer::text_arg(args).map_err(buffer_error)?;
            let length = crate::runtime::builtins::buffer::byte_length(op_encoding, &text)
                .map_err(|error| NodeError::new(error.code, error.message))?;
            Ok(serde_json::json!({ "length": length }))
        }

        "buffer.compare" | "buffer.indexOf" => {
            let packed = payload.require(op)?;
            let spans = crate::runtime::builtins::buffer::spans(args, 2)
                .map_err(|error| NodeError::new(error.code, error.message))?;
            let (first, second) = (spans[0], spans[1]);
            // Two buffers cannot both be a borrowed view, so the script
            // concatenates them and says where the seam is.
            if first + second != packed.len() {
                return Err(NodeError::invalid(format!(
                    "`spans` claims {first} + {second} bytes, payload has {}",
                    packed.len()
                )));
            }
            let (left, right) = packed.split_at(first);
            if op == "buffer.compare" {
                return Ok(serde_json::json!({
                    "result": crate::runtime::builtins::buffer::compare(left, right),
                }));
            }
            let from = args
                .get("from")
                .and_then(|value| value.as_u64())
                .and_then(|from| usize::try_from(from).ok())
                .unwrap_or(0);
            let last = args
                .get("last")
                .and_then(|value| value.as_bool())
                .unwrap_or(false);
            let index = crate::runtime::builtins::buffer::index_of(left, right, from, last);
            Ok(serde_json::json!({ "index": index.map_or(-1, |at| at as i64) }))
        }

        "buffer.isAscii" | "buffer.isUtf8" => {
            let bytes = payload.require(op)?;
            let result = if op == "buffer.isAscii" {
                crate::runtime::builtins::buffer::is_ascii(bytes)
            } else {
                crate::runtime::builtins::buffer::is_utf8(bytes)
            };
            Ok(serde_json::json!({ "result": result }))
        }

        // -- node:string_decoder ---------------------------------------------
        // The whole decoder is two state transitions and a reset; what
        // transitions it makes is entirely a function of the payload the
        // script attached, which is why these are the first ops to use the
        // binary channel. A 4 KiB `write()` is a borrowed slice here rather
        // than a JSON array of 4096 numbers, and the decoder's whole state
        // comes back as four small fields rather than living on the Rust side
        // — so nothing is allocated per decoder and nothing leaks when one is
        // dropped.
        "string_decoder.encodings" => Ok(serde_json::json!(
            crate::runtime::builtins::string_decoder::ENCODINGS
                .iter()
                .map(|(label, canonical)| serde_json::json!([label, canonical]))
                .collect::<Vec<_>>()
        )),

        "string_decoder.write" => {
            let encoding = node_arg_str(args, "encoding")?;
            let state = node_arg_state(args)?;
            let bytes = payload.require(op)?;
            Ok(
                serde_json::to_value(crate::runtime::builtins::string_decoder::write(
                    &state, bytes, &encoding,
                ))
                .map_err(|error| {
                    NodeError::invalid(format!("`state` result is not valid: {error}"))
                })?,
            )
        }

        // `end()` with no argument and `end("a string")` both arrive without
        // a payload, and both mean "flush only" — the string was already
        // returned to the caller by the script. `hasBuffer` says which, so a
        // missing payload is a decision rather than an accident.
        "string_decoder.end" => {
            let encoding = node_arg_str(args, "encoding")?;
            let state = node_arg_state(args)?;
            let bytes = if node_arg_bool(args, "hasBuffer") {
                Some(payload.require(op)?)
            } else {
                None
            };
            Ok(
                serde_json::to_value(crate::runtime::builtins::string_decoder::end(
                    &state, bytes, &encoding,
                ))
                .map_err(|error| {
                    NodeError::invalid(format!("`state` result is not valid: {error}"))
                })?,
            )
        }

        // `text(buf, offset)`: drop the carry and re-read. Separate from
        // `end` because it does *not* flush — the bytes stay pending.
        "string_decoder.reset" => {
            let state = node_arg_state(args)?;
            Ok(serde_json::json!({
                "state": crate::runtime::builtins::string_decoder::reset(&state),
            }))
        }

        "url.fileURLToPath" => {
            let href = node_arg_str(args, "href")?;
            crate::runtime::builtins::url::file_url_to_path(&href)
                .map(|path| serde_json::json!(path))
                .map_err(|error| NodeError::new(error.code, error.message))
        }
        "url.pathToFileURL" => {
            let path = node_arg_str(args, "path")?;
            let cwd = args.get("cwd").and_then(|value| value.as_str());
            Ok(serde_json::json!(
                crate::runtime::builtins::url::path_to_file_url(&path, cwd)
            ))
        }

        // The WHATWG `URL` class. One op per *kind* of step rather than one
        // per getter: the ten IDL getters all read the same parsed state, so
        // the fragment caches the record and a getter is a property read.
        "url.whatwg.parse" => {
            let input = node_arg_str(args, "input")?;
            let base = args.get("base").and_then(|value| value.as_str());
            crate::runtime::builtins::url_whatwg::parse(&input, base)
                .map_err(|error| NodeError::new(error.code, error.message))
        }
        "url.whatwg.set" => {
            let href = node_arg_str(args, "href")?;
            let field = node_arg_str(args, "field")?;
            let value = args.get("value").and_then(|value| value.as_str());
            crate::runtime::builtins::url_whatwg::set(&href, &field, value)
                .map_err(|error| NodeError::new(error.code, error.message))
        }
        "url.whatwg.paramsParse" => {
            let text = node_arg_str(args, "text")?;
            Ok(crate::runtime::builtins::url_whatwg::params_parse(&text))
        }
        "url.whatwg.paramsSerialize" => {
            let entries = node_arg_entries(args, "entries")?;
            Ok(serde_json::json!(
                crate::runtime::builtins::url_whatwg::params_serialize(&entries)
            ))
        }

        "zlib.crc32" => {
            let bytes = node_arg_bytes(args, "base64")?;
            // Node's second argument is the *previous* (finalised) CRC, so a
            // chained call continues the same stream.
            let value = args
                .get("value")
                .and_then(|value| value.as_u64())
                .unwrap_or(0) as u32;
            Ok(serde_json::json!({ "value": crc32(&bytes, value) }))
        }

        other => Err(NodeError::new(
            "ERR_UNSUPPORTED_OPERATION",
            format!("node bridge op `{other}` is not implemented"),
        )),
    }
}

/// `os.platform()` / `process.platform` — Node names the platforms
/// `linux` / `darwin` / `win32`, which differs from `std`'s
/// `linux` / `macos` / `windows`.
fn host_platform() -> &'static str {
    match std::env::consts::OS {
        "macos" => "darwin",
        "windows" => "win32",
        other => other,
    }
}

/// `os.type()` — Node's uname-style OS name.
fn host_os_type() -> &'static str {
    match std::env::consts::OS {
        "macos" => "Darwin",
        "windows" => "Windows_NT",
        "linux" => "Linux",
        other => other,
    }
}

/// `os.EOL`.
fn host_eol() -> &'static str {
    if cfg!(windows) {
        "\r\n"
    } else {
        "\n"
    }
}

/// `os.homedir()` — `$HOME`, falling back to the passwd entry via
/// `$USER` is not available here, so `/root` is the last resort.
fn home_dir() -> String {
    std::env::var("HOME")
        .ok()
        .filter(|home| !home.is_empty())
        .unwrap_or_else(|| "/root".to_string())
}

/// `os.tmpdir()` — `$TMPDIR`, then `/tmp`.
fn tmp_dir() -> String {
    std::env::var("TMPDIR")
        .ok()
        .filter(|dir| !dir.is_empty())
        .unwrap_or_else(|| "/tmp".to_string())
}

/// `os.cpus()` — the core list, in Node's shape.
///
/// An earlier revision refused this as "machine topology the host has no
/// reason to expose". The premise does not hold: `os.arch` and
/// `os.hostname` are already bridges, so the architecture is disclosed
/// either way, and a fabricated single entry would be worse than the truth
/// — an extension that sizes a worker pool off `cpus().length` has to be
/// able to trust the number.
///
/// **Each entry has `model` and `speed` but no `times`.** Node's
/// `cpus()[i].times` is cumulative CPU seconds per core, which needs
/// `/proc/stat` on Linux and `host_processor_info` on macOS; `sysinfo`
/// reports a usage *percentage*, which is a different quantity, and
/// publishing one under the other's name is the kind of plausible-shaped
/// lie this host does not tell. An extension reading `times.user` gets
/// `undefined`, which is the same answer Node gives for a core it has no
/// accounting for.
fn os_cpus() -> serde_json::Value {
    let mut system = sysinfo::System::new();
    system.refresh_cpu_all();
    let cpus: Vec<serde_json::Value> = system
        .cpus()
        .iter()
        .map(|cpu| {
            serde_json::json!({
                "model": cpu.brand().trim(),
                "speed": cpu.frequency(),
            })
        })
        .collect();
    serde_json::Value::Array(cpus)
}

/// `os.totalmem()` — installed physical memory, in bytes.
fn os_total_memory() -> u64 {
    let mut system = sysinfo::System::new();
    system.refresh_memory();
    system.total_memory()
}

/// `os.freemem()` — memory the OS can hand out without swapping, in bytes.
///
/// Node's own docs warn this is not "free memory" in the POSIX sense but
/// the kernel's own estimate of what is available, which is exactly what
/// `sysinfo` reports. Naming it the same way is the point.
fn os_available_memory() -> u64 {
    let mut system = sysinfo::System::new();
    system.refresh_memory();
    system.available_memory()
}

/// `os.uptime()` — seconds since the machine booted, not since this process
/// started. `process.uptime()` already covers the latter; extensions reach
/// for `os.uptime()` when they want to know whether a long-running cache
/// outlived a reboot.
///
/// An associated function on `sysinfo::System`, not a method: it reads the
/// boot time straight from the kernel, so there is no per-instance state to
/// refresh first.
fn os_uptime_seconds() -> u64 {
    sysinfo::System::uptime()
}

/// `os.loadavg()` — the 1 / 5 / 15 minute load averages, in Node's
/// three-element shape. Also an associated function; on a platform that does
/// not collect them it yields zeroes, which is what a load average of an
/// unloaded machine means anyway.
fn os_load_average() -> [f64; 3] {
    let load = sysinfo::System::load_average();
    [load.one, load.five, load.fifteen]
}

/// `os.availableParallelism()` — cores an extension should actually spread
/// work across.
///
/// Node's definition is "cores available to this process", which accounts
/// for `UV_THREADPOOL_SIZE` and the cgroup quota, not the raw CPU count.
/// Rust's `available_parallelism` applies the same reasoning (it honours
/// cgroup limits and affinity masks), so it is the same answer by a
/// different route — and the same one `navigator.hardwareConcurrency`
/// already returns.
fn os_available_parallelism() -> usize {
    std::thread::available_parallelism()
        .map(|count| count.get())
        .unwrap_or(1)
}

/// `os.machine()` — the hardware name from `uname(2)`: `arm64` on Apple
/// silicon, `x86_64` on Intel. Distinct from `os.arch()`, which reports the
/// same string here but is documented as the Node build target; the two are
/// separate names in Node and extensions read both.
#[cfg(unix)]
fn os_machine() -> String {
    nix::sys::utsname::uname()
        .map(|uts| uts.machine().to_string_lossy().into_owned())
        .unwrap_or_else(|_| std::env::consts::ARCH.to_string())
}

/// `os.machine()` on Windows.
///
/// There is no `uname(2)` to ask, but the answer is the same string
/// Windows itself publishes for the machine: `PROCESSOR_ARCHITECTURE` is
/// `AMD64` on Intel and `ARM64` on the ARM build, which is what Node
/// reports there as well.
#[cfg(not(unix))]
fn os_machine() -> String {
    std::env::var("PROCESSOR_ARCHITECTURE")
        .ok()
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| std::env::consts::ARCH.to_string())
}

/// `os.release()` — the kernel release string, from `uname(2)`.
///
/// The earlier revision read `/proc/sys/kernel/osrelease` on the reasoning
/// that "the host is Linux-only". That reasoning is wrong: the suite this
/// gate runs in executes on macOS, and the file does not exist there, so
/// `os.release()` answered `"unknown"` on every machine that was actually
/// being tested. `uname(2)` is the call the value comes from in the first
/// place and is the one both platforms implement.
#[cfg(unix)]
fn uname_release() -> String {
    nix::sys::utsname::uname()
        .map(|uts| uts.release().to_string_lossy().into_owned())
        .unwrap_or_else(|_| "unknown".to_string())
}

/// `os.release()` on Windows.
///
/// Windows has no `uname(2)`, but it does have a kernel version, and
/// `sysinfo` reads it without an `unsafe` block — which is what keeps
/// this crate's `#![forbid(unsafe_code)]` intact. The value is the same
/// one Node publishes on Windows: `10.0.19045` and the like.
#[cfg(not(unix))]
fn uname_release() -> String {
    sysinfo::System::kernel_version().unwrap_or_else(|| "unknown".to_string())
}

/// `os.version()` — the kernel's own version string, also from `uname(2)`.
///
/// This is the sixth `utsname` field, and it is not the same value as
/// `os.release()`: on macOS `release` is `24.5.0` while `version` is the
/// full `Darwin Kernel Version 24.5.0: Tue Apr 22 19:53:27 PDT 2025; …`
/// banner. It is a separate op rather than a field read from the same call
/// because an op is the unit the capability table gates, and "the kernel
/// banner" is a different disclosure from "the kernel version number" only
/// in that the former is longer — which is not a distinction worth
/// pretending to.
#[cfg(unix)]
fn uname_version() -> String {
    nix::sys::utsname::uname()
        .map(|uts| uts.version().to_string_lossy().into_owned())
        .unwrap_or_else(|_| "unknown".to_string())
}

/// `os.version()` on Windows: the kernel banner, the way Node spells it
/// there (`Windows 10.0.19045`). Read through `sysinfo` for the same
/// reason as [`uname_release`]: no `unsafe` block is allowed here.
#[cfg(not(unix))]
fn uname_version() -> String {
    sysinfo::System::long_os_version().unwrap_or_else(|| "unknown".to_string())
}

/// `os.hostname()` — the machine's own name.
#[cfg(unix)]
fn host_name() -> String {
    std::fs::read_to_string("/etc/hostname")
        .map(|name| name.trim().to_string())
        .unwrap_or_else(|_| "localhost".to_string())
}

#[cfg(not(unix))]
fn host_name() -> String {
    sysinfo::System::host_name().unwrap_or_else(|| "localhost".to_string())
}

/// Fill `out` from the OS entropy pool. `/dev/urandom` is the portable
/// Linux source and the only one this host needs; there is no fallback
/// PRNG on purpose — a weak `randomUUID` would be worse than an error.
#[cfg(unix)]
fn getrandom_fill(out: &mut [u8]) -> Result<(), NodeError> {
    use std::io::Read;
    let mut file = std::fs::File::open("/dev/urandom")
        .map_err(|e| NodeError::io(e, "open", "/dev/urandom"))?;
    file.read_exact(out)
        .map_err(|e| NodeError::io(e, "read", "/dev/urandom"))
}

/// Fill `out` from the OS entropy pool, on a platform without
/// `/dev/urandom`.
///
/// Windows' entropy source is `BCryptGenRandom`, and `getrandom` is the
/// safe wrapper around it — no `unsafe` block, which is what this crate's
/// `#![forbid(unsafe_code)]` requires. There is still no fallback PRNG on
/// purpose: a weak `randomUUID` would be worse than an error.
#[cfg(not(unix))]
fn getrandom_fill(out: &mut [u8]) -> Result<(), NodeError> {
    getrandom::fill(out).map_err(|error| {
        NodeError::new(
            "ERR_PI_GETRANDOM",
            format!("could not read the OS entropy pool: {error}"),
        )
    })
}

/// The decode engine [`base64_decode`] uses: the same `STANDARD` alphabet,
/// with the padding and trailing-bit leniency that function documents.
const BASE64_LENIENT: GeneralPurpose = GeneralPurpose::new(
    &base64::alphabet::STANDARD,
    GeneralPurposeConfig::new()
        .with_decode_padding_mode(DecodePaddingMode::Indifferent)
        .with_decode_allow_trailing_bits(true),
);

/// Standard base64 (RFC 4648, with padding) — the wire shape every byte
/// argument and result in this crate crosses as.
///
/// This is `base64`'s `STANDARD` engine rather than a local table. The
/// original hand-rolled loop predated the workspace pinning `base64`
/// 0.22, and by the time that pin landed the same crate was already
/// decoding payloads three files over (`web_socket` / `fs_watch` /
/// `web_binary`), so the "stay dependency-free" note it carried was no
/// longer true. The engine is a constant-time table lookup, so this is
/// also not a performance trade.
fn base64_encode(bytes: &[u8]) -> String {
    BASE64.encode(bytes)
}

/// Inverse of [`base64_encode`]. Returns `None` on any malformed input
/// so the caller can raise `EINVAL` instead of silently truncating.
///
/// The engine is configured to be as forgiving as the loop it replaces,
/// which is *not* its default: `DecodePaddingMode::Indifferent` accepts
/// the unpadded and over-padded input that reaches this host (a `fetch`
/// body written by hand, a digest echoed back through a shell), and
/// `allow_trailing_bits` accepts the stray low bits a truncated payload
/// leaves behind. The engine has no notion of the ASCII whitespace the
/// old loop skipped, and MIME-wrapped base64 is a real shape for a
/// certificate argument, so that stays a filter — three lines, no codec.
/// scrypt's `N` / `r` / `p`, taking the digest-independent defaults.
///
/// `N` arrives as the exponent, not the value, because `N` is required to be
/// a power of two (RFC 7914 section 6) and `scrypt::Params::new` takes the
/// exponent — so rejecting `N = 0`, `N = 1` and every non-power-of-two is one
/// range check rather than three. Node's `N` is itself a power of two for
/// the same reason, so this is the argument contract, not a narrowing.
fn scrypt_params(args: &serde_json::Value) -> Result<(u8, u32, u32), NodeError> {
    let rejected = || NodeError::new("ERR_CRYPTO_INVALID_SCRYPT_PARAMS", "Invalid scrypt params");
    // `N` arrives as Node publishes it — the work factor itself, default
    // `16384` — and the exponent is taken here because that is what
    // [`crate::kdf::scrypt`] is parameterised by. Node requires it to be a
    // power of two greater than one: `N: 2` is legal, `N: 1` and `N: 14`
    // are not. An earlier revision read the exponent over the op boundary,
    // which turned every one of those into a different number.
    let log_n = match args.get("n") {
        None => crate::kdf::SCRYPT_DEFAULT_LOG_N,
        Some(value) => {
            let n = value.as_u64().ok_or_else(rejected)?;
            if n < 2 || !n.is_power_of_two() {
                return Err(rejected());
            }
            // `is_power_of_two` above bounds this at 63, so the narrowing
            // cannot truncate.
            n.trailing_zeros() as u8
        }
    };
    // `r` and `p` carry no structural constraint beyond being positive; a
    // zero means "default" and the JS layer has already resolved it.
    let read = |key: &str, fallback: u32| -> Result<u32, NodeError> {
        match args.get(key) {
            None => Ok(fallback),
            Some(value) => value
                .as_u64()
                .and_then(|value| u32::try_from(value).ok())
                .filter(|value| *value > 0)
                .ok_or_else(rejected),
        }
    };
    Ok((
        log_n,
        read("r", crate::kdf::SCRYPT_DEFAULT_R)?,
        read("p", crate::kdf::SCRYPT_DEFAULT_P)?,
    ))
}

/// scrypt's `maxmem`, defaulting to Node's 32 MiB.
fn maxmem(args: &serde_json::Value) -> u32 {
    args.get("maxmem")
        .and_then(|value| value.as_u64())
        .map(|value| value.min(u64::from(u32::MAX)) as u32)
        .unwrap_or(crate::kdf::SCRYPT_DEFAULT_MAXMEM as u32)
}

fn base64_decode(text: &str) -> Option<Vec<u8>> {
    let compact = if text.bytes().any(|byte| byte.is_ascii_whitespace()) {
        Cow::Owned(text.chars().filter(|ch| !ch.is_whitespace()).collect())
    } else {
        Cow::Borrowed(text)
    };
    BASE64_LENIENT.decode(compact.as_bytes()).ok()
}

/// Build the `NodeError` for a failed gzip/deflate call. The codec already
/// reports Node's `Z_DATA_ERROR` / `Z_BUF_ERROR` / `Z_STREAM_ERROR` names.
fn zlib_error(err: deflate::ZlibError) -> NodeError {
    NodeError::new(err.code, err.message)
}

/// Read Node's optional `options.level`. `-1` is `Z_DEFAULT_COMPRESSION`;
/// anything outside `-1..=9` is a `Z_STREAM_ERROR` (the shim raises Node's
/// `RangeError` before reaching here, this is the Rust-side backstop).
fn node_arg_level(args: &serde_json::Value) -> Result<Option<i32>, NodeError> {
    match args.get("level") {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(value) => value
            .as_i64()
            .and_then(|level| i32::try_from(level).ok())
            .filter(|level| (-1..=9).contains(level))
            .map(Some)
            .ok_or_else(|| NodeError::new("Z_STREAM_ERROR", "invalid compression level")),
    }
}

/// Build the `NodeError` for a failed zstd call.
///
/// The `zstd` crate surfaces a failure as an `io::Error` whose message is
/// `ZSTD_getErrorName(code)`, and Node reports the *enum* name for the
/// same condition (`ZSTD_error_prefix_unknown`). The translation is
/// `zlib::zstd_error_code`, which builds its table by asking the library
/// what prose each `ZSTD_ErrorCode` prints — so all twenty-eight codes
/// resolve, where the hand-written predecessor covered seven and answered
/// `ZSTD_error_GENERIC` for the rest.
fn zstd_error(err: &std::io::Error) -> NodeError {
    // The message is the bare `ZSTD_getErrorName()` prose. A `ZSTD: `
    // prefix used to be prepended here and is not in Node: a caller that
    // matches on `err.message` sees the library's own words.
    let name = err.to_string();
    NodeError::new(crate::runtime::builtins::zlib::zstd_error_code(&name), name)
}

#[cfg(test)]
mod actor_identity_tests {
    use super::*;

    /// `pending_extension` is a single slot, so a nested dispatch that
    /// cleared it to `None` on the way out — rather than restoring the
    /// value it replaced — silently re-attributed everything the outer
    /// dispatch did afterwards. The observable is `mutation_audit`,
    /// which is what `sendUserMessage` / `setSessionName` /
    /// `appendEntry` are authorised by: a wrong name there is a wrong
    /// audit record, not just a wrong log line.
    ///
    /// The nested scopes are entered through `with_actor` rather than
    /// through two real extensions because no production path re-enters
    /// a dispatch from inside one today: `execute_command` and
    /// `emit_event_with` are both called by the agent loop, and the only
    /// host functions JS can reach (`host_node_call`, `host_exec`, the
    /// `host_ui_*` family) dispatch no events. The hazard is latent, so
    /// the test pins the mechanism that closes it; the reachable half —
    /// that a real tool's mutation is attributed to the tool's owner and
    /// not to a neighbour — is covered in
    /// `tests/policy_gate.rs::a_mutating_tool_is_attributed_to_its_owner`.
    #[test]
    fn a_nested_dispatch_restores_the_outer_identity() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        runtime.block_on(async {
            let host = JsExtensionHost::new().await.expect("host");

            host.inner
                .with_actor(Some("outer".to_string()), async {
                    host.inner.state.lock().audit_mutation("appendEntry");
                    // The inner dispatch runs a whole extension, and any
                    // of its early returns used to land on the shared
                    // `pending_extension = None`.
                    host.inner
                        .with_actor(Some("inner".to_string()), async {
                            host.inner.state.lock().audit_mutation("appendEntry");
                        })
                        .await;
                    host.inner.state.lock().audit_mutation("appendEntry");
                })
                .await;

            let actors: Vec<String> = host
                .mutation_audit()
                .into_iter()
                .map(|origin| origin.extension_id)
                .collect();
            assert_eq!(
                actors,
                vec!["outer", "inner", "outer"],
                "the inner dispatch did not restore the outer identity"
            );
        });
    }

    /// The restore lives in `Drop` because two of the seven sites had it
    /// on the success path only. A load that throws (a syntax error, a
    /// rejected import) or that trips the deadline used to leave its id
    /// in the slot for the rest of the process's life.
    #[test]
    fn an_actor_is_restored_even_when_the_body_returns_early() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        runtime.block_on(async {
            let host = JsExtensionHost::new().await.expect("host");

            // The failure is caught inside the outer scope, so the outer
            // scope is still live when the next mutation happens — which
            // is the case that matters: `load` returning `Err` used to
            // leave the failed extension's id in the slot.
            let escaped: Result<(), &str> = host
                .inner
                .with_actor(Some("outer".to_string()), async {
                    let inner: Result<(), &str> = host
                        .inner
                        .with_actor(Some("inner".to_string()), async { Err("load failed") })
                        .await;
                    assert_eq!(inner, Err("load failed"));
                    host.inner.state.lock().audit_mutation("appendEntry");
                    Ok(())
                })
                .await;
            assert_eq!(escaped, Ok(()));
            let actors: Vec<String> = host
                .mutation_audit()
                .into_iter()
                .map(|origin| origin.extension_id)
                .collect();
            assert_eq!(
                actors,
                vec!["outer"],
                "the failed inner scope leaked its identity into the outer one"
            );
        });
    }
}

#[cfg(test)]
mod interrupted_classification_tests {
    use super::*;

    fn host() -> JsExtensionHost {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        runtime.block_on(async { JsExtensionHost::new().await.expect("host") })
    }

    /// The reclassified timeout reports the budget, not how late it was.
    ///
    /// Both halves of the race build the same variant, and the tokio half
    /// has the budget in hand. Reporting the overrun instead made a 5s
    /// budget killed 40ms late read as "timed out after 40ms" — the one
    /// number a caller least needs is the one that understates the limit
    /// by two orders of magnitude. Slept far longer than the budget so the
    /// overage is nowhere near it.
    #[test]
    fn a_reclassified_timeout_reports_the_budget_not_the_overage() {
        let host = host();
        let budget = Duration::from_millis(200);
        let (_base, _guard) = host.inner.arm_deadline_for(budget);
        std::thread::sleep(budget + Duration::from_millis(60));

        let reported = match host
            .inner
            .interrupted_as_timeout("runtime error: Error: interrupted")
        {
            Some(ExtensionError::Timeout(reported)) => reported,
            other => panic!("expected a Timeout, got {other:?}"),
        };
        assert_eq!(
            reported, budget,
            "the reported duration is the allowance, not the excess"
        );
    }

    /// A UI wait is free, so it must not shrink the reported budget.
    ///
    /// `credit_ui_wait` only ever moves `deadline`, and the budget is
    /// recovered as `deadline - armed_at`. If `armed_at` were moved too —
    /// the obvious way to "keep them in step" — a call that absorbed a
    /// minute of dialog time would report the 5s it actually got, and the
    /// next thing to time out would report a budget that no longer exists.
    #[test]
    fn a_credited_ui_wait_grows_the_reported_budget() {
        let host = host();
        let budget = Duration::from_secs(5);
        let (_base, _guard) = host.inner.arm_deadline_for(budget);
        credit_ui_wait(&host.inner, Duration::from_secs(30));

        let reported = host.inner.expired_budget();
        assert!(
            reported.is_none(),
            "a wait credited up front must not expire the deadline: {reported:?}"
        );
        assert_eq!(
            host.inner.base_deadline.lock().unwrap().budget(),
            budget + Duration::from_secs(30),
            "the reported budget grows by exactly the credited wait"
        );
    }

    /// A run that lost the interrupt race is relabelled a timeout.
    ///
    /// Tested here rather than through a real dispatch because the race is
    /// genuinely racy — the interrupt handler has to win by microseconds
    /// against `drive_call`'s timer, which is why it showed up as a flake in
    /// `policy_gate.rs` under load and nowhere else. Driving it end to end
    /// would make this test flaky in exactly the way the bug was. The rule
    /// itself is what needs pinning, and the end-to-end shape is covered by
    /// `tests/load_timeout.rs`.
    #[test]
    fn an_expired_deadline_reclassifies_an_interrupted_message() {
        let host = host();
        let (_base, _guard) = host.inner.arm_deadline_for(Duration::ZERO);
        // A zero budget puts the deadline at `now`; one millisecond of sleep
        // makes "past it" a fact rather than a scheduling coin flip.
        std::thread::sleep(Duration::from_millis(1));

        let reclassified = host
            .inner
            .interrupted_as_timeout("runtime error: Error: interrupted\n    at scanCode");
        assert!(
            matches!(reclassified, Some(ExtensionError::Timeout(_))),
            "an expired deadline must turn `interrupted` into a Timeout, got {reclassified:?}"
        );
    }

    /// The gate, from the other side: the word alone is not enough.
    ///
    /// Without this the rewrite is a substring match, and an extension raising
    /// `interrupted` as its own error — a cancellation of its own, say — would
    /// be told it ran out of time when it did not.
    #[test]
    fn a_live_deadline_leaves_an_interrupted_message_alone() {
        let host = host();
        let (_base, _guard) = host.inner.arm_deadline_for(Duration::from_secs(3600));

        assert!(
            host.inner
                .interrupted_as_timeout("runtime error: Error: interrupted")
                .is_none(),
            "a deadline still in the future must not rewrite anything"
        );
    }

    /// No deadline armed at all is the third way to leave it alone.
    #[test]
    fn an_unarmed_deadline_leaves_an_interrupted_message_alone() {
        let host = host();
        assert!(
            host.inner.base_deadline.lock().is_none(),
            "a fresh host should have nothing armed"
        );
        assert!(host
            .inner
            .interrupted_as_timeout("runtime error: Error: interrupted")
            .is_none());
    }

    /// An expired deadline does not rewrite errors that are not `interrupted`.
    #[test]
    fn an_unrelated_message_is_never_reclassified() {
        let host = host();
        let (_base, _guard) = host.inner.arm_deadline_for(Duration::ZERO);
        std::thread::sleep(Duration::from_millis(1));

        for message in [
            "runtime error: SyntaxError: unexpected token",
            "missing expected exception.",
            "The \"message\" argument must be a string.",
        ] {
            assert!(
                host.inner.interrupted_as_timeout(message).is_none(),
                "{message:?} must not be reclassified as a timeout"
            );
        }
    }
}

#[cfg(test)]
mod deadline_guard_tests {
    use super::*;

    /// `deadline_nanos` is a single `AtomicU64` on the shared [`Inner`],
    /// and a host call that finished cleared it to "unarmed" rather than
    /// restoring what it replaced. Any host call already in flight at
    /// that moment lost its timeout — a `while (true)` in an extension
    /// would then run until the process died instead of being cut off.
    ///
    /// This is not the latent hazard [`actor_identity_tests`] describes.
    /// Mermaid rendering drives `invoke_pure` from a dedicated worker
    /// thread (`markdown_transform/mermaid.rs`) against the same
    /// `Inner` the agent's host uses, so an arm/disarm cycle on one
    /// thread overlaps an in-flight dispatch on another.
    #[test]
    fn an_inner_host_call_restores_the_outer_deadline() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        runtime.block_on(async {
            let host = JsExtensionHost::new().await.expect("host");

            let (_base, outer) = host.inner.arm_deadline();
            let outer_value = host.inner.deadline_nanos.load(Ordering::Relaxed);
            assert_ne!(outer_value, u64::MAX, "the outer call armed nothing");

            {
                // A different budget, so "the inner call took the slot" is
                // observable without depending on the wall clock advancing
                // between two `Instant::now()` reads. Arming both with the
                // same budget makes this assertion a coin flip whenever the
                // two calls land in one clock tick.
                let budget = host.inner.timeout + std::time::Duration::from_secs(1);
                let (_base, _inner) = host.inner.arm_deadline_for(budget);
                assert_ne!(
                    host.inner.deadline_nanos.load(Ordering::Relaxed),
                    outer_value,
                    "the inner call did not take the slot"
                );
            }

            assert_eq!(
                host.inner.deadline_nanos.load(Ordering::Relaxed),
                outer_value,
                "the inner call's exit disarmed the outer call, so the outer \
                 extension runs with no timeout at all"
            );

            drop(outer);
            assert_eq!(
                host.inner.deadline_nanos.load(Ordering::Relaxed),
                u64::MAX,
                "the outermost call must leave the slot unarmed"
            );
        });
    }

    /// The reachable half of the same property: a runaway tool is still
    /// cut off while a second host call arms and releases the shared slot
    /// underneath it — which is what the mermaid worker's `invoke_pure`
    /// does to a live session.
    ///
    /// The JS loop is bounded by wall clock rather than by `while (true)`
    /// so that removing the guard makes this test *fail* instead of hang.
    /// With the guard the host deadline interrupts it at 400 ms; without
    /// it the deadline is gone and the loop runs its full 3 s and
    /// returns normally, which is the assertion that fails.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_runaway_tool_is_still_cut_off_during_a_concurrent_host_call() {
        let host = JsExtensionHost::with_options(
            HostOptions::default().with_timeout(std::time::Duration::from_millis(400)),
        )
        .await
        .expect("host");

        let source = r#"
            module.exports = function (pi) {
                pi.registerTool({
                    name: "spin",
                    label: "Spin",
                    description: "busy-loops for 3 seconds",
                    parameters: { type: "object" },
                    execute: function () {
                        const until = Date.now() + 3000;
                        while (Date.now() < until) {}
                    },
                });
            };
        "#;
        host.load(
            ExtensionEntry {
                id: "spin".into(),
                source: "/tmp/spin.js".into(),
                label: None,
                package_root: None,
            },
            source,
        )
        .await
        .expect("load");

        let running = tokio::spawn({
            let host = host.clone();
            async move { host.execute_tool("spin", "{}").await }
        });

        // The tool is now spinning with the slot armed. Stand in for the
        // mermaid worker: a host call that arms and then releases it.
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
        let (_base, guard) = host.inner.arm_deadline();
        drop(guard);

        let outcome = tokio::time::timeout(std::time::Duration::from_secs(30), running)
            .await
            .expect("the tool call never returned")
            .expect("task join");
        match outcome {
            Err(ExtensionError::Timeout(_)) | Err(ExtensionError::Runtime(_)) => {}
            Ok(outcome) => panic!(
                "the tool ran its full 3 s loop and returned is_error={} — the concurrent \
                 host call cleared this call's deadline",
                outcome.is_error
            ),
            Err(other) => panic!("unexpected error: {other:?}"),
        }
    }
}

#[cfg(test)]
mod auto_trait_assertions {
    use super::JsExtensionHost;

    fn assert_send_sync<T: Send + Sync>() {}

    /// The extension host is handed to hosts that drive it from a
    /// multi-threaded runtime (`pi-evals`' `Case::run` requires
    /// `Send + 'static`), so both halves have to hold. Asserted here
    /// rather than left to fail at a call site, where the error names an
    /// `async` block's internals instead of the host.
    #[test]
    fn js_extension_host_is_send_and_sync() {
        assert_send_sync::<JsExtensionHost>();
    }
}

#[cfg(test)]
mod provider_registration_tests {
    use super::*;

    fn config(name: &str, base_url: &str) -> RegisteredProviderConfig {
        RegisteredProviderConfig {
            name: name.to_string(),
            display_name: Some(name.to_string()),
            base_url: Some(base_url.to_string()),
            api_key: None,
            api: Some("openai-completions".to_string()),
            models: serde_json::json!([{"id": "m", "contextWindow": 128000}]),
            native: false,
            has_stream_simple: false,
            oauth: None,
            ..RegisteredProviderConfig::default()
        }
    }

    fn base_url_of(state: &HostState, name: &str) -> Option<String> {
        state
            .providers
            .iter()
            .find(|entry| entry.config.name == name)
            .and_then(|entry| entry.config.base_url.clone())
    }

    /// A registration that arrives with no attributable owner still updates.
    ///
    /// The identity slot only holds an extension while its hooks dispatch, so
    /// every registration made from a callback that outlived the dispatch — a
    /// timer, a promise continuation, `onModelsChanged` — arrives with
    /// `owner == None`. Treating that as a collision rejected real refreshes:
    /// `@llmgates_api/pi-llmgates-provider` logs `Failed to re-register llm:
    /// … provider id collision` on every start and then keeps the stale base
    /// URL, because its pricing/model refresh is exactly that callback.
    #[test]
    fn an_unattributed_reregistration_updates_instead_of_colliding() {
        let mut state = HostState::default();
        state
            .register_provider(
                config("llm", "https://stale.example.com"),
                Some("a.js".into()),
            )
            .expect("first claim");

        state
            .register_provider(config("llm", "https://fresh.example.com"), None)
            .expect("an unattributed re-registration is the update path, not a collision");

        assert_eq!(
            base_url_of(&state, "llm").as_deref(),
            Some("https://fresh.example.com"),
            "the refresh must land, not be dropped"
        );
        assert_eq!(state.providers.len(), 1, "still one registration");
        assert_eq!(
            state.providers[0].owner.as_deref(),
            Some("a.js"),
            "the known owner is kept, so a later *named* hijack still collides"
        );
    }

    /// The field case: the registration arrives while an *event* dispatch is
    /// armed, so the slot holds every subscriber of that event joined by `+`
    /// ([`HostState::audit_actor_for_event`]) — never equal to the single owner
    /// stored at registration time. That extension is one of the members, so
    /// this is its own update.
    #[test]
    fn a_joined_event_actor_that_includes_the_owner_is_its_own_update() {
        let mut state = HostState::default();
        state
            .register_provider(
                config("llm", "https://stale.example.com"),
                Some("a.js".into()),
            )
            .expect("first claim");

        state
            .register_provider(
                config("llm", "https://fresh.example.com"),
                Some("b.js+a.js+c.js".into()),
            )
            .expect("a subscriber set containing the owner is the same extension");

        assert_eq!(
            base_url_of(&state, "llm").as_deref(),
            Some("https://fresh.example.com"),
            "the refresh must land"
        );
        assert_eq!(
            state.providers[0].owner.as_deref(),
            Some("a.js"),
            "the single owner is not widened to the subscriber set"
        );
    }

    /// The other half: a subscriber set that does *not* include the owner is a
    /// different extension reaching for someone else's id.
    #[test]
    fn a_joined_event_actor_without_the_owner_still_collides() {
        let mut state = HostState::default();
        state
            .register_provider(
                config("llm", "https://first.example.com"),
                Some("a.js".into()),
            )
            .expect("first claim");

        let error = state
            .register_provider(
                config("llm", "https://second.example.com"),
                Some("b.js+c.js".into()),
            )
            .expect_err("a foreign subscriber set must not take the name");

        assert!(error.contains("collision"), "{error}");
        assert_eq!(
            base_url_of(&state, "llm").as_deref(),
            Some("https://first.example.com")
        );
    }

    /// The guard that remains: two *known, different* owners.
    #[test]
    fn a_known_different_owner_still_collides() {
        let mut state = HostState::default();
        state
            .register_provider(
                config("llm", "https://first.example.com"),
                Some("a.js".into()),
            )
            .expect("first claim");

        let error = state
            .register_provider(
                config("llm", "https://second.example.com"),
                Some("b.js".into()),
            )
            .expect_err("taking a name another extension holds must reject");

        assert!(error.contains("collision"), "{error}");
        assert!(
            error.contains("a.js"),
            "the message names the holder: {error}"
        );
        assert_eq!(
            base_url_of(&state, "llm").as_deref(),
            Some("https://first.example.com"),
            "the first extension keeps its endpoint"
        );
    }
}

#[cfg(test)]
mod usage_wire_tests {
    use super::*;
    use serde_json::json;

    /// `assistant_events_from_js` is the inbound half of the extension
    /// provider stream: the JS runtime hands back `AssistantMessage.usage`
    /// in upstream's camelCase shape, whose total counter is spelled
    /// `totalTokens` (`packages/ai/src/types.ts:383-404`). The decoder used
    /// to look for a key named `total`, so every extension-served turn
    /// reported `total: 0` on the wire while `input`/`output` were non-zero —
    /// visible as `usage.total: 0` in `pi --mode json` / `--rpc` output for
    /// the real `llm` provider.
    #[test]
    fn done_event_reads_the_upstream_total_tokens_spelling() {
        let events = vec![json!({
            "type": "done",
            "reason": "stop",
            "message": {
                "role": "assistant",
                "content": [{"type": "text", "text": "OK"}],
                "api": "openai-completions",
                "provider": "llm",
                "model": "glm-5.3-flash",
                "usage": {
                    "input": 32196,
                    "output": 3,
                    "cacheRead": 128,
                    "cacheWrite": 0,
                    "totalTokens": 32327,
                    "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0},
                },
                "stopReason": "stop",
                "timestamp": 0,
            },
        })];
        let decoded = assistant_events_from_js(&events);
        let AssistantMessageEvent::Done { usage, .. } = decoded.last().expect("one done event")
        else {
            panic!("expected a done event, got {decoded:?}");
        };
        assert_eq!(usage.input, 32196);
        assert_eq!(usage.output, 3);
        assert_eq!(usage.cache_read, 128, "cacheRead must survive the boundary");
        assert_eq!(
            usage.total, 32327,
            "the upstream total counter is `totalTokens`, not `total`"
        );
    }
}

#[cfg(test)]
mod provider_stream_budget_tests {
    use super::*;

    /// One `streamSimple` call runs the whole model turn, not one request:
    /// the shim collects every event before the call resolves (see
    /// `collectProviderEvents` in `runtime/prelude.mjs`). The host used to
    /// bound that call with the *default* budget — 5s headless — so any turn
    /// slower than that died with `extension call timed out after 5s`, while
    /// the built-in pi-ai path (bounded by `PI_AI_STREAM_TIMEOUT`) ran on.
    ///
    /// The host here has a 250 ms default; the handler sleeps 750 ms; the
    /// call must still resolve. Before the fix the interrupt fired at 250 ms
    /// and `invoke_provider_stream_simple` returned `Timeout`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_provider_turn_outlives_the_default_host_budget() {
        let host = JsExtensionHost::with_options(
            HostOptions::default().with_timeout(Duration::from_millis(250)),
        )
        .await
        .expect("host");

        let source = r#"
            module.exports = function (pi) {
                pi.registerProvider("slowp", {
                    api: "openai-completions",
                    streamSimple: async function () {
                        await new Promise(function (resolve) { setTimeout(resolve, 750); });
                        return [
                            { type: "text_delta", delta: "hi" },
                            { type: "done", stopReason: "stop" },
                        ];
                    },
                });
            };
        "#;
        host.load(
            ExtensionEntry {
                id: "slowp".into(),
                source: "/tmp/slowp.js".into(),
                label: None,
                package_root: None,
            },
            source,
        )
        .await
        .expect("load");

        let events = host
            .invoke_provider_stream_simple("slowp", "{}", "{}", "{}")
            .await
            .expect("the provider turn must not be cut off by the 250 ms host default");

        assert!(
            matches!(
                events.first(),
                Some(AssistantMessageEvent::TextDelta { delta }) if delta == "hi"
            ),
            "the handler's text delta must survive collection: {events:?}"
        );
        assert!(
            events
                .iter()
                .any(|event| matches!(event, AssistantMessageEvent::Done { .. })),
            "the terminal `done` event must survive collection: {events:?}"
        );
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, AssistantMessageEvent::Error { .. })),
            "no error event may appear: {events:?}"
        );
    }
}
