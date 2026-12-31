//! `/login` + `/logout` — the credential pickers and the post-login rewire.
//!
//! Port of `handleLoginCommand` / `handleLogoutCommand` and the component
//! cluster behind them (`interactive-mode.ts:5429-5900`): the auth-type
//! selector ("Sign in with an account" / "Sign in with an API key"), the
//! provider list, the API-key prompt, and — the part that makes the feature
//! real — `completeProviderAuthentication`, which registers the freshly
//! authenticated provider so its models stream without a restart.
//!
//! ## Where the provider list comes from
//!
//! Upstream reads `session.modelRuntime.getProviders()` — the runtime
//! registry every provider module registered into. This port has two
//! sources instead of one:
//!
//! * [`BUILTIN_PROVIDERS`] — the compiled-in registry (`minimax-cn`,
//!   `openai`, …). `spec.oauth.is_some()` puts a provider under "account",
//!   `!spec.api_key_env.is_empty()` under "API key".
//! * `models-store.json` catalogs ([`InteractiveOptions::discovered`]) —
//!   providers only the TypeScript side knows about (`lumos`, `sub`,
//!   `opencode-go`). Upstream reaches these through an npm extension that
//!   declares `auth.oauth` / `auth.apiKey`; this build cannot run that
//!   extension, so they are listed under "API key" and accept whatever
//!   bearer token the user pastes. That is the honest mapping — the token
//!   goes into the same `auth.json` slot either way.
//!
//! Without the second source the user's own providers are invisible in the
//! picker, which is the gap this module exists to close.
//!
//! ## Why the OAuth flow runs on a spawned task
//!
//! `run_slash_command` is awaited inline by the render loop while it holds
//! `&mut App`, so awaiting a device-code flow there freezes the screen for
//! as long as the user takes to authorize. The flow instead runs on its own
//! task and pushes lines over a channel the loop drains every 50 ms beat
//! ([`drain_pending_login`]), which is what makes the URL / user code appear
//! when the provider emits them rather than all at once at the end.

use std::sync::Arc;

use pi_ai::auth::{ApiKeyCredential, Credential, CredentialStore};
use pi_protocol::{Api, ProviderId, UiRequest};
use pi_tui::app::App;
use pi_tui::components::keybindings::key_hint_or;
use pi_tui::dialog::{Dialog, DialogAction};
use pi_tui::input::Key;
use pi_tui::selector::{Selector, SelectorItem};
use tokio::sync::Mutex as AsyncMutex;

use pi_agent_core::Agent;

use super::oauth_login::{self, LoginOutcome};
use super::status_bar::sync_status_metrics;
use super::{sync_thinking_for_model, InteractiveOptions};

/// The two ways into a provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum LoginAuthType {
    /// OAuth / subscription sign-in.
    Account,
    /// A pasted API key.
    ApiKey,
}

impl LoginAuthType {
    /// Value fragment carried in the selector item (`login-auth:<this>`).
    fn as_value(self) -> &'static str {
        match self {
            Self::Account => "account",
            Self::ApiKey => "apikey",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value {
            "account" => Some(Self::Account),
            "apikey" => Some(Self::ApiKey),
            _ => None,
        }
    }
}

/// One row of the provider picker.
///
/// The picker only needs an id and a label; the `(transport, base_url)`
/// pairs a login would register are recomputed from `InteractiveOptions`
/// by `transports_for` at the moment the credential lands.
#[derive(Debug, Clone)]
struct LoginProvider {
    id: String,
    name: String,
}

const AUTH_ACCOUNT: &str = "login-auth:account";
const AUTH_API_KEY: &str = "login-auth:apikey";
const PROVIDER_PREFIX: &str = "login-provider:";
const LOGOUT_PREFIX: &str = "logout:";

/// Everything the driver remembers about an in-flight or waiting login.
#[derive(Default)]
pub(super) struct LoginState {
    /// An API-key prompt waiting for its answer.
    pub(super) pending_api_key: Option<PendingApiKey>,
    /// A spawned OAuth flow whose lines the loop drains.
    pending_oauth: Option<PendingOAuth>,
}

impl std::fmt::Debug for LoginState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoginState")
            .field("pending_api_key", &self.pending_api_key.is_some())
            .field("pending_oauth", &self.pending_oauth.is_some())
            .finish()
    }
}

/// An API-key prompt awaiting the dialog's answer.
pub(super) struct PendingApiKey {
    /// Provider the typed key belongs to.
    provider_id: String,
    /// Kept alive (never awaited) so the App does not reap the dialog as
    /// abandoned — the same bookkeeping `PendingRename` does.
    _reply: tokio::sync::oneshot::Receiver<Option<pi_protocol::UiResponse>>,
}

impl std::fmt::Debug for PendingApiKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PendingApiKey")
            .field("provider_id", &self.provider_id)
            .finish_non_exhaustive()
    }
}

/// A line the spawned OAuth flow wants the user to see, or its result.
enum LoginEvent {
    Progress(String),
    Done(LoginOutcome),
}

struct PendingOAuth {
    provider_id: String,
    events: tokio::sync::mpsc::UnboundedReceiver<LoginEvent>,
}

// ---------------------------------------------------------------------------
// Provider enumeration
// ---------------------------------------------------------------------------

/// Every provider the given auth type can be used with, sorted by name.
///
/// The sort is case-insensitive because `BUILTIN_PROVIDERS` is ordered by
/// hand for the *settings* screen and upstream sorts the login list by
/// `name.localeCompare` (`interactive-mode.ts:5457`).
fn login_providers(options: &InteractiveOptions, auth: LoginAuthType) -> Vec<LoginProvider> {
    let mut out: Vec<LoginProvider> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();

    for spec in pi_ai::providers::registry::BUILTIN_PROVIDERS {
        // `faux` is the offline test double: it needs no credential, so
        // offering it here would only produce an empty prompt.
        if spec.id == "faux" {
            continue;
        }
        let usable = match auth {
            LoginAuthType::Account => spec.oauth.is_some(),
            LoginAuthType::ApiKey => !spec.api_key_env.is_empty(),
        };
        if !usable {
            continue;
        }
        seen.insert(spec.id.to_string());
        out.push(LoginProvider {
            id: spec.id.to_string(),
            name: spec.display_name.to_string(),
        });
    }

    // `models-store.json` providers the registry does not know. They are
    // only reachable with a bearer token, so they belong under "API key".
    if auth == LoginAuthType::ApiKey {
        for catalog in &options.discovered {
            if seen.contains(&catalog.provider_id) {
                continue;
            }
            let transports = catalog.transports();
            if transports.is_empty() {
                continue;
            }
            seen.insert(catalog.provider_id.clone());
            out.push(LoginProvider {
                id: catalog.provider_id.clone(),
                name: catalog.provider_id.clone(),
            });
        }
    }

    out.sort_by_key(|entry| entry.name.to_lowercase());
    out
}

// ---------------------------------------------------------------------------
// Selectors
// ---------------------------------------------------------------------------

/// The key hint every login picker carries — upstream's
/// `ExtensionSelectorComponent` footer
/// (`components/extension-selector.ts:44-49`): the arrow glyphs are printed
/// raw rather than resolved from the chord table, the other two hints follow
/// whatever the user rebound them to.
fn select_hint() -> Vec<String> {
    vec![format!(
        "  ↑↓ navigate  {}  {}",
        key_hint_or("tui.select.confirm", "Enter", "select"),
        key_hint_or("tui.select.cancel", "Esc/Ctrl+C", "cancel"),
    )]
}

/// `/login` with no argument — upstream `showLoginAuthTypeSelector`
/// (`interactive-mode.ts:5518`).
pub(super) fn open_login_auth_selector(app: &mut App, options: &InteractiveOptions) {
    let mut items = Vec::new();
    if !login_providers(options, LoginAuthType::Account).is_empty() {
        items.push(
            SelectorItem::new(AUTH_ACCOUNT, "Sign in with an account".to_string())
                .with_description("Subscription / OAuth providers"),
        );
    }
    if !login_providers(options, LoginAuthType::ApiKey).is_empty() {
        items.push(
            SelectorItem::new(AUTH_API_KEY, "Sign in with an API key".to_string())
                .with_description("Providers that authenticate with a key or token"),
        );
    }
    if items.is_empty() {
        app.info("No login methods available.".to_string());
        return;
    }
    app.open_selector(
        Selector::new("Select authentication method", items).with_footer(select_hint()),
    );
}

/// The provider list for one auth type — upstream `showLoginProviderSelector`
/// (`interactive-mode.ts:5575`), titled by `OAuthSelectorComponent`
/// (`oauth-selector.ts:72`).
fn open_login_provider_selector(app: &mut App, options: &InteractiveOptions, auth: LoginAuthType) {
    let providers = login_providers(options, auth);
    if providers.is_empty() {
        let message = match auth {
            LoginAuthType::Account => "No subscription providers available.",
            LoginAuthType::ApiKey => "No API key providers available.",
        };
        app.info(message.to_string());
        return;
    }
    let items = providers
        .iter()
        .map(|provider| {
            let value = format!("{PROVIDER_PREFIX}{}:{}", auth.as_value(), provider.id);
            let item = SelectorItem::new(value, provider.name.clone());
            // Showing the id only when it differs keeps the everyday rows
            // (where the id *is* the name) uncluttered.
            if provider.name == provider.id {
                item
            } else {
                item.with_description(provider.id.clone())
            }
        })
        .collect::<Vec<_>>();
    app.open_selector(
        Selector::new("Select provider to configure:", items)
            .searchable(true)
            .with_max_visible(10)
            .with_footer(select_hint()),
    );
}

/// `/logout` with no argument — the stored credentials to remove
/// (`showOAuthSelector("logout")`, `interactive-mode.ts:5615`).
pub(super) fn open_logout_selector(app: &mut App, options: &InteractiveOptions) {
    let stored = match futures::executor::block_on(options.credential_store.list(None)) {
        Ok(stored) => stored,
        Err(error) => {
            app.info(format!("Could not read stored credentials: {error}"));
            return;
        }
    };
    if stored.is_empty() {
        app.info(
            "No stored credentials to remove. /logout only removes credentials saved by /login; \
             environment variables and models.json config are unchanged."
                .to_string(),
        );
        return;
    }
    let mut rows = stored
        .into_iter()
        .map(|info| {
            let name = pi_ai::providers::registry::find_provider(&info.provider_id)
                .map(|spec| spec.display_name.to_string())
                .unwrap_or_else(|| info.provider_id.clone());
            (info.provider_id, name)
        })
        .collect::<Vec<_>>();
    rows.sort_by_key(|row| row.1.to_lowercase());
    let items = rows
        .into_iter()
        .map(|(id, name)| {
            let item = SelectorItem::new(format!("{LOGOUT_PREFIX}{id}"), name.clone());
            // Same rule as the login list: show the id only when the display
            // name hides it.
            if name == id {
                item
            } else {
                item.with_description(id)
            }
        })
        .collect::<Vec<_>>();
    app.open_selector(
        Selector::new("Select provider to logout:", items)
            .searchable(true)
            .with_max_visible(10)
            .with_footer(select_hint()),
    );
}

// ---------------------------------------------------------------------------
// Selector dispatch
// ---------------------------------------------------------------------------

/// `login-auth:*` — drill into the provider list.
pub(super) fn handle_auth_type_choice(app: &mut App, options: &InteractiveOptions, value: &str) {
    match auth_type_of(value) {
        Some(auth) => open_login_provider_selector(app, options, auth),
        None => app.info(format!("/login: unknown authentication method `{value}`")),
    }
}

/// `login-provider:<authType>:<providerId>` — start the provider's flow.
///
/// Upstream `startProviderLogin` (`interactive-mode.ts:5508`): OAuth
/// providers run the flow, the rest prompt for a key.
pub(super) fn handle_provider_choice(app: &mut App, options: &mut InteractiveOptions, value: &str) {
    let Some((auth, provider_id)) = parse_provider_value(value) else {
        app.info(format!("/login: malformed selection `{value}`"));
        return;
    };
    let Some(auth) = LoginAuthType::parse(auth) else {
        app.info(format!("/login: unknown authentication method `{auth}`"));
        return;
    };
    match auth {
        LoginAuthType::Account => start_oauth_login(app, options, provider_id),
        LoginAuthType::ApiKey => open_api_key_dialog(app, options, provider_id),
    }
}

/// `logout:<providerId>` — remove a stored credential.
pub(super) async fn handle_logout_choice(
    app: &mut App,
    agent: &Arc<AsyncMutex<Agent>>,
    options: &mut InteractiveOptions,
    provider_id: &str,
) {
    logout_provider(app, agent, options, provider_id).await;
}

// ---------------------------------------------------------------------------
// `/login <provider>` (the argument form)
// ---------------------------------------------------------------------------

/// `/login <provider>` — skip the pickers and go straight to the flow.
///
/// Upstream has no argument form; this is the port's shortcut, and it is
/// what makes `/login minimax-cn` work as a one-liner.
pub(super) fn start_login_for_provider(
    app: &mut App,
    options: &mut InteractiveOptions,
    provider_id: &str,
) {
    let api_key_capable = login_providers(options, LoginAuthType::ApiKey)
        .iter()
        .any(|provider| provider.id == provider_id);
    if api_key_capable {
        open_api_key_dialog(app, options, provider_id);
        return;
    }
    if login_providers(options, LoginAuthType::Account)
        .iter()
        .any(|provider| provider.id == provider_id)
    {
        start_oauth_login(app, options, provider_id);
        return;
    }
    app.info(format!(
        "/login {provider_id}: unknown provider id. Run /login for the list."
    ));
}

// ---------------------------------------------------------------------------
// API-key branch
// ---------------------------------------------------------------------------

/// Prompt for the provider's key — upstream `showApiKeyLoginDialog`
/// (`interactive-mode.ts:5803`).
fn open_api_key_dialog(app: &mut App, options: &mut InteractiveOptions, provider_id: &str) {
    if options.pickers.login.pending_api_key.is_some() {
        app.info("/login: a key prompt is already open".to_string());
        return;
    }
    let name = display_name(provider_id);
    let (tx, rx) = tokio::sync::oneshot::channel();
    let request = UiRequest::Input {
        title: format!("Enter the API key for {name}"),
        placeholder: Some("sk-…".to_string()),
    };
    // The key is masked on screen: upstream renders it in the clear
    // (`interactive-mode.ts:5885`), which is a shoulder-surfing hazard in a
    // terminal that scrolls back.
    if !app.open_dialog(Dialog::new(request, tx).masked(true)) {
        app.info("/login: another dialog is already open".to_string());
        return;
    }
    options.pickers.login.pending_api_key = Some(PendingApiKey {
        provider_id: provider_id.to_string(),
        _reply: rx,
    });
}

/// Drive the key prompt for one key and persist the answer.
///
/// Mirrors [`handle_rename_dialog_key`](super::session_picker::handle_rename_dialog_key):
/// the dialog is taken out of the App so its answer can be read before the
/// App drops it, and an unresolved key puts it straight back.
pub(super) async fn handle_api_key_dialog_key(
    app: &mut App,
    agent: &Arc<AsyncMutex<Agent>>,
    options: &mut InteractiveOptions,
    key: Key,
) {
    let Some(pending) = options.pickers.login.pending_api_key.take() else {
        return;
    };
    let Some(mut dialog) = app.take_dialog() else {
        options.pickers.login.pending_api_key = Some(pending);
        return;
    };
    let DialogAction::Resolved(response) = dialog.handle_key(key) else {
        let _ = app.open_dialog(dialog);
        options.pickers.login.pending_api_key = Some(pending);
        return;
    };
    let value = match response {
        Some(pi_protocol::UiResponse::Input { value }) => value,
        // `Esc` / `Ctrl+C` cancels (`cancel_response` returns `None` for an
        // input dialog); so does an empty answer, matching upstream's
        // `LoginDialogComponent.submit` guard.
        _ => String::new(),
    };
    let key_text = value.trim();
    if key_text.is_empty() {
        app.info("Login cancelled".to_string());
        return;
    }
    let provider_id = pending.provider_id;
    match store_api_key(options.credential_store.as_ref(), &provider_id, key_text).await {
        Ok(()) => {
            app.info(format!("Saved API key for {}.", display_name(&provider_id)));
            reapply_credential(app, agent, options, &provider_id).await;
        }
        Err(error) => app.info(format!(
            "Failed to save API key for {}: {error}",
            display_name(&provider_id)
        )),
    }
}

/// Write `key` into the credential store as this provider's api key.
///
/// The value is stored **verbatim**: a `$VAR` / `${VAR}` answer stays a
/// reference and is expanded when the store is read, which is what upstream
/// does and what lets a user keep the secret out of `auth.json`.
async fn store_api_key(
    store: &dyn CredentialStore,
    provider_id: &str,
    key: &str,
) -> Result<(), String> {
    let key = key.to_string();
    let stored = store
        .modify(
            provider_id,
            Box::new(move |_current| {
                Box::pin(async move {
                    Ok(Some(Credential::ApiKey(ApiKeyCredential {
                        key: Some(key),
                        env: None,
                    })))
                })
            }),
            None,
        )
        .await
        .map_err(|error| error.to_string())?;
    stored
        .map(|_| ())
        .ok_or_else(|| "the credential store rejected the key".to_string())
}

// ---------------------------------------------------------------------------
// Account branch
// ---------------------------------------------------------------------------

/// Run the provider's OAuth flow on its own task.
fn start_oauth_login(app: &mut App, options: &mut InteractiveOptions, provider_id: &str) {
    if options.pickers.login.pending_oauth.is_some() {
        app.info("/login: a sign-in is already running".to_string());
        return;
    }
    let Some(spec) = pi_ai::providers::registry::find_provider(provider_id) else {
        app.info(format!("/login {provider_id}: unknown provider id"));
        return;
    };
    if spec.oauth.is_none() {
        app.info(format!(
            "/login {provider_id}: provider does not use OAuth — sign in with an API key instead"
        ));
        return;
    }
    let (tx, events) = tokio::sync::mpsc::unbounded_channel();
    let sink_tx = tx.clone();
    let store = options.credential_store.clone();
    app.info(format!("Signing in to {}…", display_name(provider_id)));
    // The flow owns no `App` handle: it pushes lines over the channel and
    // the render loop drains them on the next beat, so the device code the
    // provider emits is on screen while the user is still authorizing.
    tokio::spawn(async move {
        let sink: oauth_login::EventSink = Arc::new(move |body| {
            let _ = sink_tx.send(LoginEvent::Progress(body));
        });
        let outcome = oauth_login::run_oauth_login_with_sink(sink, store, spec).await;
        let _ = tx.send(LoginEvent::Done(outcome));
    });
    options.pickers.login.pending_oauth = Some(PendingOAuth {
        provider_id: provider_id.to_string(),
        events,
    });
}

/// Forward the running flow's lines to the app; finish the login when it
/// ends.
///
/// Called once per render-loop beat. A no-op when nothing is signing in.
pub(super) async fn drain_pending_login(
    app: &mut App,
    agent: &Arc<AsyncMutex<Agent>>,
    options: &mut InteractiveOptions,
) {
    let mut done: Option<(String, LoginOutcome)> = None;
    if let Some(pending) = options.pickers.login.pending_oauth.as_mut() {
        while let Ok(event) = pending.events.try_recv() {
            match event {
                LoginEvent::Progress(body) => app.info_block(body),
                LoginEvent::Done(outcome) => {
                    done = Some((pending.provider_id.clone(), outcome));
                    break;
                }
            }
        }
    }
    let Some((provider_id, outcome)) = done else {
        return;
    };
    options.pickers.login.pending_oauth = None;
    app.info(oauth_login::describe_outcome(&outcome));
    if matches!(outcome, LoginOutcome::Stored { .. }) {
        reapply_credential(app, agent, options, &provider_id).await;
    }
}

// ---------------------------------------------------------------------------
// Making the credential take effect (the `completeProviderAuthentication` half)
// ---------------------------------------------------------------------------

/// Register the provider the new credential belongs to, so its models
/// stream **without restarting the session**.
///
/// Upstream's `synchronizeCredentialState` (`model-runtime.ts:514`) rebuilds
/// the provider set and refreshes the availability snapshot. Here the
/// equivalent is [`ProviderRouter::register_provider`], which reaches the
/// `stream_fn` the TUI already holds because the router became a shared
/// handle — the adapter table is behind an `Arc<RwLock<…>>`, so registering
/// through any clone is visible to every other clone.
///
/// Registering is not optional bookkeeping: the router only installs an
/// adapter for a provider it can authenticate, so before this runs the
/// provider's models are listed by `/model` (the selector reads the store
/// live) but fail with `UnsupportedProvider` when selected.
pub(super) async fn reapply_credential(
    app: &mut App,
    agent: &Arc<AsyncMutex<Agent>>,
    options: &mut InteractiveOptions,
    provider_id: &str,
) {
    let Some(router) = options.router.clone() else {
        return;
    };
    let Some(token) = stored_token(options.credential_store.as_ref(), provider_id).await else {
        app.info(format!(
            "/login: {} is stored but empty — nothing to register",
            display_name(provider_id)
        ));
        return;
    };

    // A subscription login (Codex, Anthropic, xAI, Radius) gets an adapter
    // that refreshes the token per request; everything else is registered
    // with the token read above.
    let is_oauth = matches!(
        options.credential_store.read(provider_id, None).await,
        Ok(Some(Credential::OAuth(_)))
    );
    if !(is_oauth && router.register_oauth_provider(provider_id)) {
        let transports = transports_for(options, provider_id);
        if transports.is_empty() {
            app.info(format!(
                "/login: no endpoint known for {provider_id}; its models stay unavailable"
            ));
            return;
        }
        // Register one adapter per transport: `opencode-go` speaks three
        // protocols, and a name-keyed map could only have held one.
        let mut failed = None;
        for (api, base_url) in transports {
            if let Err(error) =
                router.register_provider(provider_id, api, Some(base_url), Some(token.clone()))
            {
                failed = Some(error.to_string());
            }
        }
        if let Some(error) = failed {
            app.info(format!("/login: {provider_id}: {error}"));
        }
    }

    // The catalog is normally already merged (startup folds `models-store`
    // in), so this only matters for a provider that appeared since — a
    // `models-store.json` written by a TypeScript run while this one was
    // open.
    if options
        .models
        .iter()
        .all(|(provider, _)| provider.0 != provider_id)
    {
        if let Some(catalog) = options
            .discovered
            .iter()
            .find(|catalog| catalog.provider_id == provider_id)
        {
            options.models.set_provider(
                ProviderId::new(provider_id),
                catalog.to_models(&ProviderId::new(provider_id)),
            );
        }
    }

    // Upstream auto-selects the provider's default model when the current
    // one is unreachable (`completeProviderAuthentication`,
    // `interactive-mode.ts:5679`) — landing the user on a working model is
    // the difference between "login succeeded" and "login did something".
    let mut agent_guard = agent.lock().await;
    if router.require(agent_guard.model()).is_err() {
        if let Some(model) = first_model_of(options, provider_id) {
            app.queue_model_switch(&mut agent_guard, model);
            sync_status_metrics(app, options, agent_guard.model());
            sync_thinking_for_model(app, &mut agent_guard);
            app.info(format!("model → {}", agent_guard.model().id));
        }
    }
}

/// The `(api, base_url)` pairs a provider's adapter is built from.
fn transports_for(options: &InteractiveOptions, provider_id: &str) -> Vec<(Api, String)> {
    if let Some(catalog) = options
        .discovered
        .iter()
        .find(|catalog| catalog.provider_id == provider_id)
    {
        let transports = catalog.transports();
        if !transports.is_empty() {
            return transports;
        }
    }
    pi_ai::providers::registry::find_provider(provider_id)
        .map(|spec| vec![(spec.api, spec.default_base_url.to_string())])
        .unwrap_or_default()
}

/// The bearer token a stored credential lends `provider_id`.
///
/// The same reduction `main.rs` performs at startup; this port reads stored
/// tokens and never refreshes them.
async fn stored_token(store: &dyn CredentialStore, provider_id: &str) -> Option<String> {
    let credential = store.read(provider_id, None).await.ok().flatten()?;
    let token = match credential {
        Credential::ApiKey(api_key) => api_key.key,
        Credential::OAuth(oauth) => Some(oauth.access),
    };
    token
        .map(|token| token.trim().to_string())
        .filter(|token| !token.is_empty())
}

/// The first model `provider_id` offers, in catalog order.
fn first_model_of(options: &InteractiveOptions, provider_id: &str) -> Option<pi_protocol::Model> {
    let mut models = options
        .models
        .iter()
        .filter(|(provider, _)| provider.0 == provider_id)
        .map(|(_, model)| model.clone())
        .collect::<Vec<_>>();
    models.sort_by(|a, b| a.id.cmp(&b.id));
    models.into_iter().next()
}

// ---------------------------------------------------------------------------
// `/logout`
// ---------------------------------------------------------------------------

/// Remove a stored credential, drop the adapter and the catalog rows behind
/// it — upstream `modelRuntime.logout` (`model-runtime.ts`, `logout`).
pub(super) async fn logout_provider(
    app: &mut App,
    agent: &Arc<AsyncMutex<Agent>>,
    options: &mut InteractiveOptions,
    provider_id: &str,
) {
    let type_is_oauth = matches!(
        options.credential_store.read(provider_id, None).await,
        Ok(Some(Credential::OAuth(_)))
    );
    if let Err(error) = options.credential_store.delete(provider_id, None).await {
        app.info(format!("Logout failed: {error}"));
        return;
    }

    if let Some(router) = options.router.as_ref() {
        router.unregister_provider(provider_id);
    }
    options
        .models
        .set_provider(ProviderId::new(provider_id), Vec::new());

    // The session must not stay pinned to a model whose provider just went
    // away: upstream re-resolves the model after a logout for the same
    // reason. Otherwise the next turn fails instead of the UI noticing now.
    let mut agent_guard = agent.lock().await;
    let current_belongs = agent_guard.model().provider.0 == provider_id;
    let orphaned = current_belongs && !provider_has_another_source(options, provider_id);
    if orphaned {
        let fallback = options
            .models
            .iter()
            .map(|(_, model)| model.clone())
            .filter(|model| {
                options
                    .router
                    .as_ref()
                    .map(|router| router.require(model).is_ok())
                    .unwrap_or(true)
            })
            .min_by(|a, b| {
                (a.provider.0.clone(), a.id.clone()).cmp(&(b.provider.0.clone(), b.id.clone()))
            });
        if let Some(model) = fallback {
            app.queue_model_switch(&mut agent_guard, model);
            sync_status_metrics(app, options, agent_guard.model());
            sync_thinking_for_model(app, &mut agent_guard);
            app.info(format!(
                "Logged out of {}. model → {}",
                display_name(provider_id),
                agent_guard.model().id
            ));
            return;
        }
    }
    drop(agent_guard);

    let action = if type_is_oauth {
        format!("Logged out of {}", display_name(provider_id))
    } else {
        format!(
            "Removed stored API key for {}. Environment variables and models.json config are unchanged.",
            display_name(provider_id)
        )
    };
    app.info(action);
}

/// Whether something other than the credential store can still authenticate
/// `provider_id` — an exported env var, or a provider that needs no auth.
fn provider_has_another_source(options: &InteractiveOptions, provider_id: &str) -> bool {
    match pi_ai::providers::registry::find_provider(provider_id) {
        Some(spec) if spec.oauth.is_some() => false,
        Some(spec) if !spec.api_key_env.is_empty() => {
            pi_ai::env_api_keys::find_env_keys(provider_id, None).is_some()
        }
        // A provider the registry does not know about (a `models-store`
        // catalog) is only reachable through the credential just deleted.
        _ => options
            .discovered
            .iter()
            .all(|catalog| catalog.provider_id != provider_id),
    }
}

/// The human name for a provider id, falling back to the id itself.
fn display_name(provider_id: &str) -> String {
    pi_ai::providers::registry::find_provider(provider_id)
        .map(|spec| spec.display_name.to_string())
        .unwrap_or_else(|| provider_id.to_string())
}

// ---------------------------------------------------------------------------
// Misc
// ---------------------------------------------------------------------------

/// Whether `name` is an auth-type selection value (used by the driver to
/// recognise the picker it opened).
pub(super) fn is_auth_type_value(value: &str) -> bool {
    matches!(value, AUTH_ACCOUNT | AUTH_API_KEY)
}

/// Turn a `login-provider:` selection back into its `(auth, id)` pair.
pub(super) fn parse_provider_value(value: &str) -> Option<(&str, &str)> {
    value.strip_prefix(PROVIDER_PREFIX)?.split_once(':')
}

/// Whether `value` is a logout selection.
pub(super) fn parse_logout_value(value: &str) -> Option<&str> {
    value.strip_prefix(LOGOUT_PREFIX)
}

/// Translate the auth-type selection value into its enum.
pub(super) fn auth_type_of(value: &str) -> Option<LoginAuthType> {
    LoginAuthType::parse(value.strip_prefix("login-auth:")?)
}

/// Whether the API-key prompt owns the keyboard: the driver routes every
/// key to it until the dialog resolves.
pub(super) fn owns_keyboard(options: &InteractiveOptions) -> bool {
    options.pickers.login.pending_api_key.is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    use pi_agent_core::AgentOptions;
    use pi_ai::auth::InMemoryCredentialStore;
    use pi_ai::providers::faux::FauxProvider;
    use pi_ai::stream::SharedStreamFn;
    use pi_protocol::Model;
    use pi_tui::app::AppConfig;
    use pi_tui::input::{KeyCode, KeyModifiers};

    const PROVIDER: &str = "openai";

    fn openai_model() -> Model {
        Model {
            provider: ProviderId::new(PROVIDER),
            id: "gpt-4o".to_string(),
            // `openai` is the Responses family, matching upstream.
            api: Api::OpenAiResponses,
            label: None,
            context_window: 0,
            max_output_tokens: 0,
        }
    }

    /// The TUI as `main.rs` wires it, minus the terminal: an env-only router
    /// (no credentials), an empty credential store, and an agent parked on
    /// the provider that is about to be signed in to.
    async fn fixture() -> (
        App,
        Arc<AsyncMutex<Agent>>,
        InteractiveOptions,
        crate::provider::ProviderRouter,
    ) {
        let agent = Arc::new(AsyncMutex::new(Agent::new(AgentOptions::new(
            openai_model(),
            Arc::new(FauxProvider::default()) as SharedStreamFn,
            "you are pi",
        ))));
        let app = App::new(
            &*agent.lock().await,
            AppConfig {
                session_id: "login".into(),
                ..AppConfig::default()
            },
        );
        let router = crate::provider::ProviderRouter::from_env_with(|_| None);
        let mut models = pi_ai::models::Models::default();
        models.set_provider(ProviderId::new(PROVIDER), vec![openai_model()]);
        let options = InteractiveOptions {
            models,
            credential_store: Arc::new(InMemoryCredentialStore::new()),
            router: Some(router.clone()),
            ..InteractiveOptions::default()
        };
        (app, agent, options, router)
    }

    /// The whole `/login` loop, driven through the driver's own dispatcher:
    /// the auth-type picker opens, "API key" leads to the provider list, the
    /// provider leads to the key prompt, and the answer makes the provider
    /// stream — no restart, no environment variable.
    #[tokio::test(flavor = "current_thread")]
    async fn login_with_an_api_key_registers_the_provider() {
        let (mut app, agent, mut options, router) = fixture().await;
        let model = openai_model();
        assert!(
            router.require(&model).is_err(),
            "openai starts unconfigured"
        );

        // `/login` with no argument.
        open_login_auth_selector(&mut app, &options);
        assert!(app.selector_open(), "the auth-type picker must open");

        // "Sign in with an API key" → the provider list.
        super::super::apply_selector_choice(&mut app, &agent, AUTH_API_KEY, &mut options).await;
        assert!(app.selector_open(), "the provider picker must open");

        // Picking a provider opens the (masked) key prompt.
        let provider_value = format!(
            "{PROVIDER_PREFIX}{}:{PROVIDER}",
            LoginAuthType::ApiKey.as_value()
        );
        super::super::apply_selector_choice(&mut app, &agent, &provider_value, &mut options).await;
        assert!(app.dialog_open(), "the key prompt must be ON SCREEN");
        assert!(owns_keyboard(&options), "the key prompt owns the keyboard");

        // Entering the key is what registers the provider.
        for ch in "sk-test".chars() {
            handle_api_key_dialog_key(&mut app, &agent, &mut options, Key::char(ch)).await;
        }
        handle_api_key_dialog_key(
            &mut app,
            &agent,
            &mut options,
            Key::new(KeyCode::Enter, KeyModifiers::NONE),
        )
        .await;
        assert!(!owns_keyboard(&options), "the prompt resolved");

        let stored = options
            .credential_store
            .read(PROVIDER, None)
            .await
            .expect("read the store")
            .expect("the key was written");
        match stored {
            Credential::ApiKey(api_key) => assert_eq!(api_key.key.as_deref(), Some("sk-test")),
            other => panic!("expected an api-key credential, got {other:?}"),
        }
        assert!(
            router.require(&model).is_ok(),
            "the provider streams without a restart"
        );
    }

    /// `/logout` is the inverse: the credential goes away and the provider
    /// stops resolving.
    #[tokio::test(flavor = "current_thread")]
    async fn logout_removes_the_credential_and_the_adapter() {
        let (mut app, agent, mut options, router) = fixture().await;
        let model = openai_model();
        router
            .register_provider(PROVIDER, Api::OpenAiResponses, None, Some("sk-test".into()))
            .expect("register");
        options
            .credential_store
            .modify(
                PROVIDER,
                Box::new(|_| {
                    Box::pin(async {
                        Ok(Some(Credential::ApiKey(ApiKeyCredential {
                            key: Some("sk-test".into()),
                            env: None,
                        })))
                    })
                }),
                None,
            )
            .await
            .expect("seed the store");
        assert!(router.require(&model).is_ok());

        logout_provider(&mut app, &agent, &mut options, PROVIDER).await;

        assert!(
            options
                .credential_store
                .read(PROVIDER, None)
                .await
                .expect("read the store")
                .is_none(),
            "the credential must be deleted"
        );
        assert!(
            router.require(&model).is_err(),
            "the adapter must be dropped"
        );
    }
}
