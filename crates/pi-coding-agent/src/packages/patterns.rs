//! Resource file collection and include / exclude pattern handling for
//! packages and settings (`core/package-manager.ts`: `collectFiles`,
//! `collectSkillEntries`, `applyPatterns`, `isEnabledByOverrides`, ...).
//!
//! Pattern entries in a manifest, a package filter or a settings array use
//! four forms:
//!
//! - plain: include matching paths,
//! - `!pattern`: exclude matching paths,
//! - `+path`: force-include one exact path (beats exclusions),
//! - `-path`: force-exclude one exact path (beats everything).

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use globset::GlobBuilder;
use pi_extensions::extension_resolution::collect_dir_entries;

use super::ignore_rules::{to_posix, IgnoreRules};
use super::source_info::ResourceType;

/// Upstream `isPattern`: anything with a sigil or a glob character.
pub fn is_pattern(entry: &str) -> bool {
    entry.starts_with(['!', '+', '-']) || entry.contains(['*', '?'])
}

/// Upstream `isOverridePattern`.
pub fn is_override_pattern(entry: &str) -> bool {
    entry.starts_with(['!', '+', '-'])
}

/// Upstream `hasGlobPattern`.
pub fn has_glob_pattern(entry: &str) -> bool {
    entry.contains(['*', '?'])
}

/// Upstream `splitPatterns`: `(plain paths, patterns)`.
pub fn split_patterns(entries: &[String]) -> (Vec<String>, Vec<String>) {
    let mut plain = Vec::new();
    let mut patterns = Vec::new();
    for entry in entries {
        if is_pattern(entry) {
            patterns.push(entry.clone());
        } else {
            plain.push(entry.clone());
        }
    }
    (plain, patterns)
}

/// Upstream `getOverridePatterns`.
pub fn override_patterns(entries: &[String]) -> Vec<String> {
    entries
        .iter()
        .filter(|entry| is_override_pattern(entry))
        .cloned()
        .collect()
}

fn glob_matches(pattern: &str, text: &str) -> bool {
    let normalized = pattern.strip_prefix("./").unwrap_or(pattern);
    GlobBuilder::new(normalized)
        .literal_separator(true)
        .build()
        .map(|glob| glob.compile_matcher().is_match(text))
        .unwrap_or(false)
}

fn relative_posix(base_dir: &Path, path: &Path) -> String {
    match path.strip_prefix(base_dir) {
        Ok(relative) => to_posix(relative),
        Err(_) => super::manager::relative_path(base_dir, path),
    }
}

/// Upstream `matchesAnyPattern`: glob match against the base-relative path,
/// the file name and the absolute path; a `SKILL.md` also matches through
/// its parent directory.
pub fn matches_any_pattern(file: &Path, patterns: &[String], base_dir: &Path) -> bool {
    let rel = relative_posix(base_dir, file);
    let name = file
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let absolute = to_posix(file);
    let is_skill_file = name == "SKILL.md";
    let parent = file.parent().filter(|_| is_skill_file);
    let parent_rel = parent.map(|dir| relative_posix(base_dir, dir));
    let parent_name = parent
        .and_then(|dir| dir.file_name())
        .map(|name| name.to_string_lossy().into_owned());
    let parent_absolute = parent.map(to_posix);

    patterns.iter().any(|pattern| {
        if glob_matches(pattern, &rel)
            || glob_matches(pattern, &name)
            || glob_matches(pattern, &absolute)
        {
            return true;
        }
        if !is_skill_file {
            return false;
        }
        [&parent_rel, &parent_name, &parent_absolute]
            .into_iter()
            .flatten()
            .any(|candidate| glob_matches(pattern, candidate))
    })
}

fn normalize_exact_pattern(pattern: &str) -> String {
    let stripped = pattern
        .strip_prefix("./")
        .or_else(|| pattern.strip_prefix(".\\"))
        .unwrap_or(pattern);
    stripped.replace('\\', "/")
}

/// Upstream `matchesAnyExactPattern`: equality against the base-relative or
/// absolute path (or a `SKILL.md`'s parent directory).
pub fn matches_any_exact_pattern(file: &Path, patterns: &[String], base_dir: &Path) -> bool {
    if patterns.is_empty() {
        return false;
    }
    let rel = relative_posix(base_dir, file);
    let absolute = to_posix(file);
    let is_skill_file = file.file_name().is_some_and(|name| name == "SKILL.md");
    let parent = file.parent().filter(|_| is_skill_file);
    let parent_rel = parent.map(|dir| relative_posix(base_dir, dir));
    let parent_absolute = parent.map(to_posix);

    patterns.iter().any(|pattern| {
        let normalized = normalize_exact_pattern(pattern);
        if normalized == rel || normalized == absolute {
            return true;
        }
        is_skill_file
            && (parent_rel.as_deref() == Some(normalized.as_str())
                || parent_absolute.as_deref() == Some(normalized.as_str()))
    })
}

/// Upstream `isEnabledByOverrides`: only `!`, `+` and `-` entries count.
pub fn is_enabled_by_overrides(file: &Path, patterns: &[String], base_dir: &Path) -> bool {
    let overrides = override_patterns(patterns);
    let strip = |sigil: char| -> Vec<String> {
        overrides
            .iter()
            .filter(|pattern| pattern.starts_with(sigil))
            .map(|pattern| pattern[1..].to_string())
            .collect()
    };
    let excludes = strip('!');
    let force_includes = strip('+');
    let force_excludes = strip('-');

    let mut enabled = true;
    if !excludes.is_empty() && matches_any_pattern(file, &excludes, base_dir) {
        enabled = false;
    }
    if !force_includes.is_empty() && matches_any_exact_pattern(file, &force_includes, base_dir) {
        enabled = true;
    }
    if !force_excludes.is_empty() && matches_any_exact_pattern(file, &force_excludes, base_dir) {
        enabled = false;
    }
    enabled
}

/// Upstream `applyPatterns`: the subset of `all_paths` the patterns enable,
/// in the order the paths were given (force-includes last).
pub fn apply_patterns(all_paths: &[PathBuf], patterns: &[String], base_dir: &Path) -> Vec<PathBuf> {
    let mut includes = Vec::new();
    let mut excludes = Vec::new();
    let mut force_includes = Vec::new();
    let mut force_excludes = Vec::new();
    for pattern in patterns {
        if let Some(rest) = pattern.strip_prefix('+') {
            force_includes.push(rest.to_string());
        } else if let Some(rest) = pattern.strip_prefix('-') {
            force_excludes.push(rest.to_string());
        } else if let Some(rest) = pattern.strip_prefix('!') {
            excludes.push(rest.to_string());
        } else {
            includes.push(pattern.clone());
        }
    }

    let mut result: Vec<PathBuf> = if includes.is_empty() {
        all_paths.to_vec()
    } else {
        all_paths
            .iter()
            .filter(|path| matches_any_pattern(path, &includes, base_dir))
            .cloned()
            .collect()
    };
    if !excludes.is_empty() {
        result.retain(|path| !matches_any_pattern(path, &excludes, base_dir));
    }
    if !force_includes.is_empty() {
        for path in all_paths {
            if !result.contains(path) && matches_any_exact_pattern(path, &force_includes, base_dir)
            {
                result.push(path.clone());
            }
        }
    }
    if !force_excludes.is_empty() {
        result.retain(|path| !matches_any_exact_pattern(path, &force_excludes, base_dir));
    }
    let mut seen = HashSet::new();
    result.retain(|path| seen.insert(path.clone()));
    result
}

/// Upstream `applyAutoloadDisabledPatterns`: a per-path verdict for paths
/// the delta filter of an `autoload: false` entry mentions.
pub fn apply_autoload_disabled_patterns(
    all_paths: &[PathBuf],
    patterns: &[String],
    base_dir: &Path,
) -> HashMap<PathBuf, bool> {
    let mut result = HashMap::new();
    for pattern in patterns {
        let has_sigil = pattern.starts_with(['+', '-', '!']);
        let target = if has_sigil {
            &pattern[1..]
        } else {
            pattern.as_str()
        };
        let enabled = !pattern.starts_with(['-', '!']);
        let exact = pattern.starts_with(['+', '-']);
        let target = vec![target.to_string()];
        for path in all_paths {
            let hit = if exact {
                matches_any_exact_pattern(path, &target, base_dir)
            } else {
                matches_any_pattern(path, &target, base_dir)
            };
            if hit {
                result.insert(path.clone(), enabled);
            }
        }
    }
    result
}

/// Upstream `expandPackageGlob`: glob entries discover visible paths only
/// (no dot segments); exact entries can still name dot paths.
pub fn expand_package_glob(pattern: &str, root: &Path) -> Vec<PathBuf> {
    let normalized = pattern.strip_prefix("./").unwrap_or(pattern);
    let Ok(glob) = GlobBuilder::new(normalized).literal_separator(true).build() else {
        return Vec::new();
    };
    let matcher = glob.compile_matcher();
    let walks_node_modules = normalized.contains("node_modules");

    let mut found = Vec::new();
    let walker = walkdir::WalkDir::new(root)
        .follow_links(true)
        .into_iter()
        .filter_entry(|entry| {
            if entry.depth() == 0 {
                return true;
            }
            let name = entry.file_name().to_string_lossy();
            !name.starts_with('.') && (walks_node_modules || name != "node_modules")
        });
    for entry in walker.filter_map(Result::ok) {
        if entry.depth() == 0 {
            continue;
        }
        let relative = to_posix(entry.path().strip_prefix(root).unwrap_or(entry.path()));
        if matcher.is_match(&relative) {
            found.push(entry.path().to_path_buf());
        }
    }
    found.sort();
    found
}

fn matches_extension(resource_type: ResourceType, name: &str) -> bool {
    match resource_type {
        ResourceType::Extensions => name.ends_with(".ts") || name.ends_with(".js"),
        ResourceType::Skills | ResourceType::Prompts => name.ends_with(".md"),
        ResourceType::Themes => name.ends_with(".json"),
    }
}

/// `(is_dir, is_file)` following symlinks; `None` for a broken link.
fn entry_kind(path: &Path) -> Option<(bool, bool)> {
    fs::metadata(path)
        .ok()
        .map(|metadata| (metadata.is_dir(), metadata.is_file()))
}

fn sorted_children(dir: &Path) -> Vec<(String, PathBuf)> {
    let Ok(read_dir) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut children: Vec<(String, PathBuf)> = read_dir
        .filter_map(Result::ok)
        .map(|entry| {
            (
                entry.file_name().to_string_lossy().into_owned(),
                entry.path(),
            )
        })
        .collect();
    children.sort();
    children
}

/// Upstream `collectFiles`: recursive file collection honoring ignore files,
/// skipping dot entries and `node_modules`.
pub fn collect_files(dir: &Path, resource_type: ResourceType) -> Vec<PathBuf> {
    let mut files = Vec::new();
    collect_files_inner(dir, resource_type, &IgnoreRules::new(dir), &mut files);
    files
}

fn collect_files_inner(
    dir: &Path,
    resource_type: ResourceType,
    parent_rules: &IgnoreRules,
    out: &mut Vec<PathBuf>,
) {
    let rules = parent_rules.with_dir_rules(dir);
    for (name, path) in sorted_children(dir) {
        if name.starts_with('.') || name == "node_modules" {
            continue;
        }
        let Some((is_dir, is_file)) = entry_kind(&path) else {
            continue;
        };
        if rules.ignores_path(&path, is_dir) {
            continue;
        }
        if is_dir {
            collect_files_inner(&path, resource_type, &rules, out);
        } else if is_file && matches_extension(resource_type, &name) {
            out.push(path);
        }
    }
}

/// Which directory shape a skill walk uses: `pi` roots accept loose `.md`
/// files only at the top level, `agents` roots only below it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkillDiscoveryMode {
    /// `.pi/skills`, `~/.pi/agent/skills`, package `skills/`.
    Pi,
    /// `.agents/skills`.
    Agents,
}

/// Upstream `collectSkillEntries`.
pub fn collect_skill_entries(dir: &Path, mode: SkillDiscoveryMode) -> Vec<PathBuf> {
    let mut entries = Vec::new();
    collect_skill_entries_inner(dir, mode, &IgnoreRules::new(dir), dir, &mut entries);
    entries
}

fn collect_skill_entries_inner(
    dir: &Path,
    mode: SkillDiscoveryMode,
    parent_rules: &IgnoreRules,
    root: &Path,
    out: &mut Vec<PathBuf>,
) -> bool {
    let rules = parent_rules.with_dir_rules(dir);
    let children = sorted_children(dir);

    if let Some((_, path)) = children.iter().find(|(name, _)| name == "SKILL.md") {
        if entry_kind(path).is_some_and(|(_, is_file)| is_file) && !rules.ignores_path(path, false)
        {
            out.push(path.clone());
            return true;
        }
    }

    for (name, path) in &children {
        if name.starts_with('.') || name == "node_modules" {
            continue;
        }
        let Some((is_dir, is_file)) = entry_kind(path) else {
            continue;
        };
        let include_markdown = is_file
            && name.ends_with(".md")
            && !rules.ignores_path(path, false)
            && match mode {
                SkillDiscoveryMode::Pi => dir == root,
                SkillDiscoveryMode::Agents => dir != root,
            };
        if include_markdown {
            out.push(path.clone());
            continue;
        }
        if !is_dir || rules.ignores_path(path, true) {
            continue;
        }
        collect_skill_entries_inner(path, mode, &rules, root, out);
    }
    false
}

/// Upstream `collectAutoPromptEntries` / `collectAutoThemeEntries`: the
/// top-level files of a directory with the given extension.
pub fn collect_flat_entries(dir: &Path, resource_type: ResourceType) -> Vec<PathBuf> {
    let rules = IgnoreRules::new(dir).with_dir_rules(dir);
    let mut entries = Vec::new();
    for (name, path) in sorted_children(dir) {
        if name.starts_with('.') || name == "node_modules" {
            continue;
        }
        let Some((_, is_file)) = entry_kind(&path) else {
            continue;
        };
        if rules.ignores_path(&path, false) {
            continue;
        }
        if is_file && matches_extension(resource_type, &name) {
            entries.push(path);
        }
    }
    entries
}

/// Upstream `collectResourceFiles`: skills use the `SKILL.md` walk,
/// extensions use entry-point discovery, prompts and themes collect
/// recursively.
pub fn collect_resource_files(dir: &Path, resource_type: ResourceType) -> Vec<PathBuf> {
    match resource_type {
        ResourceType::Skills => collect_skill_entries(dir, SkillDiscoveryMode::Pi),
        ResourceType::Extensions => collect_dir_entries(dir),
        ResourceType::Prompts | ResourceType::Themes => collect_files(dir, resource_type),
    }
}

/// Upstream `collectFilesFromPaths`: files are kept as written, directories
/// are expanded for the resource type, missing paths are skipped.
pub fn collect_files_from_paths(paths: &[PathBuf], resource_type: ResourceType) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for path in paths {
        match entry_kind(path) {
            Some((_, true)) => files.push(path.clone()),
            Some((true, _)) => files.extend(collect_resource_files(path, resource_type)),
            _ => {}
        }
    }
    files
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(items: &[&str]) -> Vec<PathBuf> {
        items.iter().map(PathBuf::from).collect()
    }

    #[test]
    fn include_exclude_force_rules_follow_upstream_order() {
        let all = paths(&[
            "/pkg/skills/a/SKILL.md",
            "/pkg/skills/b/SKILL.md",
            "/pkg/skills/c.md",
        ]);
        let base = Path::new("/pkg");

        let only_a = apply_patterns(&all, &["skills/a/**".to_string()], base);
        assert!(only_a.contains(&PathBuf::from("/pkg/skills/a/SKILL.md")));
        assert_eq!(only_a.len(), 1);

        let without_b = apply_patterns(&all, &["!b".to_string()], base);
        assert_eq!(without_b.len(), 2);
        assert!(!without_b.contains(&PathBuf::from("/pkg/skills/b/SKILL.md")));

        let forced = apply_patterns(
            &all,
            &[
                "!skills/**".to_string(),
                "+skills/b".to_string(),
                "-skills/a".to_string(),
            ],
            base,
        );
        assert_eq!(forced.len(), 1);
        assert!(forced.contains(&PathBuf::from("/pkg/skills/b/SKILL.md")));
    }

    #[test]
    fn override_only_entries_enable_by_default() {
        let file = Path::new("/base/ext/x.ts");
        let base = Path::new("/base");
        assert!(is_enabled_by_overrides(file, &[], base));
        assert!(!is_enabled_by_overrides(
            file,
            &["!ext/*.ts".to_string()],
            base
        ));
        assert!(is_enabled_by_overrides(
            file,
            &["!ext/*.ts".to_string(), "+ext/x.ts".to_string()],
            base
        ));
    }
}
