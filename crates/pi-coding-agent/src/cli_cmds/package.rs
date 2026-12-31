//! `pi install` / `remove` / `uninstall` / `update` / `list` — port of
//! upstream `handlePackageCommand` (`package-manager-cli.ts`).
//!
//! Packages are recorded in `settings.packages[]` through
//! [`crate::packages::manager::PackageManager`]. `pi update` covers
//! extensions and model catalogs; the self-update half prints guidance
//! instead of running a package manager, because this binary is a Rust build
//! that npm / the pi.dev installer do not manage.

use std::path::{Path, PathBuf};

use pi_ai::models::Models;

use crate::packages::manager::{PackageManager, Scope};

/// Which `pi update` work to do (upstream `UpdateTarget`).
#[derive(Debug, Clone, PartialEq, Eq)]
enum UpdateTarget {
    All,
    SelfOnly,
    Extensions(Option<String>),
    Models,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PackageCommand {
    Install,
    Remove,
    Update,
    List,
}

impl PackageCommand {
    fn name(self) -> &'static str {
        match self {
            Self::Install => "install",
            Self::Remove => "remove",
            Self::Update => "update",
            Self::List => "list",
        }
    }

    fn usage(self) -> &'static str {
        match self {
            Self::Install => "pi install <source> [-l] [--approve|--no-approve]",
            Self::Remove => "pi remove <source> [-l] [--approve|--no-approve]",
            Self::Update => "pi update [source|self|pi] [--self|--extensions|--models|--all] [--extension <source>] [--approve|--no-approve] [--force]",
            Self::List => "pi list [--approve|--no-approve]",
        }
    }
}

#[derive(Debug, Default)]
struct Options {
    source: Option<String>,
    update_target: Option<UpdateTarget>,
    show_extensions_skipped_note: bool,
    local: bool,
    force: bool,
    trust_override: Option<bool>,
    help: bool,
    invalid_option: Option<String>,
    invalid_argument: Option<String>,
    missing_option_value: Option<String>,
    conflicting_options: Option<String>,
}

/// Whether `word` (argv\[1\]) names a package command.
pub fn is_package_command(word: &str) -> bool {
    matches!(word, "install" | "remove" | "uninstall" | "update" | "list")
}

fn parse(args: &[String]) -> Option<(PackageCommand, Options)> {
    let (raw, rest) = args.split_first()?;
    let command = match raw.as_str() {
        "install" => PackageCommand::Install,
        "remove" | "uninstall" => PackageCommand::Remove,
        "update" => PackageCommand::Update,
        "list" => PackageCommand::List,
        _ => return None,
    };
    let mut options = Options::default();
    let (mut self_flag, mut extensions_flag, mut models_flag, mut all_flag) =
        (false, false, false, false);
    let mut extension_source: Option<String> = None;
    let invalid = |options: &mut Options, arg: &str| {
        options
            .invalid_option
            .get_or_insert_with(|| arg.to_string());
    };
    let update = command == PackageCommand::Update;
    let mut index = 0;
    while index < rest.len() {
        let arg = rest[index].as_str();
        index += 1;
        match arg {
            "-h" | "--help" => options.help = true,
            "-l" | "--local" => {
                if matches!(command, PackageCommand::Install | PackageCommand::Remove) {
                    options.local = true;
                } else {
                    invalid(&mut options, arg);
                }
            }
            "--self" if update => self_flag = true,
            "--extensions" if update => extensions_flag = true,
            "--models" if update => models_flag = true,
            "--all" if update => all_flag = true,
            "--force" if update => options.force = true,
            "--approve" | "-a" => options.trust_override = Some(true),
            "--no-approve" | "-na" => options.trust_override = Some(false),
            "--extension" if update => match rest.get(index) {
                Some(value) if !value.starts_with('-') => {
                    if extension_source.is_some() {
                        options
                            .conflicting_options
                            .get_or_insert_with(|| "--extension can only be provided once".into());
                    } else {
                        extension_source = Some(value.clone());
                    }
                    index += 1;
                }
                _ => {
                    options
                        .missing_option_value
                        .get_or_insert_with(|| arg.to_string());
                }
            },
            _ if arg.starts_with('-') => invalid(&mut options, arg),
            _ => {
                if options.source.is_none() {
                    options.source = Some(arg.to_string());
                } else {
                    options
                        .invalid_argument
                        .get_or_insert_with(|| arg.to_string());
                }
            }
        }
    }

    if update {
        let source = options.source.clone();
        let mut conflicts: Vec<&str> = Vec::new();
        let mut conflict = |message: &'static str| conflicts.push(message);
        if all_flag && (self_flag || extensions_flag || models_flag || extension_source.is_some()) {
            conflict(
                "--all cannot be combined with --self, --extensions, --models, or --extension",
            );
        }
        if all_flag && source.is_some() {
            conflict("--all cannot be combined with a positional source");
        }
        let target = if models_flag {
            if self_flag || extensions_flag || all_flag || extension_source.is_some() {
                conflict(
                    "--models cannot be combined with --self, --extensions, --all, or --extension",
                );
            }
            if source.is_some() {
                conflict("--models cannot be combined with a positional source");
            }
            UpdateTarget::Models
        } else if let Some(extension) = extension_source {
            if self_flag || extensions_flag || all_flag {
                conflict("--extension cannot be combined with --self, --extensions, or --all");
            }
            if source.is_some() {
                conflict("--extension cannot be combined with a positional source");
            }
            UpdateTarget::Extensions(Some(extension))
        } else if let Some(source) = source {
            if source == "self" || source == "pi" {
                if extensions_flag {
                    UpdateTarget::All
                } else {
                    UpdateTarget::SelfOnly
                }
            } else {
                if extensions_flag || self_flag || all_flag {
                    conflict("positional update targets cannot be combined with --self, --extensions, or --all");
                }
                UpdateTarget::Extensions(Some(source))
            }
        } else if all_flag || (self_flag && extensions_flag) {
            UpdateTarget::All
        } else if self_flag {
            UpdateTarget::SelfOnly
        } else if extensions_flag {
            UpdateTarget::Extensions(None)
        } else {
            options.show_extensions_skipped_note = true;
            UpdateTarget::SelfOnly
        };
        if options.conflicting_options.is_none() {
            options.conflicting_options = conflicts.first().map(|m| m.to_string());
        }
        options.update_target = Some(target);
    }
    Some((command, options))
}

fn print_help(command: PackageCommand) {
    let usage = command.usage();
    match command {
        PackageCommand::Install => println!(
            "Usage:\n  {usage}\n\nInstall a package and add it to settings.\n\nOptions:\n  -l, --local       Install project-locally (.pi/settings.json)\n  -a, --approve     Trust project-local files for this command\n  -na, --no-approve Ignore project-local files for this command\n\nExamples:\n  pi install npm:@foo/bar\n  pi install git:github.com/user/repo\n  pi install git:git@github.com:user/repo\n  pi install https://github.com/user/repo\n  pi install ssh://git@github.com/user/repo\n  pi install ./local/path\n"
        ),
        PackageCommand::Remove => println!(
            "Usage:\n  {usage}\n\nRemove a package and its source from settings.\nAlias: pi uninstall <source> [-l]\n\nOptions:\n  -l, --local       Remove from project settings (.pi/settings.json)\n  -a, --approve     Trust project-local files for this command\n  -na, --no-approve Ignore project-local files for this command\n\nExamples:\n  pi remove npm:@foo/bar\n  pi uninstall npm:@foo/bar\n"
        ),
        PackageCommand::Update => println!(
            "Usage:\n  {usage}\n\nUpdate pi, installed packages, or model catalogs.\n\nOptions:\n  --self                  Update pi only (default when no target is given)\n  --extensions            Update installed packages only\n  --models                Refresh model catalogs only\n  --all                   Update pi and installed packages\n  --extension <source>    Update one package only\n  -a, --approve           Trust project-local files for this command\n  -na, --no-approve       Ignore project-local files for this command\n  --force                 Reinstall pi even if the current version is latest\n\nShort forms:\n  pi update                Update pi only\n  pi update --all          Update pi and all extensions\n  pi update --models       Refresh model catalogs only\n  pi update <source>       Update one package\n  pi update pi             Update pi only (self works as alias to pi)\n\nThis Rust build of pi cannot update itself; `pi update --self` prints how to\nupgrade the binary instead.\n"
        ),
        PackageCommand::List => println!(
            "Usage:\n  {usage}\n\nList installed packages from user and project settings.\n\nOptions:\n  -a, --approve      Trust project-local files for this command\n  -na, --no-approve  Ignore project-local files for this command\n"
        ),
    }
}

/// Resolve project trust for a package / config command: `--approve` /
/// `--no-approve`, else the saved decision (no prompt).
pub(crate) fn command_project_trust(cwd: &Path, agent_dir: &Path, trust: Option<bool>) -> bool {
    let mut argv = vec!["pi".to_string()];
    match trust {
        Some(true) => argv.push("--approve".into()),
        Some(false) => argv.push("--no-approve".into()),
        None => {}
    }
    let cli = crate::cli::Cli::try_parse_from_args(argv).unwrap_or_else(|_| {
        crate::cli::Cli::try_parse_from_args(["pi"]).expect("an empty argv parses")
    });
    crate::resource_loader::resolve_cli_project_trust_for(&cli, cwd, agent_dir).0
}

/// Run a package command. `args` starts with the command word. Returns
/// `None` when `args[0]` is not a package command.
pub fn run(args: &[String], models: &dyn Fn() -> Models) -> Option<i32> {
    let (command, options) = parse(args)?;
    let fail = |message: &str, hint: String| {
        eprintln!("{message}");
        eprintln!("{hint}");
        1
    };
    if options.help {
        print_help(command);
        return Some(0);
    }
    if let Some(option) = &options.invalid_option {
        return Some(fail(
            &format!("Unknown option {option} for \"{}\".", command.name()),
            format!("Use \"pi --help\" or \"{}\".", command.usage()),
        ));
    }
    if let Some(option) = &options.missing_option_value {
        return Some(fail(
            &format!("Missing value for {option}."),
            format!("Usage: {}", command.usage()),
        ));
    }
    if let Some(argument) = &options.invalid_argument {
        return Some(fail(
            &format!("Unexpected argument {argument}."),
            format!("Usage: {}", command.usage()),
        ));
    }
    if let Some(conflict) = &options.conflicting_options {
        return Some(fail(conflict, format!("Usage: {}", command.usage())));
    }
    if matches!(command, PackageCommand::Install | PackageCommand::Remove)
        && options.source.is_none()
    {
        return Some(fail(
            &format!("Missing {} source.", command.name()),
            format!("Usage: {}", command.usage()),
        ));
    }

    if options.update_target == Some(UpdateTarget::Models) {
        return Some(refresh_models(&models()));
    }

    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let agent_dir = crate::paths::agent_dir_or_default();
    for migrated in crate::packages::manager::migrate_legacy_registry(&agent_dir) {
        eprintln!("Migrated {migrated} from ~/.pi/packages.json into settings.packages[]");
    }
    let trusted = command_project_trust(&cwd, &agent_dir, options.trust_override);
    if !trusted
        && options.local
        && matches!(command, PackageCommand::Install | PackageCommand::Remove)
    {
        eprintln!("Project is not trusted. Use --approve to modify local package config.");
        return Some(1);
    }
    let manager = PackageManager::new(cwd, agent_dir, trusted);
    let result = match command {
        PackageCommand::Install => {
            let source = options.source.as_deref().unwrap_or_default();
            manager
                .install_and_persist(source, options.local)
                .map(|()| println!("Installed {source}"))
                .map(|()| 0)
        }
        PackageCommand::Remove => {
            let source = options.source.as_deref().unwrap_or_default();
            match manager.remove_and_persist(source, options.local) {
                Ok(true) => {
                    println!("Removed {source}");
                    Ok(0)
                }
                Ok(false) => {
                    eprintln!("No matching package found for {source}");
                    Ok(1)
                }
                Err(err) => Err(err),
            }
        }
        PackageCommand::List => {
            list(&manager);
            Ok(0)
        }
        PackageCommand::Update => update(
            &manager,
            options.update_target.unwrap_or(UpdateTarget::SelfOnly),
            options.show_extensions_skipped_note,
            options.force,
        ),
    };
    Some(match result {
        Ok(code) => code,
        Err(message) => {
            eprintln!("Error: {message}");
            1
        }
    })
}

fn list(manager: &PackageManager) {
    let configured = manager.list_configured();
    if configured.is_empty() {
        println!("No packages installed.");
        return;
    }
    let print_group = |title: &str, scope: Scope| {
        println!("{title}");
        for package in configured.iter().filter(|p| p.scope == scope) {
            if package.filtered {
                println!("  {} (filtered)", package.source);
            } else {
                println!("  {}", package.source);
            }
            if let Some(path) = &package.installed_path {
                println!("    {}", path.display());
            }
        }
    };
    let has_user = configured.iter().any(|p| p.scope == Scope::User);
    let has_project = configured.iter().any(|p| p.scope == Scope::Project);
    if has_user {
        print_group("User packages:", Scope::User);
    }
    if has_project {
        if has_user {
            println!();
        }
        print_group("Project packages:", Scope::Project);
    }
}

fn update(
    manager: &PackageManager,
    target: UpdateTarget,
    show_note: bool,
    _force: bool,
) -> Result<i32, String> {
    if show_note {
        println!("Extensions are skipped. Run pi update --extensions to update extensions.");
    }
    let (extensions, self_update) = match &target {
        UpdateTarget::All => (Some(None), true),
        UpdateTarget::SelfOnly => (None, true),
        UpdateTarget::Extensions(source) => (Some(source.clone()), false),
        UpdateTarget::Models => (None, false),
    };
    if let Some(source) = extensions {
        manager.update(source.as_deref())?;
        match source {
            Some(source) => println!("Updated {source}"),
            None => println!("Updated packages"),
        }
    }
    if self_update {
        print_self_update_unavailable();
        return Ok(1);
    }
    Ok(0)
}

/// The self-update answer for this build.
///
/// Upstream runs `npm install -g` / the managed installer; neither manages a
/// Rust binary, so this prints upstream's "cannot self-update" shape with the
/// instructions that do apply.
fn print_self_update_unavailable() {
    eprintln!("error: pi cannot self-update this installation.");
    eprintln!(
        "This is the Rust build of pi (v{}). Rebuild it from source to update:",
        env!("CARGO_PKG_VERSION")
    );
    eprintln!("  git pull && cargo install --path pi-rust/crates/pi-coding-agent --force");
    eprintln!("or replace the binary with a newer release build.");
    if let Ok(exe) = std::env::current_exe() {
        eprintln!();
        eprintln!("Location of pi executable: {}", exe.display());
    }
}

fn refresh_models(models: &Models) -> i32 {
    match crate::packages::run(crate::packages::PackageCommand::UpdateModels, models) {
        Ok(()) => 0,
        Err(err) => {
            eprintln!("Error: {err}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn update_targets_follow_upstream() {
        let (_, o) = parse(&args(&["update"])).unwrap();
        assert_eq!(o.update_target, Some(UpdateTarget::SelfOnly));
        assert!(o.show_extensions_skipped_note);
        let (_, o) = parse(&args(&["update", "--all"])).unwrap();
        assert_eq!(o.update_target, Some(UpdateTarget::All));
        let (_, o) = parse(&args(&["update", "npm:foo"])).unwrap();
        assert_eq!(
            o.update_target,
            Some(UpdateTarget::Extensions(Some("npm:foo".into())))
        );
        let (_, o) = parse(&args(&["update", "--models", "--self"])).unwrap();
        assert!(o.conflicting_options.is_some());
        let (_, o) = parse(&args(&["install", "--force", "x"])).unwrap();
        assert_eq!(o.invalid_option.as_deref(), Some("--force"));
        let (c, o) = parse(&args(&["uninstall", "npm:x", "-l"])).unwrap();
        assert_eq!(c, PackageCommand::Remove);
        assert!(o.local);
    }
}
