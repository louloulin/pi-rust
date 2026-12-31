//! Which tools this run exposes to the model.
//!
//! Mirrors upstream's selection in `core/sdk.ts` (`createAgentSession`) and
//! `core/agent-session.ts` (`_isAllowedTool`, `_refreshToolRegistry`):
//!
//! ```text
//! defaults = []                              if --no-tools / --no-builtin-tools
//!          | settings.defaultTools           if set (resolved +name/-name)
//!          | read, bash, edit, write         otherwise (DEFAULT_TOOL_NAMES)
//!
//! --tools a,b*     allowlist: names or `*` patterns; applies to built-in AND
//!                  extension tools
//! --tools +x,-y    modifiers: edit `defaults`; not an allowlist
//! --no-tools       allowlist = [] (nothing), unless modifiers re-add tools
//! --exclude-tools  names / patterns removed last, from every tool
//! ```
//!
//! A built-in is active when it is excluded by nothing and either matches
//! the allowlist or (without an allowlist) is in the selected default set.
//! An extension tool is active unless the allowlist misses it or an exclude
//! hits it. Unknown names are not an error: an entry may name an extension
//! tool that loads later, and upstream simply matches nothing for a typo.

use super::DynAgentTool;

/// Built-in tools active when neither `--tools` nor `defaultTools` change
/// the selection (upstream `DEFAULT_TOOL_NAMES`).
pub const DEFAULT_TOOL_NAMES: [&str; 4] = ["read", "bash", "edit", "write"];

/// Whether a selection entry is a `+name` / `-name` modifier.
pub fn is_tool_modifier(entry: &str) -> bool {
    entry.starts_with('+') || entry.starts_with('-')
}

/// Apply the `+name` / `-name` entries of `entries` to `base`, in order
/// (upstream `applyToolModifiers`). Plain entries are ignored.
pub fn apply_tool_modifiers(base: &[String], entries: &[String]) -> Vec<String> {
    let mut tools = base.to_vec();
    for entry in entries {
        if !is_tool_modifier(entry) {
            continue;
        }
        let name = &entry[1..];
        let index = tools.iter().position(|tool| tool == name);
        if entry.starts_with('+') && index.is_none() && !name.is_empty() {
            tools.push(name.to_string());
        } else if let (true, Some(index)) = (entry.starts_with('-'), index) {
            tools.remove(index);
        }
    }
    tools
}

/// Validate a `--tools` list (upstream `getToolListError`): either plain
/// names / patterns, or only `+name` / `-name` entries with exact names.
pub fn tool_list_error(entries: &[String]) -> Option<String> {
    let modifiers: Vec<&String> = entries.iter().filter(|e| is_tool_modifier(e)).collect();
    if modifiers.is_empty() {
        return None;
    }
    if modifiers.len() < entries.len() {
        return Some("tool names cannot be mixed with +name or -name entries".to_string());
    }
    modifiers
        .iter()
        .find(|entry| entry.contains('*'))
        .map(|entry| {
            format!("+name and -name entries take exact tool names, not patterns: {entry}")
        })
}

/// Whether `name` matches any entry: an exact name or a `*` pattern
/// (upstream `createToolNameMatcher`).
pub fn matches_tool_name(entries: &[String], name: &str) -> bool {
    entries.iter().any(|entry| {
        if entry.contains('*') {
            pattern_matches(entry, name)
        } else {
            entry == name
        }
    })
}

/// `*` matches any run of characters; everything else is literal.
fn pattern_matches(pattern: &str, name: &str) -> bool {
    let parts: Vec<&str> = pattern.split('*').collect();
    let (first, last) = (parts[0], parts[parts.len() - 1]);
    if !name.starts_with(first) {
        return false;
    }
    let mut rest = &name[first.len()..];
    for middle in &parts[1..parts.len() - 1] {
        match rest.find(middle) {
            Some(index) => rest = &rest[index + middle.len()..],
            None => return false,
        }
    }
    rest.len() >= last.len() && rest.ends_with(last)
}

/// A parsed tool-selection request.
///
/// `Default` is "no flags": the upstream default active set.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ToolSelection {
    /// `--tools` entries (names, `*` patterns, or only `+name` / `-name`).
    pub include: Option<Vec<String>>,
    /// `--exclude-tools` entries (names or `*` patterns).
    pub exclude: Vec<String>,
    /// `--no-tools`.
    pub no_tools: bool,
    /// `--no-builtin-tools`.
    pub no_builtin_tools: bool,
    /// The resolved `defaultTools` setting, when one is configured.
    pub default_tools: Option<Vec<String>>,
}

impl ToolSelection {
    /// Parse the comma-separated CLI values. Empty segments are dropped, so a
    /// trailing comma does not name a tool called `""`.
    pub fn from_lists(
        include: Option<&str>,
        exclude: Option<&str>,
        no_tools: bool,
        no_builtin_tools: bool,
    ) -> Self {
        Self {
            include: include.map(split_names).filter(|names| !names.is_empty()),
            exclude: exclude.map(split_names).unwrap_or_default(),
            no_tools,
            no_builtin_tools,
            default_tools: None,
        }
    }

    /// Apply a resolved `defaultTools` setting.
    pub fn with_default_tools(mut self, default_tools: Option<Vec<String>>) -> Self {
        self.default_tools = default_tools;
        self
    }

    /// Read `defaultTools` from the settings files for `cwd`.
    pub fn with_settings_defaults(self, cwd: &std::path::Path) -> Self {
        let defaults = super::settings::ToolSettings::load(cwd).default_tools;
        self.with_default_tools(defaults)
    }

    /// True when no CLI flag narrowed or widened the selection.
    pub fn is_noop(&self) -> bool {
        self.include.is_none()
            && self.exclude.is_empty()
            && !self.no_tools
            && !self.no_builtin_tools
    }

    /// The `--tools` list-shape problem, if any (mixing modifiers and plain
    /// names, or a pattern in a modifier).
    pub fn list_error(&self) -> Option<String> {
        self.include.as_deref().and_then(tool_list_error)
    }

    fn modifiers(&self) -> Option<&[String]> {
        self.include
            .as_deref()
            .filter(|entries| entries.iter().any(|entry| is_tool_modifier(entry)))
    }

    /// The default active names before `--tools` applies.
    fn default_names(&self) -> Vec<String> {
        if self.no_tools || self.no_builtin_tools {
            return Vec::new();
        }
        self.default_tools
            .clone()
            .unwrap_or_else(|| DEFAULT_TOOL_NAMES.iter().map(|n| n.to_string()).collect())
    }

    /// The allowlist entries, when one applies (upstream `allowedToolNames`).
    fn allowlist(&self) -> Option<Vec<String>> {
        if let Some(modifiers) = self.modifiers() {
            return self
                .no_tools
                .then(|| apply_tool_modifiers(&self.default_names(), modifiers));
        }
        match &self.include {
            Some(entries) => Some(entries.clone()),
            None if self.no_tools => Some(Vec::new()),
            None => None,
        }
    }

    fn excluded(&self, name: &str) -> bool {
        matches_tool_name(&self.exclude, name)
    }

    /// Whether a **built-in** tool is active.
    pub fn allows_builtin(&self, name: &str) -> bool {
        if self.excluded(name) {
            return false;
        }
        if let Some(allowed) = self.allowlist() {
            return matches_tool_name(&allowed, name);
        }
        let selected = match self.modifiers() {
            Some(modifiers) => apply_tool_modifiers(&self.default_names(), modifiers),
            None => self.default_names(),
        };
        selected.iter().any(|tool| tool == name)
    }

    /// Whether an **extension-registered** tool is active.
    pub fn allows_extension(&self, name: &str) -> bool {
        if self.excluded(name) {
            return false;
        }
        match self.allowlist() {
            Some(allowed) => matches_tool_name(&allowed, name),
            None => true,
        }
    }

    /// Whether `name` is activated by naming it: in `--tools` or in the `defaultTools` setting.
    /// A tool that is not active on registration (`defaultActive: false`) becomes active this
    /// way.
    pub fn names_extension(&self, name: &str) -> bool {
        if self.excluded(name) {
            return false;
        }
        if let Some(allowed) = self.allowlist() {
            return matches_tool_name(&allowed, name);
        }
        self.default_tools
            .as_ref()
            .is_some_and(|names| names.iter().any(|candidate| candidate == name))
    }

    /// Filter a built-in bundle, preserving registration order.
    pub fn select_builtin(&self, bundle: Vec<DynAgentTool>) -> Vec<DynAgentTool> {
        bundle
            .into_iter()
            .filter(|tool| self.allows_builtin(tool.name()))
            .collect()
    }
}

fn split_names(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .collect()
}

/// Exact (non-pattern) names in the selection that match no entry of
/// `available`, each paired with the comma-joined valid set.
///
/// Advisory only: upstream does not reject unknown names, because an entry
/// may name an extension tool that registers later.
pub fn unknown_names(selection: &ToolSelection, available: &[&str]) -> Vec<(String, String)> {
    let mut problems = Vec::new();
    let mut check = |names: &[String]| {
        for entry in names {
            let name = if is_tool_modifier(entry) {
                &entry[1..]
            } else {
                entry.as_str()
            };
            if name.contains('*') || available.contains(&name) {
                continue;
            }
            problems.push((name.to_string(), available.join(", ")));
        }
    };
    if let Some(names) = &selection.include {
        check(names);
    }
    check(&selection.exclude);
    problems
}

#[cfg(test)]
mod tests {
    use super::*;

    fn active(selection: &ToolSelection) -> Vec<&'static str> {
        ["read", "write", "edit", "bash", "find", "grep", "ls"]
            .into_iter()
            .filter(|name| selection.allows_builtin(name))
            .collect()
    }

    #[test]
    fn default_selection_is_the_upstream_four() {
        let selection = ToolSelection::default();
        assert!(selection.is_noop());
        assert_eq!(active(&selection), vec!["read", "write", "edit", "bash"]);
        assert!(selection.allows_extension("subagent"));
    }

    #[test]
    fn include_is_an_allowlist_for_every_tool() {
        let selection = ToolSelection::from_lists(Some("bash,read"), None, false, false);
        assert_eq!(active(&selection), vec!["read", "bash"]);
        assert!(!selection.allows_extension("subagent"));
    }

    #[test]
    fn patterns_match_names() {
        let selection = ToolSelection::from_lists(Some("*e*"), Some("ed*"), false, false);
        // `*e*` also matches `grep`; `ed*` removes only `edit`.
        assert_eq!(active(&selection), vec!["read", "write", "grep"]);
    }

    #[test]
    fn modifiers_edit_the_default_set() {
        let selection = ToolSelection::from_lists(Some("+grep,-write"), None, false, false);
        assert_eq!(active(&selection), vec!["read", "edit", "bash", "grep"]);
        assert!(selection.allows_extension("subagent"));
    }

    #[test]
    fn settings_default_tools_replace_the_default() {
        let selection = ToolSelection::default().with_default_tools(Some(vec!["ls".into()]));
        assert_eq!(active(&selection), vec!["ls"]);
    }

    #[test]
    fn no_tools_removes_everything() {
        let selection = ToolSelection::from_lists(None, None, true, false);
        assert!(active(&selection).is_empty());
        assert!(!selection.allows_extension("ext"));
    }

    #[test]
    fn no_builtin_tools_keeps_extension_tools() {
        let selection = ToolSelection::from_lists(None, None, false, true);
        assert!(active(&selection).is_empty());
        assert!(selection.allows_extension("subagent"));
    }

    #[test]
    fn exclude_applies_to_everything() {
        let selection = ToolSelection::from_lists(None, Some("read, sub*"), false, false);
        assert_eq!(active(&selection), vec!["write", "edit", "bash"]);
        assert!(!selection.allows_extension("subagent"));
    }

    #[test]
    fn list_shape_errors_match_upstream() {
        let mixed = ToolSelection::from_lists(Some("read,+bash"), None, false, false);
        assert!(mixed.list_error().is_some());
        let pattern = ToolSelection::from_lists(Some("+re*"), None, false, false);
        assert!(pattern.list_error().is_some());
        let ok = ToolSelection::from_lists(Some("read,gr*"), None, false, false);
        assert!(ok.list_error().is_none());
    }

    #[test]
    fn unknown_names_skip_patterns() {
        let selection = ToolSelection::from_lists(Some("read,bahs,x*"), None, false, false);
        let problems = unknown_names(&selection, &["read", "bash"]);
        assert_eq!(problems.len(), 1);
        assert_eq!(problems[0].0, "bahs");
    }
}
