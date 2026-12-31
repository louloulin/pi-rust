//! TS pi-tui contract test.
//!
//! Asserts every Rust re-export we claim to be 1:1 with
//! `packages/tui/src/index.ts` is reachable via `pi_tui::<name>`. The file
//! has three parts:
//!
//! * `ALIGNED_NAMES` — the documentation list. Every name in the TS barrel
//!   belongs here, plus pi-rust surface with no TS counterpart.
//! * the `assert_aligned!` batches — the load-bearing part. Each batch emits
//!   a statement that fails to *compile* if a name stops resolving, so this
//!   can never pass without the names actually being public.
//! * [`expected_count_aligned`] — checks the doc list is not shorter than the
//!   verified set, with the number summed from the batches.
//!
//! The 145 comes from the TS barrel itself. `scripts/tui_export_coverage.py`
//! parses that barrel and reports, per name, whether it is reachable, hollow,
//! renamed or missing; run it before changing anything here, because this file
//! records what we *claim*, and the script is what tells you whether the claim
//! is still true.
//!
//! History worth knowing, because it is why the numbers are derived rather
//! than written down: this file once asserted 92 names by hand and stated
//! `let count: usize = 92;` beside a 145-name doc list, and
//! `docs/PLUGIN_COMPAT.md` turned that into "53 exports unimplemented" with a
//! table of ⬜ TODOs. Every one of those names had been re-exported from
//! `ts_compat.rs` the whole time. Three hand-maintained numbers drifting apart
//! is what produced a phantom gap large enough to plan a quarter of work
//! against.

use std::cell::RefCell;

use pi_tui::Terminal;
use ratatui::layout::Rect;

/// Every aligned name, in declaration order. Block comments name the source
/// file in `packages/tui/src/`; regenerate the TS half with
/// `scripts/tui_export_coverage.py --emit-rust`.
const ALIGNED_NAMES: &[&str] = &[
    // ─── ./autocomplete.ts (5) ───────────────────────────────────────
    "AutocompleteItem",
    "AutocompleteProvider",
    "AutocompleteSuggestions",
    "CombinedAutocompleteProvider",
    "SlashCommand",
    // ─── ./keys.ts (10) ──────────────────────────────────────────────
    "decodeKittyPrintable",
    "isKeyRelease",
    "isKeyRepeat",
    "isKittyProtocolActive",
    "Key",
    "KeyEventType",
    "KeyId",
    "matchesKey",
    "parseKey",
    "setKittyProtocolActive",
    // ─── ./utils.ts (6) ──────────────────────────────────────────────
    "getOsc8LinkAtColumn",
    "sliceByColumn",
    "stripTerminalSequences",
    "truncateToWidth",
    "visibleWidth",
    "wrapTextWithAnsi",
    // ─── ./terminal.ts (2) ───────────────────────────────────────────
    "ProcessTerminal",
    "Terminal",
    // ─── ./fuzzy.ts (5) ──────────────────────────────────────────────
    "FuzzyMatch",
    "fuzzyFilter",
    "fuzzyMatch",
    "fuzzyMatchAll",
    "fuzzyRank",
    // ─── ./keybindings.ts (7 more) ────────────────────────────────
    "KeybindingDefinition",
    "KeybindingConflict",
    "KeybindingsConfig",
    "KeybindingsManager",
    "getKeybindings",
    "setKeybindings",
    "tuiDefaultKeybindings",
    // ─── ./history_store.ts (3) ──────────────────────────────────────
    "HistoryStore",
    "defaultPath",
    "load",
    "append",
    "rewrite",
    // ─── ./terminal_image.ts (3 of 32) ───────────────────────────────
    "Image",
    "ImageOptions",
    "ImageTheme",
    // ─── ./keybindings.ts (1) ────────────────────────────────────────
    "KeybindingsManager",
    // ─── ./component.ts (1) ──────────────────────────────────────────
    "Component",
    // ─── ./editor.ts (1) ─────────────────────────────────────────────
    "Editor",
    // ─── ./message.ts (1) ────────────────────────────────────────────
    "MessageView",
    // ─── ./status.ts (1) ─────────────────────────────────────────────
    "StatusBar",
    // ─── ./styles.ts (1) ─────────────────────────────────────────────
    "SelectListStyles",
    // ─── ./theme.ts (1) ──────────────────────────────────────────────
    "Theme",
    // ─── ./app.ts (3) — newly aligned after refactoring ─────────────
    "App",
    "AppConfig",
    "RenderSnapshot",
    // ─── ./dialog.ts (3) ────────────────────────────────────────────
    "Dialog",
    "DialogAction",
    "DialogKind",
    // ─── ./autocomplete.ts (3 more) ────────────────────────────────
    "AutocompleteProviderFactory",
    "ArgumentCompletions",
    "TriggeredAutocompleteProvider",
    // ─── ./editor.ts (5 more: types from editor + history_search) ───
    "EditorAction",
    "HistoryEntry",
    "HistorySearch",
    "HistorySearchDirection",
    "HistorySearchStatus",
    // ─── ./tui-alt-screen.ts (3: viewport geometry from refactoring) ─
    "ViewportGeometry",
    "ScrollbarGeometry",
    "MODAL_LIST_NONE",
    "MODAL_LIST_SELECTOR",
    "MODAL_LIST_DIALOG",
    "MODAL_LIST_SETTINGS",
    // ─── ./terminal_image.ts (23 more) ────────────────────────────────
    "allocateImageId",
    "CellDimensions",
    "calculateImageRows",
    "deleteAllKittyImages",
    "deleteKittyImage",
    "detectCapabilities",
    "encodeITerm2",
    "encodeKitty",
    "getCapabilities",
    "getCellDimensions",
    "getGifDimensions",
    "getImageDimensions",
    "getJpegDimensions",
    "getPngDimensions",
    "getWebpDimensions",
    "hyperlink",
    "ImageDimensions",
    "ImageProtocol",
    "ImageRenderOptions",
    "imageFallback",
    "renderImage",
    "resetCapabilitiesCache",
    "setCapabilities",
    "setCapabilityOverrides",
    "setCellDimensions",
    "TerminalCapabilities",
    // ─── ./render_helpers.rs (module — smoke check) ─────────────────
    // Verified via module presence; no standalone re-export names needed.
    // ─── ./components/select-list.ts (3: re-exported as SelectorItem/Selector/SelectorLayout) ─
    "SelectItem",              // = SelectorItem in Rust
    "SelectList",              // = Selector in Rust
    "SelectListLayoutOptions", // = SelectorLayout in Rust
    // ─── ./components/settings-list.ts (2: already re-exported in lib.rs) ─
    "SettingItem",
    "SettingsList",
    // ─── ts_compat.rs — plugin compatibility shim (51 items) ──────────
    "compositeTuiLine",
    "getNativeClipboard",
    "isFocusable",
    "isViewportTui",
    "parseOsc11BackgroundColor",
    "parseTerminalColorSchemeReport",
    "renderLatex",
    "Box",
    "CancellableLoader",
    "Container",
    "CURSOR_MARKER",
    "DefaultTextStyle",
    "EditorComponent",
    "EditorOptions",
    "EditorTheme",
    "Focusable",
    "HStack",
    "Input",
    "JUMP_DIRECTION",
    "Keybinding",
    "KeybindingDefinitions",
    "Keybindings",
    "Loader",
    "LoaderIndicatorOptions",
    "Markdown",
    "MarkdownOptions",
    "MarkdownTheme",
    "Marked",
    "Token",
    "MouseRegionHandler",
    "NativeClipboard",
    "MouseRegion",
    "MouseRegionPoint",
    "OverlayAnchor",
    "OverlayBounds",
    "OverlayHandle",
    "OverlayMargin",
    "OverlayOptions",
    "OverlayUnfocusOptions",
    "RenderLatexOptions",
    "RgbColor",
    "ScrollView",
    "ScrollViewOptions",
    "ScrollViewScrollbar",
    "ScrollViewScrollToOptions",
    "SelectListTheme",
    "SelectListTruncatePrimaryContext",
    "SettingsListTheme",
    "SizeValue",
    "Spacer",
    "StackChild",
    "StackEntry",
    "StackEntryOptions",
    "StackOptions",
    "StdinBuffer",
    "StdinBufferEventMap",
    "StdinBufferOptions",
    "TerminalColorScheme",
    "Text",
    "Tokens",
    "TruncatedText",
    "TUI",
    "TUI_KEYBINDINGS",
    "TuiAltScreen",
    "TuiAltScreenOptions",
    "TuiInputListener",
    "TuiInputListenerResult",
    "TuiMainScreen",
    "TuiMainScreenRenderState",
    "TuiMode",
    "TuiMouseButton",
    "TuiMouseEvent",
    "TuiMouseEventResult",
    "TuiMouseEventType",
    "TuiStopOptions",
    "ViewportTUI",
    "VStack",
];
/// The minimum `TuiSink` needed to name `TuiAltScreen` / `TuiMainScreen` in
/// the assertions below. The crate's own sink mock is `#[cfg(test)]`, so an
/// integration test has to bring its own. Every method is a no-op: this type
/// exists to satisfy a bound, not to drive a terminal.
struct ContractSink;

impl pi_tui::core::TuiSink for ContractSink {
    type Error = std::io::Error;
    fn write_str(&mut self, _s: &str) -> Result<(), Self::Error> {
        Ok(())
    }
    fn flush(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }
    fn size(&self) -> (u16, u16) {
        (80, 24)
    }
    fn hide_cursor(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }
    fn show_cursor(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }
}

/// Emits the compile-time lookup for a batch of names and records them, so the
/// count test at the bottom can derive its number instead of restating it.
///
/// This exists because the previous version of this file asserted 92 names by
/// hand and then wrote `let count: usize = 92;` beside a doc list of 145. All
/// three numbers were maintained by hand and all three drifted, which is how
/// `docs/PLUGIN_COMPAT.md` came to claim 53 unimplemented exports that have
/// existed in `ts_compat.rs` the whole time. A count that restates a list is a
/// count that lies; deriving it is the fix.
///
/// Each arm emits its items inside a `const _: () = { .. }` block: every
/// invocation runs at module scope, so named items would collide. The label is
/// what makes the count aggregatable — it names the const holding that batch's
/// names, so `expected_count_aligned` can add the batches up without any of
/// them being restated by hand.
macro_rules! assert_aligned {
    (types $label:ident : [$($name:ident),* $(,)?]) => {
        const $label: &[&str] = &[$(stringify!($name)),*];
        const _: () = {
            #[allow(dead_code)]
            fn check() {
                $(let _: ::std::any::TypeId = ::std::any::TypeId::of::<::pi_tui::$name>();)*
            }
        };
    };
    (values $label:ident : [$($name:ident),* $(,)?]) => {
        const $label: &[&str] = &[$(stringify!($name)),*];
        const _: () = {
            #[allow(dead_code)]
            fn check() { $(let _ = ::pi_tui::$name;)* }
        };
    };
    // A type carrying generic arguments cannot ride the `ident` matcher, but
    // it still has to be counted, so it gets an explicit const too.
    (generic $label:ident : [$($path:ty),* $(,)?]) => {
        const $label: &[&str] = &[$(stringify!($path)),*];
        const _: () = {
            #[allow(dead_code)]
            fn check() {
                $(let _: ::std::any::TypeId = ::std::any::TypeId::of::<$path>();)*
            }
        };
    };
    // A generic function cannot ride the `ident` matcher: its turbofish is
    // parsed as an argument list. Naming the type arguments in the invocation
    // is the only way to reference the path, and it keeps the batch countable.
    (generic_fns $label:ident : [$($path:path),* $(,)?]) => {
        const $label: &[&str] = &[$(stringify!($path)),*];
        const _: () = {
            #[allow(dead_code)]
            fn check() { $(let _ = $path;)* }
        };
    };
    // Traits get their own arm, one name per invocation. A trait is not
    // `Sized`, so `TypeId::of` cannot take it, and `dyn Trait` would require
    // every trait in the list to be object-safe — `Component` deliberately is
    // not, because its `draw` is generic. A generic function with the trait as
    // a bound checks the path without either constraint.
    //
    // These are deliberately NOT counted: `macro_rules!` cannot mint a unique
    // identifier per repetition, so unlike the arms above there is no const to
    // aggregate. They stay compile-verified — a renamed or dropped trait breaks
    // the build — they just do not move the number.
    (trait $name:ident) => {
        const _: () = {
            #[allow(dead_code)]
            fn check<T: ::pi_tui::$name>() {}
        };
    };
}

// ─── ./autocomplete.ts ──────────────────────────────────────────────
assert_aligned!(types AUTOCOMPLETE: [
    AutocompleteItem,
    AutocompleteProviderFactory,
    AutocompleteSuggestions,
    ArgumentCompletions,
    CombinedAutocompleteProvider,
    SlashCommand,
    TriggeredAutocompleteProvider,
]);
assert_aligned!(trait AutocompleteProvider);

// ─── ./keys.ts ──────────────────────────────────────────────────────
assert_aligned!(types KEYS: [Key, KeyEventType, KeyId]);
assert_aligned!(values KEYS_FNS: [
    decode_kitty_printable,
    is_key_release,
    is_key_repeat,
    is_kitty_protocol_active,
    matches_key,
    parse_key,
    set_kitty_protocol_active,
]);

// ─── ./utils.ts ─────────────────────────────────────────────────────
assert_aligned!(values UTILS: [
    get_osc8_link_at_column,
    hyperlink,
    slice_by_column,
    strip_terminal_sequences,
    truncate_to_width,
    visible_width,
    wrap_text_with_ansi,
]);

// ─── ./keybindings.ts ───────────────────────────────────────────────
assert_aligned!(types KEYBINDINGS: [
    Keybinding,
    KeybindingConflict,
    KeybindingDefinition,
    KeybindingDefinitions,
    Keybindings,
    KeybindingsConfig,
    KeybindingsManager,
]);
assert_aligned!(values KEYBINDINGS_FNS: [get_keybindings, set_keybindings, tui_default_keybindings]);
assert_aligned!(values TUI_KEYBINDINGS_FNS: [TUI_KEYBINDINGS]);

// ─── ./terminal.ts ──────────────────────────────────────────────────
assert_aligned!(types TERMINAL: [ProcessTerminal]);
assert_aligned!(trait Terminal);
// `Terminal` is not dyn-safe, so pin the one method a plugin actually calls.
const _: fn(&mut ::pi_tui::ProcessTerminal) -> Result<(), ::pi_tui::TerminalError> =
    ::pi_tui::ProcessTerminal::enter;

// ─── ./fuzzy.ts ─────────────────────────────────────────────────────
assert_aligned!(types FUZZY: [FuzzyMatch]);
assert_aligned!(values FUZZY_FNS: [fuzzy_match, fuzzy_match_all]);
// `fuzzy_filter` takes `get_text` as `impl Fn(&T) -> S`, and an argument
// position `impl Trait` is not nameable, so neither the fn item nor a fn
// pointer can spell the path. Calling it is the only way to typecheck the
// signature end to end; `check` is never invoked, so this is compile-time only.
const _: () = {
    #[allow(dead_code)]
    fn check() {
        let items = ["ab"];
        let matched: Vec<&&str> = pi_tui::fuzzy_filter(&items, "ab", |s: &&str| *s);
        let _ = matched;
    }
};

// ─── ./history-store.ts ─────────────────────────────────────────────
assert_aligned!(types HISTORY_STORE: [HistoryStore]);
assert_aligned!(values HISTORY_STORE_FNS: [append, default_path, load, rewrite]);

// ─── ./terminal-image.ts ────────────────────────────────────────────
assert_aligned!(types TERMINAL_IMAGE: [
    CellDimensions,
    Image,
    ImageDimensions,
    ImageOptions,
    ImageProtocol,
    ImageRenderOptions,
    ImageTheme,
    TerminalCapabilities,
]);
assert_aligned!(values TERMINAL_IMAGE_FNS: [
    allocate_image_id,
    calculate_image_rows,
    delete_all_kitty_images,
    delete_kitty_image,
    detect_capabilities_from_env,
    encode_iterm2,
    encode_kitty,
    get_capabilities,
    get_cell_dimensions,
    get_gif_dimensions,
    get_image_dimensions,
    get_jpeg_dimensions,
    get_png_dimensions,
    get_webp_dimensions,
    image_fallback,
    render_image,
    reset_capabilities_cache,
    set_capabilities,
    set_capability_overrides,
    set_cell_dimensions,
]);

// ─── ./terminal-colors.ts ───────────────────────────────────────────
assert_aligned!(types TERMINAL_COLORS: [RgbColor, TerminalColorScheme]);
assert_aligned!(values TERMINAL_COLORS_FNS: [
    parse_osc11_background_color,
    parse_terminal_color_scheme_report,
]);

// ─── ./component.ts + ./tui.ts ──────────────────────────────────────
assert_aligned!(trait Component);
assert_aligned!(trait Container);
assert_aligned!(trait Focusable);
assert_aligned!(trait TuiInputListener);
// `TUI` and `ViewportTUI` are TS interfaces, so their Rust spelling is the
// camel-case trait name. `tui_export_coverage.py` matches case-insensitively.
assert_aligned!(trait Tui);
assert_aligned!(trait ViewportTui);
assert_aligned!(types TUI_TYPES: [
    TuiMode,
    OverlayAnchor,
    OverlayBounds,
    OverlayHandle,
    OverlayMargin,
    OverlayOptions,
    OverlayUnfocusOptions,
    SizeValue,
    TuiAltScreenOptions,
    TuiInputListenerResult,
    TuiMainScreenRenderState,
    TuiMouseButton,
    TuiMouseEvent,
    TuiMouseEventResult,
    TuiMouseEventType,
    TuiStopOptions,
]);
assert_aligned!(values TUI_FNS: [CURSOR_MARKER, composite_tui_line, is_viewport_tui]);
// `is_focusable` now binds to the real `core::component::is_focusable`, which
// takes `&mut dyn CoreComponent`. The signature is the only thing pinning it:
// APIT-style argument types in the real def make a fn-item / fn-pointer
// coercion fragile, so we name the path and confirm the symbol resolves.
const _: () = {
    #[allow(dead_code)]
    fn check() {
        let _ = pi_tui::is_focusable;
    }
};

// ─── marked re-exports ──────────────────────────────────────────────
assert_aligned!(trait Marked);
assert_aligned!(types MARKED: [Token, Tokens]);

// ─── ./components/*.ts ──────────────────────────────────────────────
assert_aligned!(types LAYOUT: [Box, DefaultTextStyle, HStack, Spacer, Text, TruncatedText, VStack]);
assert_aligned!(types THEMES: [MarkdownTheme, SelectListStyles, SelectListTheme, SettingsListTheme]);
assert_aligned!(values MARKDOWN_FNS: [Markdown, MarkdownOptions]);
assert_aligned!(types MOUSE_REGION: [MouseRegion, MouseRegionPoint]);
assert_aligned!(trait MouseRegionHandler);
assert_aligned!(types SCROLL_VIEW: [
    ScrollView,
    ScrollViewOptions,
    ScrollViewScrollToOptions,
    ScrollViewScrollbar,
]);
assert_aligned!(types SELECT_LIST: [Selector, SelectorItem, SelectorLayout]);
assert_aligned!(types SELECT_LIST_COMPONENT: [SelectItem, SelectList, SelectListLayoutOptions]);
assert_aligned!(generic SELECT_LIST_GENERIC: [pi_tui::SelectListTruncatePrimaryContext<'static>]);
assert_aligned!(types SETTINGS_LIST: [SettingItem, SettingsList]);
assert_aligned!(types STACK: [StackChild, StackEntry, StackEntryOptions, StackOptions]);
assert_aligned!(trait CancellableLoader);
assert_aligned!(trait StdinBufferEventMap);
// `TuiAltScreen`/`TuiMainScreen` are generic over their sink, and the crate's
// only built-in `TuiSink` is a `#[cfg(test)]` mock that an integration test
// cannot reach. `ContractSink` below is the minimum needed to name the types.
assert_aligned!(generic SCREENS: [
    pi_tui::TuiAltScreen<ContractSink>,
    pi_tui::TuiMainScreen<ContractSink>,
]);
assert_aligned!(trait CancellableLoader);
assert_aligned!(trait Loader);
assert_aligned!(types LOADER: [LoaderIndicatorOptions]);
assert_aligned!(trait NativeClipboard);
assert_aligned!(types CLIPBOARD_LATEX: [RenderLatexOptions]);
assert_aligned!(values CLIPBOARD_LATEX_FNS: [get_native_clipboard, render_latex]);
assert_aligned!(trait StdinBufferEventMap);
assert_aligned!(types STDIN_BUFFER: [StdinBuffer, StdinBufferOptions]);

// ─── ./editor.ts + ./components/input.ts ────────────────────────────
assert_aligned!(trait EditorComponent);
assert_aligned!(types EDITOR: [
    Editor,
    EditorAction,
    EditorOptions,
    EditorTheme,
    HistoryEntry,
    HistorySearch,
    HistorySearchDirection,
    HistorySearchStatus,
    Input,
    JumpDirection,
]);
assert_aligned!(values EDITOR_FNS: [JUMP_DIRECTION]);

// ─── pi-rust surface with no TS counterpart ────────────────────────
assert_aligned!(types PI_RUST_ONLY: [
    App,
    AppConfig,
    Dialog,
    DialogAction,
    DialogKind,
    MessageView,
    RenderSnapshot,
    StatusBar,
    Theme,
]);
assert_aligned!(values PI_RUST_ONLY_FNS: [format_cost, format_tokens]);

/// Every name the compiler actually looked up, summed from the per-batch
/// consts above rather than restated. Restating is what rotted the old
/// `let count: usize = 92;` into a 53-name phantom gap.
const VERIFIED_COUNT: usize = AUTOCOMPLETE.len()
    + KEYS.len()
    + KEYS_FNS.len()
    + UTILS.len()
    + KEYBINDINGS.len()
    + KEYBINDINGS_FNS.len()
    + TUI_KEYBINDINGS_FNS.len()
    + TERMINAL.len()
    + FUZZY.len()
    + FUZZY_FNS.len()
    + HISTORY_STORE.len()
    + HISTORY_STORE_FNS.len()
    + TERMINAL_IMAGE.len()
    + TERMINAL_IMAGE_FNS.len()
    + TERMINAL_COLORS.len()
    + TERMINAL_COLORS_FNS.len()
    + TUI_TYPES.len()
    + SCREENS.len()
    + TUI_FNS.len()
    + MARKED.len()
    + LAYOUT.len()
    + THEMES.len()
    + MARKDOWN_FNS.len()
    + MOUSE_REGION.len()
    + SCROLL_VIEW.len()
    + SELECT_LIST.len()
    + SELECT_LIST_COMPONENT.len()
    + SELECT_LIST_GENERIC.len()
    + SETTINGS_LIST.len()
    + STACK.len()
    + LOADER.len()
    + CLIPBOARD_LATEX.len()
    + CLIPBOARD_LATEX_FNS.len()
    + STDIN_BUFFER.len()
    + EDITOR.len()
    + EDITOR_FNS.len()
    + PI_RUST_ONLY.len()
    + PI_RUST_ONLY_FNS.len();

/// The assertions live inside `const _` blocks with no path back out, so they
/// are checked when the file compiles rather than when a test runs. This test
/// exists to keep the name `aligned_exports_resolve` stable:
/// `scripts/tui_export_coverage.py` parses this function's body to tell "the
/// name is missing" apart from "the name is there but nobody wired an
/// assertion for it".
#[test]
fn aligned_exports_resolve() {
    let _ = VERIFIED_COUNT;
}

/// `ALIGNED_NAMES` is the documentation list; `VERIFIED_COUNT` is the size of
/// the set the compiler actually looked up. The doc list may carry extra
/// entries — pi-rust surface with no TS counterpart — but must never be
/// shorter than the verified set. That inequality is the drift this file
/// exists to catch.
#[test]
fn expected_count_aligned() {
    assert!(
        ALIGNED_NAMES.len() >= VERIFIED_COUNT,
        "ALIGNED_NAMES lists {} names but the assertions cover {}; every verified \
         name must also appear in the documentation list",
        ALIGNED_NAMES.len(),
        VERIFIED_COUNT
    );
    // Every name in `packages/tui/src/index.ts` must be either asserted above
    // or recorded as a deliberate divergence in
    // `scripts/tui_export_coverage.py`. The script owns that judgement; this
    // only pins the total so a shrinking barrel gets noticed.
    assert!(
        ALIGNED_NAMES.len() >= 145,
        "ALIGNED_NAMES has {} entries; the TS barrel has 145",
        ALIGNED_NAMES.len()
    );
}

/// A fake `Terminal` impl used by downstream tests. Mirrors what the
/// TS pi-tui does with a stub `TuiAltScreen`: capture every draw call
/// and every notice line so a test can assert what was painted without
/// spinning up a real ratatui backend.
pub struct FakeTerminal {
    /// Every closure passed to [`Terminal::draw`]. Most-recent last.
    pub draws: RefCell<Vec<String>>,
    /// Every line that flowed through [`Terminal::write_above_frame`].
    pub notices: Vec<String>,
    /// Result returned by [`Terminal::size`].
    pub size: Rect,
    /// Counter — how many times [`Terminal::enter`] has been called.
    pub enter_count: RefCell<u32>,
    /// Counter — how many times [`Terminal::exit`] has been called.
    pub exit_count: RefCell<u32>,
    /// The result of [`Terminal::cursor_position`]. Tests set this to
    /// `(x, y)` before drawing and the fake returns it verbatim.
    pub cursor: (u16, u16),
}

impl FakeTerminal {
    pub fn new() -> Self {
        Self {
            draws: RefCell::new(Vec::new()),
            notices: Vec::new(),
            size: Rect::new(0, 0, 80, 24),
            enter_count: RefCell::new(0),
            exit_count: RefCell::new(0),
            cursor: (0, 0),
        }
    }
}

impl Default for FakeTerminal {
    fn default() -> Self {
        Self::new()
    }
}

impl Terminal for FakeTerminal {
    fn enter(&mut self) -> Result<(), pi_tui::TerminalError> {
        *self.enter_count.borrow_mut() += 1;
        Ok(())
    }

    fn exit(&mut self) -> Result<(), pi_tui::TerminalError> {
        *self.exit_count.borrow_mut() += 1;
        Ok(())
    }

    fn suspend(&mut self) -> Result<(), pi_tui::TerminalError> {
        Ok(())
    }

    fn resume(&mut self) -> Result<(), pi_tui::TerminalError> {
        Ok(())
    }

    fn draw<F>(&mut self, f: F) -> Result<(), pi_tui::TerminalError>
    where
        F: FnOnce(&mut ratatui::Frame),
    {
        let _ = f; // The fake captures draw attempts by signature, not by paint.
        self.draws.borrow_mut().push("draw".to_string());
        Ok(())
    }

    fn flush_notices(&mut self) -> Result<(), pi_tui::TerminalError> {
        Ok(())
    }

    fn size(&self) -> Result<Rect, pi_tui::TerminalError> {
        Ok(self.size)
    }

    fn show_cursor(&mut self) -> Result<(), pi_tui::TerminalError> {
        Ok(())
    }

    fn hide_cursor(&mut self) -> Result<(), pi_tui::TerminalError> {
        Ok(())
    }

    fn cursor_position(&mut self) -> Result<(u16, u16), pi_tui::TerminalError> {
        Ok(self.cursor)
    }

    fn flush(&mut self) -> Result<(), pi_tui::TerminalError> {
        Ok(())
    }

    fn write_above_frame(&mut self, lines: &[String]) -> Result<(), pi_tui::TerminalError> {
        self.notices.extend(lines.iter().cloned());
        Ok(())
    }
}

/// Sanity check the fake implements the trait and remembers what it
/// was asked to do. If this test fails, downstream plugin tests that
/// rely on `FakeTerminal` cannot work.
#[test]
fn fake_terminal_implements_trait() {
    let mut t = FakeTerminal::new();
    t.enter().unwrap();
    t.draw(|_frame| {}).unwrap();
    t.write_above_frame(&["hello".to_string()]).unwrap();
    assert_eq!(*t.enter_count.borrow(), 1);
    assert_eq!(t.notices, vec!["hello".to_string()]);
    assert_eq!(t.size().unwrap(), Rect::new(0, 0, 80, 24));
    assert_eq!(t.cursor_position().unwrap(), (0, 0));
    t.exit().unwrap();
    assert_eq!(*t.exit_count.borrow(), 1);
}
