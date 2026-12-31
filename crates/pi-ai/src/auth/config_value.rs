//! Config-value resolution — port of
//! `packages/coding-agent/src/core/resolve-config-value.ts`.
//!
//! A config value (api key, header value) is one of:
//!
//! * `!command` — the rest runs through the shell (`sh -c`, 10 s timeout);
//!   trimmed stdout is the value, a non-zero exit / timeout / empty output is
//!   `None`. Results are cached per process (including failures).
//! * a template — `$VAR` / `${VAR}` interpolate against a scoped env then the
//!   process env; `$$` is a literal `$`, `$!` a literal `!`.

use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex;

use super::types::ProviderEnv;

/// Result cache for `!command` values (upstream `commandResultCache`).
static COMMAND_CACHE: Mutex<Option<HashMap<String, Option<String>>>> = Mutex::new(None);

#[cfg(not(target_arch = "wasm32"))]
const COMMAND_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// One piece of a parsed config-value template.
enum TemplatePart {
    Literal(String),
    Env(String),
}

/// Whether `config` is a `!command` value.
pub fn is_command_config_value(config: &str) -> bool {
    config.starts_with('!')
}

/// Resolve a config value (`resolveConfigValue`): `!command` runs through the
/// shell (cached); otherwise `$VAR` / `${VAR}` references interpolate.
///
/// `None` means a referenced variable is unset or the command failed,
/// matching upstream's `undefined` (which clears the key).
pub fn resolve_config_value(config: &str, env: Option<&ProviderEnv>) -> Option<String> {
    if is_command_config_value(config) {
        return execute_command_cached(config);
    }
    resolve_template(config, env)
}

/// Like [`resolve_config_value`] but a `!command` is re-run, never cached
/// (`resolveConfigValueUncached`).
pub fn resolve_config_value_uncached(config: &str, env: Option<&ProviderEnv>) -> Option<String> {
    if is_command_config_value(config) {
        return execute_command(&config[1..]);
    }
    resolve_template(config, env)
}

/// Resolve every header value (`resolveHeaders`); unresolvable and empty
/// values are dropped, and an empty result is `None`.
pub fn resolve_headers(
    headers: Option<&BTreeMap<String, String>>,
    env: Option<&ProviderEnv>,
) -> Option<BTreeMap<String, String>> {
    let headers = headers?;
    let resolved: BTreeMap<String, String> = headers
        .iter()
        .filter_map(|(key, value)| {
            resolve_config_value(value, env)
                .filter(|v| !v.is_empty())
                .map(|v| (key.clone(), v))
        })
        .collect();
    (!resolved.is_empty()).then_some(resolved)
}

/// Names of env vars a template references (`getConfigValueEnvVarNames`).
pub fn config_value_env_var_names(config: &str) -> Vec<String> {
    if is_command_config_value(config) {
        return Vec::new();
    }
    let mut names: Vec<String> = Vec::new();
    for part in parse_template(config) {
        if let TemplatePart::Env(name) = part {
            if !names.contains(&name) {
                names.push(name);
            }
        }
    }
    names
}

/// Env vars the template needs that are unset (`getMissingConfigValueEnvVarNames`).
pub fn missing_config_value_env_var_names(
    config: &str,
    env: Option<&ProviderEnv>,
) -> Vec<String> {
    config_value_env_var_names(config)
        .into_iter()
        .filter(|name| lookup_env(name, env).is_none())
        .collect()
}

/// Whether every referenced env var is set (`isConfigValueConfigured`).
pub fn is_config_value_configured(config: &str, env: Option<&ProviderEnv>) -> bool {
    missing_config_value_env_var_names(config, env).is_empty()
}

/// Drop every cached `!command` result (`clearConfigValueCache`).
pub fn clear_config_value_cache() {
    let mut guard = COMMAND_CACHE.lock().unwrap_or_else(|p| p.into_inner());
    *guard = None;
}

fn execute_command_cached(config: &str) -> Option<String> {
    {
        let guard = COMMAND_CACHE.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(hit) = guard.as_ref().and_then(|map| map.get(config)) {
            return hit.clone();
        }
    }
    let result = execute_command(&config[1..]);
    let mut guard = COMMAND_CACHE.lock().unwrap_or_else(|p| p.into_inner());
    guard
        .get_or_insert_with(HashMap::new)
        .insert(config.to_string(), result.clone());
    result
}

/// Run `command` via `sh -c` with stdin/stderr closed and a 10 s timeout.
#[cfg(not(target_arch = "wasm32"))]
fn execute_command(command: &str) -> Option<String> {
    use std::io::Read as _;
    use std::process::{Command, Stdio};
    use std::time::Instant;

    let mut child = Command::new("sh")
        .arg("-c")
        .arg(command)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    // Drain stdout on a thread so a chatty command cannot block on a full pipe
    // while we poll for exit.
    let mut stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout.read_to_end(&mut buf);
        buf
    });
    let deadline = Instant::now() + COMMAND_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(10)),
            Err(_) => break None,
        }
    };
    let output = reader.join().ok()?;
    if !status?.success() {
        return None;
    }
    let value = String::from_utf8_lossy(&output).trim().to_string();
    (!value.is_empty()).then_some(value)
}

#[cfg(target_arch = "wasm32")]
fn execute_command(_command: &str) -> Option<String> {
    None
}

fn resolve_template(config: &str, env: Option<&ProviderEnv>) -> Option<String> {
    let mut resolved = String::new();
    for part in parse_template(config) {
        match part {
            TemplatePart::Literal(value) => resolved.push_str(&value),
            TemplatePart::Env(name) => resolved.push_str(&lookup_env(&name, env)?),
        }
    }
    Some(resolved)
}

/// `env?.[name] || process.env[name] || undefined` — an empty scoped value
/// falls through to the process environment, as upstream's `||` does.
fn lookup_env(name: &str, env: Option<&ProviderEnv>) -> Option<String> {
    env.and_then(|env| env.get(name))
        .filter(|value| !value.is_empty())
        .cloned()
        .or_else(|| std::env::var(name).ok())
}

fn parse_template(config: &str) -> Vec<TemplatePart> {
    let bytes = config.as_bytes();
    let mut parts: Vec<TemplatePart> = Vec::new();
    let mut index = 0usize;

    while index < bytes.len() {
        let Some(offset) = config[index..].find('$') else {
            append_literal(&mut parts, &config[index..]);
            break;
        };
        let dollar = index + offset;
        append_literal(&mut parts, &config[index..dollar]);

        match bytes.get(dollar + 1).copied() {
            // `$$` / `$!` are escapes for the literal character.
            Some(b'$') | Some(b'!') => {
                append_literal(&mut parts, &config[dollar + 1..dollar + 2]);
                index = dollar + 2;
            }
            Some(b'{') => match config[dollar + 2..].find('}') {
                None => {
                    append_literal(&mut parts, "$");
                    index = dollar + 1;
                }
                Some(end_offset) => {
                    let end = dollar + 2 + end_offset;
                    let name = &config[dollar + 2..end];
                    if is_env_var_name(name) {
                        parts.push(TemplatePart::Env(name.to_string()));
                    } else {
                        append_literal(&mut parts, &config[dollar..=end]);
                    }
                    index = end + 1;
                }
            },
            _ => {
                let rest = &config[dollar + 1..];
                let name_len = env_var_name_prefix_len(rest);
                if name_len > 0 {
                    parts.push(TemplatePart::Env(rest[..name_len].to_string()));
                    index = dollar + 1 + name_len;
                } else {
                    append_literal(&mut parts, "$");
                    index = dollar + 1;
                }
            }
        }
    }

    parts
}

fn append_literal(parts: &mut Vec<TemplatePart>, value: &str) {
    if value.is_empty() {
        return;
    }
    if let Some(TemplatePart::Literal(previous)) = parts.last_mut() {
        previous.push_str(value);
        return;
    }
    parts.push(TemplatePart::Literal(value.to_string()));
}

/// `^[A-Za-z_][A-Za-z0-9_]*$`.
fn is_env_var_name(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(first) if first.is_ascii_alphabetic() || first == '_' => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Length of the leading `[A-Za-z_][A-Za-z0-9_]*` run, or 0.
fn env_var_name_prefix_len(value: &str) -> usize {
    let mut len = 0;
    for (index, c) in value.char_indices() {
        if index == 0 {
            if !(c.is_ascii_alphabetic() || c == '_') {
                return 0;
            }
        } else if !(c.is_ascii_alphanumeric() || c == '_') {
            break;
        }
        len = index + c.len_utf8();
    }
    len
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_values_run_through_the_shell_and_cache() {
        clear_config_value_cache();
        assert_eq!(
            resolve_config_value("!echo  hi ", None).as_deref(),
            Some("hi")
        );
        assert_eq!(resolve_config_value("!exit 3", None), None);
        assert_eq!(resolve_config_value("!true", None), None);
        assert_eq!(
            resolve_config_value("$$!x", None).as_deref(),
            Some("$!x")
        );
    }
}
