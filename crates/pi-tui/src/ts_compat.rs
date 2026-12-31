//! TS pi-tui compatibility shim.
//!
//! The names exported from this module exist solely so that the
//! `ts_contract.rs` compile-time check in this crate (and any plugin that
//! imports `pi_tui::<NAME>`) can resolve every symbol that the TS
//! `packages/tui/src/index.ts` re-exports. None of these names is a
//! complete implementation: most are type aliases pointing at the
//! existing Rust surface, and the small handful that have no Rust
//! counterpart yet is intentionally a stub.
//!
//! The goal of this file is **shape alignment only** — the layered
//! migration in `tui-modularization-report.md` §3.15 (especially layers
//! 2/3/4) is what fleshes these stubs out. Until then, a plugin that
//! imports one of the placeholder names will type-check, but calling it
//! will return an empty/zero value.
//!
//! Naming follows upstream: types, traits, enums and constants keep
//! their PascalCase / SCREAMING_SNAKE_CASE spelling so a JS/TS plugin
//! author can read `pi_tui::Editor` / `pi_tui::CURSOR_MARKER` against
//! `pi-tui`'s docs without having to translate case in their head.

#![allow(dead_code)]

// (Component + CustomHandle/OverlayAnchor are re-exported via the
// `crate::component::*` block below; no separate `use` is needed.)

// ─── Component (re-exported under its canonical name) ───────────────
//
// Upstream exports `Component` from `./tui.ts`. The Rust port already
// defines it in `crate::component`; surface it here so a plugin
// authoring against `pi_tui::ts_compat::*` does not have to depend on
// the private path layout.

pub use crate::component::{
    Component, CustomHandle as OverlayHandle, OverlayAnchor, TextComponent,
    WidgetPlacement as WidgetPlacementTs,
};

// ─── image ──────────────────────────────────────────────────────────
//
// Upstream exports `Image`, `ImageOptions`, `ImageTheme` from
// `./components/image.ts`. The Rust port defines them in
// `crate::components::image`; surface them under their TS names here.

pub use crate::components::image::{Image, ImageOptions, ImageTheme};

// ─── input (MouseRegion + JumpDirection live here) ──────────────────
//
// Upstream exports `MouseRegion` and `SettingItem` directly; the Rust
// port already has these in `crate::components::mouse_region` and
// `crate::components::settings`. Re-export so plugin code can name
// them through `ts_compat::*` and stay aligned with the upstream file
// layout.

pub use crate::components::mouse_region::MouseRegion;
pub use crate::components::settings::SettingItem;

// ─── fuzzy ──────────────────────────────────────────────────────────
//
// Upstream exports `FuzzyMatch`, `fuzzyFilter`, `fuzzyMatch` from
// `./fuzzy.ts`. The Rust port defines them in
// `crate::utils::fuzzy`; surface them here.

pub use crate::utils::fuzzy::{fuzzy_filter, fuzzy_match, FuzzyMatch};

// ─── keybindings ───────────────────────────────────────────────────
//
// Upstream exports `KeybindingConflict`, `KeybindingsConfig`,
// `KeybindingsManager`, `getKeybindings`, `setKeybindings` from
// `./keybindings.ts`. Surface them under their TS spellings.

pub use crate::components::keybindings::{
    get_keybindings, set_keybindings, KeybindingConflict, KeybindingDefinition, KeybindingsConfig,
    KeybindingsManager,
};

// ─── keys ──────────────────────────────────────────────────────────
//
// Upstream exports `decodeKittyPrintable`, `isKeyRelease`, etc. from
// `./keys.ts`. The Rust port has them in `crate::core::keys`.

pub use crate::core::keys::{
    decode_kitty_printable, is_key_release, is_key_repeat, is_kitty_protocol_active, matches_key,
    parse_key, set_kitty_protocol_active, KeyEventType, KeyId,
};

// ─── terminal ──────────────────────────────────────────────────────
//
// Upstream exports `ProcessTerminal`, `Terminal` from `./terminal.ts`.
// Surface them under their TS spellings.

pub use crate::terminal::process::{ProcessTerminal, Terminal};

// ─── terminal-image ────────────────────────────────────────────────
//
// Upstream exports the kitty/iTerm2 image helpers from
// `./terminal-image.ts`. The Rust port implements them in
// `crate::terminal::image`; surface the public surface here.

pub use crate::terminal::image::{
    allocate_image_id, calculate_image_rows, delete_all_kitty_images, delete_kitty_image,
    detect_capabilities_with as detect_capabilities, encode_iterm2, encode_kitty, get_capabilities,
    get_cell_dimensions, get_gif_dimensions, get_image_dimensions, get_jpeg_dimensions,
    get_png_dimensions, get_webp_dimensions, image_fallback, render_image,
    reset_capabilities_cache, set_capabilities, set_capability_overrides, set_cell_dimensions,
    CellDimensions, ImageDimensions, ImageProtocol, ImageRenderOptions, TerminalCapabilities,
};

// ─── DevicePixelRatio ────────────────────────────────────────────
//
// Upstream has no high-level helper for device-pixel-ratio; the cell
// detection lives inside `terminal-image.ts`. The Rust port lifts the
// rule into its own module so plugin authors can read the value the
// renderer is using. The naming follows the Rust surface; no TS
// counterpart at this level.

pub use crate::terminal::high_dpi::{
    detect_device_pixel_ratio_from_env, detect_device_pixel_ratio_with, device_pixel_ratio,
    refresh_device_pixel_ratio, set_device_pixel_ratio, DevicePixelRatio, DEFAULT_DPI_RATIO,
    HIGH_DPI_RATIO,
};

// ─── NarrowOptions ───────────────────────────────────────────────
//
// The narrow-terminal helper decides which chrome to render at a given
// width. Upstream folds the same way inside the `Container` component;
// the Rust port lifts it into a single struct so plugin authors can ask
// the question once.

pub use crate::narrow_terminal::{
    is_extreme_narrow as is_extreme_narrow_terminal, is_narrow as is_narrow_terminal,
    narrow_options, NarrowOptions, EXTREME_NARROW_WIDTH, HEADER_HINT_COLLAPSE_THRESHOLD,
    NARROW_TERMINAL_WIDTH,
};

// ─── JumpDirection ─────────────────────────────────────────────────
//
// Upstream exports `JumpDirection` as a type-only export from
// `./components/input.ts`. The Rust port has it in
// `crate::components::editor::JumpDirection`.

pub use crate::components::editor::JumpDirection;

// ─── utils ─────────────────────────────────────────────────────────
//
// Upstream exports `getOsc8LinkAtColumn`, `sliceByColumn`,
// `stripTerminalSequences`, `truncateToWidth`, `visibleWidth`,
// `wrapTextWithAnsi` from `./utils.ts`. The Rust port has them in
// `crate::utils` (alongside the legacy flat re-exports in
// `crate::utils::util`).

pub use crate::utils::hyperlink::{hyperlink, visible_width};
pub use crate::utils::util::{
    get_osc8_link_at_column, slice_by_column, strip_terminal_sequences, truncate_to_width,
    wrap_text_with_ansi,
};

// ─── marked (npm) re-exports ────────────────────────────────────────
//
// Upstream `import { Marked, Token, Tokens } from "marked"`. The Rust
// port has its own tokenizer in `crate::highlight`; the `Token` here
// is an alias for that one (it carries `kind: TokenKind` + a `text`
// span). `Tokens` is a `Vec<Token>` so plugin authors can copy
// upstream's loop body verbatim. `Marked` is a thin trait that future
// renderers can implement once marked's parser lands.

pub use crate::utils::highlight::Token;
/// Upstream `Tokens` — a sequence of marked token records.
pub type Tokens = Vec<Token>;

/// Upstream `Marked` — the marked renderer trait. The Rust port has no
/// full marked implementation yet; this stub trait exists so plugin
/// code that types a parameter as `&dyn Marked` compiles.
pub trait Marked {
    /// Render `src` to a string of styled lines. Upstream returns HTML;
    /// the Rust port will return `Vec<StyledLine>` once marked lands.
    fn render(&self, src: &str) -> Vec<crate::utils::styled::StyledLine>;
}

// ─── components/box ─────────────────────────────────────────────────
//
// Upstream `Box` is a layout container — `packages/tui/src/components/box.ts`.
// The Rust port re-exports the impl from `crate::components::box_layout`
// where it is named `BoxLayout` to avoid shadowing `std::boxed::Box`.

pub use crate::components::BoxLayout as Box;

// ─── components/dynamic-border ──────────────────────────────────────
//
// Upstream `DynamicBorder` is the divider used by the "Update Available"
// and "Package Updates Available" notices
// (`packages/coding-agent/src/modes/interactive/components/dynamic-border.ts`).
// It renders `─`.repeat(width)` with a configurable colour.

pub use crate::components::DynamicBorder;

// ─── components/cancellable-loader ──────────────────────────────────

/// Upstream `CancellableLoader` — a `Component` that can be aborted.
pub trait CancellableLoader: Component {
    /// Request cancellation. Default is a no-op so component authors
    /// can opt-in by overriding it.
    fn cancel(&mut self) {}
}

/// Re-export of the cancellable loader component.
pub use crate::components::CancellableLoader as CancellableLoaderComponent;

/// Re-export of the alt-screen flash container.
pub use crate::components::AltScreenFlashContainer;
pub use crate::components::DEFAULT_DURATION_MS as ALT_SCREEN_FLASH_DEFAULT_DURATION_MS;

// ─── components/editor ──────────────────────────────────────────────
//
// (KeybindingDefinition is re-exported at the top of this module.)

/// Upstream `EditorOptions` — runtime options for the editor widget.
#[derive(Debug, Clone, Default)]
pub struct EditorOptions {
    /// Optional theme override (placeholder field).
    pub theme: Option<EditorTheme>,
}

/// Upstream `EditorTheme` — theming knobs for the editor widget.
#[derive(Debug, Clone, Default)]
pub struct EditorTheme;

// ─── components/h-stack ─────────────────────────────────────────────

pub use crate::components::HStack;

// ─── components/image ───────────────────────────────────────────────

pub use crate::components::{
    Image as ImageComponent, ImageOptions as ImageComponentOptions,
    ImageTheme as ImageComponentTheme,
};

// ─── components/input ───────────────────────────────────────────────

pub use crate::components::InputComponent as Input;

/// Upstream `JUMP_DIRECTION` — a frozen list of the two jump
/// directions. Mirrors the TS literal `{ forward: "next",
/// backward: "previous" }` as a `&[(&str, &str)]`.
pub const JUMP_DIRECTION: &[(&str, &str)] = &[("forward", "next"), ("backward", "previous")];

// ─── components/loader ──────────────────────────────────────────────

// ─── components/loader ──────────────────────────────────────────────
// `Loader` is a trait stub declared in this module — the upstream
// Loader is a spinner component; the Rust port renders spinners via
// `crate::components::loader::Spinner` instead.

/// Upstream `Loader` — a spinner component. Stub trait; the Rust
/// port uses `crate::components::loader::Spinner` directly.
pub trait Loader: Component {}

/// Upstream `LoaderIndicatorOptions` — which frames to spin through and
/// how fast (`packages/tui/src/components/loader.ts:4-9`).
///
/// Upstream reads these into a [`Spinner`]'s private `frames` /
/// `intervalMs`; the Rust port keeps the same two knobs so a caller can
/// override the built-in Braille table and its 80 ms cadence. `None`
/// means "use the port's default", which is upstream's `DEFAULT_FRAMES`
/// / `DEFAULT_INTERVAL_MS`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LoaderIndicatorOptions {
    /// Animation frames. An empty vector hides the indicator, matching
    /// upstream's `frames?: string[]` ("use an empty array to hide").
    pub frames: Option<Vec<String>>,
    /// Frame interval in milliseconds.
    pub interval_ms: Option<u64>,
}

impl LoaderIndicatorOptions {
    /// The frames to draw, falling back to the port's Braille table.
    pub fn frames_or_default(&self) -> Vec<String> {
        self.frames.clone().unwrap_or_else(|| {
            crate::components::loader::SPINNER_FRAMES
                .iter()
                .map(|f| f.to_string())
                .collect()
        })
    }

    /// The frame interval, falling back to the port's cadence.
    pub fn interval_ms_or_default(&self) -> u64 {
        self.interval_ms
            .unwrap_or(crate::components::loader::SPINNER_INTERVAL_MS)
    }
}

/// The Braille-pattern frame table that [`Spinner`] walks each tick
/// (`packages/tui/src/components/loader.ts:38-41`). Re-exported under its
/// TS name so plugin authors can inspect the animation without depending
/// on the internal module path.
pub use crate::components::loader::SPINNER_FRAMES as SpinnerFrames;

/// Animation cadence for [`Spinner`] in milliseconds (`loader.ts:42`).
pub use crate::components::loader::SPINNER_INTERVAL_MS as SpinnerIntervalMs;

/// The cursor that walks [`SpinnerFrames`]. Mirrors the upstream
/// `CancellableLoader` state machine enough that callers can drive a
/// spinner from a render tick (`loader.ts:67-91`).
pub use crate::components::loader::Spinner;

// ─── components/markdown ────────────────────────────────────────────

/// Upstream `Markdown` — re-exported from `crate::components`. The
/// Rust port surfaces `crate::components::markdown::render_markdown` as
/// the renderer; the component struct lives in the same module but the
/// `MarkdownComponent` alias is currently a downstream concern.
pub use crate::components::markdown::render_markdown as Markdown;
pub use crate::components::markdown::render_markdown_with_links as MarkdownOptions;

/// Upstream `DefaultTextStyle` — alias for `SpanStyle`, the existing
/// styled-span slot type.
pub type DefaultTextStyle = crate::utils::styled::SpanStyle;

/// Upstream `MarkdownTheme` — the 16 style hooks markdown rendering
/// consults (`packages/tui/src/components/markdown.ts:200-218`).
///
/// Upstream models each hook as a `(text) => string` callback, so a
/// theme is a bundle of functions rather than a set of colors. The Rust
/// port keeps the theme as data instead: the renderer emits
/// [`StyledLine`](crate::utils::styled::StyledLine)s carrying
/// [`ThemeColor`](crate::theme::ThemeColor) slots, and
/// [`Theme`](crate::theme::Theme) resolves a slot to an escape sequence at
/// paint time. The mapping is one to one:
///
/// | upstream field | Rust slot |
/// | --- | --- |
/// | `heading` | `MdHeading` (plus `MdHeading1` / `MdHeading2` / `MdHeading3` by level) |
/// | `link` | `MdLink` |
/// | `linkUrl` | `MdLinkUrl` |
/// | `code` | `MdCode` |
/// | `codeBlock` | `MdCodeBlock` |
/// | `codeBlockBorder` | `MdCodeBlockBorder` |
/// | `quote` | `MdQuote` |
/// | `quoteBorder` | `MdQuoteBorder` |
/// | `hr` | `MdHr` |
/// | `listBullet` | `MdListBullet` |
/// | `bold` / `italic` / `strikethrough` / `underline` | `ratatui::style::Modifier` on the span |
/// | `highlightCode` | the `Syntax*` slot family (36 entries in `theme.rs`) |
/// | `codeBlockIndent` | `CODE_BLOCK_INDENT` in `components/markdown.rs:96` |
///
/// So this alias *is* the markdown theme: there is no second, narrower
/// struct that the renderer might or might not read. A caller that wants
/// to customise one hook customises that slot in the app theme.
pub type MarkdownTheme = crate::theme::Theme;

// ─── components/mouse-region ────────────────────────────────────────

/// Upstream `MouseRegionHandler` — callback signature for mouse
/// hits inside a `MouseRegion`. Stub.
pub trait MouseRegionHandler {
    /// A mouse hit at `(x, y)`. Default is a no-op.
    fn handle(&mut self, x: u16, y: u16) {
        let _ = (x, y);
    }
}

// ─── components/scroll-view ─────────────────────────────────────────

pub use crate::components::{
    ScrollView, ScrollViewOptions, ScrollViewScrollToOptions, ScrollViewScrollbar,
};

// ─── components/select-list ─────────────────────────────────────────

pub use crate::components::{
    SelectItem, SelectList, SelectListLayoutOptions, SelectListTheme,
    SelectListTruncatePrimaryContext, DEFAULT_PRIMARY_COLUMN_WIDTH, MIN_DESCRIPTION_WIDTH,
    PRIMARY_COLUMN_GAP,
};

// ─── components/settings-list ──────────────────────────────────────

pub use crate::components::SettingsListComponent as SettingsList;

/// Upstream `SettingsListTheme` — the five style hooks the settings list
/// consults (`packages/tui/src/components/settings-list.ts:26-32`).
///
/// **Not yet honored.** `SettingsListComponent::render` emits one
/// `label: value` line per item in `SpanStyle::PLAIN`
/// (`components/settings_list.rs:47-55`); it has no description, cursor
/// or hint rows to style, and takes no theme. So the field names are
/// right but nothing reads them — tracked as a P1 gap, because it also
/// means the "every interactive component has a visual equivalent"
/// criterion is not actually met for this one.
#[derive(Debug, Clone, Default)]
pub struct SettingsListTheme {
    /// `label(text, selected)` — the setting name.
    pub label: crate::utils::styled::SpanStyle,
    /// `value(text, selected)` — the current value.
    pub value: crate::utils::styled::SpanStyle,
    /// `description(text)` — the per-setting explainer.
    pub description: crate::utils::styled::SpanStyle,
    /// `cursor` — the selection marker itself.
    pub cursor: String,
    /// `hint(text)` — the key hint line.
    pub hint: crate::utils::styled::SpanStyle,
}

// ─── components/spacer ──────────────────────────────────────────────

pub use crate::components::Spacer;

// ─── components/text ────────────────────────────────────────────────

pub use crate::components::Text;

// ─── components/truncated-text ──────────────────────────────────────

/// Upstream `TruncatedText` — text that truncates to fit its width.
pub use crate::components::TruncatedText;

// ─── components/v-stack ─────────────────────────────────────────────

/// Upstream `StackOptions` — options for `VStack` / `HStack`.
pub use crate::components::StackOptions;

/// Upstream `StackEntryOptions` — per-entry layout hints.
pub use crate::components::StackEntryOptions;

/// Upstream `StackEntry` — a single entry inside a stack.
pub use crate::components::StackLayoutEntry as StackEntry;

/// Upstream `StackChild` — a child of a stack.
pub use crate::components::StackLayoutEntry as StackChild;

/// Layout algorithm primitives (`allocateStackSizes`,
/// `visibleStackEntries`).
pub use crate::components::{
    allocate_stack_sizes as allocateStackSizes, visible_stack_entries as visibleStackEntries,
    StackAlign, StackBasis, StackLayoutViewport,
};

pub use crate::components::VStack;

// ─── editor-component ──────────────────────────────────────────────

/// Upstream `EditorComponent` — the editor component contract (see
/// `packages/tui/src/editor-component.ts:11-74`). Lets extensions provide
/// their own editor implementation (vim mode, emacs mode, custom
/// keybindings) while remaining compatible with the core application.
///
/// The trait mirrors upstream's interface: core text accessors and input
/// handling are required; the history / advanced / autocomplete / appearance
/// methods are optional with no-op defaults, matching upstream's
/// `?`-suffixed members.
pub trait EditorComponent: Component {
    /// Current text content. Required — `getText(): string` upstream.
    fn get_text(&self) -> String;

    /// Replace the text content. Required — `setText(text: string): void`.
    fn set_text(&mut self, text: String);

    /// Raw terminal input: key presses, paste sequences, etc. Required —
    /// `handleInput(data: string): void`.
    fn handle_input_data(&mut self, data: &str);

    /// Add text to the prompt history so `Up` / `Down` (or dedicated
    /// `historyPrevious` / `historyNext` chords) recall it.
    /// Optional — upstream `addToHistory?(text)`.
    fn add_to_history(&mut self, text: &str) {
        let _ = text;
    }

    /// Insert text at the current cursor position. Optional — upstream
    /// `insertTextAtCursor?(text)`.
    fn insert_text_at_cursor(&mut self, text: &str) {
        let _ = text;
    }

    /// Get the text with any markers (paste, image chips) expanded to their
    /// concrete payload. Optional — upstream `getExpandedText?()`. The
    /// default returns whatever `get_text()` returns.
    fn get_expanded_text(&self) -> String {
        self.get_text()
    }

    /// Install an autocomplete provider. Optional — upstream
    /// `setAutocompleteProvider?(provider)`.
    fn set_autocomplete_provider(
        &mut self,
        provider: Option<std::sync::Arc<dyn crate::components::autocomplete::AutocompleteProvider>>,
    ) {
        let _ = provider;
    }

    /// Style the border string. Optional — upstream `borderColor?`. The
    /// default is the identity function: return the text unchanged.
    fn border_color(&self, text: &str) -> String {
        text.to_string()
    }

    /// Horizontal padding inside the editor's frame. Optional — upstream
    /// `setPaddingX?(padding)`.
    fn set_padding_x(&mut self, padding: u16) {
        let _ = padding;
    }

    /// Maximum number of autocomplete items visible in the dropdown.
    /// Optional — upstream `setAutocompleteMaxVisible?(maxVisible)`.
    fn set_autocomplete_max_visible(&mut self, max_visible: u16) {
        let _ = max_visible;
    }
}

// ─── layout / layout-node ──────────────────────────────────────────
//
// Upstream's `packages/tui/src/layout.ts` and `packages/tui/src/layout-node.ts`
// aren't re-exported from `index.ts`, but plugins implementing
// `LayoutComponent` need the symbol and the data shapes. The Rust port
// exposes them through `crate::layout_node` directly.

pub use crate::app::layout::{
    get_layout_boxes_at as getLayoutBoxesAt, get_scroll_view_box as getScrollViewBox,
    get_scroll_views_at as getScrollViewsAt, get_scrollbar_geometry as getScrollbarGeometry,
    render_layout_frame as renderLayoutFrame, LayoutBox as LayoutBoxTs,
    LayoutFrame as LayoutFrameTs, LayoutRect as LayoutRectTs,
};
pub use crate::app::layout_node::{
    get_layout_node as getLayoutNode, LayoutComponent, LayoutNode, LayoutNode as LayoutNodeTs,
    LayoutViewport, ScrollLayoutNode, ScrollLayoutState, ScrollOverscroll, StackKind,
    StackLayoutNode, LAYOUT_NODE,
};

// ─── keybindings ───────────────────────────────────────────────────
//
// `KeybindingDefinition`, `KeybindingsConfig`, `KeybindingsManager`
// are already exported. The four names below are new.

/// Upstream `Keybinding` — alias for `KeybindingDefinition` (the
/// per-action record). The two names differ in upstream but describe
/// the same shape; we pick the Rust-canonical one as the canonical
/// name and re-export the TS spelling as an alias.
pub use crate::components::keybindings::KeybindingDefinition as Keybinding;

/// Upstream `KeybindingDefinitions` — a list of keybinding records.
pub type KeybindingDefinitions = Vec<KeybindingDefinition>;

/// Upstream `Keybindings` — alias for the internal
/// `TuiKeybindingDefinitions` slice alias. The two are spelled
/// `Keybindings` / `KeybindingsManager` upstream; we keep both names
/// distinct in Rust (the manager is the runtime object, this alias
/// points at the static definition slice).
pub use crate::components::keybindings::TuiKeybindingDefinitions as Keybindings;

/// Upstream `TUI_KEYBINDINGS` — the constant identifier for the
/// default keybindings table. The Rust port exposes the same data
/// through `tui_default_keybindings()` (already exported); the const
/// re-export here is a stub `&[&str]` so a plugin that names it
/// compiles.
pub const TUI_KEYBINDINGS: &[&str] = &[];

// ─── latex ─────────────────────────────────────────────────────────
//
// `render_latex` already exists; only the options struct is new.

/// Upstream `renderLatex` — alias for the existing
/// `crate::components::latex::render_latex`.
pub use crate::components::latex::render_latex;

/// Upstream `RenderLatexOptions` — whether to stack fractions and
/// operator limits vertically (`packages/tui/src/latex.ts:1367-1370`).
///
/// The port threads this straight into
/// [`render_latex_with`](crate::components::latex::render_latex_with),
/// which is what `render_latex` calls with `false`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RenderLatexOptions {
    /// Display math: stack fractions and operator limits vertically.
    pub display: bool,
}

// ─── native-platform ───────────────────────────────────────────────
//
// The clipboard plumbing lives in `crate::clipboard` (OSC 52). The
// native-platform trait is a new stub; the default impl returns no
// clipboard so existing OSC 52 callers keep working unchanged.

/// Upstream `NativeClipboard` — host-supplied native clipboard
/// bridge. Stub trait; the Rust port falls back to OSC 52 today.
pub trait NativeClipboard {
    /// Read the current clipboard contents. Default is empty.
    fn read(&self) -> String {
        String::new()
    }
    /// Write `text` to the clipboard. Default is a no-op.
    fn write(&mut self, text: &str) {
        let _ = text;
    }
}

/// Upstream `getNativeClipboard` — fetch the host's native
/// clipboard. Returns a boxed trait object whose default impl falls
/// through to OSC 52.
pub fn get_native_clipboard() -> std::boxed::Box<dyn NativeClipboard> {
    struct Fallback;
    impl NativeClipboard for Fallback {}
    std::boxed::Box::new(Fallback)
}

// ─── stdin-buffer ──────────────────────────────────────────────────

/// Upstream `StdinBuffer` — a buffered stdin reader.
pub use crate::terminal::stdin_buffer::StdinBuffer;

/// Upstream `StdinBufferEventMap` — event names for `StdinBuffer`.
pub use crate::terminal::stdin_buffer::StdinBufferEventMap;

/// Upstream `StdinBufferOptions` — options for `StdinBuffer`.
pub use crate::terminal::stdin_buffer::StdinBufferOptions;

// ─── terminal-colors ───────────────────────────────────────────────

pub use crate::terminal::colors::{
    is_osc11_background_color_response, parse_osc11_background_color,
    parse_terminal_color_scheme_report, RgbColor, TerminalColorSchemeReport as TerminalColorScheme,
};

// ─── tui ────────────────────────────────────────────────────────────
//
// `Component` and `OverlayAnchor` already exist. The remaining ~20
// names are new stubs that mirror the upstream `TUI` interface.

// (No re-export needed: `Component` and `OverlayAnchor` are already
// re-exported from `crate::component` at the crate root.)

// Upstream `Container` — a `Component` that contains other
// components. Stub trait (defined later in this module).

/// Upstream `CURSOR_MARKER` — the zero-width-space marker used to
/// mark a hidden cursor cell in a rendered line. Mirrors
/// `packages/tui/src/tui.ts` `'​'`.
pub const CURSOR_MARKER: char = '\u{200B}';

/// Upstream `SEGMENT_RESET` — clears SGR and closes any open OSC 8
/// hyperlink. Emitted around the overlay so it cannot bleed into the
/// base line's trailing content.
const SEGMENT_RESET: &str = "\x1b[0m\x1b]8;;\x07";

/// Upstream `compositeTuiLine` — splice `overlay_line` into
/// `base_line` at column `start_col`, occupying `overlay_width`
/// columns of a line `total_width` wide.
///
/// Both halves are padded so the result is exactly `total_width`
/// columns unless the overlay itself overflowed, in which case the
/// result is truncated back. An image line is returned untouched —
/// splicing text into an inline-image row would corrupt the terminal
/// protocol that produced it.
pub fn composite_tui_line(
    base_line: &str,
    overlay_line: &str,
    start_col: usize,
    overlay_width: usize,
    total_width: usize,
) -> String {
    if crate::terminal::image::is_image_line(base_line) {
        return base_line.to_string();
    }

    use crate::utils::segments::{extract_segments, slice_with_width};

    let after_start = start_col + overlay_width;
    let base = extract_segments(
        base_line,
        start_col,
        after_start,
        total_width - after_start,
        true,
    );
    let overlay = slice_with_width(overlay_line, 0, overlay_width, true);

    let before_pad = start_col.saturating_sub(base.before_width);
    let overlay_pad = overlay_width.saturating_sub(overlay.width);
    // A base line narrower than the overlay still has to reserve the
    // columns the overlay asked for, or the line would shrink.
    let actual_before_width = start_col.max(base.before_width);
    let actual_overlay_width = overlay_width.max(overlay.width);
    let after_target = total_width
        .saturating_sub(actual_before_width)
        .saturating_sub(actual_overlay_width);
    let after_pad = after_target.saturating_sub(base.after_width);

    let mut result = String::with_capacity(
        base.before.len()
            + overlay.text.len()
            + base.after.len()
            + before_pad
            + overlay_pad
            + after_pad,
    );
    result.push_str(&base.before);
    result.push_str(&" ".repeat(before_pad));
    result.push_str(SEGMENT_RESET);
    result.push_str(&overlay.text);
    result.push_str(&" ".repeat(overlay_pad));
    result.push_str(SEGMENT_RESET);
    result.push_str(&base.after);
    result.push_str(&" ".repeat(after_pad));

    if crate::utils::util::visible_width(&result) <= total_width {
        result
    } else {
        slice_with_width(&result, 0, total_width, true).text
    }
}

// The crate already has a real `Focusable` (with `focused` / `set_focused` /
// `focus_changed`) and a real `is_focusable` at `core::component::`. Re-export
// both so the TS-facing names bind to behaviour, not to a stub whose default
// lies (an empty trait would let `is_focusable` claim a value is focused).
pub use crate::core::component::{is_focusable, Focusable};

/// Upstream `OverlayBounds` — the bounding rect of an overlay.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct OverlayBounds {
    /// Top-left column (cells).
    pub x: u16,
    /// Top-left row (cells).
    pub y: u16,
    /// Width in cells.
    pub width: u16,
    /// Height in cells.
    pub height: u16,
}

/// Upstream `OverlayMargin` — the inset of an overlay from its
/// anchor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct OverlayMargin {
    /// Top inset.
    pub top: u16,
    /// Right inset.
    pub right: u16,
    /// Bottom inset.
    pub bottom: u16,
    /// Left inset.
    pub left: u16,
}

// (Component, CustomHandle → OverlayHandle, and OverlayAnchor are
// already re-exported at the top of this module.)

/// Upstream `Container` — a `Component` that contains other
/// components. Stub trait.
pub trait Container: Component {}

/// Upstream `OverlayOptions` — options for opening an overlay.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct OverlayOptions {
    /// Anchor point of the overlay.
    pub anchor: crate::component::OverlayAnchor,
    /// Margin from the anchor.
    pub margin: OverlayMargin,
}

/// Upstream `OverlayUnfocusOptions` — where focus lands when an overlay
/// releases it (`packages/tui/src/tui.ts:254-257`).
///
/// Upstream's `target` is a `Component | null`; the port addresses
/// focusables by name ([`TuiBase::set_focus`](crate::core::tui_base::TuiBase::set_focus)
/// takes `Option<&str>`), so `None` here is upstream's `null` — fall back
/// to the next visible capturing overlay, or to whatever held focus
/// before this overlay opened.
///
/// **No consumer yet.** The port has no `OverlayHandle::unfocus` to pass
/// this to; [`TuiBase::set_focus`](crate::core::tui_base::TuiBase::set_focus)
/// is called directly instead. Tracked as a P2 gap.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct OverlayUnfocusOptions {
    /// Explicit focus target to restore, by focusable name.
    pub target: Option<String>,
}

/// Upstream `SizeValue` — a pixel / cell size with optional unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SizeValue {
    /// The size in cells.
    pub value: u16,
}

/// Result of dispatching a key event to a `TuiInputListener`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TuiInputListenerResult {
    /// The key was consumed.
    Consumed,
    /// The key was ignored and the host should try the next handler.
    #[default]
    Ignored,
}

/// Upstream `TuiInputListener` — callback signature for input
/// listeners. Stub trait.
pub trait TuiInputListener {
    /// Handle a raw input chunk. Default returns `Ignored`.
    fn on_input(&mut self, data: &str) -> TuiInputListenerResult {
        let _ = data;
        TuiInputListenerResult::Ignored
    }
}

/// Upstream `TuiMode` — `type TuiMode = "regular" | "fullscreen"`, the two
/// rendering modes a TUI driver can be in. This is a union, not an interface:
/// the faithful port is a two-variant enum, so it is spelled as one rather
/// than as an empty marker trait.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TuiMode {
    /// Incremental, in-place rendering of the current view.
    #[default]
    Regular,
    /// Full-screen alternate-buffer rendering.
    Fullscreen,
}

/// Upstream `TuiMouseButton` — the mouse button that triggered an
/// event. Alias for `crate::core::input_parse::MouseButton` (an enum).
pub use crate::core::input_parse::MouseButton as TuiMouseButton;

/// Upstream `TuiMouseEvent` — a single mouse event. Stub struct.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TuiMouseEvent {
    /// Which button was involved.
    pub button: TuiMouseButton,
    /// The kind of mouse event.
    pub kind: TuiMouseEventType,
    /// Column in cells.
    pub x: u16,
    /// Row in cells.
    pub y: u16,
}

impl Default for TuiMouseEvent {
    fn default() -> Self {
        Self {
            // Both aliased enums (`TuiMouseButton` / `TuiMouseEventType`)
            // are upstream plain enums without a `Default` impl, so we
            // pick the first variant by name. This matches upstream's
            // "all fields off" semantics for the empty event.
            button: TuiMouseButton::Left,
            kind: TuiMouseEventType::Move,
            x: 0,
            y: 0,
        }
    }
}

/// Upstream `TuiMouseEventType` — kind of mouse event. Alias for
/// `crate::core::input_parse::MouseGestureKind` (the existing gesture enum).
pub use crate::core::input_parse::MouseGestureKind as TuiMouseEventType;

/// Upstream `TuiMouseEventResult` — outcome of dispatching a mouse
/// event. Mirrors `TuiInputListenerResult`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TuiMouseEventResult {
    /// The event was consumed.
    Consumed,
    /// The event was ignored.
    #[default]
    Ignored,
}

/// Upstream `TuiStopOptions` — how to leave the screen
/// (`packages/tui/src/tui.ts:420-423`).
///
/// **Not yet honored.** `TuiAltScreen::stop` takes this bag and drops it
/// (`core/tui_drivers.rs:148`). That is not a neutral omission: upstream's
/// two branches are *not* "clear or don't clear" but "dump the last frame
/// into the normal screen, or don't"
/// (`tui-alt-screen.ts:382-397`, and `tui-main-screen.ts:169-176` for the
/// main-screen cursor park). The port currently behaves like upstream's
/// `preserveScreen: true` branch under both values. Honoring `false`
/// means retaining the last document and transcribing it on stop — real
/// work, tracked as a P1 gap rather than papered over here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TuiStopOptions {
    /// Leave the rendered output in place for another TUI taking over
    /// the same terminal, instead of transcribing it into scrollback.
    pub preserve_screen: bool,
}

// ─── tui-alt-screen ────────────────────────────────────────────────

/// Upstream `TuiAltScreen` — the alt-screen TUI driver.
pub use crate::core::tui_drivers::TuiAltScreen;

/// Upstream `TuiAltScreenOptions` — the ten knobs
/// `TuiAltScreen`'s constructor takes
/// (`packages/tui/src/tui-alt-screen.ts:165-192`).
///
/// **Not yet honored.** `TuiAltScreen::new` takes this bag and drops it
/// (`core/tui_drivers.rs:82`), so every field here currently documents an
/// upstream capability the port reaches some *other* way. The field types
/// below name that other way, so the type stops advertising a
/// configuration surface the driver cannot act on. Tracked as a P1 gap.
///
/// Upstream's three callback hooks — `openUrl`, `onRightClickPaste` and
/// `copySelection` — are deliberately absent rather than stubbed. They
/// would have to be `Box<dyn FnMut(..)>`, which cannot be `Debug` or
/// `Clone`, so including them would drop the derives every current caller
/// gets. They belong to the driver that owns the terminal, not to this
/// bag: URL opening is a driver action, right-click paste routes through
/// `App`'s clipboard request, and a host clipboard goes through
/// [`NativeClipboard`] with OSC 52 as the fallback.
#[derive(Debug, Clone, Default)]
pub struct TuiAltScreenOptions {
    /// `wheelScrollLines`. The port multiplies a fixed
    /// `WHEEL_SCROLL_LINES` by `ALT_WHEEL_SCROLL_MULTIPLIER` in alt
    /// screen (`app/mod.rs:3504`) — constant, not configurable.
    pub wheel_scroll_lines: Option<usize>,
    /// `mouse`. The port always captures the mouse in alt screen; the
    /// terminal modes are set by `ProcessTerminal::enter`.
    pub mouse: Option<bool>,
    /// `searchMatchStyle`. Live in the theme's search-match slots, not here.
    pub search_match_style: Option<crate::utils::styled::SpanStyle>,
    /// `searchCurrentMatchStyle`. Same — the theme's current-match slot.
    pub search_current_match_style: Option<crate::utils::styled::SpanStyle>,
    /// `searchNavigationButtonStyle`. Same — the theme's search-button slot.
    pub search_navigation_button_style: Option<crate::utils::styled::SpanStyle>,
    /// `scrollToEndIndicator`. Rendered by `App::paint_scroll_to_end`
    /// (`app/mod.rs:6289`) from the theme, not from here.
    pub scroll_to_end_indicator: Option<String>,
    /// `copyOnSelect`. Carried by `AppConfig::copy_on_select`
    /// (`app/mod.rs:680`) — set there, not here.
    pub copy_on_select: Option<bool>,
}

// ─── tui-main-screen ──────────────────────────────────────────────

/// Upstream `TuiMainScreen` — the main-screen (non-alt) TUI driver.
pub use crate::core::tui_drivers::TuiMainScreen;

/// Upstream `TuiMainScreenRenderState` — render state for
/// `TuiMainScreen`.
#[derive(Debug, Clone, Default)]
pub struct TuiMainScreenRenderState {
    /// Number of lines in the last rendered frame.
    pub last_frame_lines: usize,
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn osc11_8bit_rgb_parses() {
        let c = parse_osc11_background_color("rgb:ff/80/00").unwrap();
        assert_eq!(
            c,
            RgbColor {
                r: 0xff,
                g: 0x80,
                b: 0x00
            }
        );
    }

    #[test]
    fn osc11_16bit_rgb_parses() {
        let c = parse_osc11_background_color("rgb:ffff/8080/0000").unwrap();
        assert_eq!(
            c,
            RgbColor {
                r: 0xff,
                g: 0x80,
                b: 0x00
            }
        );
    }

    #[test]
    fn osc11_strips_framing() {
        let c = parse_osc11_background_color("\x1b]11;rgb:12/34/56\x07").unwrap();
        assert_eq!(
            c,
            RgbColor {
                r: 0x12,
                g: 0x34,
                b: 0x56
            }
        );
    }

    #[test]
    fn osc11_rejects_garbage() {
        assert!(parse_osc11_background_color("nope").is_none());
        assert!(parse_osc11_background_color("rgb:notanumber").is_none());
    }

    #[test]
    fn osc10_dark_scheme() {
        let s = parse_terminal_color_scheme_report("\x1b]10;?1\x07").unwrap();
        assert_eq!(s, TerminalColorScheme::Dark);
    }

    #[test]
    fn osc12_light_scheme() {
        let s = parse_terminal_color_scheme_report("12;?2").unwrap();
        assert_eq!(s, TerminalColorScheme::Light);
    }

    #[test]
    fn osc_unknown_scheme_carries_payload() {
        let s = parse_terminal_color_scheme_report("\x1b]12;?5\x07").unwrap();
        assert_eq!(s, TerminalColorScheme::Unknown("?5".to_string()));
    }

    /// The composite line must be exactly `total_width` visible
    /// columns — that is the whole contract an overlay layout relies
    /// on, and the reason a stub that returned `""` was unusable.
    fn assert_width(line: &str, total: usize) {
        assert_eq!(
            crate::utils::util::visible_width(line),
            total,
            "composite line has the wrong width: {line:?}"
        );
    }

    #[test]
    fn composite_overlays_at_the_requested_column() {
        // The overlay *replaces* base columns [2,4) — that is the
        // point of compositing, not an overlay on top of them.
        let out = composite_tui_line("abcdef", "XX", 2, 2, 6);
        assert_width(&out, 6);
        let plain = crate::utils::util::strip_terminal_sequences(&out);
        assert_eq!(plain, "abXXef");
    }

    #[test]
    fn composite_pads_a_short_base_to_total_width() {
        // Base is only 3 columns for a 10-column line: the missing
        // columns become spaces, not a short line.
        let out = composite_tui_line("abc", "Z", 1, 1, 10);
        assert_width(&out, 10);
        assert_eq!(
            crate::utils::util::strip_terminal_sequences(&out),
            "aZc       "
        );
    }

    #[test]
    fn composite_pads_a_short_overlay_to_its_declared_width() {
        // A 1-column overlay in a 3-column slot is padded, and the
        // base content after the slot is preserved verbatim.
        let out = composite_tui_line("abcdef", "Z", 0, 3, 6);
        assert_width(&out, 6);
        assert_eq!(crate::utils::util::strip_terminal_sequences(&out), "Z  def");
    }

    #[test]
    fn composite_truncates_an_overflowing_overlay() {
        // A 4-column overlay into a 2-column slot must not widen the
        // line; the result is cut back to total_width.
        let out = composite_tui_line("abcdef", "WXYZ", 1, 4, 6);
        assert_width(&out, 6);
    }

    #[test]
    fn composite_drops_the_after_half_when_no_room_is_left_for_it() {
        // total_width == start_col + overlay_width leaves afterLen 0,
        // which upstream reads as "there is no after region" — the
        // base content past the overlay is intentionally discarded.
        let out = composite_tui_line("abcdef", "ZZ", 2, 2, 4);
        assert_width(&out, 4);
        assert_eq!(crate::utils::util::strip_terminal_sequences(&out), "abZZ");
    }

    #[test]
    fn composite_preserves_base_styling_after_the_overlay() {
        // `ef` is bold and lives entirely in the after region, so the
        // composite has to re-open bold for it to render right.
        let base = "\x1b[31mabcd\x1b[1mef";
        let out = composite_tui_line(base, "ZZ", 2, 2, 8);
        // The replay is the *active* state, not a copy of the original
        // sequence: bold plus the red that was still in effect.
        assert!(out.contains("\x1b[1;31mef"), "styling lost: {out:?}");
        assert_eq!(
            crate::utils::util::strip_terminal_sequences(&out),
            "abZZef  "
        );
    }

    #[test]
    fn composite_wraps_the_overlay_in_resets() {
        let out = composite_tui_line("\x1b[31mab\x1b[0mcd", "ZZ", 2, 2, 4);
        assert_eq!(out.matches(SEGMENT_RESET).count(), 2, "{out:?}");
    }

    #[test]
    fn composite_leaves_an_image_line_alone() {
        let image = "\x1b]1337;File=inline=1;base64,AAAA\x07";
        assert_eq!(composite_tui_line(image, "ZZ", 0, 2, 10), image);
    }
}
