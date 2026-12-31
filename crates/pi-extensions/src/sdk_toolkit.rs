//! The injection port behind the `host_sdk_*` imports.
//!
//! The SDK modules the shim re-exports (`@earendil-works/pi-tui`,
//! `@earendil-works/pi-coding-agent`) are backed by code that lives in
//! `pi-tui` and `pi-coding-agent`, both of which sit *above* this crate:
//! `pi-coding-agent` depends on `pi-extensions`, so the dependency cannot be
//! inverted to reach them. The port therefore lives here, in the layer that
//! needs it, and the crate that owns the implementations injects it through
//! [`crate::host::HostOptions::sdk_toolkit`].
//!
//! This is the same shape as [`crate::host::UiRegionHost`] and
//! `AutocompleteBaseProvider`: the shim always imports a `host_sdk_*` global,
//! but `install_imports` only installs the ones the injected toolkit can
//! actually serve. An embedder that wires nothing gets the upstream-shaped
//! `ERR_PI_SDK_UNIMPLEMENTED` error from the shim instead of a link failure,
//! which is what an extension written against upstream expects.
//!
//! Every method is synchronous and must not block: they run on the JS
//! thread, and the one that touches a terminal ([`render_diff`](Self::render_diff)
//! and [`highlight_code`](Self::highlight_code) only read a theme) is pure
//! computation over an owned snapshot.

/// Adapter behind the pure text / render helpers the shim re-exports under
/// the SDK specifiers.
///
/// Implementations are expected to be stateless and cheap: the shim calls
/// these from ordinary JavaScript, so a call sits on the extension's own
/// stack. A host that has a live theme should read it from a snapshot taken
/// when the theme changed rather than reaching for a lock on every call.
pub trait SdkToolkit: Send + Sync + 'static {
    /// `sliceByColumn(line, startCol, length, strict?)` from
    /// `@earendil-works/pi-tui`.
    ///
    /// The result keeps the ANSI sequences that were active inside the slice
    /// and the ones that preceded it, so a caller can cut a coloured line
    /// without losing its styling. See `packages/tui/src/utils.ts:1206`.
    fn slice_by_column(&self, line: &str, start_col: usize, length: usize, strict: bool) -> String;

    /// `getLanguageFromPath(filePath)` from `@earendil-works/pi-coding-agent`.
    ///
    /// Returns the language identifier, or `None` for upstream's `undefined`:
    /// a path with no recognised extension has no language, and a caller
    /// distinguishes that from an empty identifier.
    fn get_language_from_path(&self, file_path: &str) -> Option<String>;

    /// `highlightCode(code, lang?)` from
    /// `@earendil-works/pi-coding-agent`.
    ///
    /// Returns the highlighted source as one ANSI string with `\n` between
    /// lines, which is what upstream's `cli-highlight` returns before the
    /// shim splits it. `base_slot` is the theme slot the tokens inherit their
    /// background and attributes from — the shim passes `"mdCodeBlock"`,
    /// upstream's `theme.fg("mdCodeBlock", …)` fallback colour. An unknown
    /// or unsupported `language` must fall back to that base colour rather
    /// than fail, exactly as upstream does when `supportsLanguage` is false.
    fn highlight_code(&self, code: &str, language: Option<&str>, base_slot: &str) -> String;

    /// `renderDiff(diffText, options?)` from
    /// `@earendil-works/pi-coding-agent`.
    ///
    /// Returns the whole rendered diff as one ANSI string; upstream joins its
    /// result lines with `\n` and hands back a single string, so the shim must
    /// not re-join. `options.filePath` is unused upstream ("kept for API
    /// compatibility") and is not plumbed through the import.
    fn render_diff(&self, diff_text: &str) -> String;

    /// `copyToClipboard(text)` from `@earendil-works/pi-coding-agent`.
    ///
    /// Returns whether the text reached the clipboard. `false` is not a
    /// silent failure: upstream throws when it cannot copy, and the shim
    /// turns a `false` into that same throw, so an extension sees one
    /// outcome rather than a promise that resolves as if it worked.
    ///
    /// The whole fallback chain lives behind this one method on purpose: a
    /// platform tool, then the OSC 52 escape — and OSC 52 is emitted *even
    /// when the tool succeeded* on a remote session, because the clipboard
    /// the tool just wrote belongs to the machine running `pi`. Splitting
    /// that into separate port methods would push upstream's ordering into
    /// every implementor.
    ///
    /// Implementations run off the JavaScript thread (the import is async for
    /// the same reason upstream's is: a clipboard tool can take seconds), so
    /// this may block for as long as its own timeouts allow.
    fn copy_to_clipboard(&self, text: &str) -> bool;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The port has to be object-safe enough to sit behind `Arc<dyn …>` in
    /// `HostOptions`, which the blanket impl below is the proof of.
    fn assert_object_safe(_: &dyn SdkToolkit) {}

    struct Noop;

    impl SdkToolkit for Noop {
        fn slice_by_column(
            &self,
            _line: &str,
            _start_col: usize,
            _length: usize,
            _strict: bool,
        ) -> String {
            String::new()
        }

        fn get_language_from_path(&self, _file_path: &str) -> Option<String> {
            None
        }

        fn highlight_code(&self, _code: &str, _language: Option<&str>, _base_slot: &str) -> String {
            String::new()
        }

        fn render_diff(&self, _diff_text: &str) -> String {
            String::new()
        }

        fn copy_to_clipboard(&self, _text: &str) -> bool {
            false
        }
    }

    #[test]
    fn a_toolkit_is_usable_behind_a_trait_object() {
        let toolkit: std::sync::Arc<dyn SdkToolkit> = std::sync::Arc::new(Noop);
        assert_object_safe(toolkit.as_ref());
        assert_eq!(toolkit.get_language_from_path("a.rs"), None);
    }
}
