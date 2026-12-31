//! `pi config [-l] [list]` — the resource configuration view.
//!
//! Upstream `pi config` (`handleConfigCommand` + `cli/config-selector.ts`)
//! opens a TUI where each package / top-level resource can be toggled and the
//! choice is written back to settings ([`super::config_selector`]). When
//! stdin/stdout are not a terminal, or with `pi config list`, the same
//! resources are printed read-only, per scope, with their enabled state.

use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::config::{PackageSetting, SETTINGS_FILE_NAME};
use crate::packages::manager::entry_source;

const USAGE: &str = "pi config [list] [-l] [--approve|--no-approve]";

/// The resource kinds settings can list (upstream `RESOURCE_TYPES`).
const RESOURCE_TYPES: [(&str, &str); 4] = [
    ("extensions", "Extensions"),
    ("skills", "Skills"),
    ("prompts", "Prompts"),
    ("themes", "Themes"),
];

fn print_help() {
    println!(
        "Usage:\n  {USAGE}\n\nShow the package resources pi loads and whether each is enabled.\nWithout -l, starts with global settings (~/.pi/agent/settings.json).\n\nIn a terminal this opens an interactive selector (space toggles a resource,\ntab switches global/project, type to search). With `list`, or when not\nattached to a terminal, the resources are printed instead.\n\nOptions:\n  -l, --local       Show project overrides (.pi/settings.json) first\n  -a, --approve     Trust project-local files for this command\n  -na, --no-approve Ignore project-local files for this command\n"
    );
}

/// Run `pi config ...`. `args` starts with `config`.
pub fn run(args: &[String]) -> i32 {
    let rest = &args[1..];
    if rest.iter().any(|arg| arg == "-h" || arg == "--help") {
        print_help();
        return 0;
    }
    let mut local = false;
    let mut list = false;
    let mut trust = None;
    for arg in rest {
        match arg.as_str() {
            "-l" | "--local" => local = true,
            "-a" | "--approve" => trust = Some(true),
            "-na" | "--no-approve" => trust = Some(false),
            "list" if !list => list = true,
            other if other.starts_with('-') => {
                eprintln!("Unknown option {other} for \"config\".");
                eprintln!("Use \"pi --help\" or \"{USAGE}\".");
                return 1;
            }
            other => {
                eprintln!("Unexpected argument {other}.");
                eprintln!("Usage: {USAGE}");
                return 1;
            }
        }
    }
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let agent_dir = crate::paths::agent_dir_or_default();
    let trusted = super::package::command_project_trust(&cwd, &agent_dir, trust);
    if local && !trusted {
        eprintln!("Project is not trusted. Use --approve to modify local resource config.");
        return 1;
    }
    let interactive = !list
        && std::io::IsTerminal::is_terminal(&std::io::stdin())
        && std::io::IsTerminal::is_terminal(&std::io::stdout());
    if interactive {
        let ctx = super::config_selector::SelectorContext {
            cwd: cwd.clone(),
            agent_dir: agent_dir.clone(),
            project_trusted: trusted,
        };
        let start = if local {
            super::config_selector::WriteScope::Project
        } else {
            super::config_selector::WriteScope::Global
        };
        return match super::config_selector::run_selector(ctx, start) {
            Ok(()) => 0,
            Err(err) => {
                eprintln!("Error: {err}");
                1
            }
        };
    }

    let project_dir = cwd.join(crate::paths::CONFIG_DIR_NAME);
    let global = Scope {
        title: format!("Global ({})", agent_dir.join(SETTINGS_FILE_NAME).display()),
        base: agent_dir.clone(),
        settings: read_layer(&agent_dir.join(SETTINGS_FILE_NAME)),
    };
    let project = trusted.then(|| Scope {
        title: format!(
            "Project ({})",
            project_dir.join(SETTINGS_FILE_NAME).display()
        ),
        base: project_dir.clone(),
        settings: read_layer(&project_dir.join(SETTINGS_FILE_NAME)),
    });
    let scopes: Vec<&Scope> = match (&project, local) {
        (Some(project), true) => vec![project, &global],
        (Some(project), false) => vec![&global, project],
        (None, _) => vec![&global],
    };
    for (index, scope) in scopes.iter().enumerate() {
        if index > 0 {
            println!();
        }
        print_scope(scope, &agent_dir, &cwd);
    }
    if project.is_none() && project_dir.join(SETTINGS_FILE_NAME).exists() {
        println!();
        println!("Project settings are ignored: the project is not trusted (use --approve).");
    }
    0
}

struct Scope {
    title: String,
    base: PathBuf,
    settings: serde_json::Map<String, Value>,
}

fn read_layer(path: &Path) -> serde_json::Map<String, Value> {
    crate::settings::read_settings_layer(path)
        .ok()
        .flatten()
        .unwrap_or_default()
}

fn string_entries(settings: &serde_json::Map<String, Value>, key: &str) -> Vec<String> {
    match settings.get(key) {
        Some(Value::Array(entries)) => entries
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect(),
        _ => Vec::new(),
    }
}

/// A settings path entry and whether it enables (`+path` / `path`) or
/// disables (`-path` / `!path`) the resource.
fn entry_state(entry: &str) -> (&str, bool) {
    match entry.chars().next() {
        Some('-') | Some('!') => (&entry[1..], false),
        Some('+') => (&entry[1..], true),
        _ => (entry, true),
    }
}

fn mark(enabled: bool) -> &'static str {
    if enabled {
        "[x]"
    } else {
        "[ ]"
    }
}

fn print_scope(scope: &Scope, agent_dir: &Path, cwd: &Path) {
    println!("{}", scope.title);

    let packages: Vec<PackageSetting> = match scope.settings.get("packages") {
        Some(Value::Array(entries)) => entries
            .iter()
            .filter_map(|entry| {
                let source = entry_source(entry)?;
                let autoload = entry
                    .get("autoload")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                Some(PackageSetting { source, autoload })
            })
            .collect(),
        _ => Vec::new(),
    };
    println!("  Packages:");
    if packages.is_empty() {
        println!("    (none)");
    }
    let registry = crate::packages::Registry::load(&crate::packages::resolve_root(None)).ok();
    for resolution in crate::packages::resolve_declared_packages(
        &packages,
        Some(agent_dir),
        cwd,
        registry.as_ref(),
    ) {
        let enabled = resolution.status.reason().is_none();
        match resolution.status.reason() {
            None => println!("    {} {}", mark(enabled), resolution.source),
            Some(reason) => println!("    {} {}  ({reason})", mark(enabled), resolution.source),
        }
        for extension in &resolution.extensions {
            println!("        {}", extension.display());
        }
    }

    for (key, title) in RESOURCE_TYPES {
        let configured = string_entries(&scope.settings, key);
        let discovered = discovered_entries(&scope.base.join(key));
        if configured.is_empty() && discovered.is_empty() {
            continue;
        }
        println!("  {title}:");
        for entry in &configured {
            let (path, enabled) = entry_state(entry);
            println!("    {} {path}", mark(enabled));
        }
        for path in discovered {
            let disabled = configured.iter().any(|entry| {
                let (configured_path, enabled) = entry_state(entry);
                !enabled && scope.base.join(configured_path) == path
            });
            println!(
                "    {} {}  (auto-discovered)",
                mark(!disabled),
                path.display()
            );
        }
    }
}

/// Top-level entries of an auto-discovery directory (`<base>/extensions`,
/// `<base>/skills`, ...), skipping dotfiles.
fn discovered_entries(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| !name.starts_with('.'))
        })
        .collect();
    out.sort();
    out
}
