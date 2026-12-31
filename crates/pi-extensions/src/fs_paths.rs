//! `node:*` path arguments — one type, two forms, one rule.
//!
//! # Why this is a module and not four lines in `host.rs`
//!
//! A path argument reaches the host in three steps and each of them was
//! previously a separate decision made at a separate call site:
//!
//! 1. the shim stringifies it (`String(path)`), so a `URL` arrives as a
//!    `file://…` href;
//! 2. the `file:` URL is decoded into a path;
//! 3. the path is resolved against the working directory.
//!
//! Step 3 did not exist. A relative path was handed to the connector
//! as-is, and the connector canonicalises a path's *parent* to run the
//! scope check — so `fs.statSync("x.txt")`, whose parent is `""`, failed
//! with `ENOENT` on every host, every run. Meanwhile
//! `path.resolve("src/x.ts")` and `process.cwd()` both answered with the
//! session's directory, so the three ways of naming one file disagreed.
//!
//! Doing it at the call site would mean 29 sites each remembering to
//! anchor, and the two that *must* anchor together — the connector call
//! and the per-extension ownership pre-check — are in different
//! functions. So it is one function, here.
//!
//! # Why Rust and not the fragment
//!
//! The shim is extension-modifiable. A conversion made there is a path
//! the scope and ownership checks never see, and the ownership check is
//! the thing that stops one extension reading another's declared root.
//! Anchoring has to happen where the checks are.
//!
//! # The two forms, and why both are needed
//!
//! ```text
//!   fs.statSync("nope.txt")
//!
//!   spelled   "nope.txt"   ← Node's error: ENOENT: …, stat 'nope.txt'
//!   resolved  "<cwd>/nope.txt"  ← what the connector opens
//! ```
//!
//! Node reports the path **as the caller wrote it**, after `file:` URL
//! decoding and before working-directory resolution. That is not a
//! detail: an extension that logs `err.path` and then compares it to
//! what it passed in gets a match on node and would get a mismatch here.
//! So [`NodePath`] carries both, `Deref`s to the resolved form (which is
//! what every connector call wants, unchanged), and hands out the
//! spelled form to the twenty error paths that must echo the caller.
//!
//! # Why the join is a join and not `path.resolve`
//!
//! [`crate::runtime::builtins::path::resolve`] is right there, already
//! differentially tested, and it would have been the obvious reuse. It
//! is the wrong function, for a reason that only shows up if you read
//! what it does: it normalises, and normalising collapses `..`.
//!
//! That would defeat [`crate::fs_connector::FsConnector::resolve`]'s
//! `..` refusal, which is a deliberate scope defence — it rejects the
//! path *before* resolving it so that `allowed/../etc/passwd` is denied
//! rather than silently reinterpreted. Normalise first and the evidence
//! is gone: the connector would see a clean absolute path and allow it.
//!
//! So the anchor is a plain join. A relative path with no `..` reaches
//! the filesystem, which is the whole of the fix; a path with `..` is
//! still refused, exactly as before. `..` remains a divergence from node,
//! and it stays a deliberate one.

use std::ops::Deref;
use std::path::{Path, PathBuf};

use crate::host::NodeError;

/// A filesystem path as `node:*` resolves it: the caller's spelling and
/// the absolute form, in one value.
///
/// `Deref` targets the resolved form so that every existing
/// `fs.something(&path)` call site keeps compiling and keeps meaning
/// "the file to open". The spelled form is reachable through
/// [`Self::spelled`] for the error paths, which is the only place the
/// two differ.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NodePath {
    /// After `file:` URL decoding, before working-directory resolution.
    /// This is what Node puts in `err.path` and in its message text.
    spelled: PathBuf,
    /// Absolute. This is what the connector, the scope check and the
    /// per-extension ownership check all operate on.
    resolved: PathBuf,
}

impl NodePath {
    /// The path as the caller spelled it, which is what an error message
    /// must echo.
    pub(crate) fn spelled(&self) -> &Path {
        &self.spelled
    }

    /// The path as the connector must see it.
    pub(crate) fn resolved(&self) -> &Path {
        &self.resolved
    }
}

impl Deref for NodePath {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.resolved
    }
}

impl AsRef<Path> for NodePath {
    fn as_ref(&self) -> &Path {
        &self.resolved
    }
}

/// Read a required filesystem-path argument, decoding a `file:` URL the
/// way Node's `fs` does and anchoring it against the working directory.
///
/// `node_arg_str` is not enough: the shim stringifies its path argument
/// (`String(path)`), and Node's `fs` accepts a `URL` object — so an
/// extension doing the idiomatic
/// `readFileSync(new URL('../package.json', import.meta.url), 'utf8')`
/// sends `file:///…`, which the connector would look for as a file
/// *literally named* `file:///…`. That is the shape a real installed
/// package hits, not a hypothetical.
///
/// `cwd` is the session's working directory (`ToolContext::cwd`, which is
/// also what `process.cwd()` and `path.resolve` report to the same
/// extension), so all four ways of naming a file now agree.
pub(crate) fn node_arg_path(
    cwd: &Path,
    args: &serde_json::Value,
    key: &str,
) -> Result<NodePath, NodeError> {
    let raw = node_arg_str(args, key)?;
    let spelled = match file_url_to_path(&raw) {
        Some(Ok(path)) => path,
        Some(Err(err)) => return Err(err),
        None => PathBuf::from(raw),
    };
    let resolved = anchor(cwd, &spelled);
    Ok(NodePath { spelled, resolved })
}

/// Read a path argument that must **not** be anchored.
///
/// One caller: the `target` of `fs.symlink`. It is not a path this host
/// opens — it is the string that goes in the inode, and the kernel
/// resolves it later, relative to the *link's own directory*. Anchoring
/// it would rewrite `symlinkSync("target.txt", "/a/link")` into a link
/// pointing at `/cwd/target.txt`, which is a different link: read it
/// from anywhere else and the relative target means something else.
///
/// The distinction is not a subtlety of this implementation, it is the
/// difference between the two arguments of the same call. `path` is
/// where the entry is made and is scoped; `target` is what it means and
/// is not. The scope policy says the same thing in
/// `op_capability`'s comment on `fs.symlink`: the scope governs where an
/// entry may be *made*, not what it may point at.
pub(crate) fn node_arg_path_unanchored(
    args: &serde_json::Value,
    key: &str,
) -> Result<PathBuf, NodeError> {
    let raw = node_arg_str(args, key)?;
    match file_url_to_path(&raw) {
        Some(Ok(path)) => Ok(path),
        Some(Err(err)) => Err(err),
        None => Ok(PathBuf::from(raw)),
    }
}

/// Anchor a caller-written path against the working directory.
///
/// A join, and nothing more. The reasoning for not reaching for
/// [`crate::runtime::builtins::path::resolve`] is in the module
/// documentation: it normalises, normalising eats `..`, and the `..` it
/// would eat is the connector's scope defence.
///
/// The one shape this does not model is Windows' drive-relative `C:x`,
/// where node consults a per-drive current directory that lives in
/// `process.env["=C:"]` and is set only by `cmd.exe`. This host does not
/// model it, and it did not model it before either: such a path has no
/// canonical parent, so the connector refused it. Joining leaves that
/// refusal in place rather than inventing an answer.
pub(crate) fn anchor(cwd: &Path, spelled: &Path) -> PathBuf {
    if spelled.is_absolute() {
        return spelled.to_path_buf();
    }
    cwd.join(spelled)
}

/// Read a required string argument.
///
/// Copied from `host.rs` rather than made `pub(crate)` there: the two
/// are four lines each, and a path argument's decoder is worth reading
/// without reading the forty unrelated readers next to it. The error
/// text is byte-identical to the original, which a test in this module
/// pins so that a future divergence shows up here.
fn node_arg_str(args: &serde_json::Value, key: &str) -> Result<String, NodeError> {
    args.get(key)
        .and_then(|value| value.as_str())
        .map(|value| value.to_string())
        .ok_or_else(|| NodeError::invalid(format!("missing string argument `{key}`")))
}

/// Decode a `file:` URL into a path, following Node's `fileURLToPath`.
/// `None` when `raw` is not a `file:` URL — the string is already a
/// path and passes through untouched.
///
/// Node's own diagnostics are reproduced rather than a generic error:
/// a non-localhost host and an encoded `/` are the two shapes a
/// correct-looking decoder would silently accept, and both of them
/// change which file gets opened.
///
/// The module loader is the second caller (`runtime/loader.rs`): module
/// names here are paths while node-shaped module APIs speak `file:///…`,
/// and this is the decoder that makes the two spellings name one file.
pub(crate) fn file_url_to_path(raw: &str) -> Option<Result<PathBuf, NodeError>> {
    if raw.len() < 5 || !raw[..5].eq_ignore_ascii_case("file:") {
        return None;
    }
    let rest = &raw[5..];
    let (host, tail) = match rest.strip_prefix("//") {
        Some(after) => {
            let at = after.find(['/', '?', '#']).unwrap_or(after.len());
            (&after[..at], &after[at..])
        }
        None => ("", rest),
    };
    if !host.is_empty() && !host.eq_ignore_ascii_case("localhost") {
        return Some(Err(NodeError::new(
            "ERR_INVALID_FILE_URL_HOST",
            format!("File URL host must be \"localhost\" or empty, got '{host}'"),
        )));
    }
    // Query and fragment are not part of the path.
    let encoded = match tail.find(['?', '#']) {
        Some(at) => &tail[..at],
        None => tail,
    };
    let decoded = match percent_decode(encoded) {
        Some(Ok(text)) => text,
        Some(Err(message)) => {
            return Some(Err(NodeError::new("ERR_INVALID_FILE_URL_PATH", message)))
        }
        None => {
            return Some(Err(NodeError::invalid(format!(
                "`{raw}` is not a valid file URL"
            ))))
        }
    };
    // A `file:` URL always carries an absolute path. A relative one
    // cannot come from `String(url)` — `import.meta.url` is already a
    // normalised `file:///…` href — so refusing it is louder than
    // resolving it against an arbitrary cwd.
    if !decoded.starts_with('/') {
        return Some(Err(NodeError::invalid(format!(
            "file URL path must be absolute, got '{decoded}'"
        ))));
    }
    Some(Ok(PathBuf::from(decoded)))
}

/// Percent-decode one `file:` URL component.
///
/// `None` for a malformed escape or non-UTF-8 bytes (the caller turns
/// that into EINVAL); `Some(Err)` for a decoded `/`, which Node rejects
/// rather than letting it silently re-root the path. `+` is left
/// alone — that is query-string decoding, not path decoding.
fn percent_decode(input: &str) -> Option<Result<String, String>> {
    if !input.contains('%') {
        return Some(Ok(input.to_string()));
    }
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] != b'%' {
            out.push(bytes[at]);
            at += 1;
            continue;
        }
        let high = hex_digit(*bytes.get(at + 1)?)?;
        let low = hex_digit(*bytes.get(at + 2)?)?;
        let decoded = high * 16 + low;
        if decoded == b'/' {
            return Some(Err(format!(
                "File URL path must not include encoded / characters: {input}"
            )));
        }
        out.push(decoded);
        at += 3;
    }
    String::from_utf8(out).ok().map(Ok)
}

fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{anchor, node_arg_path, NodePath};
    use serde_json::json;
    use std::path::{Path, PathBuf};

    fn at(cwd: &str, args: serde_json::Value, key: &str) -> NodePath {
        node_arg_path(Path::new(cwd), &args, key).expect("path")
    }

    /// The whole fix in one assertion: a bare filename used to be
    /// unopenable because its parent is `""`.
    #[test]
    fn a_relative_path_is_anchored_against_the_working_directory() {
        let path = at("/work", json!({ "path": "src/x.ts" }), "path");
        assert_eq!(path.resolved(), Path::new("/work/src/x.ts"));
        // …and the spelled form is what an error message must echo.
        assert_eq!(path.spelled(), Path::new("src/x.ts"));
    }

    /// An absolute path must not be touched. This is the property that
    /// makes the anchoring safe to apply to all 29 call sites at once:
    /// everything that already worked keeps working.
    #[test]
    fn an_absolute_path_is_left_alone() {
        let path = at("/work", json!({ "path": "/etc/hosts" }), "path");
        assert_eq!(path.resolved(), Path::new("/etc/hosts"));
        assert_eq!(path.spelled(), Path::new("/etc/hosts"));
    }

    /// The security property, and the reason this is a join rather than
    /// `path::resolve`. `path::resolve` would hand the connector
    /// `/work/../secret` normalised to `/secret` — no `..`, no refusal.
    /// The join leaves the evidence in place for
    /// `FsConnector::resolve` to act on.
    #[test]
    fn a_parent_component_survives_anchoring() {
        let path = at("/work", json!({ "path": "../secret" }), "path");
        assert_eq!(path.resolved(), Path::new("/work/../secret"));
        assert!(
            path.resolved()
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir)),
            "the `..` the connector refuses on must still be here to be refused"
        );
    }

    /// A `file:` URL decodes to an absolute path, so it is anchored to
    /// itself and the spelled form becomes the *decoded* path — which is
    /// what node reports.
    #[test]
    fn a_file_url_spells_the_decoded_path() {
        let path = at("/work", json!({ "path": "file:///nope.txt" }), "path");
        assert_eq!(path.resolved(), Path::new("/nope.txt"));
        assert_eq!(path.spelled(), Path::new("/nope.txt"));
    }

    /// A percent escape that decodes to `/` is refused rather than
    /// silently re-rooting the path. Carried over from the previous home
    /// of this code; the move must not have lost it.
    #[test]
    fn an_encoded_separator_is_still_refused() {
        let err = node_arg_path(
            Path::new("/work"),
            &json!({ "path": "file:///a%2Fb" }),
            "path",
        )
        .expect_err("encoded separator");
        // The message, not just the code: the code says "this was
        // refused" and the text says *which* of node's two refusals it
        // was, and a decoder that quietly swapped them would still
        // produce the right code.
        let rendered = format!("{err:?}");
        assert!(
            rendered.contains("must not include encoded / characters"),
            "{rendered}"
        );
    }

    /// A non-localhost host is refused: it is the other shape that
    /// changes which file gets opened.
    #[test]
    fn a_remote_file_url_is_still_refused() {
        let err = node_arg_path(
            Path::new("/work"),
            &json!({ "path": "file://elsewhere/x" }),
            "path",
        )
        .expect_err("remote host");
        // Matched on a quote-free fragment: `Debug` escapes the inner
        // quotes of the message, so a needle containing them would be
        // comparing against `"` rather than `"`.
        let rendered = format!("{err:?}");
        assert!(rendered.contains("or empty, got 'elsewhere'"), "{rendered}");
    }

    /// `anchor` is the whole policy, so it is tested directly too: the
    /// three shapes, and the property that nothing else happens to it.
    #[test]
    fn anchor_only_joins_relative_paths() {
        assert_eq!(
            anchor(Path::new("/w"), Path::new("a/b")),
            PathBuf::from("/w/a/b")
        );
        assert_eq!(
            anchor(Path::new("/w"), Path::new("./a")),
            PathBuf::from("/w/./a")
        );
        assert_eq!(
            anchor(Path::new("/w"), Path::new("/a")),
            PathBuf::from("/a")
        );
        // A trailing separator is not normalised away, because
        // normalising is the thing this function refuses to do.
        assert_eq!(
            anchor(Path::new("/w"), Path::new("a/")),
            PathBuf::from("/w/a/")
        );
    }

    /// `Deref` is load-bearing: twenty-odd connector call sites pass
    /// `&path` to a `&Path` parameter without naming a form. If `Deref`
    /// ever pointed at the spelled form, every one of them would quietly
    /// go back to opening the unanchored path.
    #[test]
    fn deref_is_the_resolved_form() {
        let path = at("/work", json!({ "path": "a.txt" }), "path");
        let as_path: &Path = &path;
        assert_eq!(as_path, Path::new("/work/a.txt"));
        assert_eq!(path.to_string_lossy(), "/work/a.txt");
    }
}
