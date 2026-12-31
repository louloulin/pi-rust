//! `pi auth check | print-api-key | print-bearer-token` — port of upstream
//! `cli/auth-command.ts`, `cli/auth-check.ts` and `cli/credential-print.ts`.
//!
//! * `check` reports whether a provider is ready to authenticate:
//!   `ready` (exit 0), `not_ready` (exit 1) or `invalid` (exit 2), as text
//!   or `--json`, optionally with `--credentials`. Expired OAuth credentials
//!   are refreshed unless `--no-refresh`.
//! * `print-api-key` / `print-bearer-token` print exactly one configured
//!   credential for an external client; the bearer token is refreshed when
//!   it expires within `--min-expiry` (default 30m).
//!
//! Credentials come from `~/.pi/agent/auth.json` and the environment through
//! `pi_ai`'s shared resolution policy (a stored credential owns its
//! provider; the environment is consulted only when nothing is stored).

use std::collections::BTreeMap;
use std::sync::Arc;

use pi_ai::models::Models;
use pi_ai::{
    default_provider_auth_context, provider_auth_for, resolve_provider_auth, ApiKeyCredential,
    AuthContext, AuthResolutionOverrides, AuthResult, AuthType, Credential, CredentialStore,
    FileCredentialStore, ProviderAuth,
};
use serde::Serialize;

/// `bearer_token` default minimum validity (upstream
/// `DEFAULT_BEARER_TOKEN_MIN_EXPIRY_MS`).
const DEFAULT_BEARER_TOKEN_MIN_EXPIRY_MS: i64 = 30 * 60_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Check,
    ApiKey,
    BearerToken,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Self::Check => "auth check",
            Self::ApiKey => "auth print-api-key",
            Self::BearerToken => "auth print-bearer-token",
        }
    }

    fn usage(self) -> &'static str {
        match self {
            Self::Check => {
                "pi auth check --provider <provider> [--json] [--credentials] [--no-refresh]"
            }
            Self::ApiKey => "pi auth print-api-key --provider <provider> [--model <model>]",
            Self::BearerToken => "pi auth print-bearer-token --provider <provider> [--model <model>] [--min-expiry <duration>]",
        }
    }
}

#[derive(Debug, Default)]
struct Parsed {
    provider: Option<String>,
    model: Option<String>,
    json: bool,
    credentials: bool,
    no_refresh: bool,
    min_expiry_ms: Option<i64>,
}

/// Upstream `AuthCommandError`: the message is shown as `Error: <message>`.
struct AuthCommandError(String);

/// What the parser rejected: an unknown flag is reported with a usage hint.
enum ParseError {
    Command(AuthCommandError),
    UnknownOption(String),
}

fn print_help() {
    println!(
        "Usage:\n  pi auth print-api-key [--provider <provider>] [--model <model>]\n  pi auth print-bearer-token [--provider <provider>] [--model <model>] [--min-expiry <duration>]\n  pi auth check [--provider <provider>] [--model <model>] [--json] [--credentials] [--no-refresh]\n\nAuth commands require at least one of --provider or --model. Checks refresh expired OAuth credentials by default; --no-refresh prevents this. --credentials emits the credential, or includes it in JSON output."
    );
}

fn parse_min_expiry(value: Option<&String>) -> Result<i64, AuthCommandError> {
    let invalid = || AuthCommandError("--min-expiry must use a duration such as 30m or 1h".into());
    let value = value.ok_or_else(invalid)?.to_ascii_lowercase();
    let digits: String = value.chars().take_while(char::is_ascii_digit).collect();
    let unit = &value[digits.len()..];
    let amount: i64 = digits.parse().map_err(|_| invalid())?;
    let factor = match unit {
        "ms" => 1,
        "s" => 1_000,
        "m" => 60_000,
        "h" => 3_600_000,
        _ => return Err(invalid()),
    };
    Ok(amount * factor)
}

fn parse(kind: Kind, args: &[String]) -> Result<Parsed, ParseError> {
    let mut parsed = Parsed::default();
    let mut index = 0;
    let only_check = |arg: &str| {
        ParseError::Command(AuthCommandError(format!(
            "{arg} is only supported by auth check"
        )))
    };
    while index < args.len() {
        let arg = args[index].as_str();
        index += 1;
        let (name, inline) = match arg.split_once('=') {
            Some((name, value)) if name.starts_with("--") => (name, Some(value.to_string())),
            _ => (arg, None),
        };
        match name {
            "--min-expiry" => {
                if kind != Kind::BearerToken {
                    return Err(ParseError::Command(AuthCommandError(
                        "--min-expiry is only supported by print-bearer-token".into(),
                    )));
                }
                let value = match inline {
                    Some(value) => Some(value),
                    None => {
                        index += 1;
                        args.get(index - 1).cloned()
                    }
                };
                parsed.min_expiry_ms =
                    Some(parse_min_expiry(value.as_ref()).map_err(ParseError::Command)?);
            }
            "--json" | "--credentials" | "--no-refresh" => {
                if kind != Kind::Check {
                    return Err(only_check(name));
                }
                match name {
                    "--json" => parsed.json = true,
                    "--credentials" => parsed.credentials = true,
                    _ => parsed.no_refresh = true,
                }
            }
            "--provider" | "--model" => {
                let value = match inline {
                    Some(value) => Some(value),
                    None if index < args.len() => {
                        index += 1;
                        Some(args[index - 1].clone())
                    }
                    None => None,
                };
                if let Some(value) = value {
                    if name == "--provider" {
                        parsed.provider = Some(value);
                    } else {
                        parsed.model = Some(value);
                    }
                }
            }
            "--api-key" => {
                return Err(ParseError::Command(AuthCommandError(
                    "Auth commands only accept --provider and --model".into(),
                )))
            }
            _ if name.starts_with("--") => {
                return Err(ParseError::UnknownOption(
                    name.trim_start_matches('-').to_string(),
                ))
            }
            _ => {
                return Err(ParseError::Command(AuthCommandError(
                    "Auth commands only accept --provider and --model".into(),
                )))
            }
        }
    }
    parsed.provider = parsed
        .provider
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty());
    parsed.model = parsed
        .model
        .map(|m| m.trim().to_string())
        .filter(|m| !m.is_empty());
    if parsed.provider.is_none() && parsed.model.is_none() {
        let message = if kind == Kind::Check {
            "Auth checks require --provider <provider> or --model <model>"
        } else {
            "Credential printing requires --provider <provider> or --model <model>"
        };
        return Err(ParseError::Command(AuthCommandError(message.into())));
    }
    Ok(parsed)
}

/// Run `pi auth ...`. `args` starts with `auth`. Returns the exit code.
pub fn run(args: &[String], models: &dyn Fn() -> Models) -> i32 {
    let sub = args.get(1).map(String::as_str);
    if sub.is_none() || sub == Some("help") || args.iter().any(|arg| arg == "--help" || arg == "-h")
    {
        print_help();
        return 0;
    }
    let kind = match sub {
        Some("check") => Kind::Check,
        Some("print-api-key") => Kind::ApiKey,
        Some("print-bearer-token") => Kind::BearerToken,
        other => {
            eprintln!(
                "Error: Unknown auth command \"{}\". Use \"pi auth print-api-key\", \"pi auth print-bearer-token\", or \"pi auth check\".",
                other.unwrap_or_default()
            );
            return 1;
        }
    };
    let parsed = match parse(kind, &args[2..]) {
        Ok(parsed) => parsed,
        Err(ParseError::UnknownOption(option)) => {
            eprintln!("Unknown option --{option} for \"{}\".", kind.name());
            eprintln!("Use \"pi --help\" or \"{}\".", kind.usage());
            return 1;
        }
        Err(ParseError::Command(AuthCommandError(message))) => {
            eprintln!("Error: {message}");
            return if kind == Kind::Check { 2 } else { 1 };
        }
    };

    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(err) => {
            eprintln!("Error: failed to build tokio runtime: {err}");
            return if kind == Kind::Check { 2 } else { 1 };
        }
    };
    let env = AuthEnv {
        models: models(),
        store: Arc::new(FileCredentialStore::new(crate::paths::auth_json_path())),
        context: default_provider_auth_context(),
    };
    if kind == Kind::Check {
        return runtime.block_on(run_check(&env, &parsed));
    }
    match runtime.block_on(resolve_credential_for_print(&env, &parsed, kind)) {
        Ok(credential) => {
            println!("{credential}");
            0
        }
        Err(AuthCommandError(message)) => {
            eprintln!("Error: {message}");
            1
        }
    }
}

struct AuthEnv {
    models: Models,
    store: Arc<dyn CredentialStore>,
    context: Arc<dyn AuthContext>,
}

impl AuthEnv {
    /// Upstream `modelRuntime.getProvider(id)`: a registry provider, or one
    /// the catalog (models.json / models-store.json) carries.
    fn known_provider(&self, provider: &str) -> Option<String> {
        if provider_auth_for(provider).is_some() {
            return Some(provider.to_string());
        }
        let lower = provider.to_lowercase();
        self.models
            .iter()
            .map(|(id, _)| id.0.clone())
            .find(|id| id.to_lowercase() == lower)
    }

    async fn stored(&self, provider: &str) -> Result<Option<Credential>, AuthCommandError> {
        self.store
            .read(provider, None)
            .await
            .map_err(|_| AuthCommandError("invalid_state".into()))
    }

    /// Upstream `hasConfiguredAuth`: a stored credential or an env key.
    fn has_configured_auth(&self, provider: &str) -> bool {
        provider_has_configured_auth(self.store.as_ref(), provider)
    }

    /// Resolve request auth (refreshing OAuth inside the store lock).
    async fn resolve(
        &self,
        provider: &str,
        min_oauth_validity_ms: Option<i64>,
    ) -> Result<Option<AuthResult>, pi_ai::AuthError> {
        match provider_auth_for(provider) {
            Some(auth) => {
                resolve_provider_auth(
                    provider,
                    &auth,
                    self.store.as_ref(),
                    self.context.as_ref(),
                    Some(AuthResolutionOverrides {
                        min_oauth_validity_ms,
                        ..AuthResolutionOverrides::default()
                    }),
                )
                .await
            }
            // A catalog-only provider (models.json / models-store.json) has
            // no registry strategy: its stored credential is the auth.
            None => Ok(self
                .store
                .read(provider, None)
                .await?
                .and_then(|credential| credential_auth(&credential))),
        }
    }
}

/// Whether `provider` has a stored credential or an API-key env var set —
/// upstream `ModelRuntime.hasConfiguredAuth`, which the `--model`
/// credential tie-break and `--list-models` consult.
pub fn provider_has_configured_auth(store: &dyn CredentialStore, provider: &str) -> bool {
    let stored = futures::executor::block_on(store.read(provider, None))
        .ok()
        .flatten()
        .is_some_and(|credential| match credential {
            Credential::ApiKey(ApiKeyCredential { key, env }) => {
                key.is_some_and(|key| !key.trim().is_empty()) || env.is_some()
            }
            Credential::OAuth(_) => true,
        });
    stored || pi_ai::get_env_api_key(provider, None).is_some()
}

fn credential_auth(credential: &Credential) -> Option<AuthResult> {
    let api_key = match credential {
        Credential::ApiKey(api_key) => api_key.key.clone(),
        Credential::OAuth(oauth) => Some(oauth.access.clone()),
    }?;
    Some(AuthResult {
        auth: pi_ai::ModelAuth {
            api_key: Some(api_key),
            headers: None,
            base_url: None,
        },
        env: None,
        source: None,
    })
}

/// Upstream `getAuthCredential`: the api key, else a `Bearer` header token.
fn auth_credential(auth: Option<&AuthResult>) -> Option<String> {
    let auth = auth?;
    if let Some(key) = auth.auth.api_key.as_ref().filter(|key| !key.is_empty()) {
        return Some(key.clone());
    }
    let headers: &BTreeMap<String, Option<String>> = auth.auth.headers.as_ref()?;
    let value = headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("authorization"))
        .and_then(|(_, value)| value.clone())?;
    let (scheme, token) = value.trim().split_once(char::is_whitespace)?;
    scheme
        .eq_ignore_ascii_case("bearer")
        .then(|| token.trim().to_string())
        .filter(|token| !token.is_empty())
}

#[derive(Debug, Serialize)]
struct CheckResult {
    status: &'static str,
    provider: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'static str>,
    #[serde(rename = "authType", skip_serializing_if = "Option::is_none")]
    auth_type: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    credentials: Option<String>,
}

impl CheckResult {
    fn new(status: &'static str, provider: &str, reason: Option<&'static str>) -> Self {
        Self {
            status,
            provider: provider.to_string(),
            reason,
            auth_type: None,
            credentials: None,
        }
    }

    fn exit_code(&self) -> i32 {
        match self.status {
            "ready" => 0,
            "not_ready" => 1,
            _ => 2,
        }
    }
}

fn auth_type_name(kind: AuthType) -> &'static str {
    match kind {
        AuthType::ApiKey => "api_key",
        AuthType::OAuth => "oauth",
    }
}

/// Upstream `checkProviderAuth`.
async fn check_provider_auth(
    env: &AuthEnv,
    parsed: &Parsed,
) -> Result<CheckResult, AuthCommandError> {
    let mut provider = parsed.provider.clone();
    if let Some(model) = parsed.model.as_deref() {
        let resolved = crate::model_resolver::resolve_cli_model(
            &env.models,
            parsed.provider.as_deref(),
            model,
            false,
            &|p| env.has_configured_auth(p),
        )
        .map_err(AuthCommandError)?;
        provider = Some(resolved.model.provider.0.clone());
    }
    let provider =
        provider.ok_or_else(|| AuthCommandError("Unable to resolve an auth provider".into()))?;
    // A provider with a stored credential but no catalog entry is still a
    // provider the user configured; report it rather than "not found".
    let stored_only = match env.known_provider(&provider) {
        Some(_) => None,
        None => env
            .store
            .read(&provider, None)
            .await
            .ok()
            .flatten()
            .map(|_| provider.clone()),
    };
    let Some(provider) = env.known_provider(&provider).or(stored_only) else {
        return Ok(CheckResult::new(
            "not_ready",
            &provider,
            Some("provider_not_found"),
        ));
    };

    let stored = match env.stored(&provider).await {
        Ok(stored) => stored,
        Err(_) => {
            return Ok(CheckResult::new(
                "invalid",
                &provider,
                Some("invalid_state"),
            ))
        }
    };
    let auth = provider_auth_for(&provider);
    let auth_type = match (&stored, auth.as_ref()) {
        (Some(credential), _) => Some(credential.auth_type()),
        (
            None,
            Some(ProviderAuth {
                api_key: Some(_), ..
            }),
        ) => match env.resolve(&provider, None).await {
            Ok(Some(_)) => Some(AuthType::ApiKey),
            Ok(None) => None,
            Err(_) => {
                return Ok(CheckResult::new(
                    "invalid",
                    &provider,
                    Some("invalid_state"),
                ))
            }
        },
        (None, _) => None,
    };
    let Some(auth_type) = auth_type else {
        return Ok(CheckResult::new(
            "not_ready",
            &provider,
            Some("credentials_not_configured"),
        ));
    };
    if !parsed.no_refresh && stored.is_some() {
        match env.resolve(&provider, None).await {
            Ok(Some(_)) => {}
            Ok(None) => {
                return Ok(CheckResult::new(
                    "not_ready",
                    &provider,
                    Some("credentials_not_configured"),
                ))
            }
            Err(_) => {
                return Ok(CheckResult::new(
                    "invalid",
                    &provider,
                    Some("invalid_state"),
                ))
            }
        }
    }
    let mut result = CheckResult::new("ready", &provider, None);
    result.auth_type = Some(auth_type_name(auth_type));
    Ok(result)
}

/// Upstream `getProviderCredential`.
async fn provider_credential(env: &AuthEnv, provider: &str, refresh: bool) -> Option<String> {
    let stored = env.store.read(provider, None).await.ok().flatten();
    if !refresh {
        if let Some(Credential::OAuth(oauth)) = &stored {
            return Some(oauth.access.clone());
        }
    }
    let auth = env.resolve(provider, None).await.ok().flatten();
    auth_credential(auth.as_ref())
}

async fn run_check(env: &AuthEnv, parsed: &Parsed) -> i32 {
    let mut result = match check_provider_auth(env, parsed).await {
        Ok(result) => result,
        Err(AuthCommandError(message)) => {
            eprintln!("Error: {message}");
            return 2;
        }
    };
    if parsed.credentials && result.status == "ready" {
        match provider_credential(env, &result.provider, !parsed.no_refresh).await {
            Some(credential) => result.credentials = Some(credential),
            None => {
                result = CheckResult::new(
                    "not_ready",
                    &result.provider,
                    Some("credential_not_available"),
                );
            }
        }
    }
    let output = if parsed.json {
        serde_json::to_string(&result).unwrap_or_default()
    } else {
        result
            .credentials
            .clone()
            .unwrap_or_else(|| result.status.to_string())
    };
    println!("{output}");
    result.exit_code()
}

/// Upstream `resolveCredentialForPrint`.
async fn resolve_credential_for_print(
    env: &AuthEnv,
    parsed: &Parsed,
    kind: Kind,
) -> Result<String, AuthCommandError> {
    let credential_types: BTreeMap<String, AuthType> = env
        .store
        .list(None)
        .await
        .map_err(|err| AuthCommandError(format!("Failed to resolve credential: {err}")))?
        .into_iter()
        .map(|info| (info.provider_id, info.r#type))
        .collect();

    let mut providers: Vec<String> = Vec::new();
    if let Some(cli_provider) = parsed.provider.as_deref() {
        let provider = env.known_provider(cli_provider).ok_or_else(|| {
            AuthCommandError(format!(
                "Unknown provider \"{cli_provider}\". Use --list-models to see available providers."
            ))
        })?;
        if let Some(model) = parsed.model.as_deref() {
            crate::model_resolver::resolve_cli_model(
                &env.models,
                Some(&provider),
                model,
                false,
                &|_| true,
            )
            .map_err(AuthCommandError)?;
        }
        providers.push(provider);
    } else {
        let model = parsed.model.as_deref().unwrap_or_default();
        for provider in credential_types.keys() {
            let resolved = crate::model_resolver::resolve_cli_model(
                &env.models,
                Some(provider),
                model,
                false,
                &|_| true,
            );
            // A custom-id fallback is not a match: only a model the
            // provider really serves selects it.
            if matches!(resolved, Ok(ref cli) if cli.warning.is_none()) {
                providers.push(provider.clone());
            }
        }
        if providers.is_empty() {
            return Err(AuthCommandError(format!(
                "Model \"{model}\" not found. Use --list-models to see available models."
            )));
        }
    }

    let mut credentials: Vec<(String, String)> = Vec::new();
    for provider in &providers {
        let kind_of = credential_types.get(provider).copied();
        if kind == Kind::ApiKey && kind_of == Some(AuthType::OAuth) {
            continue;
        }
        if kind == Kind::BearerToken && kind_of != Some(AuthType::OAuth) {
            continue;
        }
        let min_validity = (kind == Kind::BearerToken).then(|| {
            parsed
                .min_expiry_ms
                .unwrap_or(DEFAULT_BEARER_TOKEN_MIN_EXPIRY_MS)
        });
        let auth = env
            .resolve(provider, min_validity)
            .await
            .map_err(|err| AuthCommandError(format!("Failed to resolve credential: {err}")))?;
        if let Some(value) = auth_credential(auth.as_ref()) {
            credentials.push((provider.clone(), value));
        }
    }

    match credentials.len() {
        1 => Ok(credentials.remove(0).1),
        0 => {
            let provider = providers.first().cloned().unwrap_or_default();
            let kind_of = credential_types.get(&provider).copied();
            if parsed.provider.is_some() && kind == Kind::ApiKey && kind_of == Some(AuthType::OAuth)
            {
                return Err(AuthCommandError(format!(
                    "Provider \"{provider}\" is configured with OAuth, not an API key"
                )));
            }
            if parsed.provider.is_some()
                && kind == Kind::BearerToken
                && kind_of != Some(AuthType::OAuth)
            {
                return Err(AuthCommandError(format!(
                    "Provider \"{provider}\" is not configured with an OAuth bearer token"
                )));
            }
            Err(AuthCommandError(format!(
                "No usable {} is configured",
                if kind == Kind::ApiKey {
                    "API key"
                } else {
                    "OAuth bearer token"
                }
            )))
        }
        _ => Err(AuthCommandError(format!(
            "Multiple configured providers matched ({}). Specify --provider.",
            credentials
                .iter()
                .map(|(provider, _)| provider.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn min_expiry_parses_durations() {
        assert_eq!(
            parse_min_expiry(Some(&"30m".to_string())).ok(),
            Some(1_800_000)
        );
        assert_eq!(
            parse_min_expiry(Some(&"2h".to_string())).ok(),
            Some(7_200_000)
        );
        assert!(parse_min_expiry(Some(&"soon".to_string())).is_err());
    }

    #[test]
    fn check_only_flags_are_rejected_elsewhere() {
        assert!(parse(Kind::ApiKey, &args(&["--provider", "openai", "--json"])).is_err());
        assert!(parse(Kind::Check, &args(&["--json"])).is_err());
        let parsed = parse(Kind::Check, &args(&["--provider", "openai", "--json"])).ok();
        assert!(parsed.is_some_and(|p| p.json));
    }

    #[test]
    fn bearer_header_is_extracted() {
        let mut headers = BTreeMap::new();
        headers.insert("Authorization".to_string(), Some("Bearer tok".to_string()));
        let auth = AuthResult {
            auth: pi_ai::ModelAuth {
                api_key: None,
                headers: Some(headers),
                base_url: None,
            },
            env: None,
            source: None,
        };
        assert_eq!(auth_credential(Some(&auth)).as_deref(), Some("tok"));
    }
}
