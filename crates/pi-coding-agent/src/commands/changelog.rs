//! `/changelog` — render the bundled changelog in the transcript.
//!
//! Upstream `handleChangelogCommand` (`interactive-mode.ts:6792`) parses the
//! package `CHANGELOG.md` with `parseChangelog` (`utils/changelog.ts`), keeps
//! only `## [x.y.z]` sections, and renders them newest-first as Markdown under
//! a "What's New" header. The Rust build has no package directory to read
//! from at run time, so the workspace changelog is embedded at compile time.

/// The workspace changelog, embedded so `/changelog` works from any install.
pub const BUNDLED_CHANGELOG: &str = include_str!("../../../../CHANGELOG.md");

/// One `## [x.y.z]` section of a changelog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangelogEntry {
    /// Major version.
    pub major: u64,
    /// Minor version.
    pub minor: u64,
    /// Patch version.
    pub patch: u64,
    /// The section, header line included, trimmed.
    pub content: String,
}

/// Upstream `parseChangelog`: scan for `## ` lines and collect each versioned
/// section until the next `## ` or the end. A `## ` line without a version
/// (`## [Unreleased]`) ends the previous section and is skipped.
pub fn parse_changelog(content: &str) -> Vec<ChangelogEntry> {
    let mut entries = Vec::new();
    let mut current: Option<(u64, u64, u64)> = None;
    let mut lines: Vec<&str> = Vec::new();
    let mut flush = |current: Option<(u64, u64, u64)>, lines: &mut Vec<&str>| {
        if let Some((major, minor, patch)) = current {
            if !lines.is_empty() {
                entries.push(ChangelogEntry {
                    major,
                    minor,
                    patch,
                    content: lines.join("\n").trim().to_string(),
                });
            }
        }
        lines.clear();
    };
    for line in content.lines() {
        if line.starts_with("## ") {
            flush(current, &mut lines);
            current = parse_version_header(line);
            if current.is_some() {
                lines.push(line);
            }
        } else if current.is_some() {
            lines.push(line);
        }
    }
    flush(current, &mut lines);
    entries
}

/// `##\s+\[?(\d+)\.(\d+)\.(\d+)\]?` from upstream, without a regex.
fn parse_version_header(line: &str) -> Option<(u64, u64, u64)> {
    let rest = line.strip_prefix("##")?.trim_start();
    let rest = rest.strip_prefix('[').unwrap_or(rest);
    let mut parts = rest.splitn(3, '.');
    let major = leading_number(parts.next()?)?;
    let minor = leading_number(parts.next()?)?;
    let patch = leading_number(parts.next()?)?;
    Some((major, minor, patch))
}

/// The digits a version component starts with (`3]` → `3`).
fn leading_number(text: &str) -> Option<u64> {
    let digits: String = text.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

/// The Markdown `/changelog` renders: every versioned entry, newest first,
/// or upstream's "No changelog entries found." when there are none.
pub fn changelog_markdown(content: &str) -> String {
    let entries = parse_changelog(content);
    if entries.is_empty() {
        return "No changelog entries found.".to_string();
    }
    entries
        .iter()
        .rev()
        .map(|entry| entry.content.as_str())
        .collect::<Vec<_>>()
        .join("\n\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_versioned_sections_and_skips_unreleased() {
        let text = "# Changelog\n\n## [Unreleased]\n\n- wip\n\n## [0.2.0] - x\n\n- two\n\n## 0.1.0\n\n- one\n";
        let entries = parse_changelog(text);
        assert_eq!(entries.len(), 2);
        assert_eq!((entries[0].major, entries[0].minor), (0, 2));
        assert!(entries[0].content.starts_with("## [0.2.0]"));
        assert!(entries[0].content.contains("- two"));
        assert!(!entries[0].content.contains("wip"));
        assert_eq!(entries[1].content, "## 0.1.0\n\n- one");
    }

    #[test]
    fn markdown_is_reversed_and_has_an_empty_fallback() {
        let text = "## [0.1.0]\n- one\n## [0.2.0]\n- two\n";
        let markdown = changelog_markdown(text);
        assert!(markdown.find("0.2.0").unwrap() < markdown.find("0.1.0").unwrap());
        assert_eq!(
            changelog_markdown("# nothing"),
            "No changelog entries found."
        );
    }

    #[test]
    fn the_bundled_changelog_has_entries() {
        assert!(!parse_changelog(BUNDLED_CHANGELOG).is_empty());
    }
}
