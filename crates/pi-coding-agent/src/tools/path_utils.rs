//! Path resolution shared by every built-in tool.
//!
//! Port of `core/tools/path-utils.ts` + the parts of `utils/paths.ts` it
//! uses. A tool path is normalized before it is resolved against the
//! **session** cwd (never the process cwd):
//!
//! 1. unicode space variants (NBSP, U+2000..U+200A, U+202F, U+205F, U+3000)
//!    become regular spaces,
//! 2. one leading `@` is stripped (models copy CLI `@file` mentions),
//! 3. on Windows, Git Bash / MSYS / WSL drive paths (`/c/x`) become `C:\x`,
//! 4. `~` and `~/…` expand to the home directory,
//! 5. `file://` URLs become filesystem paths,
//!
//! and the result is resolved lexically like Node's `path.resolve`: absolute
//! inputs are kept, relative ones are joined onto the cwd, and `.` / `..`
//! segments are collapsed. Absolute paths and `..` are allowed, as upstream.
//!
//! [`resolve_read_path`] additionally retries the macOS screenshot filename
//! variants upstream's `read` tool tries when the literal path is missing.

#![cfg(not(target_arch = "wasm32"))]

use std::path::{Component, Path, PathBuf};

use unicode_normalization::UnicodeNormalization;

const NARROW_NO_BREAK_SPACE: char = '\u{202F}';

fn is_unicode_space(c: char) -> bool {
    matches!(
        c,
        '\u{00A0}' | '\u{2000}'..='\u{200A}' | '\u{202F}' | '\u{205F}' | '\u{3000}'
    )
}

/// Normalize a tool path argument without resolving it (upstream
/// `expandPath`).
pub fn expand_path(input: &str) -> PathBuf {
    let mut normalized: String = input
        .chars()
        .map(|c| if is_unicode_space(c) { ' ' } else { c })
        .collect();
    if let Some(rest) = normalized.strip_prefix('@') {
        normalized = rest.to_string();
    }
    #[cfg(windows)]
    {
        normalized = normalize_windows_shell_path(&normalized);
    }

    if let Some(home) = crate::paths::home_dir() {
        if normalized == "~" {
            return home;
        }
        let tilde_child = normalized
            .strip_prefix("~/")
            .or_else(|| {
                if cfg!(windows) {
                    normalized.strip_prefix("~\\")
                } else {
                    None
                }
            })
            .map(str::to_string);
        if let Some(rest) = tilde_child {
            return home.join(rest);
        }
    }

    if normalized.starts_with("file://") {
        if let Some(path) = file_url_to_path(&normalized) {
            return path;
        }
    }

    PathBuf::from(normalized)
}

/// Resolve a tool path against the session `cwd` (upstream `resolveToCwd`).
pub fn resolve_to_cwd(input: &str, cwd: &Path) -> PathBuf {
    let expanded = expand_path(input);
    let joined = if expanded.is_absolute() {
        expanded
    } else {
        cwd.join(expanded)
    };
    lexical_normalize(&joined)
}

/// Resolve a path for `read`, falling back to the macOS screenshot name
/// variants when the literal path does not exist (upstream
/// `resolveReadPath`):
///
/// * `… 10.30.00 AM.png` → narrow no-break space before `AM` / `PM`,
/// * NFD normalization (macOS stores decomposed filenames),
/// * straight apostrophe → U+2019 (`Capture d’écran`),
/// * NFD + curly apostrophe combined.
pub fn resolve_read_path(input: &str, cwd: &Path) -> PathBuf {
    let resolved = resolve_to_cwd(input, cwd);
    if resolved.exists() {
        return resolved;
    }
    let text = resolved.to_string_lossy().into_owned();

    let am_pm = macos_screenshot_variant(&text);
    if am_pm != text && Path::new(&am_pm).exists() {
        return PathBuf::from(am_pm);
    }
    let nfd: String = text.nfd().collect();
    if nfd != text && Path::new(&nfd).exists() {
        return PathBuf::from(nfd);
    }
    let curly = text.replace('\'', "\u{2019}");
    if curly != text && Path::new(&curly).exists() {
        return PathBuf::from(curly);
    }
    let nfd_curly = nfd.replace('\'', "\u{2019}");
    if nfd_curly != text && Path::new(&nfd_curly).exists() {
        return PathBuf::from(nfd_curly);
    }
    resolved
}

/// ` AM.` / ` PM.` (case-insensitive) → narrow no-break space before the
/// meridiem, like `filePath.replace(/ (AM|PM)\./gi, "\u202F$1.")`.
fn macos_screenshot_variant(path: &str) -> String {
    let chars: Vec<char> = path.chars().collect();
    let mut out = String::with_capacity(path.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == ' ' && i + 3 < chars.len() {
            let a = chars[i + 1];
            let m = chars[i + 2];
            if matches!(a, 'A' | 'a' | 'P' | 'p') && matches!(m, 'M' | 'm') && chars[i + 3] == '.' {
                out.push(NARROW_NO_BREAK_SPACE);
                out.push(a);
                out.push(m);
                out.push('.');
                i += 4;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// Collapse `.` / `..` and redundant separators without touching the
/// filesystem, like Node's `path.resolve` on an absolute input. `..` above
/// the root stays at the root.
pub fn lexical_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                let popped =
                    matches!(out.components().next_back(), Some(Component::Normal(_))) && out.pop();
                if !popped && !out.has_root() {
                    out.push("..");
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    if out.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        out
    }
}

/// `fileURLToPath` for the `file://` URLs a model might paste.
fn file_url_to_path(url: &str) -> Option<PathBuf> {
    let rest = url.strip_prefix("file://")?;
    // `file:///abs` (empty host) or `file://localhost/abs`.
    let path_part = if rest.starts_with('/') {
        rest
    } else {
        let slash = rest.find('/')?;
        let host = &rest[..slash];
        if !host.eq_ignore_ascii_case("localhost") {
            return None;
        }
        &rest[slash..]
    };
    let path_part = path_part.split(['?', '#']).next().unwrap_or(path_part);
    let decoded = percent_decode(path_part)?;
    #[cfg(windows)]
    {
        // `/C:/x` → `C:\x`.
        let trimmed = decoded.strip_prefix('/').unwrap_or(&decoded);
        return Some(PathBuf::from(trimmed.replace('/', "\\")));
    }
    #[cfg(not(windows))]
    Some(PathBuf::from(decoded))
}

fn percent_decode(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let escaped = (bytes[i] == b'%' && i + 2 < bytes.len())
            .then(|| std::str::from_utf8(&bytes[i + 1..i + 3]).ok())
            .flatten()
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        if let Some(value) = escaped {
            out.push(value);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// Convert Git Bash, MSYS, Cygwin and WSL drive paths to native Windows form
/// (upstream `normalizeWindowsShellPath`).
#[cfg(windows)]
fn normalize_windows_shell_path(path: &str) -> String {
    if !path.starts_with('/') || path.starts_with("//") || path.contains('\\') {
        return path.to_string();
    }
    let rest = &path[1..];
    let rest = rest
        .strip_prefix("mnt/")
        .or_else(|| rest.strip_prefix("cygdrive/"))
        .unwrap_or(rest);
    let mut chars = rest.chars();
    let Some(drive) = chars.next().filter(char::is_ascii_alphabetic) else {
        return path.to_string();
    };
    let after = chars.as_str();
    if after.is_empty() {
        return format!("{}:\\", drive.to_ascii_uppercase());
    }
    let Some(suffix) = after.strip_prefix('/') else {
        return path.to_string();
    };
    format!(
        "{}:\\{}",
        drive.to_ascii_uppercase(),
        suffix.replace('/', "\\")
    )
}

/// `path` relative to `root` with POSIX separators, or `None` when `path` is
/// not inside `root`. An empty relative path (the root itself) is `""`.
pub fn posix_relative(root: &Path, path: &Path) -> Option<String> {
    let rel = path.strip_prefix(root).ok()?;
    let parts: Vec<String> = rel
        .components()
        .filter_map(|component| match component {
            Component::Normal(part) => Some(part.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect();
    Some(parts.join("/"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_paths_resolve_against_the_given_cwd() {
        let cwd = Path::new("/work/project");
        assert_eq!(
            resolve_to_cwd("src/lib.rs", cwd),
            PathBuf::from("/work/project/src/lib.rs")
        );
        assert_eq!(resolve_to_cwd(".", cwd), PathBuf::from("/work/project"));
        assert_eq!(resolve_to_cwd("", cwd), PathBuf::from("/work/project"));
    }

    #[test]
    fn absolute_and_parent_paths_are_allowed() {
        let cwd = Path::new("/work/project");
        assert_eq!(
            resolve_to_cwd("/etc/hosts", cwd),
            PathBuf::from("/etc/hosts")
        );
        assert_eq!(
            resolve_to_cwd("../other", cwd),
            PathBuf::from("/work/other")
        );
        assert_eq!(
            resolve_to_cwd("a/./b/../c", cwd),
            PathBuf::from("/work/project/a/c")
        );
    }

    #[test]
    fn at_prefix_and_unicode_spaces_are_normalized() {
        let cwd = Path::new("/w");
        assert_eq!(
            resolve_to_cwd("@src/a.rs", cwd),
            PathBuf::from("/w/src/a.rs")
        );
        assert_eq!(
            resolve_to_cwd("my\u{00A0}file.txt", cwd),
            PathBuf::from("/w/my file.txt")
        );
    }

    #[test]
    fn file_urls_become_paths() {
        let cwd = Path::new("/w");
        assert_eq!(
            resolve_to_cwd("file:///tmp/a%20b.txt", cwd),
            PathBuf::from("/tmp/a b.txt")
        );
    }

    #[test]
    fn screenshot_variant_inserts_narrow_nbsp() {
        assert_eq!(
            macos_screenshot_variant("/x/Screenshot 10.30.00 AM.png"),
            "/x/Screenshot 10.30.00\u{202F}AM.png"
        );
        assert_eq!(macos_screenshot_variant("/x/plain.png"), "/x/plain.png");
    }

    #[test]
    fn posix_relative_reports_inside_paths_only() {
        let root = Path::new("/w");
        assert_eq!(
            posix_relative(root, Path::new("/w/a/b")),
            Some("a/b".into())
        );
        assert_eq!(posix_relative(root, Path::new("/w")), Some(String::new()));
        assert_eq!(posix_relative(root, Path::new("/x")), None);
    }
}
