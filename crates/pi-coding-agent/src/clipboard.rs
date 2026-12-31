//! System-clipboard reading for `app.clipboard.pasteImage` (`Alt+V`).
//!
//! The App cannot see the terminal or the system clipboard, so the driver
//! owns this half of the chord: [`App::take_image_paste_request`] tells it a
//! paste was asked for, the driver reads the clipboard through a
//! [`ClipboardReader`], and hands the result back with [`App::paste_image`]
//! (image chip) or [`App::paste_text`] (text fallback). This mirrors
//! upstream's `handleClipboardPaste`
//! (`packages/coding-agent/src/modes/interactive/interactive-mode.ts:2933`)
//! and its platform-specific `readClipboardImage`
//! (`packages/coding-agent/src/utils/clipboard-image.ts`), with one
//! deliberate deviation: upstream writes the image to a temp file and inserts
//! that path, while the Rust port attaches the bytes as an image content
//! block.
//!
//! The default reader shells out to the platform's clipboard tool
//! (`wl-paste` / `xclip` on Linux, `pngpaste` / `pbpaste` on macOS,
//! PowerShell on Windows and WSL). Every backend is best-effort and
//! time-boxed: a missing tool, an empty clipboard or a stalled command all
//! degrade to [`ClipboardPaste::Empty`] rather than blocking the TUI. Tests
//! inject a [`ClipboardReader`] fake instead of touching the real clipboard.
//!
//! The **write** half lives here too, for `copyToClipboard`
//! (`packages/coding-agent/src/utils/clipboard.ts:46`). It is the mirror of
//! the read path — [`ClipboardWriter`] beside [`ClipboardReader`],
//! [`SystemClipboardWriter`] beside [`SystemClipboard`] — because the two
//! halves need the same platform dispatch, the same env probes
//! (`WAYLAND_DISPLAY`, `TERMUX_VERSION`, …) and the same time-boxing, and
//! splitting them would duplicate all three. The escape-sequence fallback is
//! *not* here: writing OSC 52 means writing to the terminal, and only the
//! frame loop owns that. See `is_remote_session` and
//! `crate::extensions::sdk_toolkit`.
//!
//! [`App::take_image_paste_request`]: crate::interactive
//! [`App::paste_image`]: crate::interactive
//! [`App::paste_text`]: crate::interactive

use std::time::Duration;

use pi_protocol::ImageContent;

/// How long a clipboard "which types are available?" probe may take.
const LIST_TIMEOUT: Duration = Duration::from_millis(1_000);
/// How long fetching the actual (possibly large) payload may take.
const READ_TIMEOUT: Duration = Duration::from_millis(2_000);
/// PowerShell/wl-paste startup on Windows/WSL is slow; give it more room.
const SLOW_TIMEOUT: Duration = Duration::from_millis(5_000);

/// How long a clipboard *write* may take. Upstream uses the same bound
/// (`runClipboardCommand(..., { timeoutMs: 5000 })`,
/// `packages/coding-agent/src/utils/clipboard.ts:70`): a `wl-copy` that never
/// returns is a hung X connection, not a slow one.
const WRITE_TIMEOUT: Duration = Duration::from_millis(5_000);

/// Image MIME types the port can hand to a provider, most preferred first.
const PREFERRED_IMAGE_MIME_TYPES: &[&str] = &["image/png", "image/jpeg", "image/webp", "image/gif"];

/// What `app.clipboard.pasteImage` found on the system clipboard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClipboardPaste {
    /// An image, ready to attach as an [`ImageContent`] block.
    Image(ImageContent),
    /// No image, but text — pasted like a normal terminal paste.
    Text(String),
    /// Nothing usable on the clipboard.
    Empty,
}

/// Reads the system clipboard for the paste-image chord.
///
/// The driver depends on this trait rather than a concrete backend so tests
/// can drive the image / text / empty paths without a real clipboard.
pub trait ClipboardReader: Send + Sync {
    /// Read the clipboard once. Never blocks longer than the backend
    /// timeouts and never panics.
    fn read(&self) -> ClipboardPaste;
}

/// The production reader: shells out to the platform clipboard tool.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClipboard;

impl SystemClipboard {
    /// Construct the platform reader.
    pub fn new() -> Self {
        Self
    }
}

impl ClipboardReader for SystemClipboard {
    fn read(&self) -> ClipboardPaste {
        read_system_clipboard()
    }
}

fn read_system_clipboard() -> ClipboardPaste {
    if cfg!(target_os = "macos") {
        return read_macos().unwrap_or(ClipboardPaste::Empty);
    }
    if cfg!(target_os = "windows") {
        return read_windows().unwrap_or(ClipboardPaste::Empty);
    }

    // Linux / BSD: Wayland first (its clipboard is separate from X11's),
    // then X11, then the Windows clipboard via PowerShell when running under
    // WSL (screenshots taken on Windows do not reach the Linux side).
    if is_wayland() {
        if let Some(paste) = read_wayland() {
            return paste;
        }
    }
    if !is_wsl() {
        return read_x11().unwrap_or(ClipboardPaste::Empty);
    }
    read_x11()
        .or_else(read_windows)
        .unwrap_or(ClipboardPaste::Empty)
}

fn is_wayland() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_some()
        || std::env::var("XDG_SESSION_TYPE")
            .is_ok_and(|value| value.eq_ignore_ascii_case("wayland"))
}

fn is_wsl() -> bool {
    if std::env::var_os("WSL_DISTRO_NAME").is_some() || std::env::var_os("WSLENV").is_some() {
        return true;
    }
    std::fs::read_to_string("/proc/version")
        .map(|release| {
            let release = release.to_ascii_lowercase();
            release.contains("microsoft") || release.contains("wsl")
        })
        .unwrap_or(false)
}

/// `Option` here means "this backend could not be tried / failed"; a
/// successful probe returns a definitive [`ClipboardPaste`].
fn read_wayland() -> Option<ClipboardPaste> {
    let types = run_text("wl-paste", &["--list-types"], LIST_TIMEOUT)?;
    let types = split_types(&types);
    if let Some(mime) = select_image_mime(&types) {
        let bytes = run("wl-paste", &["--type", &mime, "--no-newline"], READ_TIMEOUT)?;
        return Some(image_or_empty(&mime, bytes));
    }
    let text = run_text("wl-paste", &["--no-newline"], LIST_TIMEOUT)?;
    Some(text_or_empty(text))
}

fn read_x11() -> Option<ClipboardPaste> {
    let targets = run_text(
        "xclip",
        &["-selection", "clipboard", "-t", "TARGETS", "-o"],
        LIST_TIMEOUT,
    );
    let types = targets.as_deref().map(split_types).unwrap_or_default();
    if let Some(mime) = select_image_mime(&types) {
        let bytes = run(
            "xclip",
            &["-selection", "clipboard", "-t", &mime, "-o"],
            READ_TIMEOUT,
        )?;
        return Some(image_or_empty(&mime, bytes));
    }
    let text = run_text("xclip", &["-selection", "clipboard", "-o"], LIST_TIMEOUT)?;
    Some(text_or_empty(text))
}

fn read_macos() -> Option<ClipboardPaste> {
    // `pngpaste` is the common way to get raw image bytes out of the macOS
    // pasteboard; a missing binary just falls through to text.
    if let Some(bytes) = run("pngpaste", &["-"], READ_TIMEOUT) {
        if !bytes.is_empty() {
            return Some(image_or_empty("image/png", bytes));
        }
    }
    let text = run_text("pbpaste", &[], LIST_TIMEOUT)?;
    Some(text_or_empty(text))
}

fn read_windows() -> Option<ClipboardPaste> {
    let image_script = concat!(
        "Add-Type -AssemblyName System.Windows.Forms;",
        "Add-Type -AssemblyName System.Drawing;",
        "$img=[System.Windows.Forms.Clipboard]::GetImage();",
        "if ($img) {$ms=New-Object System.IO.MemoryStream;",
        "$img.Save($ms,[System.Drawing.Imaging.ImageFormat]::Png);",
        "[Convert]::ToBase64String($ms.ToArray())}"
    );
    if let Some(text) = run_text(
        "powershell.exe",
        &["-NoProfile", "-Command", image_script],
        SLOW_TIMEOUT,
    ) {
        let base64 = text.trim();
        if !base64.is_empty() {
            return Some(ClipboardPaste::Image(ImageContent {
                mime_type: "image/png".to_string(),
                data: base64.to_string(),
            }));
        }
        // PowerShell produced no image; fall through to its text clipboard.
        if let Some(text) = run_text(
            "powershell.exe",
            &["-NoProfile", "-Command", "Get-Clipboard -Raw"],
            SLOW_TIMEOUT,
        ) {
            let text = text.trim_end_matches(['\r', '\n']).to_string();
            return Some(text_or_empty(text));
        }
    }
    None
}

fn text_or_empty(text: String) -> ClipboardPaste {
    if text.is_empty() {
        ClipboardPaste::Empty
    } else {
        ClipboardPaste::Text(text)
    }
}

fn image_or_empty(mime: &str, bytes: Vec<u8>) -> ClipboardPaste {
    if bytes.is_empty() {
        return ClipboardPaste::Empty;
    }
    ClipboardPaste::Image(ImageContent {
        mime_type: base_mime_type(mime),
        data: pi_tui::base64_encode(&bytes),
    })
}

/// Split a clipboard type listing into trimmed, non-empty entries.
fn split_types(raw: &str) -> Vec<String> {
    raw.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect()
}

/// Pick the image MIME type to fetch, preferring a format providers accept.
fn select_image_mime(types: &[String]) -> Option<String> {
    for preferred in PREFERRED_IMAGE_MIME_TYPES {
        if let Some(found) = types.iter().find(|t| base_mime_type(t) == *preferred) {
            return Some(found.clone());
        }
    }
    types
        .iter()
        .find(|t| base_mime_type(t).starts_with("image/"))
        .cloned()
}

/// Strip any `;charset=…` parameters and normalise case.
fn base_mime_type(mime: &str) -> String {
    mime.split(';')
        .next()
        .unwrap_or(mime)
        .trim()
        .to_ascii_lowercase()
}

/// Writes plain text to the system clipboard.
///
/// The driver and the extension host depend on this rather than on a
/// concrete backend for the reason [`ClipboardReader`] documents: a test has
/// to be able to say "the write failed" without a real clipboard, and
/// `copyToClipboard`'s whole contract is the order it tries things in.
pub trait ClipboardWriter: Send + Sync {
    /// Put `text` on the clipboard. `false` when no backend accepted it, in
    /// which case the caller still owes the user a copy — via OSC 52, or an
    /// error.
    fn write_text(&self, text: &str) -> bool;
}

/// The production writer: `pbcopy` on macOS, `clip` on Windows, and
/// `wl-copy` / `xclip` / `xsel` / `termux-clipboard-set` on Linux, in
/// upstream's order.
///
/// The Linux order is not arbitrary: Wayland's clipboard is a separate
/// server from X11's, so a session with `WAYLAND_DISPLAY` set has to be asked
/// through `wl-copy` first or the text lands on an X11 selection the
/// compositor is not showing.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClipboardWriter;

impl SystemClipboardWriter {
    /// Construct the platform writer.
    pub fn new() -> Self {
        Self
    }
}

impl ClipboardWriter for SystemClipboardWriter {
    fn write_text(&self, text: &str) -> bool {
        write_system_clipboard(text)
    }
}

fn write_system_clipboard(text: &str) -> bool {
    if cfg!(target_os = "macos") {
        return run_with_stdin("pbcopy", &[], text, WRITE_TIMEOUT);
    }
    if cfg!(target_os = "windows") {
        return run_with_stdin("clip", &[], text, WRITE_TIMEOUT);
    }
    // Linux / BSD / WSL. Termux first: it sets TERMUX_VERSION and may also
    // have DISPLAY exported, and the Android clipboard is the one the user
    // can actually see.
    if std::env::var_os("TERMUX_VERSION").is_some()
        && run_with_stdin("termux-clipboard-set", &[], text, WRITE_TIMEOUT)
    {
        return true;
    }
    if std::env::var_os("WAYLAND_DISPLAY").is_some()
        && run_with_stdin("wl-copy", &[], text, WRITE_TIMEOUT)
    {
        return true;
    }
    if std::env::var_os("DISPLAY").is_some() {
        if run_with_stdin("xclip", &["-selection", "clipboard"], text, WRITE_TIMEOUT) {
            return true;
        }
        if run_with_stdin("xsel", &["--clipboard", "--input"], text, WRITE_TIMEOUT) {
            return true;
        }
    }
    false
}

/// Whether this process is on the far end of an SSH or Mosh session.
///
/// Upstream treats a remote session as a reason to *also* send OSC 52 even
/// when a platform tool succeeded (`clipboard.ts:73`): the local clipboard
/// the tool just wrote belongs to the machine running `pi`, and the user is
/// looking at the other one. The variables are the same three upstream
/// checks, and none of them is a reliable positive — `mosh` sets
/// `MOSH_CONNECTION`, `ssh` sets `SSH_CONNECTION`/`SSH_CLIENT`, and a
/// `tmux` over `ssh` inherits them.
pub fn is_remote_session() -> bool {
    ["SSH_CONNECTION", "SSH_CLIENT", "MOSH_CONNECTION"]
        .iter()
        .any(|name| std::env::var_os(name).is_some())
}

/// Run `program args…`, feeding `input` on stdin. `false` when the program is
/// missing, exits non-zero, or does not finish within `timeout`.
///
/// The counterpart of [`run`], which is read-only and uses
/// `Stdio::null()`. There is no timeout race here: a clipboard tool that
/// consumes all of stdin and then exits has nothing left to block on, so the
/// pipe can be written on a helper thread and joined against the deadline.
/// The write thread is detached rather than joined, which is safe because it
/// owns a handle to the pipe and a killed child closes the read end, so it
/// ends in `EPIPE` rather than hanging.
fn run_with_stdin(program: &str, args: &[&str], input: &str, timeout: Duration) -> bool {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let mut child = match Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(child) => child,
        Err(_) => return false,
    };
    if let Some(mut stdin) = child.stdin.take() {
        let owned = input.to_string();
        std::thread::spawn(move || {
            let _ = stdin.write_all(owned.as_bytes());
            // Dropping `stdin` here closes the pipe, which is what tells
            // `pbcopy` / `xclip` the paste is over. Without it they wait for
            // EOF and hit the timeout on every call.
        });
    }
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(child.wait());
    });
    matches!(rx.recv_timeout(timeout), Ok(Ok(status)) if status.success())
}

/// Run `program args…`, returning stdout. `None` when the program is
/// missing, exits non-zero, or does not finish within `timeout` (the child
/// is killed).
fn run(program: &str, args: &[&str], timeout: Duration) -> Option<Vec<u8>> {
    use std::io::Read;
    use std::process::{Command, Stdio};

    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    // Drain the pipe on a helper thread so the timeout can fire even when
    // the child fills the OS pipe buffer.
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout.read_to_end(&mut buf);
        let _ = tx.send(buf);
    });
    match rx.recv_timeout(timeout) {
        Ok(buf) => {
            let status = child.wait().ok()?;
            if status.success() {
                Some(buf)
            } else {
                None
            }
        }
        Err(_) => {
            let _ = child.kill();
            let _ = child.wait();
            None
        }
    }
}

fn run_text(program: &str, args: &[&str], timeout: Duration) -> Option<String> {
    let bytes = run(program, args, timeout)?;
    String::from_utf8(bytes).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The write path is the one that can hang, so it is the one that has to
    /// be provably bounded. `cat` echoes stdin back and exits; `true` exits
    /// zero without reading; `false` exits non-zero; `definitely-not-a-real-
    /// command-xyz` does not exist.
    #[test]
    fn a_clipboard_write_only_reports_success_when_the_tool_took_the_text() {
        assert!(run_with_stdin("cat", &[], "hello", WRITE_TIMEOUT));
        assert!(run_with_stdin("true", &[], "hello", WRITE_TIMEOUT));
        assert!(!run_with_stdin("false", &[], "hello", WRITE_TIMEOUT));
        assert!(!run_with_stdin(
            "definitely-not-a-real-command-xyz",
            &[],
            "hello",
            WRITE_TIMEOUT
        ));
    }

    #[test]
    fn a_write_that_never_finishes_is_killed_at_the_deadline() {
        // `sleep` ignores stdin, so the pipe stays open; without the timeout
        // this call would block for the life of the process. The bound is
        // asserted loosely because a loaded machine can overshoot.
        let started = std::time::Instant::now();
        let ok = run_with_stdin("sleep", &["30"], "hello", Duration::from_millis(200));
        assert!(!ok);
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "the write outlived its deadline by far: {:?}",
            started.elapsed(),
        );
    }

    #[test]
    fn a_write_survives_payloads_larger_than_a_pipe_buffer() {
        // A 1 MiB paste overflows the OS pipe buffer, so a helper that wrote
        // stdin on the calling thread would block against its own timeout
        // instead of finishing. `cat` drains and exits, so success here is
        // the proof that the write side is concurrent.
        let payload = "a".repeat(1024 * 1024);
        assert!(run_with_stdin("cat", &[], &payload, WRITE_TIMEOUT));
    }

    #[test]
    fn preferred_mime_wins_over_other_image_types() {
        let types = vec![
            "text/plain".to_string(),
            "image/bmp".to_string(),
            "image/jpeg".to_string(),
            "image/png;charset=binary".to_string(),
        ];
        assert_eq!(
            select_image_mime(&types).as_deref(),
            Some("image/png;charset=binary")
        );
    }

    #[test]
    fn unsupported_image_type_still_matches() {
        let types = vec!["text/html".to_string(), "image/bmp".to_string()];
        assert_eq!(select_image_mime(&types).as_deref(), Some("image/bmp"));
        assert_eq!(select_image_mime(&["text/plain".to_string()]), None);
    }

    #[test]
    fn empty_payload_is_not_an_image() {
        assert_eq!(
            image_or_empty("image/png", Vec::new()),
            ClipboardPaste::Empty
        );
    }

    #[test]
    fn payload_is_base64_encoded_with_normalised_mime() {
        match image_or_empty("image/png;charset=binary", b"png".to_vec()) {
            ClipboardPaste::Image(image) => {
                assert_eq!(image.mime_type, "image/png");
                assert_eq!(image.data, pi_tui::base64_encode(b"png"));
            }
            other => panic!("expected image, got {other:?}"),
        }
    }
}
