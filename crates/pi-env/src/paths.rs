//! Node's `path.posix` / `path.win32` rules of the remote system, as far as the environment needs them:
//! `resolve`, `join`, `basename`, `isAbsolute`.

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PathRules {
    Posix,
    Win32,
}

fn normalize_segments(path: &str, separators: &[char]) -> Vec<String> {
    let mut stack: Vec<String> = Vec::new();
    for segment in path.split(|c| separators.contains(&c)) {
        match segment {
            "" | "." => {}
            ".." => {
                if stack.last().is_some_and(|last| last != "..") {
                    stack.pop();
                } else {
                    stack.push("..".to_owned());
                }
            }
            other => stack.push(other.to_owned()),
        }
    }
    stack
}

/// Split a Windows path into its root (`C:\`, `C:`, `\\server\share\`, `\`) and the rest.
fn win_root(path: &str) -> (String, String) {
    let path = path.replace('/', "\\");
    let bytes = path.as_bytes();
    if let Some(unc) = path.strip_prefix("\\\\") {
        let mut parts = unc.splitn(3, '\\');
        let server = parts.next().unwrap_or("");
        let share = parts.next().unwrap_or("");
        if !server.is_empty() && !share.is_empty() {
            return (
                format!("\\\\{server}\\{share}\\"),
                parts.next().unwrap_or("").to_owned(),
            );
        }
        return ("\\".to_owned(), path[1..].to_owned());
    }
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        if bytes.get(2) == Some(&b'\\') {
            return (path[..3].to_owned(), path[3..].to_owned());
        }
        return (path[..2].to_owned(), path[2..].to_owned());
    }
    if let Some(rest) = path.strip_prefix('\\') {
        return ("\\".to_owned(), rest.to_owned());
    }
    (String::new(), path)
}

impl PathRules {
    pub fn separator(self) -> char {
        match self {
            PathRules::Posix => '/',
            PathRules::Win32 => '\\',
        }
    }

    pub fn is_absolute(self, path: &str) -> bool {
        match self {
            PathRules::Posix => path.starts_with('/'),
            PathRules::Win32 => {
                let (root, _) = win_root(path);
                root.ends_with('\\')
            }
        }
    }

    /// `path.normalize`: `.` and `..` resolved, repeated separators collapsed, trailing separators kept out
    /// (except for the root).
    pub fn normalize(self, path: &str) -> String {
        if path.is_empty() {
            return ".".to_owned();
        }
        match self {
            PathRules::Posix => {
                let absolute = path.starts_with('/');
                let mut segments = normalize_segments(path, &['/']);
                if absolute {
                    segments.retain(|segment| segment != "..");
                }
                let joined = segments.join("/");
                let trailing = path.ends_with('/') && !joined.is_empty();
                match (absolute, joined.is_empty()) {
                    (true, true) => "/".to_owned(),
                    (true, false) => format!("/{joined}{}", if trailing { "/" } else { "" }),
                    (false, true) => ".".to_owned(),
                    (false, false) => format!("{joined}{}", if trailing { "/" } else { "" }),
                }
            }
            PathRules::Win32 => {
                let (root, rest) = win_root(path);
                let mut segments = normalize_segments(&rest, &['\\']);
                if root.ends_with('\\') {
                    segments.retain(|segment| segment != "..");
                }
                let joined = segments.join("\\");
                if root.is_empty() && joined.is_empty() {
                    return ".".to_owned();
                }
                format!("{root}{joined}")
            }
        }
    }

    /// `path.resolve(base, path)` for an absolute `base`: the result has no trailing separator except at the root.
    pub fn resolve(self, base: &str, path: &str) -> String {
        match self {
            PathRules::Posix => {
                let combined = if path.starts_with('/') {
                    path.to_owned()
                } else {
                    format!("{base}/{path}")
                };
                let normalized = self.normalize(&combined);
                if normalized.len() > 1 {
                    normalized.trim_end_matches('/').to_owned()
                } else {
                    normalized
                }
            }
            PathRules::Win32 => {
                let (root, rest) = win_root(path);
                let combined = if root == "\\" {
                    let (base_root, _) = win_root(base);
                    let drive = base_root.trim_end_matches('\\');
                    format!("{drive}\\{rest}")
                } else if root.ends_with('\\') {
                    path.to_owned()
                } else if root.len() == 2 {
                    let (base_root, base_rest) = win_root(base);
                    if base_root.to_lowercase().starts_with(&root.to_lowercase()) {
                        format!("{base_root}{base_rest}\\{rest}")
                    } else {
                        format!("{root}\\{rest}")
                    }
                } else {
                    format!("{base}\\{path}")
                };
                let normalized = self.normalize(&combined);
                let (root, _) = win_root(&normalized);
                if normalized.len() > root.len() {
                    normalized.trim_end_matches('\\').to_owned()
                } else {
                    normalized
                }
            }
        }
    }

    /// `path.join`.
    pub fn join(self, parts: &[String]) -> String {
        let separator = self.separator().to_string();
        let joined = parts
            .iter()
            .filter(|part| !part.is_empty())
            .cloned()
            .collect::<Vec<_>>()
            .join(&separator);
        if joined.is_empty() {
            ".".to_owned()
        } else {
            self.normalize(&joined)
        }
    }

    /// `path.basename`.
    pub fn basename(self, path: &str) -> String {
        let separators: &[char] = match self {
            PathRules::Posix => &['/'],
            PathRules::Win32 => &['/', '\\'],
        };
        let path = match self {
            PathRules::Win32 => win_root(path).1,
            PathRules::Posix => path.to_owned(),
        };
        path.trim_end_matches(|c| separators.contains(&c))
            .rsplit(|c| separators.contains(&c))
            .next()
            .unwrap_or("")
            .to_owned()
    }
}

/// `fileURLToPath` for `file://` URLs; `None` for URLs Node rejects (non-local host on POSIX, encoded separators).
pub fn file_url_to_path(url: &str, windows: bool) -> Option<String> {
    let rest = url.strip_prefix("file://")?;
    let rest = rest.split(['?', '#']).next().unwrap_or(rest);
    let (host, path) = match rest.find('/') {
        Some(index) => (&rest[..index], &rest[index..]),
        None => (rest, ""),
    };
    let decoded = percent_decode(path)?;
    if windows {
        if !host.is_empty() && host != "localhost" {
            return Some(format!("\\\\{host}{}", decoded.replace('/', "\\")));
        }
        let trimmed = decoded.strip_prefix('/')?;
        let bytes = trimmed.as_bytes();
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            return Some(trimmed.replace('/', "\\"));
        }
        return None;
    }
    if !host.is_empty() && host != "localhost" {
        return None;
    }
    if path.to_lowercase().contains("%2f") {
        return None;
    }
    Some(decoded)
}

fn percent_decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let hex = text.get(index + 1..index + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(out).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn posix_rules() {
        let p = PathRules::Posix;
        assert_eq!(p.resolve("/a/b", "../c/./d/"), "/a/c/d");
        assert_eq!(p.resolve("/a", "/x//y"), "/x/y");
        assert_eq!(p.resolve("/", ".."), "/");
        assert_eq!(p.join(&["a".into(), "".into(), "../b".into()]), "b");
        assert_eq!(p.join(&[]), ".");
        assert_eq!(p.basename("/a/b.txt/"), "b.txt");
        assert!(p.is_absolute("/x") && !p.is_absolute("x"));
    }

    #[test]
    fn win32_rules() {
        let w = PathRules::Win32;
        assert_eq!(w.resolve("C:\\work", "a/b"), "C:\\work\\a\\b");
        assert_eq!(w.resolve("C:\\work", "D:\\x\\..\\y"), "D:\\y");
        assert_eq!(w.resolve("C:\\work", "\\z"), "C:\\z");
        assert_eq!(w.resolve("C:\\work", "C:rel"), "C:\\work\\rel");
        assert_eq!(w.basename("C:\\a\\b.txt"), "b.txt");
        assert!(w.is_absolute("C:\\a") && !w.is_absolute("C:a"));
    }

    #[test]
    fn file_urls() {
        assert_eq!(
            file_url_to_path("file:///a/b%20c", false).as_deref(),
            Some("/a/b c")
        );
        assert_eq!(file_url_to_path("file://host/a", false), None);
        assert_eq!(
            file_url_to_path("file:///C:/x/y", true).as_deref(),
            Some("C:\\x\\y")
        );
    }
}
