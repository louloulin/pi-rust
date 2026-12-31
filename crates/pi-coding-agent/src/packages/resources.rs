//! Turning declared packages into the extension files the loader evaluates.
//!
//! `settings.packages[]` is a list of *package sources*, not files. The
//! TypeScript binary turns each one into extension paths through several
//! steps; this module owns the two that need the agent's install layout,
//! and delegates the rest to [`pi_extensions::extension_resolution`] so the
//! loader and the npm ecosystem gate agree byte-for-byte on what a package
//! contributes:
//!
//! 1. [`resolve_package_root`] — where an installed package's root sits
//!    on disk (`core/package-manager.ts`, `getManagedNpmInstallPath`).
//! 2. [`registry_extension_files`] / [`resolve_declared_packages`] — the
//!    local `~/.pi/packages.json` registry and the per-setting outcome.
//! 3. the entry-point resolution itself —
//!    [`read_pi_extensions`], [`package_extension_files`], and the
//!    directory walk behind them — lives in
//!    [`pi_extensions::extension_resolution`] and is re-exported here for
//!    callers that already depend on this module.
//!
//! Without this, a `~/.pi/agent` that pi TS populated loads **zero** of its
//! installed extensions: the search walk in `ExtensionSearchPaths` never
//! descends `~/.pi/agent/npm`, and `settings.packages[]` was read only to
//! report what was missing.

use std::path::{Path, PathBuf};

use super::registry::Registry;
use super::spec::PackageSpec;
use crate::config::PackageSetting;

pub use pi_extensions::extension_resolution::{
    package_extension_files, read_pi_extensions, resolve_extension_entries,
};

/// Why a declared package contributed the extension files it did.
///
/// The point of the enum is that every outcome is *nameable*. A package
/// that loads nothing has to say which of these it was, because from the
/// outside "no extensions appeared" reads identically for a package that
/// is absent, one the user disabled, and one whose manifest is empty.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackageStatus {
    /// Resolved and contributed the files in `extensions`.
    Loaded,
    /// The source string is not a package spec this build can parse.
    Unresolvable,
    /// The source parses, but no install directory exists for it.
    NotInstalled,
    /// Installed, with `autoload: false` — deliberately not loaded.
    AutoloadDisabled,
    /// Installed, and its manifest declares no extensions.
    NoExtensions,
}

impl PackageStatus {
    /// The operator-facing reason, or `None` when the package loaded.
    pub fn reason(self) -> Option<&'static str> {
        match self {
            Self::Loaded => None,
            Self::Unresolvable => Some("unrecognised package source"),
            Self::NotInstalled => Some("not installed; run `pi install <pkg>` to fetch it"),
            Self::AutoloadDisabled => Some("installed with autoload: false; not loaded"),
            Self::NoExtensions => Some("installed but declares no pi.extensions"),
        }
    }
}

/// One `settings.packages[]` entry and what it contributed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageResolution {
    /// The source string exactly as written in settings.
    pub source: String,
    /// The package's display name.
    pub name: String,
    /// The package root that was found, when one was.
    pub root: Option<PathBuf>,
    /// The extension files to evaluate.
    pub extensions: Vec<PathBuf>,
    /// What happened.
    pub status: PackageStatus,
}

/// Resolve every declared package to the extension files it contributes.
///
/// Two install layouts are consulted, both real: upstream's npm root
/// (`<agentDir>/npm/node_modules/<name>`), which is where the TypeScript
/// binary puts `npm:` sources, and the local registry
/// (`~/.pi/packages.json`), which is where `pi install` puts them in this
/// build. Either one being invisible to the loader would be the same
/// silent-drift shape this module exists to remove.
///
/// `autoload: false` is honoured rather than ignored: upstream registers
/// such a package but keeps its resources disabled
/// (`getEnabledPaths(resolvedPaths.extensions)`), and loading it anyway
/// would run code the user explicitly turned off.
pub fn resolve_declared_packages(
    settings: &[PackageSetting],
    agent_dir: Option<&Path>,
    cwd: &Path,
    registry: Option<&Registry>,
) -> Vec<PackageResolution> {
    let mut out = Vec::with_capacity(settings.len());
    for setting in settings {
        let spec = match PackageSpec::parse(&setting.source) {
            Ok(spec) => spec,
            Err(_) => {
                out.push(PackageResolution {
                    source: setting.source.clone(),
                    name: setting.source.clone(),
                    root: None,
                    extensions: Vec::new(),
                    status: PackageStatus::Unresolvable,
                });
                continue;
            }
        };
        let name = spec.name();
        let from_npm_root = agent_dir.and_then(|dir| resolve_package_root(&spec, dir, cwd));
        let from_registry = match from_npm_root {
            Some(_) => None,
            None => registry.and_then(|registry| registry_root(registry, &setting.source, &spec)),
        };

        let Some(root) = from_npm_root.or(from_registry) else {
            out.push(PackageResolution {
                source: setting.source.clone(),
                name,
                root: None,
                extensions: Vec::new(),
                status: PackageStatus::NotInstalled,
            });
            continue;
        };

        if !setting.autoload {
            out.push(PackageResolution {
                source: setting.source.clone(),
                name,
                root: Some(root),
                extensions: Vec::new(),
                status: PackageStatus::AutoloadDisabled,
            });
            continue;
        }

        let mut extensions = package_extension_files(&root);
        if extensions.is_empty() {
            if let Some(registry) = registry {
                extensions = registry_extension_files(registry, &setting.source, &spec);
            }
        }

        let status = if extensions.is_empty() {
            PackageStatus::NoExtensions
        } else {
            PackageStatus::Loaded
        };
        out.push(PackageResolution {
            source: setting.source.clone(),
            name,
            root: Some(root),
            extensions,
            status,
        });
    }
    out
}

/// The install directory a registry entry recorded, if the entry is still
/// there. A registry that names a directory someone deleted reads as "not
/// installed", which is what it is.
pub(super) fn registry_root(registry: &Registry, raw: &str, spec: &PackageSpec) -> Option<PathBuf> {
    let name = spec.name();
    let entry = registry
        .packages()
        .iter()
        .find(|entry| entry.spec == raw || entry.name == name)?;
    let root = PathBuf::from(&entry.resolved);
    root.is_dir().then_some(root)
}

/// Where `npm:` sources are installed: `<agentDir>/npm/node_modules`.
///
/// Mirrors `getNpmInstallRoot` + `getManagedNpmInstallPath`
/// (`core/package-manager.ts:2030,2066`). This is the layout the
/// TypeScript binary writes, so it is what an already-migrated
/// `~/.pi/agent` contains — reading any other directory would find
/// nothing on a machine that has been running pi TS.
pub fn npm_install_root(agent_dir: &Path) -> PathBuf {
    agent_dir.join("npm").join("node_modules")
}

/// Where an installed package's root lives, if this build can see it.
///
/// `git:` / `https:` sources resolve to `<agentDir>/git/<host>/<path>` (or
/// the project's `.pi/git/...`), the layout `pi install` and the TypeScript
/// build share.
pub fn resolve_package_root(spec: &PackageSpec, agent_dir: &Path, cwd: &Path) -> Option<PathBuf> {
    // Project-scope installs (`pi install -l`) live under `<cwd>/.pi`; they
    // are only consulted for a trusted project, like the project settings
    // that declare them.
    let project_dir =
        crate::config::is_project_trusted(cwd).then(|| cwd.join(crate::paths::CONFIG_DIR_NAME));
    match spec {
        PackageSpec::Npm { name, .. } => project_dir
            .iter()
            .map(|dir| npm_install_root(dir).join(name))
            .chain(std::iter::once(npm_install_root(agent_dir).join(name)))
            .find(|path| path.is_dir()),
        PackageSpec::Git { host, path, .. } | PackageSpec::Https { host, path, .. } => {
            let path = path.trim_matches('/');
            let path = path.strip_suffix(".git").unwrap_or(path);
            project_dir
                .iter()
                .map(|dir| dir.join("git").join(host).join(path))
                .chain(std::iter::once(agent_dir.join("git").join(host).join(path)))
                .find(|candidate| candidate.is_dir())
        }
        PackageSpec::File { path } => {
            if path.is_absolute() || path.starts_with("~") {
                let path = crate::paths::expand_tilde(path, cwd);
                return path.is_dir().then_some(path);
            }
            // Upstream stores a local source relative to the settings file
            // that declares it (`<cwd>/.pi` or the agent dir); older entries
            // were written relative to the working directory.
            project_dir
                .iter()
                .map(|dir| dir.join(path))
                .chain([agent_dir.join(path), cwd.join(path)])
                .map(|candidate| crate::paths::normalize_lexically(&candidate))
                .find(|candidate| candidate.is_dir())
        }
    }
}

/// Extension files contributed by packages `pi install` placed itself.
///
/// `pi install` writes to `~/.pi/packages/<name>` and records the resolved
/// path in `~/.pi/packages.json` ([`Registry`]). Those packages are as
/// real as the npm ones; leaving them out would make `pi install` produce
/// extensions the loader can never see, which is the silent-drift shape
/// this module exists to remove.
///
/// `spec` is the parsed source; `raw` is the string it was parsed from, so
/// a registry entry recorded under either spelling is found.
pub fn registry_extension_files(
    registry: &Registry,
    raw: &str,
    spec: &PackageSpec,
) -> Vec<PathBuf> {
    let name = spec.name();
    let Some(entry) = registry
        .packages()
        .iter()
        .find(|entry| entry.spec == raw || entry.name == name)
    else {
        return Vec::new();
    };
    let root = PathBuf::from(&entry.resolved);
    if !entry.extensions.is_empty() {
        let declared: Vec<PathBuf> = entry
            .extensions
            .iter()
            .map(PathBuf::from)
            .filter(|path| path.exists())
            .collect();
        if !declared.is_empty() {
            return declared;
        }
    }
    package_extension_files(&root)
}
