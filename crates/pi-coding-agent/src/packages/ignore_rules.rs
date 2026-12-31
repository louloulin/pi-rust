//! `.gitignore` / `.ignore` / `.fdignore` handling for resource discovery,
//! without calling `git`.
//!
//! Upstream builds one matcher per discovery root (`ignore` npm package) and
//! feeds it every ignore file met on the way down, with each pattern
//! prefixed by the directory it was found in. This is the same scheme on
//! top of the `ignore` crate's [`Gitignore`] matcher, so a file is skipped
//! the same way whether or not the tree is inside a git repository.

use std::fs;
use std::path::{Path, PathBuf};

use ignore::gitignore::{Gitignore, GitignoreBuilder};

/// The ignore files read from every directory, in upstream's order.
pub const IGNORE_FILE_NAMES: [&str; 3] = [".gitignore", ".ignore", ".fdignore"];

/// Ignore rules accumulated while descending from `root`.
#[derive(Clone)]
pub struct IgnoreRules {
    root: PathBuf,
    lines: Vec<String>,
    matcher: Gitignore,
}

impl IgnoreRules {
    /// An empty rule set for a discovery root.
    pub fn new(root: &Path) -> Self {
        Self {
            root: root.to_path_buf(),
            lines: Vec::new(),
            matcher: Gitignore::empty(),
        }
    }

    /// A copy with the ignore files of `dir` (a directory at or below the
    /// root) added. Returns `self` unchanged when `dir` has none.
    pub fn with_dir_rules(&self, dir: &Path) -> Self {
        let relative = dir.strip_prefix(&self.root).unwrap_or(Path::new(""));
        let prefix = {
            let text = to_posix(relative);
            if text.is_empty() {
                String::new()
            } else {
                format!("{text}/")
            }
        };

        let mut lines = self.lines.clone();
        let before = lines.len();
        for name in IGNORE_FILE_NAMES {
            let path = dir.join(name);
            let Ok(content) = fs::read_to_string(&path) else {
                continue;
            };
            lines.extend(
                content
                    .lines()
                    .filter_map(|line| prefix_ignore_pattern(line, &prefix)),
            );
        }
        if lines.len() == before {
            return self.clone();
        }

        let mut builder = GitignoreBuilder::new(&self.root);
        for line in &lines {
            // A malformed glob only drops that one rule.
            let _ = builder.add_line(None, line);
        }
        let matcher = builder.build().unwrap_or_else(|_| Gitignore::empty());
        Self {
            root: self.root.clone(),
            lines,
            matcher,
        }
    }

    /// Whether the root-relative POSIX path is ignored. A trailing `/` marks
    /// a directory, as in the `ignore` npm package upstream calls with
    /// `relPath + "/"`.
    pub fn ignores(&self, relative_posix: &str, is_dir: bool) -> bool {
        let is_dir = is_dir || relative_posix.ends_with('/');
        let relative_posix = relative_posix.trim_end_matches('/');
        if self.lines.is_empty() || relative_posix.is_empty() {
            return false;
        }
        self.matcher
            .matched(Path::new(relative_posix), is_dir)
            .is_ignore()
    }

    /// Whether `path` (absolute, under the root) is ignored.
    pub fn ignores_path(&self, path: &Path, is_dir: bool) -> bool {
        match path.strip_prefix(&self.root) {
            Ok(relative) => self.ignores(&to_posix(relative), is_dir),
            Err(_) => false,
        }
    }
}

/// Upstream `prefixIgnorePattern`: re-anchor one ignore-file line to the
/// discovery root by prefixing it with the directory it was read from.
fn prefix_ignore_pattern(line: &str, prefix: &str) -> Option<String> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with('#') && !trimmed.starts_with("\\#") {
        return None;
    }

    let mut pattern = line;
    let mut negated = false;
    if let Some(rest) = pattern.strip_prefix('!') {
        negated = true;
        pattern = rest;
    } else if pattern.starts_with("\\!") {
        pattern = &pattern[1..];
    }
    if let Some(rest) = pattern.strip_prefix('/') {
        pattern = rest;
    }

    let prefixed = if prefix.is_empty() {
        pattern.to_string()
    } else {
        format!("{prefix}{pattern}")
    };
    Some(if negated {
        format!("!{prefixed}")
    } else {
        prefixed
    })
}

/// A path with `/` separators, as the ignore matcher expects.
pub fn to_posix(path: &Path) -> String {
    path.components()
        .map(|component| component.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("pi-ignore-{label}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn dot_ignore_and_nested_rules_apply_without_git() {
        let root = temp("rules");
        fs::create_dir_all(root.join("sub")).unwrap();
        fs::write(root.join(".ignore"), "skipped/\n").unwrap();
        fs::write(root.join("sub/.fdignore"), "local.md\n").unwrap();

        let rules = IgnoreRules::new(&root).with_dir_rules(&root);
        assert!(rules.ignores("skipped/", true));
        assert!(rules.ignores("skipped", true));
        assert!(!rules.ignores("kept", true));

        let nested = rules.with_dir_rules(&root.join("sub"));
        assert!(nested.ignores("sub/local.md", false));
        assert!(!nested.ignores("other/local.md", false));
        let _ = fs::remove_dir_all(&root);
    }
}
