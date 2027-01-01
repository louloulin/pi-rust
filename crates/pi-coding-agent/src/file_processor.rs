//! `@file` CLI argument expansion + stdin pipe handling.
//!
//! Mirrors the upstream `packages/coding-agent/src/cli/file-processor.ts`
//! surface for the parts the print mode needs:
//!
//! - Expand every `@<path>` token in the user-supplied prompt into a
//!   `<file name="…">…content…</file>` block (text) or an image
//!   attachment (image MIME type) — same shape the TS port produces.
//! - Drain `stdin` when it is piped (`!is_terminal`) and append the
//!   contents to the prompt so `echo hello | pi --print` works.
//! - Validate the file: must exist, must not be a directory, must not
//!   exceed the 1 MiB cap, and must decode as UTF-8 (for text files).
//!
//! Image attachments are surfaced as [`ImageContent`](pi_protocol::ImageContent)
//! values the agent loop can pass through; the Stage 7 pi-ai code path
//! encodes them in the provider request. [`process_file_arguments`] sniffs
//! images like upstream (magic bytes of the file head) and converts them to an
//! inline format through [`crate::image`]; the inline [`expand_prompt`] path
//! still detects by extension / magic bytes and attaches the bytes as-is.
//!
//! Errors are categorized with [`FileError`] so `print_mode` can report
//! *which* check failed. Every variant exits with `1`, matching upstream
//! pi; `PI_LEGACY_SYSEXITS=1` restores the finer sysexits codes the port
//! used before (see [`crate::exit_codes`]):
//!
//! | error        | legacy code (opt-in) |
//! |--------------|----------------------|
//! | `NotFound`   | 64 (EX_USAGE)        |
//! | `TooLarge`   | 64 (EX_USAGE)        |
//! | `IsDirectory`| 64 (EX_USAGE)        |
//! | `NotUtf8`    | 65 (EX_DATAERR)      |
//! | `Io` / other | 74 (EX_IOERR)        |

#![forbid(unsafe_code)]

use std::io::IsTerminal;
#[cfg(unix)]
use std::os::fd::AsFd;
use std::path::{Path, PathBuf};

use pi_protocol::ImageContent;
use thiserror::Error;

/// Maximum file size (in bytes) the file processor will read for text
/// expansion. Larger files are rejected with [`FileError::TooLarge`] so
/// we do not accidentally OOM the agent on a 200 MiB accidental paste.
pub const MAX_FILE_BYTES: u64 = 1024 * 1024;

/// Upper bound on the bytes [`drain_available`] takes from a pipe.
///
/// Unlike a file, a pipe has no size to stat, so the only way a producer
/// that never closes would exhaust memory is to keep writing faster than we
/// stop reading. The loop stops at the first `EAGAIN`, so this only bounds a
/// producer that fills the pipe faster than one 8 KiB read per iteration;
/// matching the file cap keeps the two paths' worst case the same.
const MAX_STDIN_BYTES: usize = 1024 * 1024;

/// Failure modes emitted by [`expand_prompt`] and [`read_stdin_if_piped`].
#[derive(Debug, Error)]
pub enum FileError {
    /// File path does not exist on disk.
    #[error("file not found: {path}")]
    NotFound {
        /// Path the user asked for.
        path: PathBuf,
    },
    /// File exists but is a directory.
    #[error("path is a directory: {path}")]
    IsDirectory {
        /// Path that turned out to be a directory.
        path: PathBuf,
    },
    /// File exceeds [`MAX_FILE_BYTES`].
    #[error("file too large (> {limit} bytes): {path}")]
    TooLarge {
        /// Path that exceeded the limit.
        path: PathBuf,
        /// Limit in bytes (echoed for clarity).
        limit: u64,
    },
    /// File is not valid UTF-8.
    #[error("file is not valid UTF-8: {path}")]
    NotUtf8 {
        /// Path that failed UTF-8 decoding.
        path: PathBuf,
    },
    /// Wrapped I/O error from `std::fs`.
    #[error("io error reading {path}: {source}")]
    Io {
        /// Path the operation targeted.
        path: PathBuf,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },
}

/// A [`FileError`] and the process exit code it maps to.
///
/// The categories still distinguish *why* a file was rejected (missing,
/// a directory, oversize, non-UTF-8, I/O failure) so callers can render
/// a useful message; the process exit code is uniformly `1`.
impl FileError {
    /// Process exit code for this error.
    ///
    /// Flattened to `1` like upstream pi; set
    /// `PI_LEGACY_SYSEXITS=1` to get the old `64` / `65` / `74`
    /// distinction back (see [`crate::exit_codes`]).
    pub fn exit_code(&self) -> u8 {
        let legacy = match self {
            FileError::NotFound { .. }
            | FileError::IsDirectory { .. }
            | FileError::TooLarge { .. } => 64,
            FileError::NotUtf8 { .. } => 65,
            FileError::Io { .. } => 74,
        };
        crate::exit_codes::flatten(legacy)
    }
}

/// Outcome of [`expand_prompt`].
#[derive(Debug, Default, Clone)]
pub struct ExpandedPrompt {
    /// Text the agent receives as the user prompt. Contains the
    /// original prose interleaved with `<file>` blocks for every
    /// `@file` token the user supplied.
    pub text: String,
    /// Image attachments discovered during expansion. These are
    /// surfaced separately because providers expect them as a distinct
    /// field, not folded into the text.
    pub images: Vec<ImageContent>,
}

impl ExpandedPrompt {
    /// True when the expansion produced no text and no images.
    pub fn is_empty(&self) -> bool {
        self.text.trim().is_empty() && self.images.is_empty()
    }
}

/// Expand `@file` tokens in `prompt` into `<file>` blocks + image
/// attachments, appending the piped stdin content (when present) at the
/// end. Tokens are detected with a small in-line scanner — we look for
/// an `@` character followed by a non-whitespace run that starts with a
/// path separator (`/`, `./`, `../`, `~`) or an alphanumeric segment
/// the OS recognises as a file.
pub fn expand_prompt(prompt: &str, stdin: Option<&str>) -> Result<ExpandedPrompt, FileError> {
    let mut out = ExpandedPrompt::default();
    let mut cursor = 0usize;
    let bytes = prompt.as_bytes();
    while cursor < bytes.len() {
        let ch = bytes[cursor];
        if ch == b'@' {
            // Skip `@` followed by another `@` (literal escape) — we
            // produce a single `@` and advance past the second one.
            if cursor + 1 < bytes.len() && bytes[cursor + 1] == b'@' {
                out.text.push('@');
                cursor += 2;
                continue;
            }
            // Try to read a path token starting at cursor+1.
            let token_start = cursor + 1;
            let mut token_end = token_start;
            while token_end < bytes.len() {
                let b = bytes[token_end];
                if b.is_ascii_whitespace() {
                    break;
                }
                token_end += 1;
            }
            if token_end > token_start {
                let raw = &prompt[token_start..token_end];
                // Heuristic: a path-like token must contain a `/`,
                // start with `./`, start with `../`, start with `~`,
                // or look like a file (we probe the FS to confirm).
                let looks_like_path = raw.starts_with('/')
                    || raw.starts_with("./")
                    || raw.starts_with("../")
                    || raw.starts_with('~')
                    || raw.contains('/')
                    || Path::new(raw).exists();
                if looks_like_path {
                    let path = resolve_path(raw);
                    match read_file_for_prompt(&path)? {
                        FileRead::Text(text) => {
                            out.text.push_str(&format!(
                                "<file name=\"{}\">\n{}\n</file>\n",
                                path.display(),
                                text
                            ));
                        }
                        FileRead::Image(image) => {
                            // Mirror the upstream TS surface: when an
                            // image is attached we add a placeholder
                            // `<file>` block so the model sees a
                            // `<file>` reference in the text.
                            out.text
                                .push_str(&format!("<file name=\"{}\"></file>\n", path.display()));
                            out.images.push(image);
                        }
                    }
                    cursor = token_end;
                    continue;
                }
            }
        }
        // Default: copy one byte through (UTF-8 safe: `prompt` is a
        // &str so `as_bytes()` is valid; pushing as `char` keeps any
        // multi-byte sequences intact).
        let ch_char = prompt[cursor..]
            .chars()
            .next()
            .expect("cursor sits on a char boundary");
        out.text.push(ch_char);
        cursor += ch_char.len_utf8();
    }

    if let Some(stdin_content) = stdin {
        if !stdin_content.is_empty() {
            if !out.text.is_empty() && !out.text.ends_with('\n') {
                out.text.push('\n');
            }
            out.text.push_str("<stdin>\n");
            out.text.push_str(stdin_content);
            if !stdin_content.ends_with('\n') {
                out.text.push('\n');
            }
            out.text.push_str("</stdin>\n");
        }
    }

    Ok(out)
}

/// Read `stdin` if it is piped (not a TTY). When stdin is a terminal we
/// return `Ok(None)` so callers can append nothing.
///
/// This **blocks until the writer closes**. That is correct when stdin is
/// the prompt's source, and it is what upstream does
/// (`packages/coding-agent/src/main.ts` `readPipedStdin`), but it hangs
/// forever if the writer is a parent process that simply holds the pipe
/// open. Callers that already have a prompt in hand use
/// [`read_stdin_if_piped_available`] instead; see its doc for why.
pub fn read_stdin_if_piped() -> std::io::Result<Option<String>> {
    use std::io::Read;
    if is_stdin_a_tty() {
        return Ok(None);
    }
    let mut buf = String::new();
    std::io::stdin().read_to_string(&mut buf)?;
    Ok(Some(buf))
}

/// Read whatever `stdin` already holds, without ever waiting for more.
///
/// Same contract as [`read_stdin_if_piped`] — `Ok(None)` for a TTY, the
/// drained text otherwise — except that a pipe whose writer is still alive
/// and has written nothing yet yields `Ok(None)` instead of blocking until
/// EOF. `echo hi | pi print "x"`, `pi print "x" < file` and a pipe already at
/// EOF all behave exactly as before, because their bytes (or the EOF) are
/// waiting when the call is made.
///
/// The difference is the case that otherwise has no end: a parent that
/// spawned pi with an inherited pipe and never writes to it. Blocking there
/// costs the whole invocation — measured as an indefinite hang, since stdin
/// is a transport the parent keeps for its own reasons. This is the read to
/// use when an inline prompt already supplied the text.
pub fn read_stdin_if_piped_available() -> std::io::Result<Option<String>> {
    if is_stdin_a_tty() {
        return Ok(None);
    }

    #[cfg(unix)]
    {
        let stdin = std::io::stdin();
        let fd = stdin.as_fd();

        // Take the flags once; a descriptor that is already non-blocking (some
        // parents hand pi a non-blocking pipe) restores to exactly what it had.
        let original = rustix::fs::fcntl_getfl(fd)?;

        // Read, then put the descriptor back the way it was. The restore runs on
        // every path out of `drain_available`, so a failed read cannot leave the
        // process with a non-blocking stdin.
        rustix::fs::fcntl_setfl(fd, original | rustix::fs::OFlags::NONBLOCK)?;
        let outcome = drain_available(fd);
        rustix::fs::fcntl_setfl(fd, original)?;

        // Empty reads keep the blocking path's shape: `expand_prompt` only tests
        // for `Some` without empty content, so `Some("")` and `None` agree.
        outcome.map(Some)
    }

    // Windows has no `fcntl` to flip a pipe non-blocking and this crate does
    // not allow the `unsafe` a `PeekNamedPipe` call would need. The read runs
    // on a helper thread instead and is collected within a short grace
    // period: piped input that is already waiting (or at EOF, as with `< file`)
    // answers the same as on unix, while a pipe its parent never writes to
    // answers `Ok(None)` instead of hanging — the hang this function exists
    // to prevent. A helper still blocked on the pipe ends with the process.
    #[cfg(not(unix))]
    {
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = sender.send(read_stdin_if_piped());
        });
        match receiver.recv_timeout(std::time::Duration::from_millis(250)) {
            Ok(outcome) => outcome,
            Err(_) => Ok(None),
        }
    }
}

/// `stdin`'s available bytes as UTF-8, bounded by [`MAX_STDIN_BYTES`].
///
/// Stops at EOF (`Ok(0)`) and at `EAGAIN` alike: both mean "read everything
/// that is here now", and only the second one leaves the pipe open. A
/// producer that fills the pipe faster than one read per iteration is the
/// one way past that, so the loop is capped and says so rather than
/// truncating the prompt.
#[cfg(unix)]
fn drain_available(fd: std::os::fd::BorrowedFd<'_>) -> std::io::Result<String> {
    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 8 * 1024];
    loop {
        match rustix::io::read(fd, &mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                // Past the cap only when a read would genuinely add more; a
                // pipe whose last read lands exactly on it still ends at EOF.
                if buf.len() + n > MAX_STDIN_BYTES {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        format!(
                            "piped stdin exceeds {MAX_STDIN_BYTES} bytes and is still being written"
                        ),
                    ));
                }
                buf.extend_from_slice(&chunk[..n]);
            }
            // `EAGAIN`: the writer is alive but idle — that is the whole
            // point of this reader, not an error.
            Err(rustix::io::Errno::AGAIN) => break,
            // A signal between `read` calls is not a failure either.
            Err(rustix::io::Errno::INTR) => continue,
            Err(err) => return Err(std::io::Error::from(err)),
        }
    }
    String::from_utf8(buf).map_err(|err| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("piped stdin is not valid UTF-8: {err}"),
        )
    })
}

/// One variant per kind of file the file-processor recognises.
#[derive(Debug)]
pub(crate) enum FileRead {
    /// Text file (UTF-8 decoded).
    Text(String),
    /// Image attachment (base64-encoded payload).
    Image(ImageContent),
}

/// Resolve a CLI-supplied path the way the upstream TS port does:
/// leave absolute paths alone, expand `~` to the home directory,
/// otherwise treat it as relative to the current working directory.
fn resolve_path(raw: &str) -> PathBuf {
    if let Some(stripped) = raw.strip_prefix("~/") {
        if let Some(home) = std::env::var_os("HOME")
            .map(PathBuf::from)
            .or_else(dirs::home_dir)
        {
            return PathBuf::from(home).join(stripped);
        }
    }
    let path = PathBuf::from(raw);
    if path.is_absolute() {
        path
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    }
}

/// Read a file and classify it as text or image. Errors are mapped to
/// [`FileError`] so callers can pick the right exit code.
fn read_file_for_prompt(path: &Path) -> Result<FileRead, FileError> {
    let metadata = std::fs::metadata(path).map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            FileError::NotFound {
                path: path.to_path_buf(),
            }
        } else {
            FileError::Io {
                path: path.to_path_buf(),
                source: err,
            }
        }
    })?;
    if metadata.is_dir() {
        return Err(FileError::IsDirectory {
            path: path.to_path_buf(),
        });
    }
    if metadata.len() > MAX_FILE_BYTES {
        return Err(FileError::TooLarge {
            path: path.to_path_buf(),
            limit: MAX_FILE_BYTES,
        });
    }
    let bytes = std::fs::read(path).map_err(|err| FileError::Io {
        path: path.to_path_buf(),
        source: err,
    })?;
    if let Some(mime) = detect_image_mime(path, &bytes) {
        return Ok(FileRead::Image(encode_image(path, mime, &bytes)?));
    }
    let text = String::from_utf8(bytes).map_err(|_| FileError::NotUtf8 {
        path: path.to_path_buf(),
    })?;
    Ok(FileRead::Text(text))
}

/// Base64-encode image bytes into the `ImageContent` shape the agent loop
/// already understands.
fn encode_image(path: &Path, mime: &str, bytes: &[u8]) -> Result<ImageContent, FileError> {
    use std::io::Write;
    let mut buf = Vec::with_capacity(bytes.len().div_ceil(3) * 4);
    let mut enc = base64::EncoderWriter::new(&mut buf, &BASE64_TABLE);
    enc.write_all(bytes).map_err(|err| FileError::Io {
        path: path.to_path_buf(),
        source: err,
    })?;
    drop(enc);
    Ok(ImageContent {
        mime_type: mime.to_string(),
        data: String::from_utf8(buf).unwrap_or_default(),
    })
}

/// Process standalone `@file` CLI arguments into text and image
/// attachments — upstream `processFileArguments` (`cli/file-processor.ts`).
///
/// Each path is resolved against the cwd (`~` expanded). A missing file is
/// an error, an empty file is skipped, an image becomes an attachment plus
/// a `<file name="…">hints</file>` reference (or the `[Image omitted: …]`
/// message when it cannot be converted), and anything else is read
/// as text (BOM stripped) into a `<file name="…">\n…\n</file>` block.
/// Unlike the inline [`expand_prompt`] path there is no size cap, matching
/// upstream.
pub fn process_file_arguments(file_args: &[String]) -> Result<ExpandedPrompt, FileError> {
    let mut out = ExpandedPrompt::default();
    for raw in file_args {
        let path = resolve_path(raw);
        let metadata = std::fs::metadata(&path).map_err(|err| {
            if err.kind() == std::io::ErrorKind::NotFound {
                FileError::NotFound { path: path.clone() }
            } else {
                FileError::Io {
                    path: path.clone(),
                    source: err,
                }
            }
        })?;
        if metadata.is_dir() {
            return Err(FileError::IsDirectory { path });
        }
        if metadata.len() == 0 {
            continue;
        }
        // Upstream sniffs the file head only (`detectSupportedImageMimeTypeFromFile`).
        let image_mime =
            crate::image::detect_supported_image_mime_type_from_file(&path).map_err(|err| {
                FileError::Io {
                    path: path.clone(),
                    source: err,
                }
            })?;
        let bytes = std::fs::read(&path).map_err(|err| FileError::Io {
            path: path.clone(),
            source: err,
        })?;
        if let Some(mime) = image_mime {
            // Upstream passes `autoResizeImages: false` here: the image is only
            // converted to an inline format; resizing happens when the prompt
            // is sent (`initial_message::normalize_prompt_images`).
            let options = crate::image::ProcessImageOptions {
                auto_resize: false,
                resize: None,
            };
            match crate::image::process_image(&bytes, mime, &options) {
                crate::image::ProcessedImage::Omitted { message } => {
                    out.text.push_str(&format!(
                        "<file name=\"{}\">{message}</file>\n",
                        path.display()
                    ));
                }
                crate::image::ProcessedImage::Ok {
                    data,
                    mime_type,
                    hints,
                } => {
                    out.images.push(ImageContent { mime_type, data });
                    out.text.push_str(&format!(
                        "<file name=\"{}\">{}</file>\n",
                        path.display(),
                        hints.join("\n")
                    ));
                }
            }
            continue;
        }
        let text = String::from_utf8_lossy(&bytes);
        let text = crate::paths::strip_bom(&text);
        out.text.push_str(&format!(
            "<file name=\"{}\">\n{}\n</file>\n",
            path.display(),
            text
        ));
    }
    Ok(out)
}

/// Tiny base64 alphabet table (RFC 4648 standard). Defined locally so
/// the file-processor does not pull in the `base64` crate.
const BASE64_TABLE: [u8; 64] = *b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

mod base64 {
    use std::io::Write;

    pub(super) struct EncoderWriter<'a, W: Write> {
        inner: &'a mut W,
        buf: [u8; 3],
        len: usize,
    }

    impl<'a, W: Write> EncoderWriter<'a, W> {
        pub(super) fn new(inner: &'a mut W, _table: &[u8; 64]) -> Self {
            Self {
                inner,
                buf: [0; 3],
                len: 0,
            }
        }
    }

    impl<W: Write> Write for EncoderWriter<'_, W> {
        fn write(&mut self, mut src: &[u8]) -> std::io::Result<usize> {
            let written = src.len();
            while !src.is_empty() {
                let take = src.len().min(3 - self.len);
                self.buf[self.len..self.len + take].copy_from_slice(&src[..take]);
                self.len += take;
                src = &src[take..];
                if self.len == 3 {
                    let n = ((self.buf[0] as u32) << 16)
                        | ((self.buf[1] as u32) << 8)
                        | self.buf[2] as u32;
                    let alphabet =
                        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
                    let out = [
                        alphabet[((n >> 18) & 0x3F) as usize],
                        alphabet[((n >> 12) & 0x3F) as usize],
                        alphabet[((n >> 6) & 0x3F) as usize],
                        alphabet[(n & 0x3F) as usize],
                    ];
                    self.inner.write_all(&out)?;
                    self.len = 0;
                }
            }
            Ok(written)
        }

        fn flush(&mut self) -> std::io::Result<()> {
            self.inner.flush()
        }
    }

    impl<W: Write> Drop for EncoderWriter<'_, W> {
        fn drop(&mut self) {
            // Best-effort flush of any remaining bytes.
            if self.len > 0 {
                let alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
                let mut n =
                    ((self.buf[0] as u32) << 16) | ((self.buf[1] as u32) << 8) | self.buf[2] as u32;
                let pad = 3 - self.len;
                n <<= pad * 8;
                let mut out = [alphabet[((n >> 18) & 0x3F) as usize], 0, 0, 0];
                out[1] = alphabet[((n >> 12) & 0x3F) as usize];
                if self.len >= 2 {
                    out[2] = alphabet[((n >> 6) & 0x3F) as usize];
                } else {
                    out[2] = b'=';
                }
                if self.len >= 3 {
                    out[3] = alphabet[(n & 0x3F) as usize];
                } else {
                    out[3] = b'=';
                }
                let _ = self.inner.write_all(&out);
            }
        }
    }
}

/// Detect an image MIME type from the file extension and a few magic
/// bytes. Returns `None` for everything else (text, unknown binary).
fn detect_image_mime(path: &Path, bytes: &[u8]) -> Option<&'static str> {
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase());
    let by_ext = match ext.as_deref() {
        Some("png") => Some("image/png"),
        Some("jpg") | Some("jpeg") => Some("image/jpeg"),
        Some("gif") => Some("image/gif"),
        Some("webp") => Some("image/webp"),
        _ => None,
    };
    if by_ext.is_some() {
        return by_ext;
    }
    // Magic-byte fallback when the extension is missing / unknown.
    if bytes.len() >= 8 && &bytes[..8] == b"\x89PNG\r\n\x1a\n" {
        return Some("image/png");
    }
    if bytes.len() >= 3 && &bytes[..3] == b"\xFF\xD8\xFF" {
        return Some("image/jpeg");
    }
    if bytes.len() >= 6 && (&bytes[..6] == b"GIF87a" || &bytes[..6] == b"GIF89a") {
        return Some("image/gif");
    }
    if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    None
}

/// Decide whether stdin is a TTY. Factored out so it can be overridden
/// from tests by injecting a fake stdin via [`set_stdin_tty_override`].
fn is_stdin_a_tty() -> bool {
    if let Some(value) = stdin_tty_override() {
        return value;
    }
    std::io::stdin().is_terminal()
}

// Test override plumbing — a single `AtomicI8` so the three possible
// states (unset / force-tty / force-piped) all fit without races.
use std::sync::atomic::{AtomicI8, Ordering};
static STDIN_TTY_OVERRIDE: AtomicI8 = AtomicI8::new(STATE_UNSET);
const STATE_UNSET: i8 = 0;
const STATE_FORCE_TTY: i8 = 1;
const STATE_FORCE_PIPED: i8 = 2;

/// Override the result of [`std::io::stdin().is_terminal()`] for tests.
/// Pass `Some(true)` to force a TTY (the piped branch returns `None`);
/// pass `Some(false)` to force a non-TTY (the piped branch returns the
/// piped content). Pass `None` to use the real `is_terminal()`.
pub fn set_stdin_tty_override(value: Option<bool>) {
    let state = match value {
        None => STATE_UNSET,
        Some(true) => STATE_FORCE_TTY,
        Some(false) => STATE_FORCE_PIPED,
    };
    STDIN_TTY_OVERRIDE.store(state, Ordering::SeqCst);
}

fn stdin_tty_override() -> Option<bool> {
    match STDIN_TTY_OVERRIDE.load(Ordering::SeqCst) {
        STATE_FORCE_TTY => Some(true),
        STATE_FORCE_PIPED => Some(false),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn write_temp(contents: &[u8], ext: &str) -> PathBuf {
        // `pid + nanos` collides between parallel tests of the same process;
        // the counter is what makes each caller's directory its own.
        use std::sync::atomic::{AtomicU64, Ordering};
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "pi-coding-agent-fileproc-{}-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("file.{ext}"));
        let mut f = std::fs::File::create(&path).unwrap();
        f.write_all(contents).unwrap();
        path
    }

    #[test]
    fn expands_at_file_into_block() {
        let path = write_temp(b"hello world", "txt");
        let prompt = format!("please review @{}", path.display());
        let out = expand_prompt(&prompt, None).unwrap();
        assert!(out.images.is_empty());
        assert!(out.text.contains("<file"));
        assert!(out.text.contains("hello world"));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn appends_stdin_after_files() {
        let path = write_temp(b"file body", "txt");
        let prompt = format!("@{} on stdin", path.display());
        let stdin = Some("piped content");
        let out = expand_prompt(&prompt, stdin).unwrap();
        assert!(out.text.contains("<stdin>"));
        assert!(out.text.contains("piped content"));
        assert!(out.text.contains("file body"));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn rejects_missing_file() {
        let prompt = "@/does/not/exist/file.txt please";
        let err = expand_prompt(prompt, None).unwrap_err();
        assert!(matches!(err, FileError::NotFound { .. }));
        assert_eq!(err.exit_code(), crate::exit_codes::FAILURE);
        assert_eq!(crate::exit_codes::flatten_with(true, 64), 64);
    }

    #[test]
    fn rejects_directory() {
        let dir = std::env::temp_dir().join(format!(
            "pi-coding-agent-fileproc-dir-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let prompt = format!("@{} inspect", dir.display());
        let err = expand_prompt(&prompt, None).unwrap_err();
        assert!(matches!(err, FileError::IsDirectory { .. }));
        assert_eq!(err.exit_code(), crate::exit_codes::FAILURE);
        assert_eq!(crate::exit_codes::flatten_with(true, 64), 64);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_oversize_file() {
        let path = write_temp(&vec![b'a'; (MAX_FILE_BYTES as usize) + 1], "txt");
        let prompt = format!("@{} body", path.display());
        let err = expand_prompt(&prompt, None).unwrap_err();
        assert!(matches!(err, FileError::TooLarge { .. }));
        assert_eq!(err.exit_code(), crate::exit_codes::FAILURE);
        assert_eq!(crate::exit_codes::flatten_with(true, 64), 64);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn detects_image_by_extension() {
        // Minimal PNG signature so detect_image_mime returns image/png
        // even without the extension-based shortcut.
        let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
        bytes.extend_from_slice(&[0; 32]);
        let path = write_temp(&bytes, "png");
        let prompt = format!("@{}", path.display());
        let out = expand_prompt(&prompt, None).unwrap();
        assert_eq!(out.images.len(), 1);
        assert_eq!(out.images[0].mime_type, "image/png");
        assert!(!out.images[0].data.is_empty());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn double_at_is_literal() {
        let out = expand_prompt("email me at @@someone", None).unwrap();
        assert!(out.text.contains("email me at @someone"));
    }
}
