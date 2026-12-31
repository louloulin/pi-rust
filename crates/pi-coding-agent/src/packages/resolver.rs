//! Resolving configured packages and settings into resource paths: the
//! `resolve` / `resolveExtensionSources` half of `DefaultPackageManager`
//! (`core/package-manager.ts`).
//!
//! A package contributes four kinds of resource (extensions, skills,
//! prompts, themes). For each kind the package's `pi` manifest wins, then
//! the convention directory (`<root>/skills`, ...). A settings entry in
//! object form (`{ "source": ..., "skills": ["!legacy/*"] }`) filters what
//! the package contributes; `autoload: false` turns the entry into a delta
//! over another scope's entry.
//!
//! The output keeps disabled resources (`enabled: false`) so a config UI
//! can list them; consumers load `enabled` ones.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use super::manager::{parse_source, PackageManager, Scope, Source};
use super::manifest::{read_pi_manifest, PiManifest};
use super::patterns::{
    apply_autoload_disabled_patterns, apply_patterns, collect_files_from_paths,
    collect_flat_entries, collect_resource_files, collect_skill_entries, expand_package_glob,
    has_glob_pattern, is_enabled_by_overrides, is_override_pattern, override_patterns,
    split_patterns, SkillDiscoveryMode,
};
use super::registry::Registry;
use super::source_info::{PathMetadata, ResourceType, SourceOrigin, SourceScope};
use super::spec::PackageSpec;
use crate::config;
use crate::paths;

impl From<Scope> for SourceScope {
    fn from(scope: Scope) -> Self {
        match scope {
            Scope::User => SourceScope::User,
            Scope::Project => SourceScope::Project,
            Scope::Temporary => SourceScope::Temporary,
        }
    }
}

/// What to do about a source that is configured but not installed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MissingSourceAction {
    /// Install it now.
    Install,
    /// Leave it out of the result.
    Skip,
    /// Fail the whole resolve.
    Error,
}

/// The object form of a `settings.packages[]` entry: per-resource filters.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PackageFilter {
    /// `autoload: false` makes the entry a delta over another scope's entry.
    pub autoload: Option<bool>,
    /// `extensions` patterns.
    pub extensions: Option<Vec<String>>,
    /// `skills` patterns.
    pub skills: Option<Vec<String>>,
    /// `prompts` patterns.
    pub prompts: Option<Vec<String>>,
    /// `themes` patterns.
    pub themes: Option<Vec<String>>,
}

impl PackageFilter {
    fn from_map(map: &Map<String, Value>) -> Self {
        let list = |key: &str| -> Option<Vec<String>> {
            map.get(key).and_then(Value::as_array).map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.as_str().map(str::to_string))
                    .collect()
            })
        };
        Self {
            autoload: map.get("autoload").and_then(Value::as_bool),
            extensions: list("extensions"),
            skills: list("skills"),
            prompts: list("prompts"),
            themes: list("themes"),
        }
    }

    /// The patterns for one resource type, if the filter names any.
    pub fn patterns(&self, resource_type: ResourceType) -> Option<&Vec<String>> {
        match resource_type {
            ResourceType::Extensions => self.extensions.as_ref(),
            ResourceType::Skills => self.skills.as_ref(),
            ResourceType::Prompts => self.prompts.as_ref(),
            ResourceType::Themes => self.themes.as_ref(),
        }
    }
}

/// One configured package with the scope that configures it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageSourceEntry {
    /// The source string as written in settings.
    pub source: String,
    /// The settings file it came from.
    pub scope: Scope,
    /// Object-form filters, when the entry is an object.
    pub filter: Option<PackageFilter>,
}

/// A resolved resource path and whether it is enabled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedResource {
    /// The resource file (or skill directory's `SKILL.md`).
    pub path: PathBuf,
    /// `false` when a filter or override turned it off.
    pub enabled: bool,
    /// Where it came from.
    pub metadata: PathMetadata,
}

/// Upstream `ResolvedPaths`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResolvedPaths {
    /// Extension entry files.
    pub extensions: Vec<ResolvedResource>,
    /// Skill files.
    pub skills: Vec<ResolvedResource>,
    /// Prompt template files.
    pub prompts: Vec<ResolvedResource>,
    /// Theme files.
    pub themes: Vec<ResolvedResource>,
    /// Packages that could not be installed or read; resolution continued
    /// without them.
    pub errors: Vec<String>,
}

impl ResolvedPaths {
    /// The resources of one type.
    pub fn of(&self, resource_type: ResourceType) -> &[ResolvedResource] {
        match resource_type {
            ResourceType::Extensions => &self.extensions,
            ResourceType::Skills => &self.skills,
            ResourceType::Prompts => &self.prompts,
            ResourceType::Themes => &self.themes,
        }
    }

    /// The enabled paths of one type, in precedence order.
    pub fn enabled_paths(&self, resource_type: ResourceType) -> Vec<PathBuf> {
        self.of(resource_type)
            .iter()
            .filter(|resource| resource.enabled)
            .map(|resource| resource.path.clone())
            .collect()
    }
}

#[derive(Default)]
struct Target {
    items: Vec<ResolvedResource>,
    seen: HashSet<PathBuf>,
}

impl Target {
    /// First registration of a path wins (upstream `addResource`).
    fn add(&mut self, path: PathBuf, metadata: &PathMetadata, enabled: bool) {
        if path.as_os_str().is_empty() || !self.seen.insert(path.clone()) {
            return;
        }
        self.items.push(ResolvedResource {
            path,
            enabled,
            metadata: metadata.clone(),
        });
    }
}

#[derive(Default)]
struct Accumulator {
    extensions: Target,
    skills: Target,
    prompts: Target,
    themes: Target,
    errors: Vec<String>,
}

impl Accumulator {
    fn target(&mut self, resource_type: ResourceType) -> &mut Target {
        match resource_type {
            ResourceType::Extensions => &mut self.extensions,
            ResourceType::Skills => &mut self.skills,
            ResourceType::Prompts => &mut self.prompts,
            ResourceType::Themes => &mut self.themes,
        }
    }

    /// Upstream `toResolvedPaths`: order by precedence rank, then drop
    /// later entries that name an already-seen real file.
    fn into_resolved(self) -> ResolvedPaths {
        let finish = |target: Target| -> Vec<ResolvedResource> {
            let mut items = target.items;
            items.sort_by_key(|resource| precedence_rank(&resource.metadata));
            let mut seen = HashSet::new();
            items.retain(|resource| seen.insert(paths::canonicalize(&resource.path)));
            items
        };
        ResolvedPaths {
            extensions: finish(self.extensions),
            skills: finish(self.skills),
            prompts: finish(self.prompts),
            themes: finish(self.themes),
            errors: self.errors,
        }
    }
}

/// Upstream `resourcePrecedenceRank`; lower wins name collisions.
///
/// 0 project settings entry, 1 project auto-discovered, 2 user settings
/// entry, 3 user auto-discovered, 4 package resource, 5 built-in.
fn precedence_rank(metadata: &PathMetadata) -> u8 {
    if metadata.source == "builtin" {
        return 5;
    }
    if metadata.origin == SourceOrigin::Package {
        return 4;
    }
    let scope_base = if metadata.scope == SourceScope::Project {
        0
    } else {
        2
    };
    scope_base + if metadata.source == "local" { 0 } else { 1 }
}

/// Temporary git checkouts already refreshed by this process, so a second
/// resolve (extensions, then the system prompt, then templates) does not
/// fetch again. `true` when the path was not refreshed yet.
fn mark_refreshed(path: &Path) -> bool {
    static REFRESHED: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());
    let mut guard = REFRESHED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if guard.iter().any(|known| known == path) {
        return false;
    }
    guard.push(path.to_path_buf());
    true
}

/// Whether a `-e` / `--skill`-style value names a package source (`npm:`,
/// git, URL) rather than a local path.
pub fn is_remote_package_source(source: &str) -> bool {
    !matches!(parse_source(source), Source::Local { .. })
}

type MissingCallback<'a> = Option<&'a mut dyn FnMut(&str) -> MissingSourceAction>;

fn string_array(map: &Map<String, Value>, key: &str) -> Vec<String> {
    map.get(key)
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

fn resolve_under(root: &Path, entry: &str) -> PathBuf {
    paths::normalize_lexically(&root.join(entry))
}

impl PackageManager {
    fn settings_layer(&self, scope: Scope) -> Map<String, Value> {
        let path = match scope {
            Scope::User => Some(self.agent_dir.join(config::SETTINGS_FILE_NAME)),
            Scope::Project => self
                .project_trusted
                .then(|| config::ConfigSources::project_settings_path(&self.cwd)),
            Scope::Temporary => None,
        };
        path.and_then(|path| crate::settings::read_settings_layer(&path).ok().flatten())
            .unwrap_or_default()
    }

    /// Every `settings.packages[]` entry, project first (so project
    /// resources win collisions), then user.
    pub fn configured_package_entries(&self) -> Vec<PackageSourceEntry> {
        let mut entries = Vec::new();
        for scope in [Scope::Project, Scope::User] {
            if scope == Scope::Project && !self.project_trusted {
                continue;
            }
            for value in self.read_packages(scope) {
                let Some(source) = super::manager::entry_source(&value) else {
                    continue;
                };
                let filter = value.as_object().map(PackageFilter::from_map);
                entries.push(PackageSourceEntry {
                    source,
                    scope,
                    filter,
                });
            }
        }
        entries
    }

    /// Upstream `dedupePackages`: the project entry wins over a user entry
    /// for the same package, except that a project `autoload: false` entry
    /// is a delta over the user entry, so both are kept.
    pub(super) fn dedupe_packages(
        &self,
        packages: Vec<PackageSourceEntry>,
    ) -> Vec<PackageSourceEntry> {
        let mut result: Vec<PackageSourceEntry> = Vec::new();
        let mut seen: Vec<(String, usize)> = Vec::new();
        for entry in packages {
            let identity = self.identity(&entry.source, Some(entry.scope));
            let Some(&(_, index)) = seen.iter().find(|(known, _)| *known == identity) else {
                seen.push((identity, result.len()));
                result.push(entry);
                continue;
            };
            let existing_scope = result[index].scope;
            if existing_scope == Scope::Project && entry.scope == Scope::User {
                let delta = result[index]
                    .filter
                    .as_ref()
                    .is_some_and(|filter| filter.autoload == Some(false));
                if delta {
                    result.push(entry);
                }
            } else if entry.scope == Scope::Project {
                result[index] = entry;
            }
        }
        result
    }

    /// Upstream `resolve`: packages, top-level settings entries and
    /// auto-discovered directories, for every resource type.
    ///
    /// `on_missing` decides what happens to a configured package that is not
    /// installed; `None` installs it (unless `PI_OFFLINE` is set).
    pub fn resolve(&self, mut on_missing: MissingCallback<'_>) -> Result<ResolvedPaths, String> {
        let mut acc = Accumulator::default();
        let entries = self.dedupe_packages(self.configured_package_entries());
        self.resolve_package_sources(&entries, &mut acc, &mut on_missing)?;

        let user_settings = self.settings_layer(Scope::User);
        let project_settings = self.settings_layer(Scope::Project);
        let user_base = self.agent_dir.clone();
        let project_base = self.cwd.join(paths::CONFIG_DIR_NAME);

        for resource_type in ResourceType::ALL {
            if self.project_trusted {
                let metadata = PathMetadata::top_level("local", SourceScope::Project);
                let entries = string_array(&project_settings, resource_type.key());
                self.resolve_local_entries(
                    &entries,
                    resource_type,
                    acc.target(resource_type),
                    &metadata,
                    &project_base,
                );
            }
            let metadata = PathMetadata::top_level("local", SourceScope::User);
            let entries = string_array(&user_settings, resource_type.key());
            self.resolve_local_entries(
                &entries,
                resource_type,
                acc.target(resource_type),
                &metadata,
                &user_base,
            );
        }

        self.add_auto_discovered_resources(
            &mut acc,
            &user_settings,
            &project_settings,
            &user_base,
            &project_base,
        );
        Ok(acc.into_resolved())
    }

    /// Upstream `resolveExtensionSources`: resolve sources that are not in
    /// settings (`-e <source>`, `pi install` previews). `temporary` installs
    /// under `<agentDir>/tmp/extensions`; `local` uses project scope.
    pub fn resolve_extension_sources(
        &self,
        sources: &[String],
        local: bool,
        temporary: bool,
    ) -> Result<ResolvedPaths, String> {
        let scope = if temporary {
            Scope::Temporary
        } else if local {
            Scope::Project
        } else {
            Scope::User
        };
        let entries: Vec<PackageSourceEntry> = sources
            .iter()
            .map(|source| PackageSourceEntry {
                source: source.clone(),
                scope,
                filter: None,
            })
            .collect();
        let mut acc = Accumulator::default();
        self.resolve_package_sources(&entries, &mut acc, &mut None)?;
        Ok(acc.into_resolved())
    }

    fn legacy_registry_root(&self, raw: &str) -> Option<PathBuf> {
        let spec = PackageSpec::parse(raw).ok()?;
        let root = super::installer::resolve_root(Some(&self.agent_dir));
        let registry = Registry::load(&root).ok()?;
        super::resources::registry_root(&registry, raw, &spec)
    }

    fn install_missing(
        &self,
        source: &str,
        scope: Scope,
        on_missing: &mut MissingCallback<'_>,
        acc: &mut Accumulator,
    ) -> Result<bool, String> {
        if self.offline {
            return Ok(false);
        }
        if let Some(callback) = on_missing.as_mut() {
            match callback(source) {
                MissingSourceAction::Skip => return Ok(false),
                MissingSourceAction::Error => return Err(format!("Missing source: {source}")),
                MissingSourceAction::Install => {}
            }
        }
        match self.install_in_scope(source, scope) {
            Ok(()) => Ok(true),
            Err(error) => {
                acc.errors
                    .push(format!("Failed to install {source}: {error}"));
                Ok(false)
            }
        }
    }

    fn resolve_package_sources(
        &self,
        entries: &[PackageSourceEntry],
        acc: &mut Accumulator,
        on_missing: &mut MissingCallback<'_>,
    ) -> Result<(), String> {
        for entry in entries {
            let delta_base = self.find_autoload_delta_base(entry, entries);
            let (resolved_source, resolved_scope) = match &delta_base {
                Some(base) => (base.source.clone(), base.scope),
                None => (entry.source.clone(), entry.scope),
            };
            if resolved_scope == Scope::Project && !self.project_trusted {
                continue;
            }
            let mut metadata = PathMetadata {
                source: entry.source.clone(),
                scope: entry.scope.into(),
                origin: SourceOrigin::Package,
                base_dir: None,
                package_root: None,
            };
            let filter = entry.filter.as_ref();

            match parse_source(&resolved_source) {
                Source::Local { path } => {
                    let base = self.base_dir(resolved_scope);
                    let resolved = self.resolve_from(&path, &base);
                    self.resolve_local_package_source(&resolved, acc, filter, &mut metadata);
                }
                Source::Npm { name, version, .. } => {
                    let range = super::updates::npm_range_of(version.as_deref());
                    let mut installed = self
                        .npm_install_root(resolved_scope)
                        .join("node_modules")
                        .join(&name);
                    if !installed.exists() {
                        if let Some(legacy) = self.legacy_registry_root(&resolved_source) {
                            installed = legacy;
                        }
                    }
                    let needs_install = !installed.exists()
                        || !self.installed_npm_matches_range(&installed, range.as_deref());
                    if needs_install {
                        if !self.install_missing(
                            &resolved_source,
                            resolved_scope,
                            on_missing,
                            acc,
                        )? {
                            continue;
                        }
                        installed = self
                            .npm_install_root(resolved_scope)
                            .join("node_modules")
                            .join(&name);
                    }
                    metadata.base_dir = Some(installed.clone());
                    metadata.package_root = Some(installed.clone());
                    collect_package_resources(&installed, acc, filter, &metadata);
                }
                Source::Git {
                    repo,
                    host,
                    path,
                    reference,
                } => {
                    let Ok(mut installed) =
                        self.git_install_path(&host, &path, reference.as_deref(), resolved_scope)
                    else {
                        continue;
                    };
                    if !installed.exists() {
                        if let Some(legacy) = self.legacy_registry_root(&resolved_source) {
                            installed = legacy;
                        } else if !self.install_missing(
                            &resolved_source,
                            resolved_scope,
                            on_missing,
                            acc,
                        )? {
                            continue;
                        }
                    } else if resolved_scope == Scope::Temporary
                        && reference.is_none()
                        && !self.offline
                        && mark_refreshed(&installed)
                    {
                        // Keep the cached checkout if refreshing fails.
                        let _ = self.update_git(&repo, &host, &path, None, Scope::Temporary);
                    }
                    metadata.base_dir = Some(installed.clone());
                    metadata.package_root = Some(installed.clone());
                    collect_package_resources(&installed, acc, filter, &metadata);
                }
            }
        }
        Ok(())
    }

    /// Upstream `findAutoloadDeltaBase`: a project `autoload: false` entry
    /// resolves through the same package's user entry.
    fn find_autoload_delta_base(
        &self,
        entry: &PackageSourceEntry,
        all: &[PackageSourceEntry],
    ) -> Option<PackageSourceEntry> {
        let is_delta = entry.scope == Scope::Project
            && entry
                .filter
                .as_ref()
                .is_some_and(|filter| filter.autoload == Some(false));
        if !is_delta {
            return None;
        }
        let identity = self.identity(&entry.source, Some(Scope::Project));
        all.iter()
            .find(|candidate| {
                candidate.scope == Scope::User
                    && self.identity(&candidate.source, Some(Scope::User)) == identity
            })
            .cloned()
    }

    /// Upstream `resolveLocalExtensionSource`.
    fn resolve_local_package_source(
        &self,
        resolved: &Path,
        acc: &mut Accumulator,
        filter: Option<&PackageFilter>,
        metadata: &mut PathMetadata,
    ) {
        let Ok(meta) = std::fs::metadata(resolved) else {
            return;
        };
        if meta.is_file() {
            metadata.base_dir = resolved.parent().map(Path::to_path_buf);
            acc.extensions.add(resolved.to_path_buf(), metadata, true);
        } else if meta.is_dir() {
            metadata.base_dir = Some(resolved.to_path_buf());
            metadata.package_root = Some(resolved.to_path_buf());
            if !collect_package_resources(resolved, acc, filter, metadata) {
                acc.extensions.add(resolved.to_path_buf(), metadata, true);
            }
        }
    }

    /// Upstream `resolveLocalEntries`: a top-level `extensions` / `skills` /
    /// `prompts` / `themes` settings array.
    fn resolve_local_entries(
        &self,
        entries: &[String],
        resource_type: ResourceType,
        target: &mut Target,
        metadata: &PathMetadata,
        base_dir: &Path,
    ) {
        if entries.is_empty() {
            return;
        }
        let (plain, patterns) = split_patterns(entries);
        let resolved: Vec<PathBuf> = plain
            .iter()
            .map(|entry| self.resolve_from(entry, base_dir))
            .collect();
        let all_files = collect_files_from_paths(&resolved, resource_type);
        let enabled: HashSet<PathBuf> = apply_patterns(&all_files, &patterns, base_dir)
            .into_iter()
            .collect();
        for file in all_files {
            let is_enabled = enabled.contains(&file);
            target.add(file, metadata, is_enabled);
        }
    }

    /// Upstream `addAutoDiscoveredResources`: `~/.pi/agent/{extensions,
    /// skills,prompts,themes}`, the project's `.pi/...`, and `.agents/skills`
    /// directories, filtered by the top-level override patterns.
    fn add_auto_discovered_resources(
        &self,
        acc: &mut Accumulator,
        user_settings: &Map<String, Value>,
        project_settings: &Map<String, Value>,
        user_base: &Path,
        project_base: &Path,
    ) {
        let make_metadata = |scope: SourceScope, base: &Path| PathMetadata {
            source: "auto".to_string(),
            scope,
            origin: SourceOrigin::TopLevel,
            base_dir: Some(base.to_path_buf()),
            package_root: None,
        };
        let user_metadata = make_metadata(SourceScope::User, user_base);
        let project_metadata = make_metadata(SourceScope::Project, project_base);

        let overrides = |settings: &Map<String, Value>, resource_type: ResourceType| {
            string_array(settings, resource_type.key())
        };

        let add = |acc: &mut Accumulator,
                   resource_type: ResourceType,
                   found: Vec<PathBuf>,
                   metadata: &PathMetadata,
                   patterns: &[String],
                   base: &Path| {
            for path in found {
                let enabled = is_enabled_by_overrides(&path, patterns, base);
                acc.target(resource_type).add(path, metadata, enabled);
            }
        };

        let user_agents_skills = paths::home_dir().map(|home| home.join(".agents").join("skills"));
        let project_agents_dirs: Vec<PathBuf> = if self.project_trusted {
            collect_ancestor_agents_skill_dirs(&self.cwd)
                .into_iter()
                .filter(|dir| Some(dir) != user_agents_skills.as_ref())
                .collect()
        } else {
            Vec::new()
        };

        if self.project_trusted {
            add(
                acc,
                ResourceType::Extensions,
                dir_entries(&project_base.join("extensions"), ResourceType::Extensions),
                &project_metadata,
                &overrides(project_settings, ResourceType::Extensions),
                project_base,
            );
            add(
                acc,
                ResourceType::Skills,
                dir_entries(&project_base.join("skills"), ResourceType::Skills),
                &project_metadata,
                &overrides(project_settings, ResourceType::Skills),
                project_base,
            );
        }

        for agents_skills in &project_agents_dirs {
            let agents_base = agents_skills
                .parent()
                .unwrap_or(agents_skills)
                .to_path_buf();
            let metadata = PathMetadata {
                base_dir: Some(agents_base.clone()),
                ..project_metadata.clone()
            };
            add(
                acc,
                ResourceType::Skills,
                if agents_skills.exists() {
                    collect_skill_entries(agents_skills, SkillDiscoveryMode::Agents)
                } else {
                    Vec::new()
                },
                &metadata,
                &overrides(project_settings, ResourceType::Skills),
                &agents_base,
            );
        }

        if self.project_trusted {
            for resource_type in [ResourceType::Prompts, ResourceType::Themes] {
                add(
                    acc,
                    resource_type,
                    flat_entries(&project_base.join(resource_type.key()), resource_type),
                    &project_metadata,
                    &overrides(project_settings, resource_type),
                    project_base,
                );
            }
        }

        add(
            acc,
            ResourceType::Extensions,
            dir_entries(&user_base.join("extensions"), ResourceType::Extensions),
            &user_metadata,
            &overrides(user_settings, ResourceType::Extensions),
            user_base,
        );
        add(
            acc,
            ResourceType::Skills,
            dir_entries(&user_base.join("skills"), ResourceType::Skills),
            &user_metadata,
            &overrides(user_settings, ResourceType::Skills),
            user_base,
        );
        if let Some(agents_skills) = &user_agents_skills {
            let agents_base = agents_skills
                .parent()
                .unwrap_or(agents_skills)
                .to_path_buf();
            let metadata = PathMetadata {
                base_dir: Some(agents_base.clone()),
                ..user_metadata.clone()
            };
            add(
                acc,
                ResourceType::Skills,
                if agents_skills.exists() {
                    collect_skill_entries(agents_skills, SkillDiscoveryMode::Agents)
                } else {
                    Vec::new()
                },
                &metadata,
                &overrides(user_settings, ResourceType::Skills),
                &agents_base,
            );
        }
        for resource_type in [ResourceType::Prompts, ResourceType::Themes] {
            add(
                acc,
                resource_type,
                flat_entries(&user_base.join(resource_type.key()), resource_type),
                &user_metadata,
                &overrides(user_settings, resource_type),
                user_base,
            );
        }
    }
}

fn dir_entries(dir: &Path, resource_type: ResourceType) -> Vec<PathBuf> {
    if dir.is_dir() {
        collect_resource_files(dir, resource_type)
    } else {
        Vec::new()
    }
}

fn flat_entries(dir: &Path, resource_type: ResourceType) -> Vec<PathBuf> {
    if dir.is_dir() {
        collect_flat_entries(dir, resource_type)
    } else {
        Vec::new()
    }
}

/// Upstream `collectAncestorAgentsSkillDirs`: `.agents/skills` from `start`
/// up to the git repository root (or the filesystem root outside a repo).
fn collect_ancestor_agents_skill_dirs(start: &Path) -> Vec<PathBuf> {
    let start = paths::absolute(start);
    let git_root = start
        .ancestors()
        .find(|dir| dir.join(".git").exists())
        .map(Path::to_path_buf);
    let mut dirs = Vec::new();
    for dir in start.ancestors() {
        dirs.push(dir.join(".agents").join("skills"));
        if git_root.as_deref() == Some(dir) {
            break;
        }
    }
    dirs
}

/// Upstream `collectPackageResources`. Returns whether the root contributed
/// anything declarative (a filter, a manifest or a convention directory); a
/// local directory that does not is itself treated as an extension.
fn collect_package_resources(
    package_root: &Path,
    acc: &mut Accumulator,
    filter: Option<&PackageFilter>,
    metadata: &PathMetadata,
) -> bool {
    if let Some(filter) = filter {
        for resource_type in ResourceType::ALL {
            let patterns = filter.patterns(resource_type);
            if filter.autoload == Some(false) {
                apply_package_delta_filter(
                    package_root,
                    patterns.map(Vec::as_slice).unwrap_or(&[]),
                    resource_type,
                    acc.target(resource_type),
                    metadata,
                );
            } else if let Some(patterns) = patterns {
                apply_package_filter(
                    package_root,
                    patterns,
                    resource_type,
                    acc.target(resource_type),
                    metadata,
                );
            } else {
                collect_default_resources(
                    package_root,
                    resource_type,
                    acc.target(resource_type),
                    metadata,
                );
            }
        }
        return true;
    }

    if let Some(manifest) = read_pi_manifest(&package_root.join("package.json")) {
        for resource_type in ResourceType::ALL {
            add_manifest_entries(
                manifest.entries(resource_type).map(Vec::as_slice),
                package_root,
                resource_type,
                acc.target(resource_type),
                metadata,
            );
        }
        return true;
    }

    let mut has_any_dir = false;
    for resource_type in ResourceType::ALL {
        let dir = package_root.join(resource_type.key());
        if dir.exists() {
            for file in collect_resource_files(&dir, resource_type) {
                acc.target(resource_type).add(file, metadata, true);
            }
            has_any_dir = true;
        }
    }
    has_any_dir
}

/// Upstream `collectDefaultResources`: a filter that says nothing about this
/// type leaves the package's own manifest / convention in force.
fn collect_default_resources(
    package_root: &Path,
    resource_type: ResourceType,
    target: &mut Target,
    metadata: &PathMetadata,
) {
    let manifest = read_pi_manifest(&package_root.join("package.json"));
    if let Some(entries) = manifest.as_ref().and_then(|m| m.entries(resource_type)) {
        add_manifest_entries(Some(entries), package_root, resource_type, target, metadata);
        return;
    }
    let dir = package_root.join(resource_type.key());
    if dir.exists() {
        for file in collect_resource_files(&dir, resource_type) {
            target.add(file, metadata, true);
        }
    }
}

/// Upstream `applyPackageFilter`: the user's patterns over the package's own
/// file set. An empty array disables the type entirely.
fn apply_package_filter(
    package_root: &Path,
    user_patterns: &[String],
    resource_type: ResourceType,
    target: &mut Target,
    metadata: &PathMetadata,
) {
    let all_files = collect_manifest_files(package_root, resource_type);
    if user_patterns.is_empty() {
        for file in all_files {
            target.add(file, metadata, false);
        }
        return;
    }
    let enabled: HashSet<PathBuf> = apply_patterns(&all_files, user_patterns, package_root)
        .into_iter()
        .collect();
    for file in all_files {
        let is_enabled = enabled.contains(&file);
        target.add(file, metadata, is_enabled);
    }
}

/// Upstream `applyPackageDeltaFilter`: only the paths an `autoload: false`
/// entry names get a verdict; everything else is left to the base entry.
fn apply_package_delta_filter(
    package_root: &Path,
    user_patterns: &[String],
    resource_type: ResourceType,
    target: &mut Target,
    metadata: &PathMetadata,
) {
    if user_patterns.is_empty() {
        return;
    }
    let all_files = collect_manifest_files(package_root, resource_type);
    let verdicts = apply_autoload_disabled_patterns(&all_files, user_patterns, package_root);
    for file in all_files {
        if let Some(enabled) = verdicts.get(&file) {
            target.add(file, metadata, *enabled);
        }
    }
}

/// Upstream `collectManifestFiles`: the package's files for a type after the
/// manifest's own `!` / `+` / `-` entries, or the convention directory.
fn collect_manifest_files(package_root: &Path, resource_type: ResourceType) -> Vec<PathBuf> {
    let manifest: Option<PiManifest> = read_pi_manifest(&package_root.join("package.json"));
    if let Some(entries) = manifest
        .as_ref()
        .and_then(|manifest| manifest.entries(resource_type))
        .filter(|entries| !entries.is_empty())
    {
        let all_files = collect_files_from_manifest_entries(entries, package_root, resource_type);
        let manifest_patterns: Vec<String> = entries
            .iter()
            .filter(|entry| is_override_pattern(entry))
            .cloned()
            .collect();
        return if manifest_patterns.is_empty() {
            all_files
        } else {
            apply_patterns(&all_files, &manifest_patterns, package_root)
        };
    }

    let convention = package_root.join(resource_type.key());
    if !convention.exists() {
        return Vec::new();
    }
    collect_resource_files(&convention, resource_type)
}

/// Upstream `addManifestEntries`.
fn add_manifest_entries(
    entries: Option<&[String]>,
    root: &Path,
    resource_type: ResourceType,
    target: &mut Target,
    metadata: &PathMetadata,
) {
    let Some(entries) = entries else {
        return;
    };
    let all_files = collect_files_from_manifest_entries(entries, root, resource_type);
    let patterns = override_patterns(entries);
    let enabled: HashSet<PathBuf> = apply_patterns(&all_files, &patterns, root)
        .into_iter()
        .collect();
    for file in all_files {
        if enabled.contains(&file) {
            target.add(file, metadata, true);
        }
    }
}

/// Upstream `collectFilesFromManifestEntries`: plain entries are paths under
/// the root, glob entries expand against it, `!` / `+` / `-` entries are
/// patterns and name no files.
fn collect_files_from_manifest_entries(
    entries: &[String],
    root: &Path,
    resource_type: ResourceType,
) -> Vec<PathBuf> {
    let resolved: Vec<PathBuf> = entries
        .iter()
        .filter(|entry| !is_override_pattern(entry))
        .flat_map(|entry| {
            if has_glob_pattern(entry) {
                expand_package_glob(entry, root)
            } else {
                vec![resolve_under(root, entry)]
            }
        })
        .collect();
    collect_files_from_paths(&resolved, resource_type)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn write(root: &Path, relative: &str, content: &str) {
        let path = root.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn temp(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("pi-resolver-{label}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn names(resources: &[ResolvedResource], enabled: bool) -> Vec<String> {
        let mut out: Vec<String> = resources
            .iter()
            .filter(|resource| resource.enabled == enabled)
            .map(|resource| {
                resource
                    .path
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        out.sort();
        out
    }

    #[test]
    fn manifest_globs_negations_and_convention_dirs() {
        let root = temp("manifest");
        write(
            &root,
            "package.json",
            r#"{"pi":{"skills":["./skills/*","!skills/old"],"prompts":["prompts"]}}"#,
        );
        write(
            &root,
            "skills/a/SKILL.md",
            "---\nname: a\ndescription: A.\n---\n",
        );
        write(
            &root,
            "skills/old/SKILL.md",
            "---\nname: old\ndescription: Old.\n---\n",
        );
        write(&root, "prompts/hello.md", "hi");
        write(&root, "themes/dark.json", "{}");

        let mut acc = Accumulator::default();
        let metadata = PathMetadata::top_level("npm:x", SourceScope::User);
        assert!(collect_package_resources(&root, &mut acc, None, &metadata));
        let resolved = acc.into_resolved();
        assert_eq!(names(&resolved.skills, true), vec!["SKILL.md"]);
        assert_eq!(resolved.skills.len(), 1, "negated skill must be dropped");
        assert!(resolved.skills[0]
            .path
            .to_string_lossy()
            .contains("/skills/a/"));
        assert_eq!(names(&resolved.prompts, true), vec!["hello.md"]);
        // A manifest without `themes` contributes no themes (the manifest
        // replaces the convention directory).
        assert!(resolved.themes.is_empty());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn convention_directories_load_without_a_manifest() {
        let root = temp("convention");
        write(&root, "package.json", r#"{"name":"x"}"#);
        write(&root, "prompts/p.md", "x");
        write(&root, "themes/t.json", "{}");
        write(
            &root,
            "skills/s/SKILL.md",
            "---\nname: s\ndescription: S.\n---\n",
        );
        let mut acc = Accumulator::default();
        let metadata = PathMetadata::top_level("npm:x", SourceScope::User);
        collect_package_resources(&root, &mut acc, None, &metadata);
        let resolved = acc.into_resolved();
        assert_eq!(names(&resolved.prompts, true), vec!["p.md"]);
        assert_eq!(names(&resolved.themes, true), vec!["t.json"]);
        assert_eq!(resolved.skills.len(), 1);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn package_filters_disable_and_force_resources() {
        let root = temp("filter");
        write(&root, "prompts/a.md", "a");
        write(&root, "prompts/b.md", "b");
        write(&root, "themes/t.json", "{}");
        let filter = PackageFilter {
            prompts: Some(vec!["!b.md".to_string()]),
            themes: Some(Vec::new()),
            ..Default::default()
        };
        let mut acc = Accumulator::default();
        let metadata = PathMetadata::top_level("npm:x", SourceScope::Project);
        collect_package_resources(&root, &mut acc, Some(&filter), &metadata);
        let resolved = acc.into_resolved();
        assert_eq!(names(&resolved.prompts, true), vec!["a.md"]);
        assert_eq!(names(&resolved.prompts, false), vec!["b.md"]);
        assert_eq!(names(&resolved.themes, false), vec!["t.json"]);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn npm_ranges_parse_for_installed_version_checks() {
        assert!(super::super::npm_version::NpmRange::parse("^1.2.0").is_some());
    }
}
