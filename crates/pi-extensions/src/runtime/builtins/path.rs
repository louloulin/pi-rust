//! `node:path`, POSIX flavour — a port of Node's own `lib/path.js`.
//!
//! The prelude used to carry a hand-written approximation of this module.
//! It moved here because `path` is pure string maths over the caller's own
//! arguments — nothing about it needs a JavaScript engine — and because
//! the approximation was *not* Node: `dirname("//a//")` answered `"//a"`
//! where Node answers `"//"`, `extname("..")` answered `"."` where Node
//! answers `""`, and `relative("/a", "b")` did not resolve `b` against the
//! working directory at all. Porting Node's algorithm makes the module
//! *more* compatible than the JavaScript it replaces.
//!
//! The port is verified differentially: `tests/node_path.rs` replays
//! `tests/fixtures/path_posix_node24.json` — the output of Node v24.16.0's
//! `path.posix` over the same inputs — through a real extension import.

use super::VirtualModule;

/// The module this file implements.
pub(crate) const MODULE: VirtualModule = VirtualModule {
    specifier: "node:path",
    aliases: &["path"],
    exports: EXPORTS,
    install_script: INSTALL_SCRIPT,
};

/// Names the published object carries. `default` is not here: the ESM
/// facade declares its own.
pub(crate) const EXPORTS: &[&str] = &[
    "sep",
    "delimiter",
    "normalize",
    "join",
    "resolve",
    "dirname",
    "basename",
    "extname",
    "isAbsolute",
    "relative",
    "parse",
    "format",
    "posix",
    "win32",
];

/// The object the host publishes at boot.
///
/// Every function is one bridge call: the argument validation that Node
/// does with a `TypeError` stays here (the bridge reports failures as
/// `Error` with a `code`, which is the wrong shape for a type error), and
/// the algorithm is on the Rust side.
const INSTALL_SCRIPT: &str = r#"
(() => {
  const call = (op, args) => globalThis.__pi_node_call(op, args);
  function assertPath(p) {
    if (typeof p !== "string") {
      throw new TypeError("Path must be a string. Received " + typeof p);
    }
  }
  function assertPaths(parts) {
    for (const part of parts) assertPath(part);
  }
  function join(...parts) {
    assertPaths(parts);
    return call("path.join", { parts: parts });
  }
  function resolve(...parts) {
    assertPaths(parts);
    // Node resolves against `process.cwd()`; this host answers that with
    // the working directory the extension was handed (`_pi_cwd`), and
    // falls back to the host process's own directory.
    const cwd =
      typeof globalThis._pi_cwd === "string" && globalThis._pi_cwd ? globalThis._pi_cwd : null;
    return call("path.resolve", { parts: parts, cwd: cwd });
  }
  function normalize(path) {
    assertPath(path);
    return call("path.normalize", { path: path });
  }
  function dirname(path) {
    assertPath(path);
    return call("path.dirname", { path: path });
  }
  function basename(path, suffix) {
    assertPath(path);
    if (suffix !== undefined && typeof suffix !== "string") {
      throw new TypeError("The 'suffix' argument must be of type string");
    }
    return call("path.basename", { path: path, suffix: suffix === undefined ? null : suffix });
  }
  function extname(path) {
    assertPath(path);
    return call("path.extname", { path: path });
  }
  function isAbsolute(path) {
    assertPath(path);
    return call("path.isAbsolute", { path: path });
  }
  function relative(from, to) {
    assertPath(from);
    assertPath(to);
    const cwd =
      typeof globalThis._pi_cwd === "string" && globalThis._pi_cwd ? globalThis._pi_cwd : null;
    return call("path.relative", { from: from, to: to, cwd: cwd });
  }
  function parse(path) {
    assertPath(path);
    return call("path.parse", { path: path });
  }
  function format(pathObject) {
    if (typeof pathObject !== "object" || pathObject === null) {
      throw new TypeError("The 'pathObject' argument must be of type object");
    }
    const pick = (name) => (typeof pathObject[name] === "string" ? pathObject[name] : "");
    return call("path.format", {
      root: pick("root"),
      dir: pick("dir"),
      base: pick("base"),
      ext: pick("ext"),
      name: pick("name"),
    });
  }

  // `path.win32` is the same twelve functions over Windows rules. It is
  // a second object rather than a flag on the first because node's is:
  // `path.win32.posix === path.posix` and `path.win32.win32 ===
  // path.win32`, and packages compare those identities.
  function winResolve(...parts) {
    assertPaths(parts);
    const cwd =
      typeof globalThis._pi_cwd === "string" && globalThis._pi_cwd ? globalThis._pi_cwd : null;
    return call("path.win32.resolve", { parts: parts, cwd: cwd });
  }
  function winNormalize(path) {
    assertPath(path);
    return call("path.win32.normalize", { path: path });
  }
  function winJoin(...parts) {
    assertPaths(parts);
    return call("path.win32.join", { parts: parts });
  }
  function winDirname(path) {
    assertPath(path);
    return call("path.win32.dirname", { path: path });
  }
  function winBasename(path, suffix) {
    assertPath(path);
    if (suffix !== undefined && typeof suffix !== "string") {
      throw new TypeError("The 'suffix' argument must be of type string");
    }
    return call("path.win32.basename", { path: path, suffix: suffix === undefined ? null : suffix });
  }
  function winExtname(path) {
    assertPath(path);
    return call("path.win32.extname", { path: path });
  }
  function winIsAbsolute(path) {
    assertPath(path);
    return call("path.win32.isAbsolute", { path: path });
  }
  function winRelative(from, to) {
    assertPath(from);
    assertPath(to);
    const cwd =
      typeof globalThis._pi_cwd === "string" && globalThis._pi_cwd ? globalThis._pi_cwd : null;
    return call("path.win32.relative", { from: from, to: to, cwd: cwd });
  }
  function winParse(path) {
    assertPath(path);
    return call("path.win32.parse", { path: path });
  }
  function winFormat(pathObject) {
    if (typeof pathObject !== "object" || pathObject === null) {
      throw new TypeError("The 'pathObject' argument must be of type object");
    }
    const pick = (name) => (typeof pathObject[name] === "string" ? pathObject[name] : "");
    return call("path.win32.format", {
      root: pick("root"),
      dir: pick("dir"),
      base: pick("base"),
      ext: pick("ext"),
      name: pick("name"),
    });
  }

  const mod = {
    sep: "/",
    delimiter: ":",
    normalize: normalize,
    join: join,
    resolve: resolve,
    dirname: dirname,
    basename: basename,
    extname: extname,
    isAbsolute: isAbsolute,
    relative: relative,
    parse: parse,
    format: format,
  };
  mod.posix = mod;
  mod.default = mod;

  const modWin32 = {
    sep: "\\",
    delimiter: ";",
    normalize: winNormalize,
    join: winJoin,
    resolve: winResolve,
    dirname: winDirname,
    basename: winBasename,
    extname: winExtname,
    isAbsolute: winIsAbsolute,
    relative: winRelative,
    parse: winParse,
    format: winFormat,
    toNamespacedPath: function toNamespacedPath(path) {
      // Node does not validate here: a non-string or an empty string
      // comes straight back out.
      if (typeof path !== "string" || path.length === 0) return path;
      const cwd =
        typeof globalThis._pi_cwd === "string" && globalThis._pi_cwd ? globalThis._pi_cwd : null;
      return call("path.win32.toNamespacedPath", { path: path, cwd: cwd });
    },
  };
  // Node's own name for `toNamespacedPath`, assigned at the bottom of
  // `lib/path.js` on both flavours. Some packages reach for it directly.
  modWin32._makeLong = modWin32.toNamespacedPath;
  modWin32.win32 = modWin32;
  modWin32.posix = mod;
  mod.win32 = modWin32;
  // Not frozen: Node's builtin namespaces are plain mutable objects and the
  // npm ecosystem patches them (`graceful-fs` replaces `fs.close`).
  globalThis.__pi_virtual_modules["node:path"] = mod;
  globalThis.__pi_virtual_modules["path"] = mod;
})();
"#;

/// A path split the way `path.parse` reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ParsedPath {
    /// `/` for an absolute path, `""` otherwise.
    pub(crate) root: String,
    /// Everything before the basename, without its trailing separator.
    pub(crate) dir: String,
    /// The last component, extension included.
    pub(crate) base: String,
    /// The extension, dot included, or `""`.
    pub(crate) ext: String,
    /// The last component without its extension.
    pub(crate) name: String,
}

impl ParsedPath {
    /// Every field empty — what `path.parse("")` answers.
    ///
    /// The Windows port builds one of these before it knows the path has
    /// a root, so that a path which turns out to be a bare drive root
    /// (`parse("C:")`) can return early with `root` and `dir` set and
    /// nothing else.
    pub(crate) fn empty() -> Self {
        ParsedPath {
            root: String::new(),
            dir: String::new(),
            base: String::new(),
            ext: String::new(),
            name: String::new(),
        }
    }
}

/// `path.join` — `normalize` over the non-empty arguments.
pub(crate) fn join(parts: &[String]) -> String {
    if parts.is_empty() {
        return ".".to_string();
    }
    let mut joined: Vec<&str> = Vec::with_capacity(parts.len());
    for part in parts {
        if !part.is_empty() {
            joined.push(part);
        }
    }
    if joined.is_empty() {
        return ".".to_string();
    }
    normalize(&joined.join("/"))
}

/// `path.resolve` — right to left until an absolute part, then normalised.
///
/// `cwd` is the directory a relative result is resolved against; `None`
/// means the host process's own working directory, which is what
/// `process.cwd()` reports. An empty `cwd` is never passed in — the script
/// sends `null` rather than `""` so the fallback is unambiguous.
pub(crate) fn resolve(parts: &[String], cwd: Option<&str>) -> String {
    let cwd = match cwd {
        Some(cwd) => cwd.to_string(),
        None => std::env::current_dir()
            .map(|dir| dir.to_string_lossy().to_string())
            .unwrap_or_else(|_| "/".to_string()),
    };

    // Node's fast path, kept because it is observable: `path.resolve()` and
    // `path.resolve("")` answer the working directory *verbatim*, without
    // normalising it.
    if (parts.is_empty() || (parts.len() == 1 && (parts[0].is_empty() || parts[0] == ".")))
        && cwd.starts_with('/')
    {
        return cwd;
    }

    let mut resolved_path = String::new();
    let mut resolved_absolute = false;
    for part in parts.iter().rev() {
        if resolved_absolute {
            break;
        }
        if part.is_empty() {
            continue;
        }
        resolved_path = format!("{part}/{resolved_path}");
        resolved_absolute = part.starts_with('/');
    }
    if !resolved_absolute {
        resolved_path = format!("{cwd}/{resolved_path}");
        resolved_absolute = cwd.starts_with('/');
    }

    let normalized = normalize_string(&resolved_path, !resolved_absolute);
    if resolved_absolute {
        format!("/{normalized}")
    } else if normalized.is_empty() {
        ".".to_string()
    } else {
        normalized
    }
}

/// `path.normalize`.
pub(crate) fn normalize(path: &str) -> String {
    if path.is_empty() {
        return ".".to_string();
    }
    let is_absolute = path.starts_with('/');
    let trailing_separator = path.ends_with('/');
    let mut body = normalize_string(path, !is_absolute);
    if body.is_empty() {
        if is_absolute {
            return "/".to_string();
        }
        return if trailing_separator {
            "./".to_string()
        } else {
            ".".to_string()
        };
    }
    if trailing_separator {
        body.push('/');
    }
    if is_absolute {
        format!("/{body}")
    } else {
        body
    }
}

/// `path.dirname`, including Node's `hasRoot && end === 1` quirk that makes
/// `dirname("//a//")` answer `"//"` rather than `"//a"`.
pub(crate) fn dirname(path: &str) -> String {
    if path.is_empty() {
        return ".".to_string();
    }
    let bytes = path.as_bytes();
    let has_root = path.starts_with('/');
    let mut end: i64 = -1;
    let mut matched_slash = true;
    let mut index = path.len() as i64 - 1;
    while index >= 1 {
        let i = index as usize;
        if bytes[i] == b'/' {
            if !matched_slash {
                end = index;
                break;
            }
        } else {
            matched_slash = false;
        }
        index -= 1;
    }
    if end == -1 {
        return if has_root {
            "/".to_string()
        } else {
            ".".to_string()
        };
    }
    if has_root && end == 1 {
        return "//".to_string();
    }
    path[..end as usize].to_string()
}

/// `path.basename`, with Node's suffix-matching branch.
pub(crate) fn basename(path: &str, suffix: Option<&str>) -> String {
    let bytes = path.as_bytes();
    let len = path.len();
    let mut start = 0usize;
    let mut end: i64 = -1;
    let mut matched_slash = true;

    let suffix = suffix.filter(|suffix| !suffix.is_empty() && suffix.len() <= len);
    if let Some(suffix) = suffix {
        if suffix == path {
            return String::new();
        }
        let suffix_bytes = suffix.as_bytes();
        let mut ext_index: i64 = suffix.len() as i64 - 1;
        let mut first_non_slash_end: i64 = -1;
        let mut index = len as i64 - 1;
        while index >= 0 {
            let i = index as usize;
            let code = bytes[i];
            if code == b'/' {
                if !matched_slash {
                    start = i + 1;
                    break;
                }
            } else {
                if first_non_slash_end == -1 {
                    matched_slash = false;
                    first_non_slash_end = index + 1;
                }
                if ext_index >= 0 {
                    if code == suffix_bytes[ext_index as usize] {
                        ext_index -= 1;
                        if ext_index == -1 {
                            end = index;
                        }
                    } else {
                        ext_index = -1;
                        end = first_non_slash_end;
                    }
                }
            }
            index -= 1;
        }
        if start as i64 == end {
            end = first_non_slash_end;
        } else if end == -1 {
            end = len as i64;
        }
        return path[start..end as usize].to_string();
    }

    let mut index = len as i64 - 1;
    while index >= 0 {
        let i = index as usize;
        if bytes[i] == b'/' {
            if !matched_slash {
                start = i + 1;
                break;
            }
        } else if end == -1 {
            matched_slash = false;
            end = index + 1;
        }
        index -= 1;
    }
    if end == -1 {
        return String::new();
    }
    path[start..end as usize].to_string()
}

/// `path.extname`, including the `..` and trailing-dot rules.
pub(crate) fn extname(path: &str) -> String {
    let bytes = path.as_bytes();
    let mut start_dot: i64 = -1;
    let mut start_part: i64 = 0;
    let mut end: i64 = -1;
    let mut matched_slash = true;
    let mut pre_dot_state: i32 = 0;
    let mut index = path.len() as i64 - 1;
    while index >= 0 {
        let i = index as usize;
        let code = bytes[i];
        if code == b'/' {
            if !matched_slash {
                start_part = index + 1;
                break;
            }
            index -= 1;
            continue;
        }
        if end == -1 {
            matched_slash = false;
            end = index + 1;
        }
        if code == b'.' {
            if start_dot == -1 {
                start_dot = index;
            } else if pre_dot_state != 1 {
                pre_dot_state = 1;
            }
        } else if start_dot != -1 {
            pre_dot_state = -1;
        }
        index -= 1;
    }
    if start_dot == -1
        || end == -1
        || pre_dot_state == 0
        || (pre_dot_state == 1 && start_dot == end - 1 && start_dot == start_part + 1)
    {
        return String::new();
    }
    path[start_dot as usize..end as usize].to_string()
}

/// `path.isAbsolute`.
pub(crate) fn is_absolute(path: &str) -> bool {
    path.starts_with('/')
}

/// `path.relative` — both sides resolved first, exactly as Node does.
pub(crate) fn relative(from: &str, to: &str, cwd: Option<&str>) -> String {
    if from == to {
        return String::new();
    }
    let from = resolve(&[from.to_string()], cwd);
    let to = resolve(&[to.to_string()], cwd);
    if from == to {
        return String::new();
    }

    let from_start = 1usize;
    let from_end = from.len();
    let from_len = from_end - from_start;
    let to_start = 1usize;
    let to_len = to.len() - to_start;

    let length = if from_len < to_len { from_len } else { to_len };
    let from_bytes = from.as_bytes();
    let to_bytes = to.as_bytes();
    let mut last_common_sep: i64 = -1;
    let mut index = 0usize;
    while index < length {
        let from_code = from_bytes[from_start + index];
        if from_code != to_bytes[to_start + index] {
            break;
        }
        if from_code == b'/' {
            last_common_sep = index as i64;
        }
        index += 1;
    }
    if index == length {
        if to_len > length {
            if to_bytes[to_start + index] == b'/' {
                return to[to_start + index + 1..].to_string();
            }
            if index == 0 {
                return to[to_start + index..].to_string();
            }
        } else if from_len > length {
            if from_bytes[from_start + index] == b'/' {
                last_common_sep = index as i64;
            } else if index == 0 {
                last_common_sep = 0;
            }
        }
    }

    let mut out = String::new();
    let mut cursor = (from_start as i64 + last_common_sep + 1) as usize;
    while cursor <= from_end {
        if cursor == from_end || from_bytes[cursor] == b'/' {
            out.push_str(if out.is_empty() { ".." } else { "/.." });
        }
        cursor += 1;
    }
    let tail = &to[(to_start as i64 + last_common_sep) as usize..];
    format!("{out}{tail}")
}

/// `path.parse`.
pub(crate) fn parse(path: &str) -> ParsedPath {
    let mut parsed = ParsedPath {
        root: String::new(),
        dir: String::new(),
        base: String::new(),
        ext: String::new(),
        name: String::new(),
    };
    if path.is_empty() {
        return parsed;
    }
    let bytes = path.as_bytes();
    let is_absolute = path.starts_with('/');
    let start = if is_absolute {
        parsed.root = "/".to_string();
        1usize
    } else {
        0usize
    };

    let mut start_dot: i64 = -1;
    let mut start_part: i64 = 0;
    let mut end: i64 = -1;
    let mut matched_slash = true;
    let mut pre_dot_state: i32 = 0;
    let mut index = path.len() as i64 - 1;
    while index >= start as i64 {
        let i = index as usize;
        let code = bytes[i];
        if code == b'/' {
            if !matched_slash {
                start_part = index + 1;
                break;
            }
            index -= 1;
            continue;
        }
        if end == -1 {
            matched_slash = false;
            end = index + 1;
        }
        if code == b'.' {
            if start_dot == -1 {
                start_dot = index;
            } else if pre_dot_state != 1 {
                pre_dot_state = 1;
            }
        } else if start_dot != -1 {
            pre_dot_state = -1;
        }
        index -= 1;
    }

    if end != -1 {
        let base_start = if start_part == 0 && is_absolute {
            1
        } else {
            start_part as usize
        };
        if start_dot == -1
            || pre_dot_state == 0
            || (pre_dot_state == 1 && start_dot == end - 1 && start_dot == start_part + 1)
        {
            let base = path[base_start..end as usize].to_string();
            parsed.base = base.clone();
            parsed.name = base;
        } else {
            parsed.name = path[base_start..start_dot as usize].to_string();
            parsed.base = path[base_start..end as usize].to_string();
            parsed.ext = path[start_dot as usize..end as usize].to_string();
        }
    }

    if start_part > 0 {
        parsed.dir = path[..start_part as usize - 1].to_string();
    } else if is_absolute {
        parsed.dir = "/".to_string();
    }
    parsed
}

/// `path.format`.
pub(crate) fn format(root: &str, dir: &str, base: &str, ext: &str, name: &str) -> String {
    let dir = if !dir.is_empty() { dir } else { root };
    let base = if !base.is_empty() {
        base.to_string()
    } else {
        let ext = if ext.is_empty() {
            String::new()
        } else if ext.starts_with('.') {
            ext.to_string()
        } else {
            format!(".{ext}")
        };
        format!("{name}{ext}")
    };
    if dir.is_empty() {
        return base;
    }
    if dir == root {
        format!("{dir}{base}")
    } else {
        format!("{dir}/{base}")
    }
}

/// Node's `normalizeString` with the POSIX separator.
///
/// Equivalent to splitting on `/`, dropping `.` and empty segments, and
/// resolving `..` against the segment before it — with `..` kept when
/// there is nothing to consume and `allow_above_root` is set.
fn normalize_string(path: &str, allow_above_root: bool) -> String {
    let mut segments: Vec<&str> = Vec::new();
    for segment in path.split('/') {
        match segment {
            "" | "." => {}
            ".." => match segments.last() {
                Some(last) if *last != ".." => {
                    segments.pop();
                }
                _ if allow_above_root => segments.push(".."),
                _ => {}
            },
            other => segments.push(other),
        }
    }
    segments.join("/")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Expectations in this module come from Node v24.16.0's `path.posix`;
    /// the full table is replayed through the live module in
    /// `tests/node_path.rs`.
    #[test]
    fn normalize_matches_node() {
        let cases = [
            ("", "."),
            (".", "."),
            ("/", "/"),
            ("//", "/"),
            ("///", "/"),
            ("/a/b/", "/a/b/"),
            ("/a/./b/../c//", "/a/c/"),
            ("a/b/../../c", "c"),
            ("../a", "../a"),
            ("a/..", "."),
            ("a/../..", ".."),
            ("/..", "/"),
            ("/../..", "/"),
            ("a//b", "a/b"),
            ("./", "./"),
            ("..", ".."),
            ("a/b////", "a/b/"),
            ("/a//b//", "/a/b/"),
            ("/.", "/"),
            ("/..", "/"),
            ("a/.", "a"),
            ("a/..b", "a/..b"),
            ("...", "..."),
            ("a/.../b", "a/.../b"),
            (".hidden", ".hidden"),
        ];
        for (input, expected) in cases {
            assert_eq!(normalize(input), expected, "normalize({input:?})");
        }
    }

    #[test]
    fn dirname_keeps_nodes_double_slash_quirk() {
        let cases = [
            ("", "."),
            (".", "."),
            ("/", "/"),
            ("//", "/"),
            ("///", "/"),
            ("/a", "/"),
            ("/a/b", "/a"),
            ("a", "."),
            ("a/b", "a"),
            ("a/", "."),
            ("a//", "."),
            ("/a/", "/"),
            ("a/b/", "a"),
            ("//a//", "//"),
            ("///a", "//"),
            ("a//b", "a/"),
            ("/a//b//", "/a/"),
            ("/a/b/", "/a"),
            ("a.b", "."),
            ("/a.b/c", "/a.b"),
        ];
        for (input, expected) in cases {
            assert_eq!(dirname(input), expected, "dirname({input:?})");
        }
    }

    #[test]
    fn basename_and_extname_match_node() {
        assert_eq!(basename("a/b/c.txt", None), "c.txt");
        assert_eq!(basename("a/b/c.txt", Some(".txt")), "c");
        assert_eq!(basename("a/b/c.txt", Some("txt")), "c.");
        assert_eq!(basename("/", Some("/")), "");
        assert_eq!(basename("", Some("")), "");
        assert_eq!(basename("a/", None), "a");
        assert_eq!(basename("/a/", None), "a");
        assert_eq!(basename("a.b.c", Some(".c")), "a.b");
        assert_eq!(basename("//", None), "");
        assert_eq!(basename("//", Some("/")), "//");
        assert_eq!(basename("//", Some("//")), "");
        assert_eq!(basename("a.txt", Some("a.txt")), "");

        assert_eq!(extname(""), "");
        assert_eq!(extname("."), "");
        assert_eq!(extname("a"), "");
        assert_eq!(extname("a."), ".");
        assert_eq!(extname(".a"), "");
        assert_eq!(extname("a.txt"), ".txt");
        assert_eq!(extname("/a/b/c.tar.gz"), ".gz");
        assert_eq!(extname("a/b.c."), ".");
        assert_eq!(extname(".hidden"), "");
        assert_eq!(extname("a.hidden"), ".hidden");
        assert_eq!(extname("a/b/.hidden.txt"), ".txt");
        assert_eq!(extname("a/b/"), "");
        assert_eq!(extname("a/.."), "");
        assert_eq!(extname("a.b/c"), "");
    }

    #[test]
    fn join_and_is_absolute_match_node() {
        let join_cases: &[(&[&str], &str)] = &[
            (&["a", "b"], "a/b"),
            (&["/a", "b"], "/a/b"),
            (&["a/", "/b"], "a/b"),
            (&[""], "."),
            (&["", ""], "."),
            (&["a", ""], "a"),
            (&["/"], "/"),
            (&["a", "..", ".."], ".."),
            (&["a", "../b"], "b"),
            (&["/a", "/b"], "/a/b"),
            (&["a", "", "b"], "a/b"),
        ];
        for (parts, expected) in join_cases {
            let owned: Vec<String> = parts.iter().map(|part| part.to_string()).collect();
            assert_eq!(join(&owned), *expected, "join({parts:?})");
        }
        assert!(is_absolute("/a"));
        assert!(!is_absolute("a"));
        assert!(!is_absolute(""));
    }

    #[test]
    fn resolve_uses_the_working_directory_it_is_given() {
        let cwd = Some("/private/tmp");
        let resolve_cases: &[(&[&str], &str)] = &[
            (&["a", "b"], "/private/tmp/a/b"),
            (&["/a", "b"], "/a/b"),
            (&["/a", "/b"], "/b"),
            (&["..", "a"], "/private/a"),
            (&["/", ".."], "/"),
            (&[""], "/private/tmp"),
            (&["a", "", "b"], "/private/tmp/a/b"),
            (&["/a", ""], "/a"),
            (&[], "/private/tmp"),
            (&["./a", "../b"], "/private/tmp/b"),
            (&["/a/b", "../../../c"], "/c"),
        ];
        for (parts, expected) in resolve_cases {
            let owned: Vec<String> = parts.iter().map(|part| part.to_string()).collect();
            assert_eq!(resolve(&owned, cwd), *expected, "resolve({parts:?})");
        }
    }

    #[test]
    fn relative_resolves_both_sides_like_node() {
        let cwd = Some("/private/tmp");
        let cases: &[(&str, &str, &str)] = &[
            ("/a", "/b", "../b"),
            ("/a/b", "/a/c", "../c"),
            ("/a", "/a/b/c", "b/c"),
            ("a", "b", "../b"),
            ("a/b", "a/b/c", "c"),
            ("/a", "/a", ""),
            ("/a/b", "/a/b", ""),
            ("/a/b/c", "/a/x/y", "../../x/y"),
            ("/a", "b", "../private/tmp/b"),
            ("a", "/b", "../../../b"),
            (".", ".", ""),
            ("/a/b/", "/a/b/", ""),
            ("/a/./b", "/a/b", ""),
            ("", "", ""),
            ("/a", "/a/", ""),
            ("../a", "../b", "../b"),
        ];
        for (from, to, expected) in cases {
            assert_eq!(
                relative(from, to, cwd),
                *expected,
                "relative({from:?}, {to:?})"
            );
        }
    }

    #[test]
    fn parse_and_format_match_node() {
        let parsed = parse("/a/b/c.txt");
        assert_eq!(parsed.root, "/");
        assert_eq!(parsed.dir, "/a/b");
        assert_eq!(parsed.base, "c.txt");
        assert_eq!(parsed.ext, ".txt");
        assert_eq!(parsed.name, "c");

        let parsed = parse("a/b/c.tar.gz");
        assert_eq!(parsed.root, "");
        assert_eq!(parsed.dir, "a/b");
        assert_eq!(parsed.base, "c.tar.gz");
        assert_eq!(parsed.ext, ".gz");
        assert_eq!(parsed.name, "c.tar");

        let parsed = parse("/");
        assert_eq!(parsed.root, "/");
        assert_eq!(parsed.dir, "/");
        assert_eq!(parsed.base, "");
        assert_eq!(parsed.name, "");

        let parsed = parse("//a/b");
        assert_eq!(parsed.root, "/");
        assert_eq!(parsed.dir, "//a");
        assert_eq!(parsed.base, "b");

        let parsed = parse(".hidden");
        assert_eq!(parsed.dir, "");
        assert_eq!(parsed.base, ".hidden");
        assert_eq!(parsed.ext, "");

        // `root` here is `pathObject.root`, and `dir` is `pathObject.dir`:
        // an empty `dir` falls back to `root`, and a `dir` *equal* to `root`
        // is joined without a separator, which is why `{dir: "/", base: "a"}`
        // answers `"//a"` in Node and not `"/a"`.
        assert_eq!(format("/", "/a", "b.txt", "", ""), "/a/b.txt");
        assert_eq!(format("/", "/a", "", ".txt", "b"), "/a/b.txt");
        assert_eq!(format("/", "", "", ".txt", "b"), "/b.txt");
        assert_eq!(format("/", "", "", "", "b"), "/b");
        assert_eq!(format("/", "/", "a", "", ""), "/a");
        assert_eq!(format("/", "", "", "txt", "b"), "/b.txt");
        assert_eq!(format("/", "/a", "", "", ""), "/a/");
        assert_eq!(format("/", "", "", "", ""), "/");
        assert_eq!(format("", "/a", "", "", ""), "/a/");
        assert_eq!(format("", "", "", ".md", "readme"), "readme.md");
    }
}
