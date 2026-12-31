//! The `pi-extensions` [`SdkToolkit`] implementation.
//!
//! Everything this crate serves already exists: `sliceWithColumn` is
//! `pi_tui::utils::segments::slice_with_width`, `getLanguageFromPath` and the
//! highlighter are `pi_tui::utils::highlight`, and `renderDiff` is
//! [`crate::tools::render_diff`]. What did not exist was a way for the
//! extension host to reach them — `pi-extensions` sits below both crates, so
//! the port is declared there and filled in here. See
//! `crates/pi-extensions/src/sdk_toolkit.rs` for the dependency-inversion
//! argument.
//!
//! Rendering goes through `pi_tui`'s own `SpanStyle::ansi` rather than a
//! second ANSI encoder. That is the whole reason the toolkit is handed the
//! live [`Theme`] instead of the `UiEnvironment` wire snapshot the shim
//! reads: `renderDiff` marks changed tokens with `inverse`, and an encoder
//! built from slot-name-to-prefix pairs cannot express an attribute. Sharing
//! the App's renderer is what makes `highlightCode("…")` and `renderDiff(…)`
//! produce byte-identical output to what the user sees on screen.

use parking_lot::Mutex;
use std::sync::Arc;

use pi_extensions::sdk_toolkit::SdkToolkit;

use crate::clipboard::{is_remote_session, ClipboardWriter, SystemClipboardWriter};

/// Serves the SDK text / render helpers from this crate's `pi-tui` port.
///
/// Holds the theme slot rather than a theme: the theme is chosen (and can be
/// hot-reloaded) long after extensions have loaded, and it is republished by
/// the frame loop whenever it changes. Before the first publish — a headless
/// run, or a call that lands before the first frame — the helpers fall back
/// to a plain, uncoloured result, which is what a host with no theme can
/// honestly produce.
pub struct HostSdkToolkit {
    theme: Arc<Mutex<Option<Arc<pi_tui::theme::Theme>>>>,
    /// Where `copyToClipboard` leaves text that has to become an OSC 52
    /// escape. `None` when nothing will ever drain it, which turns the
    /// escape fallback off rather than letting it fill a queue forever.
    ///
    /// The queue is text, not a finished sequence: the frame loop encodes and
    /// writes it, next to the code that already does exactly that for a mouse
    /// selection. See
    /// [`crate::extensions::ui_bridge::TuiRegionHost::clipboard_outbox`].
    clipboard_outbox: Option<Arc<Mutex<Vec<String>>>>,
    /// The platform-tool half of the clipboard chain, behind a trait so a
    /// test can say "the tool failed" without one.
    writer: Arc<dyn ClipboardWriter>,
    /// Overrides [`is_remote_session`] when set.
    ///
    /// Only a test sets this. The real answer comes from three environment
    /// variables, and a test that depended on them would pass or fail
    /// depending on whether the machine running it had an `ssh` in its
    /// ancestry — which is exactly the kind of green that means nothing.
    remote_session: Option<bool>,
}

impl HostSdkToolkit {
    /// Bind to the slot [`crate::extensions::ui_bridge::TuiRegionHost::theme_slot`]
    /// publishes into, with no escape-sequence fallback.
    pub fn new(theme: Arc<Mutex<Option<Arc<pi_tui::theme::Theme>>>>) -> Self {
        Self {
            theme,
            clipboard_outbox: None,
            writer: Arc::new(SystemClipboardWriter::new()),
            remote_session: None,
        }
    }

    /// Add the escape-sequence fallback, drained by the frame loop.
    pub fn with_clipboard_outbox(mut self, outbox: Arc<Mutex<Vec<String>>>) -> Self {
        self.clipboard_outbox = Some(outbox);
        self
    }

    /// Replace the platform-tool backend. Tests use this; production does
    /// not.
    pub fn with_writer(mut self, writer: Arc<dyn ClipboardWriter>) -> Self {
        self.writer = writer;
        self
    }

    /// Pretend this is (or is not) a remote session. See
    /// [`Self::remote_session`].
    pub fn with_remote_session(mut self, remote: bool) -> Self {
        self.remote_session = Some(remote);
        self
    }

    fn is_remote_session(&self) -> bool {
        self.remote_session.unwrap_or_else(is_remote_session)
    }

    /// The current theme, or `None` before the frame loop's first publish.
    fn theme(&self) -> Option<Arc<pi_tui::theme::Theme>> {
        self.theme.lock().clone()
    }
}

impl SdkToolkit for HostSdkToolkit {
    fn slice_by_column(&self, line: &str, start_col: usize, length: usize, strict: bool) -> String {
        pi_tui::utils::segments::slice_with_width(line, start_col, length, strict).text
    }

    fn get_language_from_path(&self, file_path: &str) -> Option<String> {
        pi_tui::get_language_from_path(file_path).map(str::to_string)
    }

    fn highlight_code(&self, code: &str, language: Option<&str>, base_slot: &str) -> String {
        // An unknown slot name degrades to unstyled rather than to a guessed
        // colour: the caller names a slot it wants, and picking a different
        // one would be a lie about the theme. `highlight_code` still splits
        // the code into the right number of lines either way, which is what
        // the caller actually depends on.
        let base = pi_tui::SpanStyle {
            fg: pi_tui::ThemeColor::from_key(base_slot),
            ..pi_tui::SpanStyle::PLAIN
        };
        let lines = pi_tui::highlight_code(code, language, base);
        self.render(&lines)
    }

    fn render_diff(&self, diff_text: &str) -> String {
        self.render(&crate::tools::render_diff(diff_text))
    }

    /// Upstream's chain, in upstream's order: a platform tool, then OSC 52
    /// when the tool failed **or** when this is a remote session.
    ///
    /// The remote-session case is the one that is easy to get wrong. Over
    /// SSH the tool writes the clipboard of the machine running `pi`, and the
    /// user is looking at the other one, so a "successful" copy is not a copy
    /// the user will see. Upstream sends the escape anyway
    /// (`clipboard.ts:73`), and so does this.
    fn copy_to_clipboard(&self, text: &str) -> bool {
        let mut copied = self.writer.write_text(text);
        if self.is_remote_session() || !copied {
            // `osc52_fits` rather than encoding here: the encoding happens on
            // the frame loop, and a payload that will be refused must not be
            // queued first and discovered later.
            if let Some(outbox) = self
                .clipboard_outbox
                .as_ref()
                .filter(|_| pi_tui::osc52_fits(text))
            {
                outbox.lock().push(text.to_string());
                copied = true;
            }
        }
        copied
    }
}

impl HostSdkToolkit {
    /// Flatten styled lines to one ANSI string.
    ///
    /// The same join [`crate::tools::render_lines_ansi`] performs, so the
    /// toolkit does not need a theme to *join* — only to colour. Without a
    /// theme the result is the plain text of the same lines, which keeps
    /// `renderDiff`'s line structure intact and its content correct.
    fn render(&self, lines: &[pi_tui::StyledLine]) -> String {
        let Some(theme) = self.theme() else {
            return crate::tools::render_lines_plain(lines);
        };
        crate::tools::render_lines_ansi(lines, &theme)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pi_tui::theme::{ColorMode, ThemeColor};
    use pi_tui::{SpanStyle, StyledLine, StyledSpan};

    fn plain(text: &str) -> StyledSpan {
        StyledSpan::new(text.to_string(), SpanStyle::PLAIN)
    }

    fn dark_theme() -> Arc<pi_tui::Theme> {
        Arc::new(pi_tui::builtin_theme("dark", ColorMode::TrueColor).expect("built-in dark theme"))
    }

    #[test]
    fn the_theme_slot_round_trips() {
        let slot = Arc::new(Mutex::new(None));
        let toolkit = HostSdkToolkit::new(Arc::clone(&slot));
        // No publish yet: the plain fallback, not a panic and not a wrong
        // colour. A headless run and the frame before the loop's first tick
        // both look like this.
        assert!(toolkit.theme().is_none());
        assert_eq!(toolkit.render(&[vec![plain("x")]]), "x");

        *slot.lock() = Some(dark_theme());
        assert!(toolkit.theme().is_some());
    }

    #[test]
    fn every_theme_slot_name_resolves_back_to_its_slot() {
        // The bridge hands the shim slot *names*, so the reverse lookup has
        // to be total over the forward one. A slot that cannot be named back
        // is a slot `host_sdk_highlight_code` would silently drop.
        for slot in ThemeColor::ALL {
            assert_eq!(
                ThemeColor::from_key(slot.key()),
                Some(slot),
                "slot {} does not resolve back",
                slot.key(),
            );
        }
        assert_eq!(
            ThemeColor::from_key("mdCodeBlock"),
            Some(ThemeColor::MdCodeBlock)
        );
        assert_eq!(ThemeColor::from_key("noSuchSlot"), None);
    }

    #[test]
    fn an_unpublished_theme_still_returns_the_right_lines() {
        // The plain fallback has to preserve line count and content, or a
        // caller that numbers the lines (which is what `highlightCode` does
        // when it splits) would be reading the wrong source.
        let toolkit = HostSdkToolkit::new(Arc::new(Mutex::new(None)));
        let lines: Vec<StyledLine> = vec![
            vec![plain("let x = 1;")],
            vec![plain("")],
            vec![plain("let y = 2;")],
        ];
        assert_eq!(toolkit.render(&lines), "let x = 1;\n\nlet y = 2;");
    }

    /// A [`ClipboardWriter`] that answers whatever the test tells it to and
    /// counts the calls, so "the tool was tried" is assertable.
    struct FakeWriter {
        succeeds: bool,
        calls: Mutex<usize>,
    }

    impl FakeWriter {
        fn new(succeeds: bool) -> Self {
            Self {
                succeeds,
                calls: Mutex::new(0),
            }
        }
    }

    impl crate::clipboard::ClipboardWriter for FakeWriter {
        fn write_text(&self, _text: &str) -> bool {
            *self.calls.lock() += 1;
            self.succeeds
        }
    }

    #[test]
    fn a_local_copy_that_works_does_not_also_emit_an_escape_sequence() {
        let outbox = Arc::new(Mutex::new(Vec::new()));
        let toolkit = HostSdkToolkit::new(Arc::new(Mutex::new(None)))
            .with_clipboard_outbox(Arc::clone(&outbox))
            .with_writer(Arc::new(FakeWriter::new(true)))
            .with_remote_session(false);
        assert!(toolkit.copy_to_clipboard("hello"));
        assert!(
            outbox.lock().is_empty(),
            "a local tool already copied it; the escape would be a second, redundant write",
        );
    }

    #[test]
    fn a_remote_session_also_escapes_when_the_local_tool_worked() {
        // The case that is easy to get wrong: over SSH the tool writes the
        // clipboard of the machine running `pi`, and the user is looking at
        // the other one. A "successful" copy is not a copy the user sees.
        let outbox = Arc::new(Mutex::new(Vec::new()));
        let toolkit = HostSdkToolkit::new(Arc::new(Mutex::new(None)))
            .with_clipboard_outbox(Arc::clone(&outbox))
            .with_writer(Arc::new(FakeWriter::new(true)))
            .with_remote_session(true);
        assert!(toolkit.copy_to_clipboard("hello"));
        assert_eq!(outbox.lock().as_slice(), ["hello".to_string()]);
    }

    #[test]
    fn a_failed_tool_falls_back_to_the_escape_sequence() {
        let outbox = Arc::new(Mutex::new(Vec::new()));
        let toolkit = HostSdkToolkit::new(Arc::new(Mutex::new(None)))
            .with_clipboard_outbox(Arc::clone(&outbox))
            .with_writer(Arc::new(FakeWriter::new(false)))
            .with_remote_session(false);
        assert!(toolkit.copy_to_clipboard("hello"));
        assert_eq!(outbox.lock().as_slice(), ["hello".to_string()]);
    }

    #[test]
    fn a_host_with_no_terminal_reports_failure_instead_of_queueing_nobody_reads() {
        // A headless run has no frame loop, so an escape sequence would sit
        // in a queue forever. Reporting `false` is what makes the shim throw
        // upstream's "Failed to copy to clipboard" rather than resolve as if
        // the copy had happened.
        let toolkit = HostSdkToolkit::new(Arc::new(Mutex::new(None)))
            .with_writer(Arc::new(FakeWriter::new(false)))
            .with_remote_session(false);
        assert!(!toolkit.copy_to_clipboard("hello"));
    }

    #[test]
    fn an_over_long_payload_is_refused_rather_than_queued() {
        let outbox = Arc::new(Mutex::new(Vec::new()));
        let toolkit = HostSdkToolkit::new(Arc::new(Mutex::new(None)))
            .with_clipboard_outbox(Arc::clone(&outbox))
            .with_writer(Arc::new(FakeWriter::new(false)))
            .with_remote_session(false);
        let too_long = "a".repeat(pi_tui::MAX_OSC52_ENCODED_LENGTH);
        assert!(!toolkit.copy_to_clipboard(&too_long));
        assert!(outbox.lock().is_empty());
    }

    #[test]
    fn the_toolkit_serves_the_five_sdk_exports() {
        let toolkit = HostSdkToolkit::new(Arc::new(Mutex::new(Some(dark_theme()))));

        // `sliceByColumn` keeps the ANSI that was active inside the range.
        let coloured = "\x1b[31mhello world\x1b[39m";
        assert_eq!(
            toolkit.slice_by_column(coloured, 0, 5, false),
            "\x1b[31mhello"
        );
        // `getLanguageFromPath` is `string | undefined`, and an unknown
        // extension has to be distinguishable from an empty identifier.
        assert_eq!(
            toolkit.get_language_from_path("src/main.rs"),
            Some("rust".to_string()),
        );
        assert_eq!(toolkit.get_language_from_path("src/main.unknownext"), None);
        // `highlightCode` splits on the host side, so the host always returns a
        // newline-joined block with one line per source line.
        let highlighted = toolkit.highlight_code("let x = 1;\n", Some("rust"), "mdCodeBlock");
        assert_eq!(highlighted.matches('\n').count(), 1, "got {highlighted:?}");
        // An unsupported language falls back to the base colour instead of
        // failing, which is upstream's `supportsLanguage` guard.
        let plain = toolkit.highlight_code("hello", Some("not-a-language"), "mdCodeBlock");
        assert!(plain.contains("hello"));
        // `renderDiff` is a single string, not a list.
        let diff = toolkit.render_diff(" 1 a\n-2 b\n+2 c");
        assert!(diff.contains('a') && diff.contains('b') && diff.contains('c'));
    }
}
