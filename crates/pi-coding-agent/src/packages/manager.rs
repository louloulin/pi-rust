//! Settings-backed package manager — port of upstream `DefaultPackageManager`
//! (`core/package-manager.ts`) for the CLI subcommands.
//!
//! `pi install` / `pi remove` / `pi update` / `pi list` record packages in
//! `settings.packages[]` (user `~/.pi/agent/settings.json`, or the project
//! `.pi/settings.json` with `-l`) and lay installs out exactly where the
//! TypeScript build does:
//!
//! | source | user scope | project scope |
//! | ------ | ---------- | ------------- |
//! | `npm:` | `<agentDir>/npm/node_modules/<name>` | `<cwd>/.pi/npm/node_modules/<name>` |
//! | git / https | `<agentDir>/git/<host>/<path>` | `<cwd>/.pi/git/<host>/<path>` |
//! | local path | not copied; the path itself | same |
//!
//! The legacy Rust-only `~/.pi/packages.json` registry is no longer written.
//! [`migrate_legacy_registry`] folds its entries into the user
//! `settings.packages[]` once; the registry itself is left on disk so the
//! loader can still find what it installed.

use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

use super::registry::Registry;
use super::spec::PackageSpec;
use crate::config::{self, ConfigSources};
use crate::paths;

/// Where a package entry lives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// `~/.pi/agent/settings.json`.
    User,
    /// `<cwd>/.pi/settings.json`.
    Project,
    /// A one-run install under `<agentDir>/tmp/extensions` (`-e <source>`).
    Temporary,
}

impl Scope {
    fn from_local(local: bool) -> Self {
        if local {
            Self::Project
        } else {
            Self::User
        }
    }
}

/// A parsed package source (upstream `ParsedSource`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// `npm:<spec>`.
    Npm {
        /// The spec after `npm:` (`name@version`).
        spec: String,
        /// The package name.
        name: String,
        /// The requested version / range, when present.
        version: Option<String>,
        /// Exact version pin (`1.2.3`), which `update` leaves alone.
        pinned: bool,
    },
    /// A git repository (`git:` or an `http(s)://` / `ssh://` URL).
    Git {
        /// URL handed to `git clone`.
        repo: String,
        /// Host, for the install layout and identity.
        host: String,
        /// `user/repo`, without a `.git` suffix.
        path: String,
        /// Pinned ref.
        reference: Option<String>,
    },
    /// A local file or directory.
    Local {
        /// The path as written.
        path: String,
    },
}

/// Parse a source string the way upstream `parseSource` does: `npm:` is npm,
/// recognised git / URL forms are git, everything else is a local path.
pub fn parse_source(source: &str) -> Source {
    let trimmed = source.trim();
    match PackageSpec::parse(trimmed) {
        Ok(PackageSpec::Npm {
            spec,
            name,
            version,
        }) => {
            let pinned = version
                .as_deref()
                .is_some_and(super::npm_version::is_exact_version);
            Source::Npm {
                spec,
                name,
                version,
                pinned,
            }
        }
        Ok(PackageSpec::Git {
            url,
            host,
            path,
            reference,
        })
        | Ok(PackageSpec::Https {
            url,
            host,
            path,
            reference,
        }) => Source::Git {
            repo: url,
            host,
            path: normalize_git_path(&path),
            reference,
        },
        Ok(PackageSpec::File { path }) => Source::Local {
            path: path.display().to_string(),
        },
        Err(_) => Source::Local {
            path: trimmed.strip_prefix("file:").unwrap_or(trimmed).to_string(),
        },
    }
}

fn normalize_git_path(path: &str) -> String {
    let trimmed = path.trim_matches('/');
    trimmed.strip_suffix(".git").unwrap_or(trimmed).to_string()
}

/// One `settings.packages[]` entry as `pi list` shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfiguredPackage {
    /// The source string.
    pub source: String,
    /// The settings file it came from.
    pub scope: Scope,
    /// Object form (`{ source, extensions: [...] }`): a filtered entry.
    pub filtered: bool,
    /// Install location, when it exists on disk.
    pub installed_path: Option<PathBuf>,
}

/// The CLI package manager.
#[derive(Debug, Clone)]
pub struct PackageManager {
    pub(super) cwd: PathBuf,
    pub(super) agent_dir: PathBuf,
    pub(super) project_trusted: bool,
    pub(super) npm_command: Vec<String>,
    pub(super) offline: bool,
}

impl PackageManager {
    /// A manager for `cwd`. `project_trusted` gates every project-scope read
    /// and write (upstream `assertProjectTrustedForScope`).
    pub fn new(cwd: PathBuf, agent_dir: PathBuf, project_trusted: bool) -> Self {
        let sources = ConfigSources {
            user: Some(agent_dir.join(config::SETTINGS_FILE_NAME)),
            project: None,
        };
        let npm_command = config::load_settings(&sources)
            .npm_command()
            .filter(|command| !command.is_empty())
            .unwrap_or_else(|| vec!["npm".to_string()]);
        let offline = std::env::var("PI_OFFLINE")
            .map(|value| matches!(value.to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
            .unwrap_or(false);
        Self {
            cwd,
            agent_dir,
            project_trusted,
            npm_command,
            offline,
        }
    }

    /// Whether project-scope operations are allowed.
    pub fn project_trusted(&self) -> bool {
        self.project_trusted
    }

    fn sources(&self) -> ConfigSources {
        ConfigSources {
            user: Some(self.agent_dir.join(config::SETTINGS_FILE_NAME)),
            project: self
                .project_trusted
                .then(|| ConfigSources::project_settings_path(&self.cwd)),
        }
    }

    fn settings_path(&self, scope: Scope) -> Option<PathBuf> {
        let sources = self.sources();
        match scope {
            Scope::User => sources.user,
            Scope::Project => sources.project,
            Scope::Temporary => None,
        }
    }

    fn assert_trusted(&self, scope: Scope) -> Result<(), String> {
        if scope == Scope::Project && !self.project_trusted {
            return Err(
                "Project is not trusted; refusing to access project package storage".into(),
            );
        }
        Ok(())
    }

    /// The raw `packages` array of one settings file.
    pub fn read_packages(&self, scope: Scope) -> Vec<Value> {
        let Some(path) = self.settings_path(scope) else {
            return Vec::new();
        };
        crate::settings::read_settings_layer(&path)
            .ok()
            .flatten()
            .and_then(|map| map.get("packages").cloned())
            .and_then(|value| match value {
                Value::Array(entries) => Some(entries),
                _ => None,
            })
            .unwrap_or_default()
    }

    fn write_packages(&self, scope: Scope, packages: Vec<Value>) -> Result<(), String> {
        let sources = self.sources();
        let result = match scope {
            Scope::User => config::save_user_setting(&sources, "packages", Value::Array(packages)),
            Scope::Project => {
                config::save_project_setting(&sources, "packages", Value::Array(packages))
            }
            Scope::Temporary => return Err("temporary packages are never persisted".into()),
        };
        result.map(|_| ()).map_err(|err| format!("{err:#}"))
    }

    pub(super) fn base_dir(&self, scope: Scope) -> PathBuf {
        match scope {
            Scope::User => self.agent_dir.clone(),
            Scope::Project => self.cwd.join(paths::CONFIG_DIR_NAME),
            Scope::Temporary => self.cwd.clone(),
        }
    }

    pub(super) fn resolve_from(&self, input: &str, base: &Path) -> PathBuf {
        let input = input.trim();
        let input = input.strip_prefix("file:").unwrap_or(input);
        let expanded = paths::expand_tilde(Path::new(input), base);
        let absolute = if expanded.is_absolute() {
            expanded
        } else {
            base.join(expanded)
        };
        paths::normalize_lexically(&absolute)
    }

    /// Upstream `getPackageIdentity`: npm by name, git by host/path, local by
    /// resolved path.
    pub(super) fn identity(&self, source: &str, scope: Option<Scope>) -> String {
        match parse_source(source) {
            Source::Npm { name, .. } => format!("npm:{name}"),
            Source::Git { host, path, .. } => format!("git:{host}/{path}"),
            Source::Local { path } => {
                let base = match scope {
                    Some(scope) => self.base_dir(scope),
                    None => self.cwd.clone(),
                };
                let resolved =
                    crate::paths::canonicalize_allow_missing(&self.resolve_from(&path, &base));
                format!("local:{}", resolved.display())
            }
        }
    }

    /// Upstream `normalizePackageSourceForSettings`: a local path is stored
    /// relative to the settings file's base directory.
    fn normalize_for_settings(&self, source: &str, scope: Scope) -> String {
        let Source::Local { path } = parse_source(source) else {
            return source.to_string();
        };
        let resolved =
            crate::paths::canonicalize_allow_missing(&self.resolve_from(&path, &self.cwd));
        let base = crate::paths::canonicalize_allow_missing(&self.base_dir(scope));
        relative_path(&base, &resolved)
    }

    /// Upstream `getTemporaryDir(prefix, suffix, ref)`:
    /// `<agentDir>/tmp/extensions/<prefix>/<hash8>/<suffix>`. The hash covers
    /// the ref so each pinned ref gets its own checkout.
    pub(super) fn temporary_dir(
        &self,
        prefix: &str,
        suffix: Option<&str>,
        reference: Option<&str>,
    ) -> PathBuf {
        use sha2::{Digest, Sha256};
        let root = self.temporary_root();
        let seed = format!(
            "{prefix}-{}{}",
            suffix.unwrap_or(""),
            reference.map(|r| format!("@{r}")).unwrap_or_default()
        );
        let digest = Sha256::digest(seed.as_bytes());
        let hash: String = digest
            .iter()
            .take(4)
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let mut dir = root.join(prefix).join(hash);
        if let Some(suffix) = suffix {
            dir = paths::normalize_lexically(&dir.join(suffix));
        }
        dir
    }

    /// `<agentDir>/tmp/extensions`, created private (0700) like upstream.
    pub(super) fn temporary_root(&self) -> PathBuf {
        let root = self.agent_dir.join("tmp").join("extensions");
        let _ = std::fs::create_dir_all(&root);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700));
        }
        root
    }

    pub(super) fn npm_install_root(&self, scope: Scope) -> PathBuf {
        match scope {
            Scope::Temporary => self.temporary_dir("npm", None, None),
            _ => self.base_dir(scope).join("npm"),
        }
    }

    fn git_install_root(&self, scope: Scope) -> PathBuf {
        match scope {
            Scope::Temporary => self.temporary_root(),
            _ => self.base_dir(scope).join("git"),
        }
    }

    pub(super) fn git_install_path(
        &self,
        host: &str,
        path: &str,
        reference: Option<&str>,
        scope: Scope,
    ) -> Result<PathBuf, String> {
        let root = self.git_install_root(scope);
        if scope == Scope::Temporary {
            return Ok(self.temporary_dir(&format!("git-{host}"), Some(path), reference));
        }
        let target = paths::normalize_lexically(&root.join(host).join(path));
        if !target.starts_with(&root) || target == root {
            return Err(format!(
                "Refusing to use path outside package install root: {}",
                target.display()
            ));
        }
        Ok(target)
    }

    /// Upstream `getInstalledPath`.
    pub fn installed_path(&self, source: &str, scope: Scope) -> Option<PathBuf> {
        if self.assert_trusted(scope).is_err() {
            return None;
        }
        let path = match parse_source(source) {
            Source::Npm { name, .. } => {
                self.npm_install_root(scope).join("node_modules").join(name)
            }
            Source::Git {
                host,
                path,
                reference,
                ..
            } => self
                .git_install_path(&host, &path, reference.as_deref(), scope)
                .ok()?,
            Source::Local { path } => self.resolve_from(&path, &self.base_dir(scope)),
        };
        path.exists().then_some(path)
    }

    /// Upstream `listConfiguredPackages`.
    pub fn list_configured(&self) -> Vec<ConfiguredPackage> {
        let mut out = Vec::new();
        for scope in [Scope::User, Scope::Project] {
            if scope == Scope::Project && !self.project_trusted {
                continue;
            }
            for entry in self.read_packages(scope) {
                let Some(source) = entry_source(&entry) else {
                    continue;
                };
                out.push(ConfiguredPackage {
                    installed_path: self.installed_path(&source, scope),
                    filtered: entry.is_object(),
                    source,
                    scope,
                });
            }
        }
        out
    }

    /// Upstream `addSourceToSettings`. Returns whether the file changed.
    pub fn add_source_to_settings(&self, source: &str, local: bool) -> Result<bool, String> {
        let scope = Scope::from_local(local);
        self.assert_trusted(scope)?;
        let mut packages = self.read_packages(scope);
        let normalized = self.normalize_for_settings(source, scope);
        let wanted = self.identity(source, None);
        if let Some(index) = packages.iter().position(|existing| {
            entry_source(existing).is_some_and(|s| self.identity(&s, Some(scope)) == wanted)
        }) {
            if entry_source(&packages[index]).as_deref() == Some(normalized.as_str()) {
                return Ok(false);
            }
            match &mut packages[index] {
                Value::Object(map) => {
                    map.insert("source".into(), Value::String(normalized));
                }
                other => *other = Value::String(normalized),
            }
        } else {
            packages.push(Value::String(normalized));
        }
        self.write_packages(scope, packages)?;
        Ok(true)
    }

    /// Upstream `removeSourceFromSettings`. Returns whether an entry matched.
    pub fn remove_source_from_settings(&self, source: &str, local: bool) -> Result<bool, String> {
        let scope = Scope::from_local(local);
        self.assert_trusted(scope)?;
        let packages = self.read_packages(scope);
        let wanted = self.identity(source, None);
        let kept: Vec<Value> = packages
            .iter()
            .filter(|existing| {
                !entry_source(existing).is_some_and(|s| self.identity(&s, Some(scope)) == wanted)
            })
            .cloned()
            .collect();
        if kept.len() == packages.len() {
            return Ok(false);
        }
        self.write_packages(scope, kept)?;
        Ok(true)
    }

    /// Upstream `install`: fetch the source into its scope's install root.
    pub fn install(&self, source: &str, local: bool) -> Result<(), String> {
        self.install_in_scope(source, Scope::from_local(local))
    }

    /// [`Self::install`] for an explicit scope, including [`Scope::Temporary`].
    pub fn install_in_scope(&self, source: &str, scope: Scope) -> Result<(), String> {
        self.assert_trusted(scope)?;
        println!("Installing {source}...");
        match parse_source(source) {
            Source::Npm { spec, .. } => self.install_npm(&[spec], scope),
            Source::Git {
                repo,
                host,
                path,
                reference,
            } => self.install_git(&repo, &host, &path, reference.as_deref(), scope),
            Source::Local { path } => {
                let resolved = self.resolve_from(&path, &self.cwd);
                if resolved.exists() {
                    Ok(())
                } else {
                    Err(format!("Path does not exist: {}", resolved.display()))
                }
            }
        }
    }

    /// `install` + `addSourceToSettings`.
    pub fn install_and_persist(&self, source: &str, local: bool) -> Result<(), String> {
        self.install(source, local)?;
        self.add_source_to_settings(source, local).map(|_| ())
    }

    /// Upstream `remove`: uninstall from the scope's install root.
    pub fn remove(&self, source: &str, local: bool) -> Result<(), String> {
        let scope = Scope::from_local(local);
        self.assert_trusted(scope)?;
        println!("Removing {source}...");
        match parse_source(source) {
            Source::Npm { name, .. } => {
                let root = self.npm_install_root(scope);
                if !root.exists() {
                    return Ok(());
                }
                let root_text = root.display().to_string();
                let mut args = vec!["uninstall", name.as_str(), "--prefix", root_text.as_str()];
                if self.package_manager_name() != "pnpm" {
                    args.push("--legacy-peer-deps");
                }
                self.run_npm(&args, None)
            }
            Source::Git { host, path, .. } => {
                let target = self.git_install_path(&host, &path, None, scope)?;
                if target.exists() {
                    std::fs::remove_dir_all(&target)
                        .map_err(|err| format!("remove {}: {err}", target.display()))?;
                }
                prune_empty_parents(&target, &self.git_install_root(scope));
                Ok(())
            }
            Source::Local { .. } => Ok(()),
        }
    }

    /// `remove` + `removeSourceFromSettings`. `false`: nothing matched.
    pub fn remove_and_persist(&self, source: &str, local: bool) -> Result<bool, String> {
        self.remove(source, local)?;
        self.remove_source_from_settings(source, local)
    }

    /// Upstream `update(source?)`: refresh every configured npm / git
    /// package (or the one matching `source`). Pinned npm versions are left
    /// alone; offline mode skips the network entirely.
    pub fn update(&self, source: Option<&str>) -> Result<(), String> {
        let wanted = source.map(|source| self.identity(source, None));
        let mut targets: Vec<(String, Scope)> = Vec::new();
        let mut configured: Vec<String> = Vec::new();
        for scope in [Scope::User, Scope::Project] {
            if scope == Scope::Project && !self.project_trusted {
                continue;
            }
            for entry in self.read_packages(scope) {
                let Some(entry_source) = entry_source(&entry) else {
                    continue;
                };
                configured.push(entry_source.clone());
                if let Some(wanted) = wanted.as_deref() {
                    if self.identity(&entry_source, Some(scope)) != wanted {
                        continue;
                    }
                }
                targets.push((entry_source, scope));
            }
        }
        if let Some(source) = source {
            if targets.is_empty() {
                return Err(no_matching_package_message(source, &configured));
            }
        }
        if self.offline || targets.is_empty() {
            return Ok(());
        }

        for scope in [Scope::User, Scope::Project] {
            let specs: Vec<String> = targets
                .iter()
                .filter(|(_, target_scope)| *target_scope == scope)
                .filter_map(|(source, _)| match parse_source(source) {
                    Source::Npm {
                        spec,
                        name,
                        version,
                        pinned,
                    } if !pinned
                        && self.should_update_npm_source(
                            &name,
                            version.as_deref(),
                            &spec,
                            scope,
                        ) =>
                    {
                        Some(match version {
                            Some(_) => spec,
                            None => format!("{name}@latest"),
                        })
                    }
                    _ => None,
                })
                .collect();
            if !specs.is_empty() {
                let label = if specs.len() == 1 {
                    targets
                        .iter()
                        .find(|(_, s)| *s == scope)
                        .map(|(source, _)| source.clone())
                        .unwrap_or_default()
                } else {
                    format!("{} npm packages", scope_label(scope))
                };
                println!("Updating {label}...");
                self.install_npm(&specs, scope)?;
            }
        }
        for (source, scope) in &targets {
            if let Source::Git {
                repo,
                host,
                path,
                reference,
            } = parse_source(source)
            {
                println!("Updating {source}...");
                self.update_git(&repo, &host, &path, reference.as_deref(), *scope)?;
            }
        }
        Ok(())
    }

    pub(super) fn package_manager_name(&self) -> String {
        let command = self
            .npm_command
            .first()
            .map(|command| {
                Path::new(command)
                    .file_stem()
                    .and_then(|stem| stem.to_str())
                    .unwrap_or(command)
                    .to_string()
            })
            .unwrap_or_else(|| "npm".to_string());
        if ["npm", "pnpm", "bun"].contains(&command.as_str()) {
            return command;
        }
        self.npm_command
            .iter()
            .skip(1)
            .filter_map(|arg| Path::new(arg).file_stem().and_then(|stem| stem.to_str()))
            .find(|name| ["npm", "pnpm", "bun"].contains(name))
            .map(str::to_string)
            .unwrap_or(command)
    }

    pub(super) fn install_npm(&self, specs: &[String], scope: Scope) -> Result<(), String> {
        let root = self.npm_install_root(scope);
        ensure_npm_project(&root).map_err(|err| format!("prepare {}: {err}", root.display()))?;
        let root_text = root.display().to_string();
        let mut args: Vec<&str> = vec!["install"];
        args.extend(specs.iter().map(String::as_str));
        match self.package_manager_name().as_str() {
            "bun" => args.extend(["--cwd", root_text.as_str(), "--omit=peer"]),
            "pnpm" => args.extend([
                "--prefix",
                root_text.as_str(),
                "--config.auto-install-peers=false",
                "--config.strict-peer-dependencies=false",
                "--config.strict-dep-builds=false",
            ]),
            _ => args.extend(["--prefix", root_text.as_str(), "--legacy-peer-deps"]),
        }
        self.run_npm(&args, None)
    }

    fn git_dependency_install_args(&self) -> Vec<&'static str> {
        match self.package_manager_name().as_str() {
            "bun" => vec!["install", "--omit=dev", "--omit=peer"],
            "pnpm" => vec![
                "install",
                "--prod",
                "--config.auto-install-peers=false",
                "--config.strict-peer-dependencies=false",
                "--config.strict-dep-builds=false",
            ],
            "npm" => vec!["install", "--omit=dev", "--legacy-peer-deps"],
            _ => vec!["install"],
        }
    }

    pub(super) fn install_git(
        &self,
        repo: &str,
        host: &str,
        path: &str,
        reference: Option<&str>,
        scope: Scope,
    ) -> Result<(), String> {
        let target = self.git_install_path(host, path, reference, scope)?;
        if target.exists() {
            return self.update_git(repo, host, path, reference, scope);
        }
        let root = self.git_install_root(scope);
        ensure_gitignore(&root).map_err(|err| format!("prepare {}: {err}", root.display()))?;
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|err| format!("create {}: {err}", parent.display()))?;
        }
        let target_text = target.display().to_string();
        let result = (|| {
            run_command("git", &["clone", repo, target_text.as_str()], None)?;
            if let Some(reference) = reference {
                run_command("git", &["checkout", reference], Some(&target))?;
            }
            if target.join("package.json").exists() {
                self.run_npm(&self.git_dependency_install_args(), Some(&target))?;
            }
            Ok(())
        })();
        if result.is_err() {
            let _ = std::fs::remove_dir_all(&target);
            prune_empty_parents(&target, &root);
        }
        result
    }

    pub(super) fn update_git(
        &self,
        repo: &str,
        host: &str,
        path: &str,
        reference: Option<&str>,
        scope: Scope,
    ) -> Result<(), String> {
        let target = self.git_install_path(host, path, reference, scope)?;
        if !target.exists() {
            return self.install_git(repo, host, path, reference, scope);
        }
        let (fetch, reset_to): (Vec<&str>, String) = match reference {
            Some(reference) => (vec!["fetch", "origin", reference], "FETCH_HEAD".to_string()),
            None => (
                vec!["fetch", "origin"],
                capture_command(
                    "git",
                    &[
                        "rev-parse",
                        "--abbrev-ref",
                        "--symbolic-full-name",
                        "@{upstream}",
                    ],
                    &target,
                )
                .unwrap_or_else(|_| "origin/HEAD".to_string()),
            ),
        };
        run_command("git", &fetch, Some(&target))?;
        let commit_ref = format!("{reset_to}^{{commit}}");
        let local = capture_command("git", &["rev-parse", "HEAD"], &target)?;
        let remote = capture_command("git", &["rev-parse", commit_ref.as_str()], &target)?;
        if local == remote {
            return Ok(());
        }
        run_command(
            "git",
            &["reset", "--hard", commit_ref.as_str()],
            Some(&target),
        )?;
        run_command("git", &["clean", "-fdx"], Some(&target))?;
        if target.join("package.json").exists() {
            self.run_npm(&self.git_dependency_install_args(), Some(&target))?;
        }
        Ok(())
    }

    pub(super) fn run_npm(&self, args: &[&str], cwd: Option<&Path>) -> Result<(), String> {
        let (command, prefix) = self
            .npm_command
            .split_first()
            .ok_or_else(|| "Invalid npmCommand: first array entry must be a non-empty command")?;
        let mut full: Vec<&str> = prefix.iter().map(String::as_str).collect();
        full.extend_from_slice(args);
        run_command(command, &full, cwd)
    }
}

fn scope_label(scope: Scope) -> &'static str {
    match scope {
        Scope::User => "user",
        Scope::Project => "project",
        Scope::Temporary => "temporary",
    }
}

/// The `source` of a `packages[]` entry (string or `{ source }` object).
pub fn entry_source(entry: &Value) -> Option<String> {
    match entry {
        Value::String(source) => Some(source.trim().to_string()).filter(|s| !s.is_empty()),
        Value::Object(map) => map
            .get("source")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
        _ => None,
    }
}

/// Upstream `buildNoMatchingPackageMessage`.
fn no_matching_package_message(source: &str, configured: &[String]) -> String {
    let trimmed = source.trim();
    let suggestion = configured
        .iter()
        .find(|candidate| match parse_source(candidate) {
            Source::Npm { spec, name, .. } => trimmed == name || trimmed == spec,
            Source::Git {
                host,
                path,
                reference,
                ..
            } => {
                let shorthand = format!("{host}/{path}");
                trimmed == shorthand
                    || reference
                        .is_some_and(|reference| trimmed == format!("{shorthand}@{reference}"))
            }
            Source::Local { .. } => false,
        });
    match suggestion {
        Some(suggestion) => {
            format!("No matching package found for {source}. Did you mean {suggestion}?")
        }
        None => format!("No matching package found for {source}"),
    }
}

/// `path.relative(base, target)`, or `.` when they are the same.
pub(super) fn relative_path(base: &Path, target: &Path) -> String {
    let base: Vec<_> = base.components().collect();
    let target_components: Vec<_> = target.components().collect();
    let common = base
        .iter()
        .zip(target_components.iter())
        .take_while(|(a, b)| a == b)
        .count();
    if common == 0 {
        return target.display().to_string();
    }
    let mut out = PathBuf::new();
    for _ in common..base.len() {
        out.push("..");
    }
    for component in &target_components[common..] {
        out.push(component.as_os_str());
    }
    let text = out.display().to_string();
    if text.is_empty() {
        ".".to_string()
    } else {
        text
    }
}

fn ensure_gitignore(dir: &Path) -> io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let ignore = dir.join(".gitignore");
    if !ignore.exists() {
        std::fs::write(ignore, "*\n!.gitignore\n")?;
    }
    Ok(())
}

fn ensure_npm_project(root: &Path) -> io::Result<()> {
    ensure_gitignore(root)?;
    let package_json = root.join("package.json");
    if !package_json.exists() {
        std::fs::write(
            package_json,
            "{\n  \"name\": \"pi-extensions\",\n  \"private\": true\n}",
        )?;
    }
    Ok(())
}

fn prune_empty_parents(target: &Path, root: &Path) {
    let mut current = target.parent().map(Path::to_path_buf);
    while let Some(dir) = current {
        if !dir.starts_with(root) || dir == root {
            break;
        }
        let empty = std::fs::read_dir(&dir)
            .map(|mut entries| entries.next().is_none())
            .unwrap_or(false);
        if !empty || std::fs::remove_dir(&dir).is_err() {
            break;
        }
        current = dir.parent().map(Path::to_path_buf);
    }
}

pub(super) fn run_command(command: &str, args: &[&str], cwd: Option<&Path>) -> Result<(), String> {
    let mut cmd = Command::new(command);
    cmd.args(args).env("GIT_TERMINAL_PROMPT", "0");
    if let Some(cwd) = cwd {
        cmd.current_dir(cwd);
    }
    let status = cmd.status().map_err(|err| {
        if err.kind() == io::ErrorKind::NotFound {
            format!("`{command}` is not available on PATH")
        } else {
            format!("failed to run {command}: {err}")
        }
    })?;
    if status.success() {
        Ok(())
    } else {
        Err(format!(
            "{command} {} exited with code {}",
            args.join(" "),
            status
                .code()
                .map(|code| code.to_string())
                .unwrap_or_else(|| "unknown".to_string())
        ))
    }
}

pub(super) fn capture_command(command: &str, args: &[&str], cwd: &Path) -> Result<String, String> {
    let output = Command::new(command)
        .args(args)
        .current_dir(cwd)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .map_err(|err| format!("failed to run {command}: {err}"))?;
    if !output.status.success() {
        return Err(format!(
            "{command} {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// Marker written next to the legacy registry once it has been migrated.
const LEGACY_MIGRATED_MARKER: &str = "packages.json.migrated";

/// Fold the Rust-only `<root>/packages.json` registry into the user
/// `settings.packages[]`, once.
///
/// Each registry entry becomes a settings source (a `file:` entry is
/// recorded by its installed copy's absolute path, since the original
/// relative spec named a directory relative to wherever `pi install` ran).
/// The registry file stays on disk — [`super::resolve_declared_packages`]
/// still reads it to find the copies it installed — and a sibling marker
/// keeps the migration from running twice. Returns the sources added.
pub fn migrate_legacy_registry(agent_dir: &Path) -> Vec<String> {
    let root = super::installer::resolve_root(None);
    let marker = root.join(LEGACY_MIGRATED_MARKER);
    if marker.exists() {
        return Vec::new();
    }
    let Ok(registry) = Registry::load(&root) else {
        return Vec::new();
    };
    if registry.is_empty() {
        return Vec::new();
    }
    let sources = ConfigSources {
        user: Some(agent_dir.join(config::SETTINGS_FILE_NAME)),
        project: None,
    };
    let mut existing: Vec<Value> = sources
        .user
        .as_deref()
        .and_then(|path| crate::settings::read_settings_layer(path).ok().flatten())
        .and_then(|map| map.get("packages").cloned())
        .and_then(|value| match value {
            Value::Array(entries) => Some(entries),
            _ => None,
        })
        .unwrap_or_default();
    let known: BTreeSet<String> = existing.iter().filter_map(entry_source).collect();
    let mut added = Vec::new();
    for entry in registry.packages() {
        let source = match PackageSpec::parse(&entry.spec) {
            Ok(PackageSpec::File { .. }) => entry.resolved.clone(),
            _ => entry.spec.clone(),
        };
        if known.contains(&source) || known.contains(&entry.spec) {
            continue;
        }
        existing.push(Value::String(source.clone()));
        added.push(source);
    }
    if !added.is_empty()
        && config::save_user_setting(&sources, "packages", Value::Array(existing)).is_err()
    {
        return Vec::new();
    }
    let _ = std::fs::write(&marker, "migrated into settings.packages[]\n");
    added
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_source_follows_upstream_kinds() {
        assert!(matches!(
            parse_source("npm:@foo/bar@1.2.3"),
            Source::Npm { pinned: true, .. }
        ));
        assert!(matches!(
            parse_source("npm:foo"),
            Source::Npm { pinned: false, .. }
        ));
        match parse_source("https://github.com/user/repo.git") {
            Source::Git { host, path, .. } => {
                assert_eq!(host, "github.com");
                assert_eq!(path, "user/repo");
            }
            other => panic!("{other:?}"),
        }
        assert!(matches!(parse_source("some-dir"), Source::Local { .. }));
    }

    #[test]
    fn relative_path_matches_node() {
        assert_eq!(relative_path(Path::new("/a/b"), Path::new("/a/b")), ".");
        assert_eq!(
            relative_path(Path::new("/a/b"), Path::new("/a/c/d")),
            "../c/d"
        );
    }
}
