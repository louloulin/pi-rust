//! "What's New" after an update — upstream `getChangelogForDisplay` and
//! `showStartupNoticesIfNeeded` (`interactive-mode.ts`).
//!
//! `lastChangelogVersion` (global settings) records the version whose
//! changelog the user has seen. A fresh install only records the running
//! version; a later start with a newer version shows the entries in between,
//! condensed to one line when `collapseChangelog` is set. Resumed sessions
//! (that already have messages) never show it.

use pi_tui::app::App;
use pi_tui::{SpanStyle, StyledLine, StyledSpan, ThemeColor};
use serde_json::Value;

use crate::commands::changelog::{parse_changelog, ChangelogEntry, BUNDLED_CHANGELOG};
use crate::config::ConfigSources;

/// The settings key holding the last version whose changelog was shown.
pub const LAST_CHANGELOG_VERSION_KEY: &str = "lastChangelogVersion";

/// `major.minor.patch` of `version`, missing parts as 0 (upstream
/// `getNewEntries`' `Number(part) || 0`).
fn parse_version(version: &str) -> (u64, u64, u64) {
    let mut parts = version.trim().split('.').map(|part| {
        part.chars()
            .take_while(char::is_ascii_digit)
            .collect::<String>()
            .parse()
            .unwrap_or(0)
    });
    (
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
    )
}

/// Upstream `getNewEntries`: entries newer than `last_version`.
pub fn new_entries<'a>(
    entries: &'a [ChangelogEntry],
    last_version: &str,
) -> Vec<&'a ChangelogEntry> {
    let last = parse_version(last_version);
    entries
        .iter()
        .filter(|entry| (entry.major, entry.minor, entry.patch) > last)
        .collect()
}

/// Upstream `getChangelogForDisplay`, against explicit inputs.
///
/// Returns the Markdown to show, or `None`. Records `current_version` as
/// seen (in the user settings of `sources`) on a fresh install and whenever
/// it returns entries.
pub fn changelog_for_display(
    sources: &ConfigSources,
    has_messages: bool,
    current_version: &str,
    changelog: &str,
) -> Option<String> {
    if has_messages {
        return None;
    }
    let snapshot = crate::config::load_settings(&sources.user_only());
    let record = || {
        let _ = crate::config::save_user_setting(
            sources,
            LAST_CHANGELOG_VERSION_KEY,
            Value::String(current_version.to_string()),
        );
    };
    let Some(last) = snapshot
        .global()
        .get(LAST_CHANGELOG_VERSION_KEY)
        .and_then(Value::as_str)
        .map(str::to_string)
    else {
        record();
        return None;
    };
    let entries = parse_changelog(changelog);
    let fresh = new_entries(&entries, &last);
    if fresh.is_empty() {
        return None;
    }
    record();
    Some(
        fresh
            .iter()
            .map(|entry| entry.content.as_str())
            .collect::<Vec<_>>()
            .join("\n\n"),
    )
}

/// The version named by the first `## [x.y.z]` header of `markdown`.
fn first_version(markdown: &str) -> Option<String> {
    parse_changelog(markdown)
        .first()
        .map(|entry| format!("{}.{}.{}", entry.major, entry.minor, entry.patch))
}

/// Render the notice into the transcript, between borders like upstream.
pub fn push_notice(app: &mut App, markdown: &str, collapse: bool) {
    let width = usize::from(match app.viewport().0 {
        0 => 80,
        w => w,
    })
    .saturating_sub(2)
    .max(20);
    let border: StyledLine = vec![StyledSpan::new(
        "─".repeat(width),
        SpanStyle::fg(ThemeColor::Border),
    )];
    let mut lines: Vec<StyledLine> = vec![border.clone()];
    if collapse {
        let version =
            first_version(markdown).unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_string());
        lines.push(vec![
            StyledSpan::new(
                format!(" Updated to v{version}. Use "),
                SpanStyle::default(),
            ),
            StyledSpan::new("/changelog", SpanStyle::default().bold()),
            StyledSpan::new(" to view full changelog.", SpanStyle::default()),
        ]);
    } else {
        lines.push(vec![StyledSpan::new(
            " What's New",
            SpanStyle::fg(ThemeColor::Accent).bold(),
        )]);
        lines.push(Vec::new());
        for line in pi_tui::markdown::render_markdown_with_links(
            markdown.trim(),
            width - 1,
            app.hyperlinks(),
        ) {
            let mut row = vec![StyledSpan::new(" ", SpanStyle::default())];
            row.extend(line);
            lines.push(row);
        }
        lines.push(Vec::new());
    }
    lines.push(border);
    app.messages_mut().push_notice(lines);
}

/// The startup hook: show the bundled changelog's new entries unless the
/// session already has messages.
pub fn show_if_needed(app: &mut App, has_messages: bool) {
    let cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
    let sources = ConfigSources::discover(&cwd);
    let Some(markdown) = changelog_for_display(
        &sources,
        has_messages,
        env!("CARGO_PKG_VERSION"),
        BUNDLED_CHANGELOG,
    ) else {
        return;
    };
    let collapse = crate::config::load_settings(&sources)
        .merged()
        .get("collapseChangelog")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    push_notice(app, &markdown, collapse);
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOG: &str =
        "## [Unreleased]\n- wip\n## [0.3.0]\n- three\n## [0.2.0]\n- two\n## [0.1.0]\n- one\n";

    #[test]
    fn only_entries_newer_than_the_last_version_are_shown() {
        let entries = parse_changelog(LOG);
        let fresh = new_entries(&entries, "0.1.0");
        assert_eq!(fresh.len(), 2);
        assert!(new_entries(&entries, "0.3.0").is_empty());
        assert_eq!(first_version("## [0.3.0]\n- x").as_deref(), Some("0.3.0"));
    }

    #[test]
    fn a_fresh_install_records_the_version_and_shows_nothing() {
        let dir = std::env::temp_dir().join(format!("pi-changelog-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        let _ = std::fs::remove_file(&path);
        let sources = ConfigSources {
            user: Some(path.clone()),
            project: None,
        };
        assert_eq!(changelog_for_display(&sources, false, "0.2.0", LOG), None);
        let shown = changelog_for_display(&sources, false, "0.3.0", LOG).unwrap();
        assert!(shown.contains("0.3.0"));
        assert!(!shown.contains("- two"));
        assert_eq!(changelog_for_display(&sources, true, "0.4.0", LOG), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
