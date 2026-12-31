//! The interactive `pi config` resource selector (upstream
//! `cli/config-selector.ts` + `components/config-selector.ts`).
//!
//! Resources (extensions, skills, prompts, themes) are grouped by origin: a
//! package, the auto-discovery directory, or entries listed in
//! `settings.json`. Space toggles the highlighted resource and the change is
//! written to settings immediately, using the same `+path` / `-path` override
//! entries upstream writes.
//!
//! Two layers live here: a terminal-independent model (resolution and
//! toggling, unit-testable) and a small raw-mode driver that renders lines
//! and reads keys through `pi_tui` key matching.

use std::io::Write;
use std::path::{Path, PathBuf};

use crossterm::{cursor, execute, queue, style, terminal};
use globset::GlobBuilder;
use pi_tui::input::{InputEvent, KeyCode};
use pi_tui::utils::util::{truncate_to_width, visible_width};
use serde_json::{Map, Value};

use crate::config::{self, ConfigSources};
use crate::packages::manager::{entry_source, PackageManager, Scope};

/// The resource kinds a selector row can be.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ResourceType {
    /// `extensions`
    Extensions,
    /// `skills`
    Skills,
    /// `prompts`
    Prompts,
    /// `themes`
    Themes,
}

impl ResourceType {
    /// Display order.
    pub const ALL: [ResourceType; 4] = [
        ResourceType::Extensions,
        ResourceType::Skills,
        ResourceType::Prompts,
        ResourceType::Themes,
    ];

    /// The settings key (and auto-discovery directory name).
    pub fn key(self) -> &'static str {
        match self {
            Self::Extensions => "extensions",
            Self::Skills => "skills",
            Self::Prompts => "prompts",
            Self::Themes => "themes",
        }
    }

    /// The section title.
    pub fn label(self) -> &'static str {
        match self {
            Self::Extensions => "Extensions",
            Self::Skills => "Skills",
            Self::Prompts => "Prompts",
            Self::Themes => "Themes",
        }
    }
}

/// Which settings file a toggle writes to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WriteScope {
    /// `~/.pi/agent/settings.json`
    Global,
    /// `<cwd>/.pi/settings.json`
    Project,
}

/// One toggleable resource.
#[derive(Debug, Clone)]
pub struct ResourceItem {
    /// Absolute path of the resource file.
    pub path: PathBuf,
    /// Its kind.
    pub resource_type: ResourceType,
    /// Whether it is currently enabled.
    pub enabled: bool,
    /// The settings layer it comes from.
    pub scope: WriteScope,
    /// Directory override patterns are relative to.
    pub base_dir: PathBuf,
    /// Short row label.
    pub display: String,
}

/// A set of resources that share an origin.
#[derive(Debug, Clone)]
pub struct ResourceGroup {
    /// Header text.
    pub label: String,
    /// The settings layer it comes from.
    pub scope: WriteScope,
    /// The `packages[]` source for a package group, `None` for top-level.
    pub package_source: Option<String>,
    /// Rows, sorted by type then name.
    pub items: Vec<ResourceItem>,
}

/// Where the selector reads and writes.
#[derive(Debug, Clone)]
pub struct SelectorContext {
    /// Working directory.
    pub cwd: PathBuf,
    /// Agent directory (`~/.pi/agent`).
    pub agent_dir: PathBuf,
    /// Whether project settings may be read and written.
    pub project_trusted: bool,
}

impl SelectorContext {
    fn base_dir(&self, scope: WriteScope) -> PathBuf {
        match scope {
            WriteScope::Global => self.agent_dir.clone(),
            WriteScope::Project => self.cwd.join(crate::paths::CONFIG_DIR_NAME),
        }
    }

    fn sources(&self) -> ConfigSources {
        ConfigSources::discover_with_trust(&self.cwd, self.project_trusted)
    }

    fn read_settings(&self, scope: WriteScope) -> Map<String, Value> {
        let path = self.base_dir(scope).join(config::SETTINGS_FILE_NAME);
        crate::settings::read_settings_layer(&path)
            .ok()
            .flatten()
            .unwrap_or_default()
    }

    fn save(&self, scope: WriteScope, key: &str, value: Value) -> Result<(), String> {
        let sources = self.sources();
        let result = match scope {
            WriteScope::Global => config::save_user_setting(&sources, key, value),
            WriteScope::Project => config::save_project_setting(&sources, key, value),
        };
        result.map(|_| ()).map_err(|err| format!("{err:#}"))
    }
}

// ---------------------------------------------------------------------------
// Patterns
// ---------------------------------------------------------------------------

fn is_override(entry: &str) -> bool {
    entry.starts_with(['!', '+', '-'])
}

fn strip_marker(entry: &str) -> &str {
    if is_override(entry) {
        &entry[1..]
    } else {
        entry
    }
}

fn has_glob(entry: &str) -> bool {
    entry.contains('*') || entry.contains('?')
}

fn posix(text: &str) -> String {
    text.replace('\\', "/")
}

fn normalize_pattern(pattern: &str) -> String {
    posix(pattern.strip_prefix("./").unwrap_or(pattern))
}

/// `target` relative to `base` (`..` segments when needed), matching
/// `path.relative`.
fn relative(base: &Path, target: &Path) -> String {
    let base_parts: Vec<_> = base.components().collect();
    let target_parts: Vec<_> = target.components().collect();
    let common = base_parts
        .iter()
        .zip(target_parts.iter())
        .take_while(|(a, b)| a == b)
        .count();
    if common == 0 {
        return target.display().to_string();
    }
    let mut out = PathBuf::new();
    for _ in common..base_parts.len() {
        out.push("..");
    }
    for part in &target_parts[common..] {
        out.push(part.as_os_str());
    }
    out.display().to_string()
}

fn glob_match(pattern: &str, text: &str) -> bool {
    GlobBuilder::new(pattern)
        .literal_separator(true)
        .build()
        .map(|glob| glob.compile_matcher().is_match(text))
        .unwrap_or(false)
}

/// The strings a pattern is tested against: path relative to `base`, file
/// name, absolute path, and for `SKILL.md` also its folder.
fn candidates(path: &Path, base: &Path) -> Vec<String> {
    let mut out = vec![
        posix(&relative(base, path)),
        path.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        posix(&path.display().to_string()),
    ];
    if path.file_name().is_some_and(|n| n == "SKILL.md") {
        if let Some(parent) = path.parent() {
            out.push(posix(&relative(base, parent)));
            out.push(
                parent
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default(),
            );
            out.push(posix(&parent.display().to_string()));
        }
    }
    out
}

fn matches_any_pattern(path: &Path, patterns: &[&str], base: &Path) -> bool {
    let cands = candidates(path, base);
    patterns.iter().any(|pattern| {
        let pattern = normalize_pattern(pattern);
        cands.iter().any(|cand| glob_match(&pattern, cand))
    })
}

fn matches_any_exact(path: &Path, patterns: &[&str], base: &Path) -> bool {
    let cands = candidates(path, base);
    let is_skill = path.file_name().is_some_and(|n| n == "SKILL.md");
    // Exact entries compare against the relative path, absolute path and
    // (for skills) the skill folder; never the bare file name.
    let exact: Vec<&String> = if is_skill {
        vec![&cands[0], &cands[2], &cands[3], &cands[5]]
    } else {
        vec![&cands[0], &cands[2]]
    };
    patterns.iter().any(|pattern| {
        exact
            .iter()
            .any(|cand| **cand == normalize_pattern(pattern))
    })
}

/// Upstream `isEnabledByOverrides` (top-level resources).
fn enabled_by_overrides(path: &Path, entries: &[String], base: &Path) -> bool {
    let collect = |marker: char| -> Vec<&str> {
        entries
            .iter()
            .filter(|e| e.starts_with(marker))
            .map(|e| &e[1..])
            .collect()
    };
    let (excludes, includes, force_excludes) = (collect('!'), collect('+'), collect('-'));
    let mut enabled = true;
    if !excludes.is_empty() && matches_any_pattern(path, &excludes, base) {
        enabled = false;
    }
    if !includes.is_empty() && matches_any_exact(path, &includes, base) {
        enabled = true;
    }
    if !force_excludes.is_empty() && matches_any_exact(path, &force_excludes, base) {
        enabled = false;
    }
    enabled
}

/// Upstream `applyPatterns` (package filters): plain entries include,
/// `!` excludes, `+` force-includes, `-` force-excludes.
fn enabled_by_filter(path: &Path, entries: &[String], base: &Path) -> bool {
    let plain: Vec<&str> = entries
        .iter()
        .filter(|e| !is_override(e))
        .map(String::as_str)
        .collect();
    let part = |marker: char| -> Vec<&str> {
        entries
            .iter()
            .filter(|e| e.starts_with(marker))
            .map(|e| &e[1..])
            .collect()
    };
    let (excludes, includes, force_excludes) = (part('!'), part('+'), part('-'));
    let mut enabled = plain.is_empty() || matches_any_pattern(path, &plain, base);
    if enabled && !excludes.is_empty() && matches_any_pattern(path, &excludes, base) {
        enabled = false;
    }
    if !enabled && !includes.is_empty() && matches_any_exact(path, &includes, base) {
        enabled = true;
    }
    if enabled && !force_excludes.is_empty() && matches_any_exact(path, &force_excludes, base) {
        enabled = false;
    }
    enabled
}

// ---------------------------------------------------------------------------
// Discovery
// ---------------------------------------------------------------------------

fn sorted_children(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| !n.starts_with('.') && n != "node_modules")
        })
        .collect();
    out.sort();
    out
}

fn has_extension(path: &Path, exts: &[&str]) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| exts.contains(&e))
}

fn pi_manifest(dir: &Path) -> Option<Map<String, Value>> {
    let text = std::fs::read_to_string(dir.join("package.json")).ok()?;
    let value: Value = serde_json::from_str(&text).ok()?;
    value.get("pi")?.as_object().cloned()
}

fn manifest_paths(manifest: &Map<String, Value>, key: &str) -> Vec<String> {
    match manifest.get(key) {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect(),
        _ => Vec::new(),
    }
}

fn extension_entries(dir: &Path) -> Option<Vec<PathBuf>> {
    if let Some(manifest) = pi_manifest(dir) {
        let entries: Vec<PathBuf> = manifest_paths(&manifest, "extensions")
            .iter()
            .map(|p| dir.join(p))
            .filter(|p| p.exists())
            .collect();
        if !entries.is_empty() {
            return Some(entries);
        }
    }
    ["index.ts", "index.js"]
        .iter()
        .map(|name| dir.join(name))
        .find(|p| p.exists())
        .map(|p| vec![p])
}

fn collect_extensions(dir: &Path) -> Vec<PathBuf> {
    if let Some(entries) = extension_entries(dir) {
        return entries;
    }
    let mut out = Vec::new();
    for child in sorted_children(dir) {
        if child.is_file() && has_extension(&child, &["ts", "js"]) {
            out.push(child);
        } else if child.is_dir() {
            out.extend(extension_entries(&child).unwrap_or_default());
        }
    }
    out
}

fn collect_skills(dir: &Path, root: bool) -> Vec<PathBuf> {
    let skill_file = dir.join("SKILL.md");
    if skill_file.is_file() {
        return vec![skill_file];
    }
    let mut out = Vec::new();
    for child in sorted_children(dir) {
        if child.is_dir() {
            out.extend(collect_skills(&child, false));
        } else if root && child.is_file() && has_extension(&child, &["md"]) {
            out.push(child);
        }
    }
    out
}

fn collect_files(dir: &Path, exts: &[&str], deep: bool) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for child in sorted_children(dir) {
        if child.is_file() && has_extension(&child, exts) {
            out.push(child);
        } else if deep && child.is_dir() {
            out.extend(collect_files(&child, exts, true));
        }
    }
    out
}

fn collect_dir(dir: &Path, ty: ResourceType, deep: bool) -> Vec<PathBuf> {
    match ty {
        ResourceType::Extensions => collect_extensions(dir),
        ResourceType::Skills => collect_skills(dir, true),
        ResourceType::Prompts => collect_files(dir, &["md"], deep),
        ResourceType::Themes => collect_files(dir, &["json"], deep),
    }
}

fn collect_any(path: &Path, ty: ResourceType, deep: bool) -> Vec<PathBuf> {
    if path.is_file() {
        vec![path.to_path_buf()]
    } else if path.is_dir() {
        collect_dir(path, ty, deep)
    } else {
        Vec::new()
    }
}

fn display_name(path: &Path, ty: ResourceType) -> String {
    let file = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let parent = path
        .parent()
        .and_then(Path::file_name)
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    match ty {
        ResourceType::Extensions if parent != "extensions" => format!("{parent}/{file}"),
        ResourceType::Skills if file == "SKILL.md" => parent,
        _ => file,
    }
}

fn format_dir(dir: &Path) -> String {
    let text = dir.display().to_string();
    let text = match dirs_home() {
        Some(home) if text.starts_with(&home) => format!("~{}", &text[home.len()..]),
        _ => text,
    };
    if text.ends_with('/') {
        text
    } else {
        format!("{text}/")
    }
}

fn dirs_home() -> Option<String> {
    std::env::var("HOME").ok().filter(|h| !h.is_empty())
}

fn string_array(settings: &Map<String, Value>, key: &str) -> Vec<String> {
    match settings.get(key) {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect(),
        _ => Vec::new(),
    }
}

fn push_items(
    group: &mut ResourceGroup,
    paths: Vec<PathBuf>,
    ty: ResourceType,
    base: &Path,
    enabled: &dyn Fn(&Path) -> bool,
) {
    for path in paths {
        if group
            .items
            .iter()
            .any(|i| i.path == path && i.resource_type == ty)
        {
            continue;
        }
        group.items.push(ResourceItem {
            display: display_name(&path, ty),
            enabled: enabled(&path),
            resource_type: ty,
            scope: group.scope,
            base_dir: base.to_path_buf(),
            path,
        });
    }
}

fn sort_items(group: &mut ResourceGroup) {
    group.items.sort_by(|a, b| {
        let order = |t: ResourceType| ResourceType::ALL.iter().position(|x| *x == t);
        order(a.resource_type)
            .cmp(&order(b.resource_type))
            .then_with(|| a.display.cmp(&b.display))
    });
}

/// Every resource for one settings layer, grouped: packages first, then the
/// settings-listed and auto-discovered top-level groups.
pub fn resolve_groups(ctx: &SelectorContext, scope: WriteScope) -> Vec<ResourceGroup> {
    if scope == WriteScope::Project && !ctx.project_trusted {
        return Vec::new();
    }
    let settings = ctx.read_settings(scope);
    let base = ctx.base_dir(scope);
    let scope_name = if scope == WriteScope::Global {
        "user"
    } else {
        "project"
    };
    let mut groups = Vec::new();

    // Packages.
    let manager = PackageManager::new(ctx.cwd.clone(), ctx.agent_dir.clone(), ctx.project_trusted);
    let pkg_scope = if scope == WriteScope::Global {
        Scope::User
    } else {
        Scope::Project
    };
    if let Some(Value::Array(entries)) = settings.get("packages") {
        for entry in entries {
            let Some(source) = entry_source(entry) else {
                continue;
            };
            let Some(root) = manager.installed_path(&source, pkg_scope) else {
                continue;
            };
            let autoload = entry
                .get("autoload")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let manifest = pi_manifest(&root);
            let mut group = ResourceGroup {
                label: format!("{source} ({scope_name})"),
                scope,
                package_source: Some(source.clone()),
                items: Vec::new(),
            };
            for ty in ResourceType::ALL {
                let declared = manifest
                    .as_ref()
                    .map(|m| manifest_paths(m, ty.key()))
                    .unwrap_or_default();
                let mut paths = Vec::new();
                if declared.is_empty() {
                    paths.extend(collect_dir(&root.join(ty.key()), ty, true));
                } else {
                    for declared_path in declared.iter().filter(|p| !has_glob(p)) {
                        paths.extend(collect_any(&root.join(declared_path), ty, true));
                    }
                }
                let filter: Option<Vec<String>> = entry
                    .get(ty.key())
                    .and_then(Value::as_array)
                    .map(|_| string_array(entry.as_object().unwrap_or(&Map::new()), ty.key()));
                let is_enabled = |path: &Path| match (&filter, autoload) {
                    (Some(f), true) => enabled_by_filter(path, f, &root),
                    (Some(f), false) => {
                        let includes: Vec<&str> = f
                            .iter()
                            .filter(|e| e.starts_with('+'))
                            .map(|e| &e[1..])
                            .collect();
                        matches_any_exact(path, &includes, &root)
                    }
                    (None, true) => true,
                    (None, false) => false,
                };
                push_items(&mut group, paths, ty, &root, &is_enabled);
            }
            if !group.items.is_empty() {
                sort_items(&mut group);
                groups.push(group);
            }
        }
    }

    // Top-level: entries listed in settings, then the auto-discovery dir.
    let mut listed = ResourceGroup {
        label: if scope == WriteScope::Global {
            "User settings".into()
        } else {
            "Project settings".into()
        },
        scope,
        package_source: None,
        items: Vec::new(),
    };
    let mut auto = ResourceGroup {
        label: format!(
            "{} ({})",
            if scope == WriteScope::Global {
                "User"
            } else {
                "Project"
            },
            format_dir(&base)
        ),
        scope,
        package_source: None,
        items: Vec::new(),
    };
    for ty in ResourceType::ALL {
        let entries = string_array(&settings, ty.key());
        let is_enabled = |path: &Path| enabled_by_overrides(path, &entries, &base);
        let mut explicit = Vec::new();
        for entry in entries.iter().filter(|e| !is_override(e) && !has_glob(e)) {
            let resolved = crate::paths::expand_tilde(Path::new(entry), &base);
            let resolved = if resolved.is_absolute() {
                resolved
            } else {
                base.join(resolved)
            };
            explicit.extend(collect_any(
                &crate::paths::normalize_lexically(&resolved),
                ty,
                true,
            ));
        }
        push_items(&mut listed, explicit, ty, &base, &is_enabled);
        let discovered = collect_dir(&base.join(ty.key()), ty, false);
        push_items(&mut auto, discovered, ty, &base, &is_enabled);
    }
    for mut group in [listed, auto] {
        if !group.items.is_empty() {
            sort_items(&mut group);
            groups.push(group);
        }
    }
    groups
}

// ---------------------------------------------------------------------------
// Toggling
// ---------------------------------------------------------------------------

fn with_marker(current: &[String], pattern: &str, enabled: bool) -> Vec<String> {
    let mut updated: Vec<String> = current
        .iter()
        .filter(|entry| strip_marker(entry) != pattern)
        .cloned()
        .collect();
    updated.push(format!("{}{pattern}", if enabled { '+' } else { '-' }));
    updated
}

/// Persist the new enabled state of `item`, writing the same override entry
/// upstream's selector writes (`+rel/path` or `-rel/path`).
pub fn set_item_enabled(
    ctx: &SelectorContext,
    group: &ResourceGroup,
    item: &ResourceItem,
    enabled: bool,
) -> Result<(), String> {
    let settings = ctx.read_settings(item.scope);
    let pattern = relative(&item.base_dir, &item.path);
    let Some(source) = &group.package_source else {
        let key = item.resource_type.key();
        let updated = with_marker(&string_array(&settings, key), &pattern, enabled);
        return ctx.save(
            item.scope,
            key,
            Value::Array(updated.into_iter().map(Value::String).collect()),
        );
    };

    let mut packages = match settings.get("packages") {
        Some(Value::Array(entries)) => entries.clone(),
        _ => Vec::new(),
    };
    let Some(index) = packages
        .iter()
        .position(|e| entry_source(e).as_deref() == Some(source.as_str()))
    else {
        return Err(format!("package {source} is not in settings"));
    };
    let mut object = match &packages[index] {
        Value::Object(map) => map.clone(),
        _ => {
            let mut map = Map::new();
            map.insert("source".into(), Value::String(source.clone()));
            map
        }
    };
    let key = item.resource_type.key();
    let updated = with_marker(&string_array(&object, key), &pattern, enabled);
    object.insert(
        key.into(),
        Value::Array(updated.into_iter().map(Value::String).collect()),
    );
    packages[index] = Value::Object(object);
    ctx.save(item.scope, "packages", Value::Array(packages))
}

// ---------------------------------------------------------------------------
// UI
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum Row {
    Group(usize),
    Sub(ResourceType),
    Item(usize, usize),
}

struct State {
    ctx: SelectorContext,
    scope: WriteScope,
    project_available: bool,
    global: Vec<ResourceGroup>,
    project: Vec<ResourceGroup>,
    selected: usize,
    query: String,
    status: Option<String>,
    height: usize,
}

impl State {
    fn groups(&self) -> Vec<(&ResourceGroup, bool)> {
        match self.scope {
            WriteScope::Global => self.global.iter().map(|g| (g, false)).collect(),
            WriteScope::Project => self
                .project
                .iter()
                .map(|g| (g, false))
                .chain(self.global.iter().map(|g| (g, true)))
                .collect(),
        }
    }

    fn rows(&self) -> Vec<Row> {
        let query = self.query.trim().to_lowercase();
        let mut rows = Vec::new();
        for (gi, (group, _)) in self.groups().into_iter().enumerate() {
            let mut group_rows = Vec::new();
            let mut last: Option<ResourceType> = None;
            for (ii, item) in group.items.iter().enumerate() {
                if !query.is_empty()
                    && !item.display.to_lowercase().contains(&query)
                    && !item.resource_type.key().contains(&query)
                    && !item
                        .path
                        .display()
                        .to_string()
                        .to_lowercase()
                        .contains(&query)
                {
                    continue;
                }
                if last != Some(item.resource_type) {
                    group_rows.push(Row::Sub(item.resource_type));
                    last = Some(item.resource_type);
                }
                group_rows.push(Row::Item(gi, ii));
            }
            if !group_rows.is_empty() {
                rows.push(Row::Group(gi));
                rows.extend(group_rows);
            }
        }
        rows
    }

    fn first_item(rows: &[Row]) -> usize {
        rows.iter()
            .position(|r| matches!(r, Row::Item(..)))
            .unwrap_or(0)
    }

    fn step(&mut self, rows: &[Row], delta: isize) {
        let mut idx = self.selected as isize + delta;
        while idx >= 0 && (idx as usize) < rows.len() {
            if matches!(rows[idx as usize], Row::Item(..)) {
                self.selected = idx as usize;
                return;
            }
            idx += delta.signum();
        }
    }

    fn toggle(&mut self, rows: &[Row]) {
        let Some(Row::Item(gi, ii)) = rows.get(self.selected).copied() else {
            return;
        };
        let (group, inherited) = {
            let groups = self.groups();
            let (group, inherited) = groups[gi];
            (group.clone(), inherited)
        };
        if inherited {
            self.status =
                Some("Inherited global resource: switch to global mode to change it".into());
            return;
        }
        let item = group.items[ii].clone();
        let enabled = !item.enabled;
        match set_item_enabled(&self.ctx, &group, &item, enabled) {
            Ok(()) => {
                let list = if item.scope == WriteScope::Global {
                    &mut self.global
                } else {
                    &mut self.project
                };
                // Locate by identity: group label + item path.
                if let Some(g) = list.iter_mut().find(|g| g.label == group.label) {
                    if let Some(i) = g
                        .items
                        .iter_mut()
                        .find(|i| i.path == item.path && i.resource_type == item.resource_type)
                    {
                        i.enabled = enabled;
                    }
                }
                self.status = None;
            }
            Err(err) => self.status = Some(format!("Failed to save: {err}")),
        }
    }

    fn switch_scope(&mut self) {
        self.scope = match self.scope {
            WriteScope::Global => WriteScope::Project,
            WriteScope::Project => WriteScope::Global,
        };
        self.query.clear();
        self.status = None;
        let rows = self.rows();
        self.selected = Self::first_item(&rows);
    }
}

const BOLD: &str = "\x1b[1m";
const DIM: &str = "\x1b[2m";
const GREEN: &str = "\x1b[32m";
const CYAN: &str = "\x1b[36m";
const YELLOW: &str = "\x1b[33m";
const RESET: &str = "\x1b[0m";

fn fit(line: &str, width: usize) -> String {
    if visible_width(line) <= width {
        line.to_string()
    } else {
        format!("{}{RESET}", truncate_to_width(line, width))
    }
}

fn render(state: &State, rows: &[Row], width: usize) -> Vec<String> {
    let project = state.scope == WriteScope::Project;
    let title = if project {
        "Project Local Resources"
    } else {
        "Global Resources"
    };
    let mut hint = String::new();
    if state.project_available {
        hint.push_str("tab switch mode · ");
    }
    hint.push_str(if project {
        "space toggle · esc close"
    } else {
        "space toggle · esc close"
    });
    let scope_hint = if project {
        format!(
            "{}/settings.json · inherited global resources are dimmed",
            crate::paths::CONFIG_DIR_NAME
        )
    } else {
        "~/.pi/agent/settings.json".to_string()
    };
    let mut lines = vec![
        String::new(),
        format!("{BOLD}{title}{RESET}  {DIM}{hint}{RESET}"),
        format!("{DIM}{scope_hint}{RESET}"),
        String::new(),
        format!("{DIM}search:{RESET} {}", state.query),
        String::new(),
    ];
    let chrome = lines.len() + 3;
    let max_visible = state.height.saturating_sub(chrome).max(5);

    if rows.is_empty() {
        lines.push(format!("{DIM}  No resources found{RESET}"));
    } else {
        let start = state
            .selected
            .saturating_sub(max_visible / 2)
            .min(rows.len().saturating_sub(max_visible));
        let end = (start + max_visible).min(rows.len());
        let groups = state.groups();
        for (index, row) in rows.iter().enumerate().take(end).skip(start) {
            match *row {
                Row::Group(gi) => {
                    let (group, inherited) = groups[gi];
                    let suffix = if inherited {
                        " · inherited global"
                    } else {
                        ""
                    };
                    let color = if inherited { DIM } else { CYAN };
                    lines.push(format!("  {color}{BOLD}{}{suffix}{RESET}", group.label));
                }
                Row::Sub(ty) => lines.push(format!("    {DIM}{}{RESET}", ty.label())),
                Row::Item(gi, ii) => {
                    let (group, inherited) = groups[gi];
                    let item = &group.items[ii];
                    let cursor = if index == state.selected { "> " } else { "  " };
                    let check = if item.enabled {
                        format!("{GREEN}[x]{RESET}")
                    } else {
                        format!("{DIM}[ ]{RESET}")
                    };
                    let name = if inherited {
                        format!("{DIM}{}{RESET}", item.display)
                    } else if index == state.selected {
                        format!("{BOLD}{}{RESET}", item.display)
                    } else {
                        item.display.clone()
                    };
                    lines.push(format!("{cursor}    {check} {name}"));
                }
            }
        }
        if start > 0 || end < rows.len() {
            let total = rows.iter().filter(|r| matches!(r, Row::Item(..))).count();
            let current = rows[..state.selected.min(rows.len())]
                .iter()
                .filter(|r| matches!(r, Row::Item(..)))
                .count()
                + 1;
            lines.push(format!("{DIM}  ({current}/{total}){RESET}"));
        }
    }
    if let Some(status) = &state.status {
        lines.push(format!("{YELLOW}{status}{RESET}"));
    }
    lines.into_iter().map(|l| fit(&l, width)).collect()
}

fn draw(out: &mut impl Write, lines: &[String]) -> std::io::Result<()> {
    queue!(
        out,
        cursor::MoveTo(0, 0),
        terminal::Clear(terminal::ClearType::All)
    )?;
    for (index, line) in lines.iter().enumerate() {
        if index > 0 {
            queue!(out, style::Print("\r\n"))?;
        }
        queue!(out, style::Print(line))?;
    }
    out.flush()
}

/// Run the selector until the user closes it. Needs a terminal on both
/// stdin and stdout.
pub fn run_selector(ctx: SelectorContext, start: WriteScope) -> std::io::Result<()> {
    let project_available = ctx.project_trusted;
    let mut state = State {
        global: resolve_groups(&ctx, WriteScope::Global),
        project: resolve_groups(&ctx, WriteScope::Project),
        ctx,
        scope: start,
        project_available,
        selected: 0,
        query: String::new(),
        status: None,
        height: 24,
    };
    let rows = state.rows();
    state.selected = State::first_item(&rows);

    terminal::enable_raw_mode()?;
    let mut out = std::io::stdout();
    execute!(out, terminal::EnterAlternateScreen, cursor::Hide)?;
    let result = event_loop(&mut out, &mut state);
    let _ = execute!(out, cursor::Show, terminal::LeaveAlternateScreen);
    let _ = terminal::disable_raw_mode();
    result
}

fn event_loop(out: &mut impl Write, state: &mut State) -> std::io::Result<()> {
    loop {
        let (cols, rows_h) = terminal::size().unwrap_or((80, 24));
        state.height = rows_h as usize;
        let rows = state.rows();
        if state.selected >= rows.len() {
            state.selected = State::first_item(&rows);
        }
        draw(out, &render(state, &rows, (cols as usize).max(10)))?;

        let Some(event) = pi_tui::app::App::translate_event(crossterm::event::read()?) else {
            continue;
        };
        let InputEvent::Key(key) = &event else {
            continue;
        };
        let keybindings = pi_tui::keybindings::get_keybindings();
        let matches = |id: &str, builtin: &[&str]| {
            pi_tui::keybindings::matches_with_fallback(&keybindings, &event, id, builtin)
        };
        let page = state.height.saturating_sub(8).max(5) as isize;
        if matches("tui.select.cancel", &["escape"]) || matches("app.exit", &["ctrl+c"]) {
            return Ok(());
        } else if matches("tui.select.up", &["up"]) {
            state.step(&rows, -1);
        } else if matches("tui.select.down", &["down"]) {
            state.step(&rows, 1);
        } else if matches("tui.select.pageUp", &["pageUp"]) {
            state.step(&rows, -page);
            if !matches!(rows.get(state.selected), Some(Row::Item(..))) {
                state.selected = State::first_item(&rows);
            }
        } else if matches("tui.select.pageDown", &["pageDown"]) {
            state.step(&rows, page);
        } else if matches("tui.input.tab", &["tab"]) {
            if state.project_available {
                state.switch_scope();
            }
        } else if matches("tui.select.confirm", &["enter"])
            || (key.code == KeyCode::Char(' ') && !key.modifiers.control)
        {
            state.toggle(&rows);
        } else if key.code == KeyCode::Backspace {
            state.query.pop();
            state.selected = State::first_item(&state.rows());
        } else if let KeyCode::Char(c) = key.code {
            if !key.modifiers.control && !key.modifiers.alt && !c.is_control() {
                state.query.push(c);
                state.selected = State::first_item(&state.rows());
            }
        }
    }
}
