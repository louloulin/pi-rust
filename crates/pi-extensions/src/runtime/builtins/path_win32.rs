//! `path.win32` — Node's Windows path semantics, on any host.
//!
//! A port of the `win32` object literal in Node v24's `lib/path.js`
//! (lines 184–1222), sibling to [`super::path`], which ports `posix`.
//!
//! # Why this is a second file and not a flag
//!
//! Node does not build its two flavours from one parameterised factory —
//! `resolve`, `normalize`, `relative`, `dirname`, `basename`, `extname`
//! and `parse` each carry their *own* inline root matcher, and the three
//! matchers disagree in load-bearing ways. `resolve` recognises only
//! `X:` as a device root and has no reserved-name branch at all;
//! `normalize` adds one and short-circuits a bare `\\server\share` with an
//! early `return`; `dirname` and `parse` each add their own again with
//! different UNC offsets and different `len <= 2` / `len === 3` exits.
//! Threading those four concepts through the POSIX algorithm as
//! conditionals would make the POSIX half harder to read than a second
//! function, so node wrote them twice and so does this port. Folding them
//! into one shared matcher — which an earlier draft here did — silently
//! gives `resolve` a reserved-name branch it does not have.
//!
//! # Why it matters on a POSIX host
//!
//! `path.win32` is pure string maths: it never touches the filesystem, so
//! it is exactly as correct on macOS as on Windows. The corpus needs it —
//! `minimatch` and friends read `path.win32.sep` and
//! `path.win32.normalize` at module scope, and any package that
//! normalises a pattern a Windows user typed needs the rest. A host that
//! answers `undefined` for `path.win32` makes those packages throw a
//! `TypeError` on a line that has nothing to do with the platform it is
//! running on.
//!
//! # Index arithmetic
//!
//! Node indexes these paths by UTF-16 code unit. This port indexes by
//! `char`, the Unicode scalar value. The two agree for every character
//! in the Basic Multilingual Plane — which is every character the
//! Windows reserved-name list uses (`COM¹` is U+00B9) and every
//! character in the recorded corpus. They differ only above U+FFFF,
//! where a surrogate pair counts as two units in node and one scalar
//! here; the gate contains no such path, and adding one is the way to
//! find out whether it matters.
//!
//! # The three things that cannot match node here
//!
//! * **`process.env["=C:"]`.** `resolve` consults a per-drive current
//!   directory before falling back to `process.cwd()`. That variable is
//!   set by `cmd.exe`, not by a POSIX shell, so on this platform node
//!   falls back too and the two agree. On a real Windows host they would
//!   not.
//! * **The `!isWindows` flip in `resolve`'s fast path.** When the caller
//!   passed nothing (or only `""` / `"."`) and the working directory
//!   starts with a separator, node returns that directory with `/`
//!   rewritten to `\` — and it does so *because* the host is not Windows
//!   (the `win32` object is the one asking). That reads backwards, and it
//!   is reproduced here: on macOS `path.win32.resolve()` answers
//!   `\private\tmp`, on Windows `C:\private\tmp`. [`resolve`] takes the
//!   answer as `cwd` and never needs to know which host it is on.
//! * **`matchesGlob`.** Node v24's `win32` carries it; this port does
//!   not, because it is a lazy `require('internal/fs/glob')` rather than
//!   path arithmetic and the POSIX half does not have it either. It is
//!   tracked as its own gap, not silently dropped.

use super::path::ParsedPath;

const CHAR_FORWARD_SLASH: char = '/';
const CHAR_BACKWARD_SLASH: char = '\\';
const CHAR_COLON: char = ':';
const CHAR_DOT: char = '.';

/// Node's own list, verbatim from `lib/path.js`. `COM¹` is U+00B9, not
/// `1`, and dropping it would let `path.win32.normalize("COM¹:x")`
/// answer the drive-relative path where node answers `.\COM¹:x`.
const WINDOWS_RESERVED_NAMES: [&str; 28] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9", "COM¹", "COM²",
    "COM³", "LPT¹", "LPT²", "LPT³",
];

/// `String.prototype.charCodeAt` out of range is `NaN`, and every
/// comparison node makes against it is false. `'\0'` is false against
/// `'/'`, `'\\'`, `'.'`, `':'` and against `is_windows_device_root` in
/// the same way, so it stands in without a sentinel type.
fn at(chars: &[char], index: i64) -> char {
    if index < 0 || index >= chars.len() as i64 {
        '\0'
    } else {
        chars[index as usize]
    }
}

/// `String.prototype.slice(start, end)` with JavaScript's negative-index
/// rule: `end === -1` drops the last character.
///
/// That rule is load-bearing rather than defensive. `normalize` ends
/// with `isWindowsReservedName(path, indexOf(path, ':'))`, and when the
/// path has no colon that index is `-1`, so node compares
/// `path.slice(0, -1)` against the reserved list. `path.win32
/// .normalize("CONx")` therefore answers `.\CONx` — the `CON` prefix of
/// `CONx` is a device name — while `normalize("xCON1")` answers
/// `xCON1`. Reproducing node means reproducing that.
fn slice_to(chars: &[char], start: i64, end: i64) -> String {
    let len = chars.len() as i64;
    let start = start.clamp(0, len) as usize;
    let end = if end < 0 {
        (len + end).clamp(0, len)
    } else {
        end.min(len)
    } as usize;
    if end <= start {
        return String::new();
    }
    chars[start..end].iter().collect()
}

/// `String.prototype.slice(start)` — from `start` to the end.
///
/// Node writes these as one-argument `slice` calls and they are not the
/// same function as `slice_to` with `end === -1`, which drops the last
/// character. Keeping them apart is what stops `resolve`'s tail from
/// losing a character.
fn slice_from(chars: &[char], start: i64) -> String {
    slice_to(chars, start, chars.len() as i64)
}

/// `String.prototype.indexOf(needle)` — `-1` when absent.
fn index_of(chars: &[char], needle: char) -> i64 {
    chars
        .iter()
        .position(|c| *c == needle)
        .map_or(-1, |at| at as i64)
}

/// `String.prototype.indexOf(needle, from)`. A negative `from` is
/// clamped to zero, as in JavaScript.
fn index_of_from(chars: &[char], needle: char, from: i64) -> i64 {
    let from = from.clamp(0, chars.len() as i64) as usize;
    chars[from..]
        .iter()
        .position(|c| *c == needle)
        .map_or(-1, |offset| (from + offset) as i64)
}

/// `String.prototype.lastIndexOf(needle)`.
fn last_index_of(chars: &[char], needle: char) -> i64 {
    chars
        .iter()
        .rposition(|c| *c == needle)
        .map_or(-1, |at| at as i64)
}

/// Windows treats both slashes as separators; the POSIX flavour does not.
fn is_path_separator(code: char) -> bool {
    code == CHAR_FORWARD_SLASH || code == CHAR_BACKWARD_SLASH
}

fn is_windows_device_root(code: char) -> bool {
    code.is_ascii_alphabetic()
}

/// `isWindowsReservedName(path, colonIndex)`: uppercase the text before
/// the colon and look it up. `colonIndex` is `-1` for "no colon", which
/// [`slice_to`] turns into "all but the last character" — see its docs.
fn is_windows_reserved_name(chars: &[char], colon_index: i64) -> bool {
    let device_part = slice_to(chars, 0, colon_index).to_uppercase();
    WINDOWS_RESERVED_NAMES.contains(&device_part.as_str())
}

/// Node's `normalizeString`, with the separator fixed to `\` because the
/// POSIX half is the only other caller and it passes `/`.
///
/// `code` is declared outside the loop on purpose: at `i === len` the
/// branch reads the *previous* iteration's character to decide whether
/// to stop, and hoisting the binding into the loop body makes every
/// string gain a trailing separator.
fn normalize_string(path: &[char], allow_above_root: bool, separator: char) -> String {
    let len = path.len();
    let mut res: Vec<char> = Vec::new();
    let mut last_segment_length: i64 = 0;
    let mut last_slash: i64 = -1;
    let mut dots: i64 = 0;
    let mut code = '\0';

    let mut i: i64 = 0;
    while i <= len as i64 {
        if i < len as i64 {
            code = path[i as usize];
        } else if is_path_separator(code) {
            break;
        } else {
            code = CHAR_FORWARD_SLASH;
        }

        if is_path_separator(code) {
            if last_slash == i - 1 || dots == 1 {
                // Repeated separator, or a single `.`: nothing to emit.
            } else if dots == 2 {
                let res_len = res.len() as i64;
                let ends_in_dotdot = res_len >= 2
                    && res[res_len as usize - 1] == CHAR_DOT
                    && res[res_len as usize - 2] == CHAR_DOT;
                if res_len < 2 || last_segment_length != 2 || !ends_in_dotdot {
                    if res_len > 2 {
                        let last_slash_index = res_len - last_segment_length - 1;
                        if last_slash_index == -1 {
                            res.clear();
                            last_segment_length = 0;
                        } else {
                            res.truncate(last_slash_index as usize);
                            last_segment_length =
                                res.len() as i64 - 1 - last_index_of(&res, separator);
                        }
                        last_slash = i;
                        dots = 0;
                        i += 1;
                        continue;
                    } else if res_len != 0 {
                        res.clear();
                        last_segment_length = 0;
                        last_slash = i;
                        dots = 0;
                        i += 1;
                        continue;
                    }
                }
                if allow_above_root {
                    if res.is_empty() {
                        res.extend(['.', '.']);
                    } else {
                        res.push(separator);
                        res.extend(['.', '.']);
                    }
                    last_segment_length = 2;
                }
            } else {
                let segment = slice_to(path, last_slash + 1, i);
                if res.is_empty() {
                    res = segment.chars().collect();
                } else {
                    res.push(separator);
                    res.extend(segment.chars());
                }
                last_segment_length = i - last_slash - 1;
            }
            last_slash = i;
            dots = 0;
        } else if code == CHAR_DOT && dots != -1 {
            dots += 1;
        } else {
            dots = -1;
        }
        i += 1;
    }
    res.into_iter().collect()
}

/// What `resolve`'s inline root matcher found.
struct ResolvedRoot {
    device: String,
    root_end: usize,
    is_absolute: bool,
}

/// `resolve`'s own root matcher, transcribed on its own rather than
/// shared with `normalize`'s. The two differ: this one has no
/// reserved-name branch, so `resolve("COM1:x")` keeps the text where
/// `normalize` would prefix it with `.\`.
fn resolve_root(chars: &[char]) -> ResolvedRoot {
    let len = chars.len();
    let mut root_end = 0usize;
    let mut device = String::new();
    let mut is_absolute = false;
    let code = at(chars, 0);

    if len == 1 {
        if is_path_separator(code) {
            root_end = 1;
            is_absolute = true;
        }
    } else if is_path_separator(code) {
        is_absolute = true;
        if is_path_separator(at(chars, 1)) {
            // `\\server\share`, or the device form `\\.\PHYSICALDRIVE0`.
            let mut j = 2usize;
            let mut last = j;
            while j < len && !is_path_separator(chars[j]) {
                j += 1;
            }
            if j < len && j != last {
                let first_part = slice_to(chars, last as i64, j as i64);
                last = j;
                while j < len && is_path_separator(chars[j]) {
                    j += 1;
                }
                if j < len && j != last {
                    last = j;
                    while j < len && !is_path_separator(chars[j]) {
                        j += 1;
                    }
                    if j == len || j != last {
                        if first_part != "." && first_part != "?" {
                            device = format!(
                                "\\\\{first_part}\\{}",
                                slice_to(chars, last as i64, j as i64)
                            );
                            root_end = j;
                        } else {
                            device = format!("\\\\{first_part}");
                            root_end = 4;
                        }
                    }
                }
            }
        } else {
            root_end = 1;
        }
    } else if is_windows_device_root(code) && at(chars, 1) == CHAR_COLON {
        device = slice_to(chars, 0, 2);
        root_end = 2;
        if len > 2 && is_path_separator(chars[2]) {
            is_absolute = true;
            root_end = 3;
        }
    }

    ResolvedRoot {
        device,
        root_end,
        is_absolute,
    }
}

/// `path.win32.resolve([...])`.
///
/// `cwd` stands in for `process.cwd()`; `None` means the host process's
/// own directory. It arrives already slash-flipped or not — see the
/// fast path below, which is why this function has no `is_windows`
/// parameter.
pub(crate) fn resolve(parts: &[String], cwd: Option<&str>) -> String {
    let cwd: Vec<char> = match cwd {
        Some(cwd) => cwd.chars().collect(),
        None => std::env::current_dir()
            .map(|dir| dir.to_string_lossy().to_string())
            .unwrap_or_else(|_| CHAR_BACKWARD_SLASH.to_string())
            .chars()
            .collect(),
    };

    let mut resolved_device = String::new();
    let mut resolved_tail = String::new();
    let mut resolved_absolute = false;

    let mut i = parts.len() as i64 - 1;
    while i >= -1 {
        let path: Vec<char> = if i >= 0 {
            let part: Vec<char> = parts[i as usize].chars().collect();
            if part.is_empty() {
                i -= 1;
                continue;
            }
            part
        } else if resolved_device.is_empty() {
            // Fast path for the current directory. Node returns it
            // verbatim rather than normalising it, and rewrites `/` to
            // `\` on the way out because this object is being asked on a
            // non-Windows host. Keeping the flip here rather than in the
            // caller is what makes `resolve()` and `resolve(".")` agree
            // with node on macOS and disagree on Windows, which is
            // what node does.
            if parts.is_empty()
                || (parts.len() == 1
                    && (parts[0].is_empty() || parts[0] == ".")
                    && is_path_separator(at(&cwd, 0)))
            {
                return cwd
                    .iter()
                    .map(|c| {
                        if *c == CHAR_FORWARD_SLASH {
                            CHAR_BACKWARD_SLASH
                        } else {
                            *c
                        }
                    })
                    .collect();
            }
            cwd.clone()
        } else {
            // A drive letter is resolved but no absolute path yet, so the
            // result depends on that drive's current directory. Node
            // reads `process.env["=C:"]`, which only `cmd.exe` sets; on a
            // POSIX host it is always absent and `process.cwd()` is used
            // instead. Keep the second half of node's check anyway: a
            // working directory that is neither on the drive nor a
            // one-segment prefix of it falls back to the drive root.
            let head = slice_to(&cwd, 0, 2).to_lowercase();
            if head != resolved_device.to_lowercase() && at(&cwd, 2) == CHAR_BACKWARD_SLASH {
                format!("{resolved_device}\\").chars().collect()
            } else {
                cwd.clone()
            }
        };

        let root = resolve_root(&path);

        if !root.device.is_empty() {
            if !resolved_device.is_empty() {
                if root.device.to_lowercase() != resolved_device.to_lowercase() {
                    // This path points at another device, so it does not
                    // apply.
                    i -= 1;
                    continue;
                }
            } else {
                resolved_device = root.device.clone();
            }
        }

        if resolved_absolute {
            if !resolved_device.is_empty() {
                break;
            }
        } else {
            resolved_tail = format!(
                "{}\\{resolved_tail}",
                slice_from(&path, root.root_end as i64)
            );
            resolved_absolute = root.is_absolute;
            if root.is_absolute && !resolved_device.is_empty() {
                break;
            }
        }
        i -= 1;
    }

    let tail_chars: Vec<char> = resolved_tail.chars().collect();
    let normalized = normalize_string(&tail_chars, !resolved_absolute, CHAR_BACKWARD_SLASH);
    if resolved_absolute {
        format!("{resolved_device}\\{normalized}")
    } else {
        let joined = format!("{resolved_device}{normalized}");
        if joined.is_empty() {
            ".".to_string()
        } else {
            joined
        }
    }
}

/// `path.win32.normalize`.
///
/// Its root matcher is transcribed separately from [`resolve_root`]
/// because it is a different function: it adds the reserved-name branch,
/// turns a bare `\\server\share` into an early return rather than a
/// device, and carries the CVE-2024-36139 guard at the end.
pub(crate) fn normalize(path: &str) -> String {
    let chars: Vec<char> = path.chars().collect();
    let len = chars.len();
    if len == 0 {
        return ".".to_string();
    }
    let mut root_end = 0usize;
    let mut device: Option<String> = None;
    let mut is_absolute = false;
    let code = chars[0];

    if len == 1 {
        // A lone character: only `/` is worth turning into a separator.
        return if code == CHAR_FORWARD_SLASH {
            "\\".to_string()
        } else {
            path.to_string()
        };
    }

    if is_path_separator(code) {
        is_absolute = true;
        if is_path_separator(at(&chars, 1)) {
            let mut j = 2usize;
            let mut last = j;
            while j < len && !is_path_separator(chars[j]) {
                j += 1;
            }
            if j < len && j != last {
                let first_part = slice_to(&chars, last as i64, j as i64);
                last = j;
                while j < len && is_path_separator(chars[j]) {
                    j += 1;
                }
                if j < len && j != last {
                    last = j;
                    while j < len && !is_path_separator(chars[j]) {
                        j += 1;
                    }
                    if j == len || j != last {
                        if first_part == "." || first_part == "?" {
                            // A device root. `\\?\COM1:` is a reserved
                            // name wearing the long-path prefix, and node
                            // rewrites the prefix to `\\?\` and stops the
                            // root after the name.
                            device = Some(format!("\\\\{first_part}"));
                            root_end = 4;
                            let colon_index = index_of(&chars, CHAR_COLON);
                            let possible_device: Vec<char> =
                                slice_to(&chars, 4, colon_index + 1).chars().collect();
                            let name_len = possible_device.len() as i64;
                            if is_windows_reserved_name(&possible_device, name_len - 1) {
                                device = Some(format!(
                                    "\\\\?\\{}",
                                    slice_to(&chars, 4, colon_index + 1)
                                ));
                                root_end = 4 + name_len as usize;
                            }
                        } else if j == len {
                            // A UNC root and nothing else. There is no
                            // tail to normalise, so answer the root with a
                            // trailing separator and stop.
                            return format!(
                                "\\\\{first_part}\\{}\\",
                                slice_from(&chars, last as i64)
                            );
                        } else {
                            device = Some(format!(
                                "\\\\{first_part}\\{}",
                                slice_to(&chars, last as i64, j as i64)
                            ));
                            root_end = j;
                        }
                    }
                }
            }
        } else {
            root_end = 1;
        }
    } else {
        let colon_index = index_of(&chars, CHAR_COLON);
        if colon_index > 0 {
            if is_windows_device_root(code) && colon_index == 1 {
                device = Some(slice_to(&chars, 0, 2));
                root_end = 2;
                if len > 2 && is_path_separator(chars[2]) {
                    is_absolute = true;
                    root_end = 3;
                }
            } else if is_windows_reserved_name(&chars, colon_index) {
                device = Some(slice_to(&chars, 0, colon_index + 1));
                root_end = colon_index as usize + 1;
            }
        }
    }

    let mut tail = if root_end < len {
        normalize_string(&chars[root_end..], !is_absolute, CHAR_BACKWARD_SLASH)
    } else {
        String::new()
    };
    if tail.is_empty() && !is_absolute {
        tail = ".".to_string();
    }
    if !tail.is_empty() && is_path_separator(chars[len - 1]) {
        tail.push(CHAR_BACKWARD_SLASH);
    }
    if !is_absolute && device.is_none() && chars.contains(&CHAR_COLON) {
        // CVE-2024-36139: a relative path whose tail came out looking
        // like a drive or like a drive-relative name would be read back
        // by Windows as absolute. Re-anchor it under `.\`.
        let tail_chars: Vec<char> = tail.chars().collect();
        if tail_chars.len() >= 2
            && is_windows_device_root(tail_chars[0])
            && tail_chars[1] == CHAR_COLON
        {
            return format!(".\\{tail}");
        }
        let mut index = index_of(&chars, CHAR_COLON);
        loop {
            if index == len as i64 - 1 || is_path_separator(at(&chars, index + 1)) {
                return format!(".\\{tail}");
            }
            index = index_of_from(&chars, CHAR_COLON, index + 1);
            if index == -1 {
                break;
            }
        }
    }
    // The unguarded `-1` here is node's, and [`is_windows_reserved_name`]
    // documents what it does: a colon-free path whose last character
    // removed is a device name gets `.\` in front of it.
    if is_windows_reserved_name(&chars, index_of(&chars, CHAR_COLON)) {
        return format!(".\\{}{tail}", device.unwrap_or_default());
    }
    match device {
        None => {
            if is_absolute {
                format!("\\{tail}")
            } else {
                tail
            }
        }
        Some(device) => {
            if is_absolute {
                format!("{device}\\{tail}")
            } else {
                format!("{device}{tail}")
            }
        }
    }
}

/// `path.win32.isAbsolute`.
pub(crate) fn is_absolute(path: &str) -> bool {
    let chars: Vec<char> = path.chars().collect();
    let len = chars.len();
    if len == 0 {
        return false;
    }
    let code = chars[0];
    is_path_separator(code)
        || (len > 2
            && is_windows_device_root(code)
            && chars[1] == CHAR_COLON
            && is_path_separator(chars[2]))
}

/// `path.win32.join`.
///
/// The long middle section is node's, and every line of it is
/// observable: collapsing a leading `//` would make `normalize` read the
/// result as a UNC path, and the reserved-name bail-out is what stops
/// `join("a", "b:")` from losing the `.\` that `normalize` would add.
pub(crate) fn join(parts: &[String]) -> String {
    if parts.is_empty() {
        return ".".to_string();
    }
    let non_empty: Vec<&String> = parts.iter().filter(|part| !part.is_empty()).collect();
    if non_empty.is_empty() {
        return ".".to_string();
    }

    let first_part: Vec<char> = non_empty[0].chars().collect();
    let borrowed: Vec<&str> = non_empty.iter().map(|part| part.as_str()).collect();
    let joined_text: String = borrowed.join("\\");
    let mut joined: Vec<char> = joined_text.chars().collect();

    // Make sure the joined path does not start with two slashes, because
    // `normalize` would mistake it for a UNC path. Skipped when the first
    // non-empty argument is clearly a UNC path the caller meant: two
    // separators followed by at least one non-separator.
    let mut needs_replace = true;
    let mut slash_count = 0usize;
    if is_path_separator(at(&first_part, 0)) {
        slash_count += 1;
        let first_len = first_part.len();
        if first_len > 1 && is_path_separator(first_part[1]) {
            slash_count += 1;
            if first_len > 2 {
                if is_path_separator(first_part[2]) {
                    slash_count += 1;
                } else {
                    needs_replace = false;
                }
            }
        }
    }
    if needs_replace {
        while slash_count < joined.len() && is_path_separator(joined[slash_count]) {
            slash_count += 1;
        }
        if slash_count >= 2 {
            joined = std::iter::once(CHAR_BACKWARD_SLASH)
                .chain(joined[slash_count..].iter().copied())
                .collect();
        }
    }

    // A reserved device name anywhere in the result means normalisation
    // would rewrite it, so join returns the joined text with `/` folded to
    // `\` instead.
    let has_reserved = joined_text
        .split(CHAR_BACKWARD_SLASH)
        .filter(|part| !part.is_empty())
        .any(|part| {
            let part_chars: Vec<char> = part.chars().collect();
            let colon_index = index_of(&part_chars, CHAR_COLON);
            colon_index != -1 && is_windows_reserved_name(&part_chars, colon_index)
        });
    if has_reserved {
        return joined_text.replace(CHAR_FORWARD_SLASH, "\\");
    }

    normalize(&joined.into_iter().collect::<String>())
}

/// `path.win32.relative`.
///
/// The two halves are node's: a case-insensitive comparison over the
/// resolved paths, split on `\` when a lowercasing pass changed the
/// length, and a character walk when it did not. Only the first can
/// return a drive-qualified answer; the second trims separators and
/// counts `..` segments.
pub(crate) fn relative(from: &str, to: &str, cwd: Option<&str>) -> String {
    if from == to {
        return String::new();
    }

    let from_orig = resolve(&[from.to_string()], cwd);
    let to_orig = resolve(&[to.to_string()], cwd);
    if from_orig == to_orig {
        return String::new();
    }

    let from_lower: Vec<char> = from_orig.to_lowercase().chars().collect();
    let to_lower: Vec<char> = to_orig.to_lowercase().chars().collect();
    if from_lower == to_lower {
        return String::new();
    }

    if from_lower.len() != from_orig.chars().count() || to_lower.len() != to_orig.chars().count() {
        let mut from_split = split_backslash(&from_orig);
        let mut to_split = split_backslash(&to_orig);
        if from_split.last() == Some(&String::new()) {
            from_split.pop();
        }
        if to_split.last() == Some(&String::new()) {
            to_split.pop();
        }

        let from_len = from_split.len();
        let to_len = to_split.len();
        let length = from_len.min(to_len);
        let mut i = 0usize;
        while i < length && from_split[i].to_lowercase() == to_split[i].to_lowercase() {
            i += 1;
        }

        if i == 0 {
            return to_orig;
        }
        if i == length {
            if to_len > length {
                return to_split[i..].join("\\");
            }
            if from_len > length {
                return format!("{}{}", "..\\".repeat(from_len - 1 - i), "..");
            }
            return String::new();
        }
        return format!(
            "{}{}",
            "..\\".repeat(from_len - i),
            to_split[i..].join("\\")
        );
    }

    // Trim leading backslashes.
    let mut from_start = 0usize;
    while from_start < from_lower.len() && from_lower[from_start] == CHAR_BACKWARD_SLASH {
        from_start += 1;
    }
    // Trim trailing backslashes — a UNC path can carry them.
    let mut from_end = from_lower.len();
    while from_end > from_start + 1 && from_lower[from_end - 1] == CHAR_BACKWARD_SLASH {
        from_end -= 1;
    }
    let from_len = from_end - from_start;

    let mut to_start = 0usize;
    while to_start < to_lower.len() && to_lower[to_start] == CHAR_BACKWARD_SLASH {
        to_start += 1;
    }
    let mut to_end = to_lower.len();
    while to_end > to_start + 1 && to_lower[to_end - 1] == CHAR_BACKWARD_SLASH {
        to_end -= 1;
    }
    let to_len = to_end - to_start;

    // Longest common prefix, remembering where the last shared separator
    // fell.
    let length = from_len.min(to_len);
    let mut last_common_sep: i64 = -1;
    let mut i = 0usize;
    while i < length {
        if from_lower[from_start + i] != to_lower[to_start + i] {
            break;
        }
        if from_lower[from_start + i] == CHAR_BACKWARD_SLASH {
            last_common_sep = i as i64;
        }
        i += 1;
    }

    if i != length {
        if last_common_sep == -1 {
            return to_orig;
        }
    } else {
        if to_len > length {
            if at(&to_lower, to_start as i64 + i as i64) == CHAR_BACKWARD_SLASH {
                // `from` is the exact base of `to`.
                return slice_from(
                    &to_orig.chars().collect::<Vec<char>>(),
                    (to_start + i + 1) as i64,
                );
            }
            if i == 2 {
                // `from` is the device root.
                return slice_from(
                    &to_orig.chars().collect::<Vec<char>>(),
                    (to_start + i) as i64,
                );
            }
        }
        if from_len > length {
            if at(&from_lower, from_start as i64 + i as i64) == CHAR_BACKWARD_SLASH {
                // `to` is the exact base of `from`.
                last_common_sep = i as i64;
            } else if i == 2 {
                // `to` is the device root.
                last_common_sep = 3;
            }
        }
        if last_common_sep == -1 {
            last_common_sep = 0;
        }
    }

    let mut out = String::new();
    let mut i = from_start as i64 + last_common_sep + 1;
    while i <= from_end as i64 {
        if i == from_end as i64 || at(&from_lower, i) == CHAR_BACKWARD_SLASH {
            out.push_str(if out.is_empty() { ".." } else { "\\.." });
        }
        i += 1;
    }

    to_start += last_common_sep as usize;
    let to_orig_chars: Vec<char> = to_orig.chars().collect();
    if !out.is_empty() {
        return format!(
            "{out}{}",
            slice_to(&to_orig_chars, to_start as i64, to_end as i64)
        );
    }
    let mut start = to_start;
    if at(&to_orig_chars, start as i64) == CHAR_BACKWARD_SLASH {
        start += 1;
    }
    slice_to(&to_orig_chars, start as i64, to_end as i64)
}

/// `String.prototype.split('\\')` on a path.
fn split_backslash(path: &str) -> Vec<String> {
    path.split(CHAR_BACKWARD_SLASH)
        .map(str::to_string)
        .collect()
}

/// `path.win32.toNamespacedPath`.
pub(crate) fn to_namespaced_path(path: &str, cwd: Option<&str>) -> String {
    if path.is_empty() {
        return path.to_string();
    }
    let resolved = resolve(&[path.to_string()], cwd);
    let chars: Vec<char> = resolved.chars().collect();
    if chars.len() <= 2 {
        return path.to_string();
    }
    if chars[0] == CHAR_BACKWARD_SLASH {
        if chars[1] == CHAR_BACKWARD_SLASH {
            let code = chars[2];
            if code != '?' && code != '.' {
                return format!("\\\\?\\UNC\\{}", slice_from(&chars, 2));
            }
        }
    } else if is_windows_device_root(chars[0])
        && chars[1] == CHAR_COLON
        && chars[2] == CHAR_BACKWARD_SLASH
    {
        return format!("\\\\?\\{resolved}");
    }
    resolved
}

/// `path.win32.dirname`.
///
/// Its root matcher offsets a UNC root by one extra character (`j + 1`)
/// so the separator after `\\server\share\` counts as part of the root,
/// and returns the path unchanged when the UNC root is the whole thing.
pub(crate) fn dirname(path: &str) -> String {
    let chars: Vec<char> = path.chars().collect();
    let len = chars.len();
    if len == 0 {
        return ".".to_string();
    }
    let mut root_end: i64 = -1;
    let mut offset: usize = 0;
    let code = chars[0];

    if len == 1 {
        return if is_path_separator(code) {
            path.to_string()
        } else {
            ".".to_string()
        };
    }

    if is_path_separator(code) {
        root_end = 1;
        offset = 1;
        if is_path_separator(at(&chars, 1)) {
            let mut j = 2usize;
            let mut last = j;
            while j < len && !is_path_separator(chars[j]) {
                j += 1;
            }
            if j < len && j != last {
                last = j;
                while j < len && is_path_separator(chars[j]) {
                    j += 1;
                }
                if j < len && j != last {
                    last = j;
                    while j < len && !is_path_separator(chars[j]) {
                        j += 1;
                    }
                    if j == len {
                        // A UNC root and nothing else.
                        return path.to_string();
                    }
                    if j != last {
                        root_end = (j + 1) as i64;
                        offset = j + 1;
                    }
                }
            }
        }
    } else if is_windows_device_root(code) && at(&chars, 1) == CHAR_COLON {
        root_end = if len > 2 && is_path_separator(chars[2]) {
            3
        } else {
            2
        };
        offset = root_end as usize;
    }

    let mut end: i64 = -1;
    let mut matched_slash = true;
    let mut i = len as i64 - 1;
    while i >= offset as i64 {
        if is_path_separator(at(&chars, i)) {
            if !matched_slash {
                end = i;
                break;
            }
        } else {
            matched_slash = false;
        }
        i -= 1;
    }

    if end == -1 {
        if root_end == -1 {
            return ".".to_string();
        }
        end = root_end;
    }
    slice_to(&chars, 0, end)
}

/// `path.win32.basename`.
pub(crate) fn basename(path: &str, suffix: Option<&str>) -> String {
    let chars: Vec<char> = path.chars().collect();
    let len = chars.len();
    let mut start = 0usize;
    let mut end: i64 = -1;
    let mut matched_slash = true;

    // A drive letter is not part of the name, and the separator after it
    // must not read as a trailing separator.
    if len >= 2 && is_windows_device_root(chars[0]) && chars[1] == CHAR_COLON {
        start = 2;
    }

    if let Some(suffix) =
        suffix.filter(|suffix| !suffix.is_empty() && suffix.chars().count() <= len)
    {
        if suffix == path {
            return String::new();
        }
        let suffix_chars: Vec<char> = suffix.chars().collect();
        let mut ext_idx = suffix_chars.len() as i64 - 1;
        let mut first_non_slash_end: i64 = -1;
        let mut i = len as i64 - 1;
        while i >= start as i64 {
            let code = at(&chars, i);
            if is_path_separator(code) {
                if !matched_slash {
                    start = (i + 1) as usize;
                    break;
                }
            } else {
                if first_non_slash_end == -1 {
                    matched_slash = false;
                    first_non_slash_end = i + 1;
                }
                if ext_idx >= 0 {
                    if code == at(&suffix_chars, ext_idx) {
                        ext_idx -= 1;
                        if ext_idx == -1 {
                            end = i;
                        }
                    } else {
                        // The suffix does not match, so the answer is the
                        // whole component.
                        ext_idx = -1;
                        end = first_non_slash_end;
                    }
                }
            }
            i -= 1;
        }

        if start as i64 == end {
            end = first_non_slash_end;
        } else if end == -1 {
            end = len as i64;
        }
        return slice_to(&chars, start as i64, end);
    }

    let mut i = len as i64 - 1;
    while i >= start as i64 {
        if is_path_separator(at(&chars, i)) {
            if !matched_slash {
                start = (i + 1) as usize;
                break;
            }
        } else if end == -1 {
            matched_slash = false;
            end = i + 1;
        }
        i -= 1;
    }

    if end == -1 {
        return String::new();
    }
    slice_to(&chars, start as i64, end)
}

/// `path.win32.extname`.
///
/// Shares its trailing-component walk with [`parse`]; only the root
/// matcher and the early exits differ.
pub(crate) fn extname(path: &str) -> String {
    let chars: Vec<char> = path.chars().collect();
    let len = chars.len();
    let mut start = 0usize;
    let mut start_dot: i64 = -1;
    let mut start_part = 0usize;
    let mut end: i64 = -1;
    let mut matched_slash = true;
    // What we have seen before the first dot since the last separator:
    // `0` nothing, `1` only dots, `-1` a real character.
    let mut pre_dot_state: i8 = 0;

    if len >= 2 && chars[1] == CHAR_COLON && is_windows_device_root(chars[0]) {
        start = 2;
        start_part = 2;
    }

    let mut i = len as i64 - 1;
    while i >= start as i64 {
        let code = at(&chars, i);
        if is_path_separator(code) {
            if !matched_slash {
                start_part = (i + 1) as usize;
                break;
            }
            i -= 1;
            continue;
        }
        if end == -1 {
            matched_slash = false;
            end = i + 1;
        }
        if code == CHAR_DOT {
            if start_dot == -1 {
                start_dot = i;
            } else if pre_dot_state != 1 {
                pre_dot_state = 1;
            }
        } else if start_dot != -1 {
            pre_dot_state = -1;
        }
        i -= 1;
    }

    if start_dot == -1
        || end == -1
        // A non-dot character sits immediately before the dot.
        || pre_dot_state == 0
        // The component is exactly `..`.
        || (pre_dot_state == 1 && start_dot == end - 1 && start_dot == start_part as i64 + 1)
    {
        return String::new();
    }
    slice_to(&chars, start_dot, end)
}

/// `path.win32.parse`.
///
/// The root matcher has two early exits of its own — `len <= 2` and
/// `len === 3` both answer "the whole path is the root" — and a UNC root
/// that is the whole path leaves `root_end` at the end of the share
/// rather than one past it.
pub(crate) fn parse(path: &str) -> ParsedPath {
    let mut parsed = ParsedPath::empty();
    let chars: Vec<char> = path.chars().collect();
    let len = chars.len();
    if len == 0 {
        return parsed;
    }

    let mut root_end = 0usize;
    let code = chars[0];

    if len == 1 {
        if is_path_separator(code) {
            parsed.root = path.to_string();
            parsed.dir = path.to_string();
            return parsed;
        }
        parsed.base = path.to_string();
        parsed.name = path.to_string();
        return parsed;
    }

    if is_path_separator(code) {
        root_end = 1;
        if is_path_separator(at(&chars, 1)) {
            let mut j = 2usize;
            let mut last = j;
            while j < len && !is_path_separator(chars[j]) {
                j += 1;
            }
            if j < len && j != last {
                last = j;
                while j < len && is_path_separator(chars[j]) {
                    j += 1;
                }
                if j < len && j != last {
                    last = j;
                    while j < len && !is_path_separator(chars[j]) {
                        j += 1;
                    }
                    if j == len {
                        root_end = j;
                    } else if j != last {
                        root_end = j + 1;
                    }
                }
            }
        }
    } else if is_windows_device_root(code) && at(&chars, 1) == CHAR_COLON {
        if len <= 2 {
            parsed.root = path.to_string();
            parsed.dir = path.to_string();
            return parsed;
        }
        root_end = 2;
        if is_path_separator(chars[2]) {
            if len == 3 {
                parsed.root = path.to_string();
                parsed.dir = path.to_string();
                return parsed;
            }
            root_end = 3;
        }
    }
    if root_end > 0 {
        parsed.root = slice_to(&chars, 0, root_end as i64);
    }

    let mut start_dot: i64 = -1;
    let mut start_part = root_end;
    let mut end: i64 = -1;
    let mut matched_slash = true;
    let mut pre_dot_state: i8 = 0;
    let mut i = len as i64 - 1;

    while i >= root_end as i64 {
        let code = at(&chars, i);
        if is_path_separator(code) {
            if !matched_slash {
                start_part = (i + 1) as usize;
                break;
            }
            i -= 1;
            continue;
        }
        if end == -1 {
            matched_slash = false;
            end = i + 1;
        }
        if code == CHAR_DOT {
            if start_dot == -1 {
                start_dot = i;
            } else if pre_dot_state != 1 {
                pre_dot_state = 1;
            }
        } else if start_dot != -1 {
            pre_dot_state = -1;
        }
        i -= 1;
    }

    if end != -1 {
        if start_dot == -1
            || pre_dot_state == 0
            || (pre_dot_state == 1 && start_dot == end - 1 && start_dot == start_part as i64 + 1)
        {
            parsed.base = slice_to(&chars, start_part as i64, end);
            parsed.name = parsed.base.clone();
        } else {
            parsed.name = slice_to(&chars, start_part as i64, start_dot);
            parsed.base = slice_to(&chars, start_part as i64, end);
            parsed.ext = slice_to(&chars, start_dot, end);
        }
    }

    // A directory that is only the root keeps the root's trailing
    // separator; anything else drops it.
    parsed.dir = if start_part > 0 && start_part != root_end {
        slice_to(&chars, 0, start_part as i64 - 1)
    } else {
        parsed.root.clone()
    };

    parsed
}

/// `path.win32.format` — `_format` bound to `\`.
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
        format!("{dir}\\{base}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The recorded Node v24.16.0 answers, replayed as a table. The
    /// full corpus — 44 paths across six functions, plus `resolve` and
    /// `relative` matrices — is the differential gate in
    /// `tests/path_win32.rs`; these are the cases where a reader is most
    /// likely to "simplify" the port and break it.
    const CASES: &[(&str, &str)] = &[
        // `normalize`: a device root is not an absolute path.
        ("C:", "C:."),
        ("a:b", "a:b"),
        // `normalize`: a UNC root with no tail gains a separator.
        ("\\\\server\\share", "\\\\server\\share\\"),
        ("\\\\server", "\\server"),
        // `normalize`: CVE-2024-36139 and the reserved-name prefix.
        ("COM1:x", ".\\COM1:x"),
        ("a\\b:", ".\\a\\b:"),
        // `normalize`: the `-1` colon index. "CON" plus any character is
        // a device name as far as node is concerned.
        ("CONx", ".\\CONx"),
        ("xCOM1", "xCOM1"),
        // `normalize`: a reserved name behind the long-path prefix.
        ("\\\\.\\COM1:x", "\\\\?\\COM1:\\x"),
    ];

    #[test]
    fn normalize_matches_node() {
        for (input, expected) in CASES {
            assert_eq!(&normalize(input), expected, "normalize({input:?})");
        }
    }

    #[test]
    fn resolve_flips_the_working_directory_on_a_posix_host() {
        let cwd = "/private/tmp/pw";
        // `resolve()` with nothing takes node's fast path and rewrites
        // every `/` to `\`.
        assert_eq!(resolve(&[], Some(cwd)), "\\private\\tmp\\pw");
        assert_eq!(resolve(&[String::new()], Some(cwd)), "\\private\\tmp\\pw");
        assert_eq!(
            resolve(&[String::from(".")], Some(cwd)),
            "\\private\\tmp\\pw"
        );
        // Past the fast path the answer is normalised, so a drive-relative
        // part lands on the working directory.
        assert_eq!(
            resolve(&[String::from("C:foo")], Some(cwd)),
            "C:\\private\\tmp\\pw\\foo"
        );
    }

    #[test]
    fn resolve_keeps_a_unc_root() {
        assert_eq!(
            resolve(&[String::from("//server/share/x")], Some("/tmp")),
            "\\\\server\\share\\x"
        );
        assert_eq!(
            resolve(&[String::from("\\\\?\\C:\\x")], Some("/tmp")),
            "\\\\?\\C:\\x"
        );
    }

    #[test]
    fn relative_is_case_insensitive() {
        assert_eq!(relative("C:\\a", "c:\\b", Some("/tmp")), "..\\b");
    }

    #[test]
    fn to_namespaced_path_rewrites_unc_and_drives() {
        assert_eq!(to_namespaced_path("C:\\x", Some("/tmp")), "\\\\?\\C:\\x");
        assert_eq!(
            to_namespaced_path("//srv/sh", Some("/tmp")),
            "\\\\?\\UNC\\srv\\sh\\"
        );
    }

    #[test]
    fn dirname_keeps_a_unc_root_whole() {
        assert_eq!(dirname("//server/share"), "//server/share");
    }

    #[test]
    fn basename_of_a_drive_root_is_empty() {
        assert_eq!(basename("C:", None), "");
    }

    #[test]
    fn extname_ignores_a_leading_dot() {
        assert_eq!(extname("C:.x"), "");
    }

    #[test]
    fn parse_of_a_drive_root_has_no_base() {
        let parsed = parse("C:");
        assert_eq!(parsed.root, "C:");
        assert_eq!(parsed.dir, "C:");
        assert_eq!(parsed.base, "");
        assert_eq!(parsed.name, "");
        assert_eq!(parsed.ext, "");
    }

    #[test]
    fn normalize_string_does_not_add_a_trailing_separator() {
        // The `code` binding has to outlive the loop iteration, or every
        // string gains one.
        assert_eq!(
            normalize_string(&"a/b".chars().collect::<Vec<char>>(), true, '/'),
            "a/b"
        );
        assert_eq!(
            normalize_string(&"a/b/".chars().collect::<Vec<char>>(), true, '/'),
            "a/b"
        );
    }
}
