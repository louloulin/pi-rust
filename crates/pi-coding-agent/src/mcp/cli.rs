//! `pi mcp`: add, remove, and check MCP servers and sign in to them outside
//! a session. Port of `extensions/mcp/cli.ts`.
//!
//! Entry point: [`run`] (synchronous, builds its own runtime) or
//! [`run_async`] when a runtime is already running.

use std::collections::BTreeMap;
use std::io::IsTerminal as _;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use super::config::{
    add_server_config, global_config_path, load_mcp_config, project_config_path,
    remove_server_config, validate_server_config, LoadedMcpConfig, McpServerEntry,
};
use super::connection::{McpServerConnection, ServerState};
use super::oauth::{begin_sign_in, open_browser, CredentialStore, SignIn};

const HELP: &str = "Usage:
  pi mcp add <server> [options] -- <command> [args...]
  pi mcp add <server> [options] --url <url>
  pi mcp remove <server> [-l]
  pi mcp list [--json]
  pi mcp login <server> [--timeout <seconds>]
  pi mcp logout <server>

Configure and check MCP servers and sign in to OAuth servers without starting a session.
Reads ~/.pi/agent/mcp.json and, in trusted projects, .pi/mcp.json.

Commands:
  add <server>            Add or replace a server in mcp.json
  remove <server>         Remove a server from mcp.json
  list                    Show state, tools, and errors (exits 1 on failure)
  login <server>          Sign in through the browser
  logout <server>         Delete the stored OAuth credentials

Options for add and remove:
  -l, --local             Use .pi/mcp.json in the current project instead of the global file

Options for add:
  --url <url>             Streamable HTTP server URL (instead of a command)
  --env <KEY=VALUE>       Environment variable for a stdio server (repeatable)
  --cwd <dir>             Working directory for a stdio server
  --header <KEY=VALUE>    HTTP header (repeatable)
  --bearer-token-env-var <NAME>
                          Send \"Authorization: Bearer ${NAME}\"
  --oauth-client-id <id>  Pre-registered OAuth client id
  --oauth-client-secret <secret>
                          OAuth client secret (may be ${NAME} or !command)
  --oauth-callback-port <port>
                          Fixed OAuth callback port
  --oauth-client-name <name>
                          Client name sent when registering with the OAuth server
  --exposure <mode>       codemode (default), deferred, direct, or hidden
  --description <text>    What the server offers, shown in the system prompt

Other options:
  --json                  Print the list as JSON
  --timeout <seconds>     Time limit for the whole sign-in (default: 300)";

const HELP_HINT: &str = "Use \"pi mcp --help\" for usage.";
const DEFAULT_LOGIN_TIMEOUT_SECONDS: f64 = 300.0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Flag,
    Value,
    List,
}

#[derive(Default)]
struct Parsed {
    positional: Vec<String>,
    values: BTreeMap<String, Option<String>>,
    lists: BTreeMap<String, Vec<String>>,
}

impl Parsed {
    fn value(&self, name: &str) -> Option<&str> {
        self.values.get(name).and_then(|v| v.as_deref())
    }
    fn has(&self, name: &str) -> bool {
        self.values.contains_key(name) || self.lists.contains_key(name)
    }
}

/// Parse `--name value` options; `--` ends options, as does reaching
/// `max_positionals` positional arguments (so a command's own flags pass
/// through).
fn parse_options(
    args: &[String],
    known: &[(&str, Kind)],
    max_positionals: usize,
) -> Result<Parsed, String> {
    let mut parsed = Parsed::default();
    let mut index = 0;
    while index < args.len() {
        let arg = if args[index] == "-l" {
            "--local"
        } else {
            args[index].as_str()
        };
        if arg == "--" || parsed.positional.len() >= max_positionals {
            let start = if arg == "--" { index + 1 } else { index };
            parsed.positional.extend(args[start..].iter().cloned());
            break;
        }
        let Some(name) = arg.strip_prefix("--") else {
            parsed.positional.push(arg.to_string());
            index += 1;
            continue;
        };
        let Some((_, kind)) = known.iter().find(|(k, _)| *k == name) else {
            return Err(format!("Unknown option {arg}.\n{HELP_HINT}"));
        };
        match kind {
            Kind::Flag => {
                parsed.values.insert(name.to_string(), None);
            }
            Kind::Value | Kind::List => {
                index += 1;
                let Some(value) = args.get(index) else {
                    return Err(format!("{arg} needs a value."));
                };
                if *kind == Kind::List {
                    parsed
                        .lists
                        .entry(name.to_string())
                        .or_default()
                        .push(value.clone());
                } else {
                    parsed.values.insert(name.to_string(), Some(value.clone()));
                }
            }
        }
        index += 1;
    }
    Ok(parsed)
}

fn parse_pairs(
    option: &str,
    pairs: Option<&Vec<String>>,
) -> Result<serde_json::Map<String, Value>, String> {
    let mut out = serde_json::Map::new();
    for pair in pairs.into_iter().flatten() {
        match pair.find('=') {
            Some(index) if index > 0 => {
                out.insert(pair[..index].to_string(), json!(pair[index + 1..]));
            }
            _ => return Err(format!("--{option} expects KEY=VALUE, got \"{pair}\".")),
        }
    }
    Ok(out)
}

/// Run `pi mcp <args>` and return the exit code. Builds its own tokio
/// runtime, so call it outside one (use [`run_async`] inside).
pub fn run(args: Vec<String>) -> anyhow::Result<i32> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let code = runtime.block_on(run_async(args));
    // A pending stdin read (the paste prompt of `login`) must not keep the
    // process alive.
    runtime.shutdown_background();
    code
}

/// [`run`] on the current runtime.
pub async fn run_async(args: Vec<String>) -> anyhow::Result<i32> {
    let cwd = std::env::current_dir()?;
    let agent_dir = crate::paths::agent_dir_or_default();
    Ok(run_in(&args, &cwd, &agent_dir).await)
}

async fn run_in(args: &[String], cwd: &Path, agent_dir: &Path) -> i32 {
    let Some(command) = args.first().map(String::as_str) else {
        println!("{HELP}");
        return 0;
    };
    if command == "help" || args.iter().any(|a| a == "--help" || a == "-h") {
        println!("{HELP}");
        return 0;
    }
    let rest = &args[1..];
    let project_config = project_config_path(cwd);
    match command {
        "add" => return add(rest, &project_config, cwd, agent_dir),
        "remove" => return remove(rest, &project_config, cwd, agent_dir),
        _ => {}
    }
    let trusted = crate::config::is_project_trusted(cwd);
    let loaded = load_mcp_config(agent_dir, cwd, trusted);
    let untrusted_note = (!trusted && project_config.exists()).then(|| {
        format!(
            "{} is ignored because the project is not trusted. Start pi in the project to trust it.",
            project_config.display()
        )
    });
    let credentials = CredentialStore::new(agent_dir);
    match command {
        "list" => {
            let parsed = match parse_options(rest, &[("json", Kind::Flag)], usize::MAX) {
                Ok(parsed) => parsed,
                Err(err) => {
                    eprintln!("{err}");
                    return 1;
                }
            };
            if !parsed.positional.is_empty() {
                eprintln!("Usage: pi mcp list [--json]\n{HELP_HINT}");
                return 1;
            }
            list(
                &loaded,
                parsed.has("json"),
                untrusted_note,
                cwd,
                agent_dir,
                &credentials,
            )
            .await
        }
        "login" | "logout" => {
            let known: &[(&str, Kind)] = if command == "login" {
                &[("timeout", Kind::Value)]
            } else {
                &[]
            };
            let parsed = match parse_options(rest, known, usize::MAX) {
                Ok(parsed) => parsed,
                Err(err) => {
                    eprintln!("{err}");
                    return 1;
                }
            };
            let [name] = parsed.positional.as_slice() else {
                eprintln!("Usage: pi mcp {command} <server>\n{HELP_HINT}");
                return 1;
            };
            let Some(entry) = loaded.servers.iter().find(|s| &s.name == name) else {
                let configured: Vec<&str> =
                    loaded.servers.iter().map(|s| s.name.as_str()).collect();
                eprintln!(
                    "No MCP server named \"{name}\".{} Configured: {}.",
                    untrusted_note
                        .as_deref()
                        .map(|n| format!(" {n}"))
                        .unwrap_or_default(),
                    if configured.is_empty() {
                        "none".to_string()
                    } else {
                        configured.join(", ")
                    }
                );
                return 1;
            };
            let Some(url) = entry.config.oauth_url().map(str::to_string) else {
                eprintln!("MCP server \"{name}\" does not use OAuth. Only HTTP servers without an Authorization header do.");
                return 1;
            };
            if command == "logout" {
                if credentials.remove(name, &url) {
                    println!("Signed out of MCP server \"{name}\".");
                } else {
                    println!("No stored credentials for MCP server \"{name}\".");
                }
                return 0;
            }
            let timeout = match parsed.value("timeout") {
                None => DEFAULT_LOGIN_TIMEOUT_SECONDS,
                Some(raw) => match raw.parse::<f64>() {
                    Ok(t) if t > 0.0 && t.is_finite() => t,
                    _ => {
                        eprintln!("--timeout must be a positive number of seconds.");
                        return 1;
                    }
                },
            };
            let connection =
                McpServerConnection::new(entry.clone(), cwd, agent_dir, credentials.clone(), None);
            let code = login(
                entry,
                &connection,
                &url,
                Duration::from_secs_f64(timeout),
                &credentials,
            )
            .await;
            connection.close().await;
            code
        }
        other => {
            eprintln!("Unknown mcp command \"{other}\".\n{HELP_HINT}");
            1
        }
    }
}

fn add(args: &[String], project_config: &Path, cwd: &Path, agent_dir: &Path) -> i32 {
    let usage = format!(
        "Usage: pi mcp add <server> [options] (--url <url> | -- <command> [args...])\n{HELP_HINT}"
    );
    let known = [
        ("local", Kind::Flag),
        ("url", Kind::Value),
        ("env", Kind::List),
        ("cwd", Kind::Value),
        ("header", Kind::List),
        ("bearer-token-env-var", Kind::Value),
        ("oauth-client-id", Kind::Value),
        ("oauth-client-secret", Kind::Value),
        ("oauth-callback-port", Kind::Value),
        ("oauth-client-name", Kind::Value),
        ("exposure", Kind::Value),
        ("description", Kind::Value),
    ];
    let parsed = match parse_options(args, &known, 2) {
        Ok(parsed) => parsed,
        Err(err) => {
            eprintln!("{err}");
            return 1;
        }
    };
    let Some((name, command)) = parsed.positional.split_first() else {
        eprintln!("{usage}");
        return 1;
    };
    let url = parsed.value("url");
    if url.is_none() == command.is_empty() {
        eprintln!("{usage}");
        return 1;
    }
    let http_only = [
        "header",
        "bearer-token-env-var",
        "oauth-client-id",
        "oauth-client-secret",
        "oauth-callback-port",
        "oauth-client-name",
    ];
    let stdio_only = ["env", "cwd"];
    let misplaced = if url.is_none() {
        &http_only[..]
    } else {
        &stdio_only[..]
    }
    .iter()
    .find(|option| parsed.has(option));
    if let Some(option) = misplaced {
        eprintln!(
            "--{option} only applies to {}.",
            if url.is_none() {
                "HTTP servers (--url)"
            } else {
                "stdio servers"
            }
        );
        return 1;
    }
    let mut config = serde_json::Map::new();
    if let Some(url) = url {
        let mut headers = match parse_pairs("header", parsed.lists.get("header")) {
            Ok(headers) => headers,
            Err(err) => {
                eprintln!("{err}");
                return 1;
            }
        };
        if let Some(bearer) = parsed.value("bearer-token-env-var") {
            headers.insert(
                "Authorization".to_string(),
                json!(format!("Bearer ${{{bearer}}}")),
            );
        }
        let mut oauth = serde_json::Map::new();
        if let Some(id) = parsed.value("oauth-client-id") {
            oauth.insert("clientId".to_string(), json!(id));
        }
        if let Some(secret) = parsed.value("oauth-client-secret") {
            oauth.insert("clientSecret".to_string(), json!(secret));
        }
        if let Some(port) = parsed.value("oauth-callback-port") {
            oauth.insert(
                "callbackPort".to_string(),
                port.parse::<f64>()
                    .map(|p| json!(p as i64))
                    .unwrap_or(json!(port)),
            );
        }
        if let Some(name) = parsed.value("oauth-client-name") {
            oauth.insert("clientName".to_string(), json!(name));
        }
        config.insert("url".to_string(), json!(url));
        if !headers.is_empty() {
            config.insert("headers".to_string(), Value::Object(headers));
        }
        if !oauth.is_empty() {
            config.insert("oauth".to_string(), Value::Object(oauth));
        }
    } else {
        let env = match parse_pairs("env", parsed.lists.get("env")) {
            Ok(env) => env,
            Err(err) => {
                eprintln!("{err}");
                return 1;
            }
        };
        let (executable, command_args) = command.split_first().expect("non-empty");
        config.insert("command".to_string(), json!(executable));
        if !command_args.is_empty() {
            config.insert("args".to_string(), json!(command_args));
        }
        if !env.is_empty() {
            config.insert("env".to_string(), Value::Object(env));
        }
        if let Some(dir) = parsed.value("cwd") {
            config.insert("cwd".to_string(), json!(dir));
        }
    }
    if let Some(exposure) = parsed.value("exposure") {
        config.insert("exposure".to_string(), json!(exposure));
    }
    if let Some(description) = parsed.value("description") {
        config.insert("description".to_string(), json!(description));
    }
    let config = Value::Object(config);
    let validated = match validate_server_config(name, &config) {
        Ok(validated) => validated,
        Err(err) => {
            eprintln!("{err}");
            return 1;
        }
    };
    let project = parsed.has("local");
    let global = global_config_path(agent_dir);
    let path = if project {
        project_config
    } else {
        global.as_path()
    };
    let scope = if project { "project" } else { "global" };
    let replaced = match add_server_config(path, name, config) {
        Ok(replaced) => replaced,
        Err(err) => {
            eprintln!("Could not update {}: {err}", path.display());
            return 1;
        }
    };
    println!(
        "{} {scope} MCP server \"{name}\" in {}.",
        if replaced { "Replaced" } else { "Added" },
        path.display()
    );
    if project && !crate::config::is_project_trusted(cwd) {
        println!(
            "The project is not trusted, so {} is ignored until you start pi in the project and trust it.",
            path.display()
        );
    }
    let may_need_sign_in = validated.oauth_url().is_some();
    println!(
        "Check it with: pi mcp list{}",
        if may_need_sign_in {
            format!(". If it requires sign-in: pi mcp login {name}")
        } else {
            String::new()
        }
    );
    0
}

fn remove(args: &[String], project_config: &Path, cwd: &Path, agent_dir: &Path) -> i32 {
    let parsed = match parse_options(args, &[("local", Kind::Flag)], usize::MAX) {
        Ok(parsed) => parsed,
        Err(err) => {
            eprintln!("{err}");
            return 1;
        }
    };
    let [name] = parsed.positional.as_slice() else {
        eprintln!("Usage: pi mcp remove <server> [-l]\n{HELP_HINT}");
        return 1;
    };
    let project = parsed.has("local");
    let global = global_config_path(agent_dir);
    let path = if project {
        project_config
    } else {
        global.as_path()
    };
    let scope = if project { "project" } else { "global" };
    match remove_server_config(path, name) {
        Ok(true) => {
            println!(
                "Removed {scope} MCP server \"{name}\" from {}.",
                path.display()
            );
            0
        }
        Ok(false) => {
            let other = load_mcp_config(agent_dir, cwd, true)
                .servers
                .into_iter()
                .find(|s| &s.name == name && s.scope.as_str() != scope);
            let hint = other
                .map(|o| {
                    format!(
                        " It is defined in {}{}.",
                        o.source.display(),
                        if o.scope.as_str() == "project" {
                            "; use --local"
                        } else {
                            "; omit --local"
                        }
                    )
                })
                .unwrap_or_default();
            eprintln!(
                "No {scope} MCP server named \"{name}\" in {}.{hint}",
                path.display()
            );
            1
        }
        Err(err) => {
            eprintln!("Could not update {}: {err}", path.display());
            1
        }
    }
}

async fn list(
    loaded: &LoadedMcpConfig,
    as_json: bool,
    untrusted_note: Option<String>,
    cwd: &Path,
    agent_dir: &Path,
    credentials: &CredentialStore,
) -> i32 {
    let reports = futures::future::join_all(loaded.servers.iter().map(|entry| async move {
        let mut report = json!({
            "name": entry.name,
            "scope": entry.scope.as_str(),
            "source": entry.source.display().to_string(),
            "enabled": entry.config.is_enabled(),
            "exposure": entry.config.exposure().as_str(),
            "transport": entry.config.describe_transport(),
            "state": "disabled",
            "tools": [],
        });
        if let Some(path) = &entry.override_path {
            report["override"] = json!(path.display().to_string());
        }
        if !entry.config.is_enabled() {
            return report;
        }
        let connection =
            McpServerConnection::new(entry.clone(), cwd, agent_dir, credentials.clone(), None);
        let _ = connection.get_client().await;
        let status = connection.status();
        report["state"] = json!(status.state.as_str());
        let tools: Vec<&str> = status.tools.iter().map(|t| t.name.as_str()).collect();
        report["tools"] = json!(tools);
        let overrides: serde_json::Map<String, Value> = status
            .tools
            .iter()
            .filter_map(|t| {
                let exposure = entry.config.tool_exposure(&t.name);
                (exposure != entry.config.exposure())
                    .then(|| (t.name.clone(), json!(exposure.as_str())))
            })
            .collect();
        if !overrides.is_empty() {
            report["toolExposure"] = Value::Object(overrides);
        }
        if status.has_resources {
            report["resources"] = json!(true);
        }
        if status.state != ServerState::Connected {
            if let Some(error) = status.error {
                report["error"] = json!(error);
            }
        }
        connection.close().await;
        report
    }))
    .await;
    let failed = !loaded.errors.is_empty()
        || reports
            .iter()
            .any(|r| r["enabled"] == json!(true) && r["state"] != json!("connected"));
    if as_json {
        let mut out = json!({ "servers": reports, "errors": loaded.errors });
        if let Some(note) = &untrusted_note {
            out["note"] = json!(note);
        }
        println!("{}", serde_json::to_string_pretty(&out).unwrap_or_default());
        return i32::from(failed);
    }
    if reports.is_empty() && loaded.errors.is_empty() {
        println!(
            "No MCP servers configured. Add them to {} or .pi/mcp.json.",
            global_config_path(agent_dir).display()
        );
    }
    for report in &reports {
        let name = report["name"].as_str().unwrap_or_default();
        let tools: Vec<String> = report["tools"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(
                        |tool| match report["toolExposure"].get(tool).and_then(Value::as_str) {
                            Some(exposure) => format!("{tool} [{exposure}]"),
                            None => tool.to_string(),
                        },
                    )
                    .collect()
            })
            .unwrap_or_default();
        let state = match report["state"].as_str().unwrap_or_default() {
            "connected" => format!(
                "connected, {} tool{}",
                tools.len(),
                if tools.len() == 1 { "" } else { "s" }
            ),
            "needs-auth" => "needs sign-in".to_string(),
            other => other.to_string(),
        };
        println!(
            "{name}: {state} ({}, {})",
            report["exposure"].as_str().unwrap_or_default(),
            report["scope"].as_str().unwrap_or_default()
        );
        println!("  {}", report["transport"].as_str().unwrap_or_default());
        if let Some(path) = report["override"].as_str() {
            println!("  project override: {path}");
        }
        if report["state"] == json!("needs-auth") {
            println!("  sign in with: pi mcp login {name}");
        }
        if !tools.is_empty() {
            println!("  tools: {}", tools.join(", "));
        }
        if report["resources"] == json!(true) {
            println!("  offers resources");
        }
        if let Some(error) = report["error"].as_str() {
            println!("  {}", error.replace('\n', "\n  "));
        }
    }
    for error in &loaded.errors {
        println!("config error: {error}");
    }
    if let Some(note) = untrusted_note {
        println!("{note}");
    }
    i32::from(failed)
}

async fn login(
    entry: &McpServerEntry,
    connection: &Arc<McpServerConnection>,
    url: &str,
    timeout: Duration,
    credentials: &CredentialStore,
) -> i32 {
    let name = &entry.name;
    // Connecting first answers whether a sign-in is needed and records the
    // server's challenge.
    match connection.get_client().await {
        Ok(_) => {
            println!(
                "Already signed in to MCP server \"{name}\" ({} tools).",
                connection.status().tools.len()
            );
            return 0;
        }
        Err(err) if connection.status().state != ServerState::NeedsAuth => {
            eprintln!("MCP server \"{name}\" failed to connect: {err}");
            return 1;
        }
        Err(_) => {}
    }
    let settings = match connection.oauth_settings() {
        Ok(settings) => settings,
        Err(err) => {
            eprintln!("{err}");
            return 1;
        }
    };
    let challenge = connection.challenge.lock().clone();
    let store = credentials.for_server(name, url);
    let pending = match begin_sign_in(url, store, settings, challenge).await {
        Ok(SignIn::Authorized) => None,
        Ok(SignIn::Pending(pending)) => Some(pending),
        Err(err) => {
            eprintln!("Sign-in to MCP server \"{name}\" failed: {err}");
            return 1;
        }
    };
    if let Some(pending) = pending {
        println!(
            "Sign in to MCP server \"{name}\" in your browser:\n{}",
            pending.authorization_url
        );
        open_browser(&pending.authorization_url);
        let manual = if std::io::stdin().is_terminal() {
            let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
            std::thread::spawn(move || {
                eprint!("If the browser cannot reach this machine, paste the URL it was redirected to: ");
                let mut line = String::new();
                if std::io::stdin().read_line(&mut line).is_ok() {
                    let _ = tx.send(line);
                }
            });
            Some(rx)
        } else {
            None
        };
        let cancel = CancellationToken::new();
        let result = tokio::time::timeout(timeout, pending.finish(manual, cancel.clone())).await;
        match result {
            Err(_) => {
                cancel.cancel();
                eprintln!(
                    "Sign-in to MCP server \"{name}\" was cancelled or not completed within {} seconds.",
                    timeout.as_secs()
                );
                return 1;
            }
            Ok(Err(err)) => {
                eprintln!("Sign-in to MCP server \"{name}\" failed: {err}");
                return 1;
            }
            Ok(Ok(())) => {}
        }
    }
    *connection.challenge.lock() = None;
    if let Err(err) = connection.reconnect().await {
        eprintln!("Signed in, but {err}");
        return 1;
    }
    println!(
        "Signed in to MCP server \"{name}\" ({} tools).",
        connection.status().tools.len()
    );
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_stop_at_the_command() {
        let args: Vec<String> = ["fs", "npx", "--yes", "server"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let parsed = parse_options(&args, &[("local", Kind::Flag)], 2).unwrap();
        assert_eq!(parsed.positional, ["fs", "npx", "--yes", "server"]);
        let args: Vec<String> = ["-l", "fs", "--", "cmd"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let parsed = parse_options(&args, &[("local", Kind::Flag)], 2).unwrap();
        assert!(parsed.has("local"));
        assert_eq!(parsed.positional, ["fs", "cmd"]);
    }
}
