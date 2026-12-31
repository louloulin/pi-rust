//! Theme model, JSON loading/validation and ANSI colour resolution.
//!
//! Rust port of `packages/coding-agent/src/modes/interactive/theme/theme.ts`
//! and `theme-json.ts` (plus the `dark.json` / `light.json` built-ins, embedded
//! verbatim below). The TS module is a 1234-line file that mixes palette
//! resolution with chalk, a file watcher, syntax highlighting and per-component
//! theme adapters; this port keeps the parts that are pure data + string
//! formatting:
//!
//! * [`ThemeColor`] / [`ThemeBg`] — the 49 foreground and 7 background slots.
//! * [`ThemeJson`] — the on-disk document (`vars` / `colors` / `export`),
//!   including the required-token validation the typebox schema performs
//!   upstream, with the same "missing required color tokens" report.
//! * [`Theme`] — resolved palette with the same fallbacks for the five optional
//!   slots and the same `fg()` / `bg()` ANSI wrapping (including the
//!   colour-only resets `\x1b[39m` / `\x1b[49m`).
//! * [`ThemeController`] — name → theme resolution (built-in, then the custom
//!   themes directory), with the upstream "invalid theme falls back to dark"
//!   behaviour.
//!
//! Deliberately **not** ported here (belongs to the coding-agent layer that
//! consumes the palette): the chalk proxies, the `fs.watch` live reload, the
//! shiki/CLI highlight adapters, `MarkdownTheme` / `SelectListTheme` /
//! `SettingsListTheme` adapters and the `theme` global proxy.
//!
//! # Examples
//!
//! ```
//! use pi_tui::theme::{builtin_theme, ColorMode, ThemeBg, ThemeColor};
//!
//! let theme = builtin_theme("dark", ColorMode::TrueColor).unwrap();
//! assert!(theme.get_fg_ansi(ThemeColor::Accent).starts_with("\x1b[38;2;"));
//! assert!(theme.bg(ThemeBg::SelectedBg, "x").ends_with("x\x1b[49m"));
//! ```

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::path::{Path, PathBuf};

use pi_agent_core::ThinkingLevel;
use serde::de::{self, Visitor};

pub mod color;
pub mod morandi;
pub mod system;
pub use morandi::{context_color, Morandi, MorandiAccent};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
pub use system::{
    detect_color_fgbg_theme, detect_terminal_theme, generate_system_theme_colors,
    set_terminal_color_scheme, set_terminal_colors, terminal_appearance, terminal_colors,
    terminal_theme, SystemThemeColors, SystemThemeInput, TerminalColors, SYSTEM_THEME_NAME,
};
use thiserror::Error;

/// The built-in `dark` theme, byte-identical to upstream v1.3.0 `dark.json`.
pub const BUILTIN_DARK_JSON: &str = include_str!("../assets/themes/dark.json");

/// The built-in `light` theme, byte-identical to upstream v1.3.0 `light.json`.
pub const BUILTIN_LIGHT_JSON: &str = include_str!("../assets/themes/light.json");

/// Environment variable that overrides the agent config directory
/// (upstream `PI_CODING_AGENT_DIR`).
pub const ENV_AGENT_DIR: &str = "PI_CODING_AGENT_DIR";

/// Environment variable the terminal background hint is read from
/// (upstream `COLORFGBG`).
pub const ENV_COLORFGBG: &str = "COLORFGBG";

// ============================================================================
// Errors
// ============================================================================

/// Everything that can go wrong while parsing, resolving or loading a theme.
#[derive(Debug, Error, PartialEq, Eq, Clone)]
pub enum ThemeError {
    /// The document is not valid JSON.
    #[error("Failed to parse theme {label}: {message}")]
    InvalidJson {
        /// Label naming the document (a path or theme name).
        label: String,
        /// The underlying serde message.
        message: String,
    },
    /// A theme name contained `/`, which is reserved for `light/dark` auto
    /// settings upstream.
    #[error(
        "Invalid theme name \"{name}\": theme names cannot contain \"/\" because it is reserved \
         for automatic light/dark theme settings."
    )]
    InvalidThemeName {
        /// The offending name.
        name: String,
    },
    /// One or more required colour tokens are absent (upstream typebox report).
    #[error("{}", format_missing_colors(label, missing))]
    MissingRequiredColors {
        /// Label naming the theme.
        label: String,
        /// The missing tokens, sorted.
        missing: Vec<String>,
    },
    /// A required colour token is missing after fallback resolution.
    #[error("Invalid theme {label}: missing color token \"{token}\"")]
    MissingColorToken {
        /// Label naming the theme.
        label: String,
        /// The token name.
        token: String,
    },
    /// A colour string was not `#rrggbb`.
    #[error("Invalid hex color: {0}")]
    InvalidHexColor(String),
    /// A value that should have been resolved still references a variable.
    #[error("Invalid color value: {0}")]
    InvalidColorValue(String),
    /// A `vars` reference that does not exist.
    #[error("Variable reference not found: {0}")]
    VariableNotFound(String),
    /// Two `vars` referencing each other.
    #[error("Circular variable reference detected: {0}")]
    CircularVariableReference(String),
    /// The theme is neither built-in nor present in the custom themes dir.
    #[error("Theme not found: {0}")]
    ThemeNotFound(String),
    /// Reading a theme file failed.
    #[error("Failed to read theme {path}: {message}")]
    Io {
        /// Path that could not be read.
        path: String,
        /// The underlying OS message.
        message: String,
    },
}

fn format_missing_colors(label: &str, missing: &[String]) -> String {
    let mut message = format!("Invalid theme \"{label}\":\n");
    if !missing.is_empty() {
        message.push_str("\nMissing required color tokens:\n");
        message.push_str(
            &missing
                .iter()
                .map(|color| format!("  - {color}"))
                .collect::<Vec<_>>()
                .join("\n"),
        );
        message.push_str("\n\nPlease add these colors to your theme's \"colors\" object.");
        message.push_str("\nSee the built-in themes (dark.json, light.json) for reference values.");
    }
    message
}

// ============================================================================
// Colour values
// ============================================================================

/// A theme colour value.
///
/// Mirrors the TypeScript `ColorValue = string | number` union: a `#rrggbb`
/// literal, the empty string (terminal default), a 256-colour index, or — before
/// resolution — a `vars` reference.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ColorValue {
    /// The empty string: use the terminal's default colour.
    Reset,
    /// A `#rrggbb` literal.
    Hex(String),
    /// A 256-colour palette index (`0..=255`).
    Index(u8),
    /// A reference into the document's `vars` map. Resolution replaces this;
    /// finding one afterwards is an error.
    Var(String),
}

impl ColorValue {
    /// Classify a raw JSON string the way upstream does: `""` → default,
    /// `#…` / `oklch(…)` / `okhsl(…)` → colour literal, anything else →
    /// variable reference.
    ///
    /// Colour literals are normalised to `#rrggbb` here (`#RGB` expanded,
    /// OKLCH / OKHSL converted to sRGB), so everything downstream only sees
    /// six-digit hex. A literal that does not parse is kept verbatim and
    /// reported when the theme is built; [`ColorValue::parse_text`] is the
    /// strict form the JSON loader uses.
    pub fn from_text(text: &str) -> Self {
        Self::parse_text(text).unwrap_or_else(|_| Self::Hex(text.to_string()))
    }

    /// [`ColorValue::from_text`], failing on a malformed colour literal
    /// (upstream `parseColor` throwing `Invalid color value`).
    pub fn parse_text(text: &str) -> Result<Self, ThemeError> {
        if text.is_empty() {
            Ok(Self::Reset)
        } else if text.starts_with('#') || color::is_functional_color(text) {
            color::parse_color(text)
                .map(|rgb| Self::Hex(color::rgb_to_hex(rgb)))
                .map_err(|_| ThemeError::InvalidColorValue(text.to_string()))
        } else {
            Ok(Self::Var(text.to_string()))
        }
    }

    /// The hex literal, when this value is one.
    pub fn as_hex(&self) -> Option<&str> {
        match self {
            Self::Hex(hex) => Some(hex),
            _ => None,
        }
    }
}

impl fmt::Display for ColorValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Reset => f.write_str("\"\""),
            Self::Hex(hex) => write!(f, "{hex}"),
            Self::Index(index) => write!(f, "{index}"),
            Self::Var(name) => write!(f, "{name}"),
        }
    }
}

impl Serialize for ColorValue {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Reset => serializer.serialize_str(""),
            Self::Hex(hex) => serializer.serialize_str(hex),
            Self::Var(name) => serializer.serialize_str(name),
            Self::Index(index) => serializer.serialize_u8(*index),
        }
    }
}

struct ColorValueVisitor;

// `clippy::needless_lifetimes`: the impl introduces no lifetime of its own, so
// the anonymous form is equivalent and shorter.
impl Visitor<'_> for ColorValueVisitor {
    type Value = ColorValue;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a hex color string, a variable name, or a 0..=255 palette index")
    }

    fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
        ColorValue::parse_text(value).map_err(|error| E::custom(error.to_string()))
    }

    fn visit_i64<E: de::Error>(self, value: i64) -> Result<Self::Value, E> {
        if (0..=255).contains(&value) {
            Ok(ColorValue::Index(value as u8))
        } else {
            Err(E::custom(format!("palette index out of range: {value}")))
        }
    }

    fn visit_u64<E: de::Error>(self, value: u64) -> Result<Self::Value, E> {
        if value <= 255 {
            Ok(ColorValue::Index(value as u8))
        } else {
            Err(E::custom(format!("palette index out of range: {value}")))
        }
    }
}

impl<'de> Deserialize<'de> for ColorValue {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(ColorValueVisitor)
    }
}

// ============================================================================
// Theme slots
// ============================================================================

/// A foreground theme colour (upstream `ThemeColor`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ThemeColor {
    /// Primary accent colour.
    Accent,
    /// Default border colour.
    Border,
    /// Highlighted border colour.
    BorderAccent,
    /// Muted border colour.
    BorderMuted,
    /// Success text.
    Success,
    /// Error text.
    Error,
    /// Warning text.
    Warning,
    /// Muted text.
    Muted,
    /// Dimmed text.
    Dim,
    /// Default text.
    Text,
    /// Reasoning / thinking text.
    ThinkingText,
    /// Scrollbar track (optional; falls back to [`ThemeColor::Muted`]).
    ScrollbarTrack,
    /// Scrollbar thumb (optional; falls back to [`ThemeColor::Text`]).
    ScrollbarThumb,
    /// Search match text (optional; falls back to [`ThemeColor::Text`]).
    SearchMatchText,
    /// User message text.
    UserMessageText,
    /// Custom message text.
    CustomMessageText,
    /// Custom message label.
    CustomMessageLabel,
    /// Tool title.
    ToolTitle,
    /// Tool output.
    ToolOutput,
    /// Markdown heading.
    MdHeading,
    /// Markdown H1 colour (optional; falls back to [`ThemeColor::MdHeading`]).
    /// nanopi borrows: each heading level gets its own warm hue so the
    /// hierarchy is visible before the eye reaches the `#` prefix. The
    /// TS pi-tui uses one colour for every level, so this is a deliberate
    /// deviation in the spirit of "borrow when TS doesn't cover".
    MdHeading1,
    /// Markdown H2 colour (optional; falls back to [`ThemeColor::MdHeading`]).
    MdHeading2,
    /// Markdown H3 colour (optional; falls back to [`ThemeColor::MdHeading`]).
    MdHeading3,
    /// Markdown link text.
    MdLink,
    /// Markdown link URL.
    MdLinkUrl,
    /// Markdown inline code.
    MdCode,
    /// Markdown code block body.
    MdCodeBlock,
    /// Markdown code block border.
    MdCodeBlockBorder,
    /// Markdown quote body.
    MdQuote,
    /// Markdown quote border.
    MdQuoteBorder,
    /// Markdown horizontal rule.
    MdHr,
    /// Markdown list bullet.
    MdListBullet,
    /// Added lines in tool diffs.
    ToolDiffAdded,
    /// Removed lines in tool diffs.
    ToolDiffRemoved,
    /// Context lines in tool diffs.
    ToolDiffContext,
    /// Syntax: comments.
    SyntaxComment,
    /// Syntax: keywords.
    SyntaxKeyword,
    /// Syntax: function names.
    SyntaxFunction,
    /// Syntax: variables.
    SyntaxVariable,
    /// Syntax: strings.
    SyntaxString,
    /// Syntax: numbers.
    SyntaxNumber,
    /// Syntax: types.
    SyntaxType,
    /// Syntax: operators.
    SyntaxOperator,
    /// Syntax: punctuation.
    SyntaxPunctuation,
    /// Thinking border: off.
    ThinkingOff,
    /// Thinking border: minimal.
    ThinkingMinimal,
    /// Thinking border: low.
    ThinkingLow,
    /// Thinking border: medium.
    ThinkingMedium,
    /// Thinking border: high.
    ThinkingHigh,
    /// Thinking border: extra high.
    ThinkingXhigh,
    /// Thinking border: max (optional; falls back to [`ThemeColor::ThinkingXhigh`]).
    ThinkingMax,
    /// Bash mode border.
    BashMode,
    /// Brand/accent color for highlighted elements (falls back to Accent).
    Brand,
    /// Hint/secondary muted text (falls back to Muted).
    Hint,
    /// Secondary foreground color (falls back to Dim).
    FgSecondary,
    /// Caption/metadata text (falls back to Muted).
    Caption,
}

impl ThemeColor {
    /// Every foreground slot, in upstream declaration order.
    pub const ALL: [ThemeColor; 56] = [
        ThemeColor::Accent,
        ThemeColor::Border,
        ThemeColor::BorderAccent,
        ThemeColor::BorderMuted,
        ThemeColor::Success,
        ThemeColor::Error,
        ThemeColor::Warning,
        ThemeColor::Muted,
        ThemeColor::Dim,
        ThemeColor::Text,
        ThemeColor::ThinkingText,
        ThemeColor::ScrollbarTrack,
        ThemeColor::ScrollbarThumb,
        ThemeColor::SearchMatchText,
        ThemeColor::UserMessageText,
        ThemeColor::CustomMessageText,
        ThemeColor::CustomMessageLabel,
        ThemeColor::ToolTitle,
        ThemeColor::ToolOutput,
        ThemeColor::MdHeading,
        ThemeColor::MdHeading1,
        ThemeColor::MdHeading2,
        ThemeColor::MdHeading3,
        ThemeColor::MdLink,
        ThemeColor::MdLinkUrl,
        ThemeColor::MdCode,
        ThemeColor::MdCodeBlock,
        ThemeColor::MdCodeBlockBorder,
        ThemeColor::MdQuote,
        ThemeColor::MdQuoteBorder,
        ThemeColor::MdHr,
        ThemeColor::MdListBullet,
        ThemeColor::ToolDiffAdded,
        ThemeColor::ToolDiffRemoved,
        ThemeColor::ToolDiffContext,
        ThemeColor::SyntaxComment,
        ThemeColor::SyntaxKeyword,
        ThemeColor::SyntaxFunction,
        ThemeColor::SyntaxVariable,
        ThemeColor::SyntaxString,
        ThemeColor::SyntaxNumber,
        ThemeColor::SyntaxType,
        ThemeColor::SyntaxOperator,
        ThemeColor::SyntaxPunctuation,
        ThemeColor::ThinkingOff,
        ThemeColor::ThinkingMinimal,
        ThemeColor::ThinkingLow,
        ThemeColor::ThinkingMedium,
        ThemeColor::ThinkingHigh,
        ThemeColor::ThinkingXhigh,
        ThemeColor::ThinkingMax,
        ThemeColor::BashMode,
        ThemeColor::Brand,
        ThemeColor::Hint,
        ThemeColor::FgSecondary,
        ThemeColor::Caption,
    ];

    /// The JSON key used for this slot.
    pub fn key(self) -> &'static str {
        match self {
            ThemeColor::Accent => "accent",
            ThemeColor::Border => "border",
            ThemeColor::BorderAccent => "borderAccent",
            ThemeColor::BorderMuted => "borderMuted",
            ThemeColor::Success => "success",
            ThemeColor::Error => "error",
            ThemeColor::Warning => "warning",
            ThemeColor::Muted => "muted",
            ThemeColor::Dim => "dim",
            ThemeColor::Text => "text",
            ThemeColor::ThinkingText => "thinkingText",
            ThemeColor::ScrollbarTrack => "scrollbarTrack",
            ThemeColor::ScrollbarThumb => "scrollbarThumb",
            ThemeColor::SearchMatchText => "searchMatchText",
            ThemeColor::UserMessageText => "userMessageText",
            ThemeColor::CustomMessageText => "customMessageText",
            ThemeColor::CustomMessageLabel => "customMessageLabel",
            ThemeColor::ToolTitle => "toolTitle",
            ThemeColor::ToolOutput => "toolOutput",
            ThemeColor::MdHeading => "mdHeading",
            ThemeColor::MdHeading1 => "mdHeading1",
            ThemeColor::MdHeading2 => "mdHeading2",
            ThemeColor::MdHeading3 => "mdHeading3",
            ThemeColor::MdLink => "mdLink",
            ThemeColor::MdLinkUrl => "mdLinkUrl",
            ThemeColor::MdCode => "mdCode",
            ThemeColor::MdCodeBlock => "mdCodeBlock",
            ThemeColor::MdCodeBlockBorder => "mdCodeBlockBorder",
            ThemeColor::MdQuote => "mdQuote",
            ThemeColor::MdQuoteBorder => "mdQuoteBorder",
            ThemeColor::MdHr => "mdHr",
            ThemeColor::MdListBullet => "mdListBullet",
            ThemeColor::ToolDiffAdded => "toolDiffAdded",
            ThemeColor::ToolDiffRemoved => "toolDiffRemoved",
            ThemeColor::ToolDiffContext => "toolDiffContext",
            ThemeColor::SyntaxComment => "syntaxComment",
            ThemeColor::SyntaxKeyword => "syntaxKeyword",
            ThemeColor::SyntaxFunction => "syntaxFunction",
            ThemeColor::SyntaxVariable => "syntaxVariable",
            ThemeColor::SyntaxString => "syntaxString",
            ThemeColor::SyntaxNumber => "syntaxNumber",
            ThemeColor::SyntaxType => "syntaxType",
            ThemeColor::SyntaxOperator => "syntaxOperator",
            ThemeColor::SyntaxPunctuation => "syntaxPunctuation",
            ThemeColor::ThinkingOff => "thinkingOff",
            ThemeColor::ThinkingMinimal => "thinkingMinimal",
            ThemeColor::ThinkingLow => "thinkingLow",
            ThemeColor::ThinkingMedium => "thinkingMedium",
            ThemeColor::ThinkingHigh => "thinkingHigh",
            ThemeColor::ThinkingXhigh => "thinkingXhigh",
            ThemeColor::ThinkingMax => "thinkingMax",
            ThemeColor::BashMode => "bashMode",
            ThemeColor::Brand => "brand",
            ThemeColor::Hint => "hint",
            ThemeColor::FgSecondary => "fgSecondary",
            ThemeColor::Caption => "caption",
        }
    }

    /// The fallback slot upstream substitutes when this one is absent, if any.
    pub fn fallback(self) -> Option<ThemeColor> {
        match self {
            ThemeColor::ScrollbarTrack => Some(ThemeColor::Muted),
            ThemeColor::ScrollbarThumb => Some(ThemeColor::Text),
            ThemeColor::SearchMatchText => Some(ThemeColor::Text),
            ThemeColor::ThinkingMax => Some(ThemeColor::ThinkingXhigh),
            ThemeColor::Brand => Some(ThemeColor::Accent),
            ThemeColor::Hint => Some(ThemeColor::Muted),
            ThemeColor::FgSecondary => Some(ThemeColor::Dim),
            ThemeColor::Caption => Some(ThemeColor::Muted),
            // Per-level heading colours fall back to the unified
            // `MdHeading` slot so themes that don't want a hierarchy can
            // keep using a single colour. nanopi borrows: each level
            // gets a distinct warm hue (`Indexed(214)` / `220` / `228`)
            // when the theme opts in via `mdHeading1/2/3`.
            ThemeColor::MdHeading1 => Some(ThemeColor::MdHeading),
            ThemeColor::MdHeading2 => Some(ThemeColor::MdHeading),
            ThemeColor::MdHeading3 => Some(ThemeColor::MdHeading),
            _ => None,
        }
    }

    /// True when the token may be omitted from a theme document.
    pub fn is_optional(self) -> bool {
        self.fallback().is_some()
    }

    /// The inverse of [`ThemeColor::key`]: the slot whose name is `key`.
    ///
    /// Public because the extension host receives theme slot *names* over the
    /// bridge (`host_sdk_highlight_code` is handed `"mdCodeBlock"`, not an
    /// enum) and has to turn one back into a slot before it can style
    /// anything. A name that matches no slot is `None` rather than a
    /// default, so the caller can decide between "unstyled" and "wrong
    /// colour" instead of getting one silently.
    pub fn from_key(key: &str) -> Option<ThemeColor> {
        ThemeColor::ALL.into_iter().find(|slot| slot.key() == key)
    }
}

impl fmt::Display for ThemeColor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.key())
    }
}

/// A background theme colour (upstream `ThemeBg`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ThemeBg {
    /// Background of the selected list row.
    SelectedBg,
    /// Background of a search match (optional; falls back to
    /// [`ThemeBg::SelectedBg`]).
    SearchMatchBg,
    /// Background of a user message.
    UserMessageBg,
    /// Background of a custom message.
    CustomMessageBg,
    /// Background of a pending tool call.
    ToolPendingBg,
    /// Background of a successful tool call.
    ToolSuccessBg,
    /// Background of a failed tool call.
    ToolErrorBg,
    /// Panel/popup background (falls back to SelectedBg).
    Panel,
    /// Background of inline `` `code` `` (falls back to `ToolPendingBg`).
    /// Borrowed from nanopi's `Indexed(236)` fill — without a fill, an
    /// inline `code` span is just coloured text and reads as ordinary
    /// prose; the bg fill makes the run visually "boxed" so the eye
    /// catches it as a syntactic token. Falls back to a dark grey-blue
    /// so themes without an explicit value still get a visible fill.
    MdCodeBg,
}

impl ThemeBg {
    /// Every background slot, in upstream declaration order.
    pub const ALL: [ThemeBg; 9] = [
        ThemeBg::SelectedBg,
        ThemeBg::SearchMatchBg,
        ThemeBg::UserMessageBg,
        ThemeBg::CustomMessageBg,
        ThemeBg::ToolPendingBg,
        ThemeBg::ToolSuccessBg,
        ThemeBg::ToolErrorBg,
        ThemeBg::Panel,
        ThemeBg::MdCodeBg,
    ];

    /// The JSON key used for this slot.
    pub fn key(self) -> &'static str {
        match self {
            ThemeBg::SelectedBg => "selectedBg",
            ThemeBg::SearchMatchBg => "searchMatchBg",
            ThemeBg::UserMessageBg => "userMessageBg",
            ThemeBg::CustomMessageBg => "customMessageBg",
            ThemeBg::ToolPendingBg => "toolPendingBg",
            ThemeBg::ToolSuccessBg => "toolSuccessBg",
            ThemeBg::ToolErrorBg => "toolErrorBg",
            ThemeBg::Panel => "panel",
            ThemeBg::MdCodeBg => "mdCodeBg",
        }
    }

    /// The fallback slot upstream substitutes when this one is absent, if any.
    pub fn fallback(self) -> Option<ThemeBg> {
        match self {
            ThemeBg::SearchMatchBg => Some(ThemeBg::SelectedBg),
            ThemeBg::Panel => Some(ThemeBg::SelectedBg),
            // Inline code gets a subtle dark fill by default — closer to
            // nanopi's `Indexed(236)` than to the page background. Themes
            // that want a transparent inline-code look can still override
            // it via the JSON key `mdCodeBg`.
            ThemeBg::MdCodeBg => Some(ThemeBg::ToolPendingBg),
            _ => None,
        }
    }

    /// True when the token may be omitted from a theme document.
    pub fn is_optional(self) -> bool {
        self.fallback().is_some()
    }

    /// The inverse of [`ThemeBg::key`].
    pub fn from_key(key: &str) -> Option<ThemeBg> {
        ThemeBg::ALL.into_iter().find(|slot| slot.key() == key)
    }
}

impl fmt::Display for ThemeBg {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.key())
    }
}

// ============================================================================
// Color utilities (upstream theme.ts)
// ============================================================================

/// The 6x6x6 colour-cube channel values (indices 0-5).
const CUBE_VALUES: [u8; 6] = [0, 95, 135, 175, 215, 255];

/// Grayscale ramp values (indices 232-255, 24 grays from 8 to 238).
const GRAY_VALUES: [u8; 24] = [
    8, 18, 28, 38, 48, 58, 68, 78, 88, 98, 108, 118, 128, 138, 148, 158, 168, 178, 188, 198, 208,
    218, 228, 238,
];

/// Which ANSI colour depth a [`Theme`] renders for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ColorMode {
    /// 24-bit `\x1b[38;2;r;g;bm` output.
    #[default]
    TrueColor,
    /// 8-bit `\x1b[38;5;Nm` output; hex colours are quantised.
    Ansi256,
    /// No ANSI at all: every [`Theme`] markup method returns its input
    /// unchanged and every slot's ANSI prefix is the empty string.
    ///
    /// Upstream has no such mode (`theme.ts:104` is
    /// `"truecolor" | "256color"`), so this is a deliberate Rust addition for
    /// callers that must emit plain text (`NO_COLOR`, piped output, tests).
    /// It is what makes the component-style regression test
    /// "`ColorMode::None` emits no `\x1b[`" expressible.
    None,
    /// Resolve at render time against the terminal's detected
    /// capabilities — `TrueColor` when the running terminal advertises
    /// 24-bit support, otherwise `Ansi256`. Use this in user-facing entry
    /// points that cannot know the depth up front (the live TUI driver
    /// feeds it the cached record from
    /// [`crate::terminal::capabilities::true_color_supported`]).
    Auto,
}

impl ColorMode {
    /// Pick the mode the way upstream `createTheme` does from
    /// `getCapabilities().trueColor`.
    pub fn from_true_color(true_color: bool) -> Self {
        if true_color {
            Self::TrueColor
        } else {
            Self::Ansi256
        }
    }

    /// Resolve [`ColorMode::Auto`] against a runtime capability flag.
    ///
    /// `TrueColor`, `Ansi256`, and `None` pass through unchanged; `Auto`
    /// becomes whichever concrete mode the `true_color` flag selects. This
    /// indirection lets callers carry an `Auto` through their API and pin
    /// it only when the terminal record is known, without forcing the
    /// `theme` module to import `terminal::capabilities` (which would
    /// produce a `theme` ↔ `terminal` cycle in the dependency graph).
    pub fn resolve(&self, true_color: bool) -> ColorMode {
        match self {
            ColorMode::Auto => Self::from_true_color(true_color),
            other => *other,
        }
    }

    /// Whether the resolved mode emits any ANSI at all. `Auto` is
    /// treated as "yes, it picks either TrueColor or Ansi256" — the
    /// same answer callers get when they ask whether a theme can render
    /// colour before they've pinned the capability.
    pub fn emits_ansi(&self) -> bool {
        !matches!(self, ColorMode::None)
    }
}

/// Parse `#rrggbb` (or `#rgb`) into channel values (upstream `hexToRgb`).
pub fn hex_to_rgb(hex: &str) -> Result<(u8, u8, u8), ThemeError> {
    let prefixed;
    let text = if hex.starts_with('#') {
        hex
    } else {
        prefixed = format!("#{hex}");
        &prefixed
    };
    color::parse_hex(text).ok_or_else(|| ThemeError::InvalidHexColor(hex.to_string()))
}

fn find_closest_cube_index(value: u8) -> usize {
    let mut min_dist = f64::INFINITY;
    let mut min_idx = 0;
    for (index, cube) in CUBE_VALUES.iter().enumerate() {
        let dist = (value as f64 - *cube as f64).abs();
        if dist < min_dist {
            min_dist = dist;
            min_idx = index;
        }
    }
    min_idx
}

fn find_closest_gray_index(gray: u8) -> usize {
    let mut min_dist = f64::INFINITY;
    let mut min_idx = 0;
    for (index, value) in GRAY_VALUES.iter().enumerate() {
        let dist = (gray as f64 - *value as f64).abs();
        if dist < min_dist {
            min_dist = dist;
            min_idx = index;
        }
    }
    min_idx
}

/// Weighted Euclidean distance (the eye is more sensitive to green).
fn color_distance(left: (u8, u8, u8), right: (u8, u8, u8)) -> f64 {
    let dr = left.0 as f64 - right.0 as f64;
    let dg = left.1 as f64 - right.1 as f64;
    let db = left.2 as f64 - right.2 as f64;
    dr * dr * 0.299 + dg * dg * 0.587 + db * db * 0.114
}

/// Quantise RGB to the nearest xterm-256 index (upstream `rgbTo256`).
pub fn rgb_to_256(r: u8, g: u8, b: u8) -> u8 {
    let r_idx = find_closest_cube_index(r);
    let g_idx = find_closest_cube_index(g);
    let b_idx = find_closest_cube_index(b);
    let cube = (CUBE_VALUES[r_idx], CUBE_VALUES[g_idx], CUBE_VALUES[b_idx]);
    let cube_index = 16 + 36 * r_idx as u16 + 6 * g_idx as u16 + b_idx as u16;
    let cube_dist = color_distance((r, g, b), cube);

    let gray = (0.299 * r as f64 + 0.587 * g as f64 + 0.114 * b as f64).round() as u8;
    let gray_idx = find_closest_gray_index(gray);
    let gray_value = GRAY_VALUES[gray_idx];
    let gray_index = 232 + gray_idx as u16;
    let gray_dist = color_distance((r, g, b), (gray_value, gray_value, gray_value));

    let max_c = r.max(g).max(b);
    let min_c = r.min(g).min(b);
    let spread = max_c - min_c;

    // Only consider grayscale when the colour is nearly neutral and closer.
    if spread < 10 && gray_dist < cube_dist {
        return gray_index as u8;
    }

    cube_index as u8
}

/// Quantise a `#rrggbb` literal to a 256-colour index (upstream `hexTo256`).
pub fn hex_to_256(hex: &str) -> Result<u8, ThemeError> {
    let (r, g, b) = hex_to_rgb(hex)?;
    Ok(rgb_to_256(r, g, b))
}

/// The xterm-256 palette entry as `#rrggbb` (upstream `ansi256ToHex`).
pub fn ansi256_to_hex(index: u8) -> String {
    const BASIC_COLORS: [&str; 16] = [
        "#000000", "#800000", "#008000", "#808000", "#000080", "#800080", "#008080", "#c0c0c0",
        "#808080", "#ff0000", "#00ff00", "#ffff00", "#0000ff", "#ff00ff", "#00ffff", "#ffffff",
    ];
    if index < 16 {
        return BASIC_COLORS[index as usize].to_string();
    }
    if index < 232 {
        let cube = index as u16 - 16;
        let to_hex = |n: u16| -> String {
            let value = if n == 0 { 0 } else { 55 + n * 40 };
            format!("{value:02x}")
        };
        let r = cube / 36;
        let g = (cube % 36) / 6;
        let b = cube % 6;
        return format!("#{}{}{}", to_hex(r), to_hex(g), to_hex(b));
    }
    let gray = 8 + (index as u16 - 232) * 10;
    format!("#{gray:02x}{gray:02x}{gray:02x}")
}

/// Foreground ANSI sequence for a resolved colour (upstream `fgAnsi`).
///
/// [`ColorMode::None`] resolves every colour to the empty string so a
/// [`Theme`] built with it never contributes an escape sequence.
pub fn fg_ansi(color: &ColorValue, mode: ColorMode) -> Result<String, ThemeError> {
    if matches!(mode, ColorMode::None) {
        return Ok(String::new());
    }
    match color {
        ColorValue::Reset => Ok("\x1b[39m".to_string()),
        ColorValue::Index(index) => Ok(format!("\x1b[38;5;{index}m")),
        ColorValue::Hex(hex) => match mode {
            ColorMode::TrueColor => {
                let (r, g, b) = hex_to_rgb(hex)?;
                Ok(format!("\x1b[38;2;{r};{g};{b}m"))
            }
            ColorMode::Ansi256 => Ok(format!("\x1b[38;5;{}m", hex_to_256(hex)?)),
            // `Auto` is supposed to be resolved by the driver before a
            // Theme is built; this is a defensive fallback for callers that
            // skip the resolve step (mostly tests). Ansi256 is the safe
            // concrete mode — every modern terminal that does not support
            // true color still supports 256.
            ColorMode::Auto => Ok(format!("\x1b[38;5;{}m", hex_to_256(hex)?)),
            ColorMode::None => Ok(String::new()),
        },
        ColorValue::Var(name) => Err(ThemeError::InvalidColorValue(name.clone())),
    }
}

/// Background ANSI sequence for a resolved colour (upstream `bgAnsi`).
///
/// [`ColorMode::None`] resolves every colour to the empty string so a
/// [`Theme`] built with it never contributes an escape sequence.
pub fn bg_ansi(color: &ColorValue, mode: ColorMode) -> Result<String, ThemeError> {
    if matches!(mode, ColorMode::None) {
        return Ok(String::new());
    }
    match color {
        ColorValue::Reset => Ok("\x1b[49m".to_string()),
        ColorValue::Index(index) => Ok(format!("\x1b[48;5;{index}m")),
        ColorValue::Hex(hex) => match mode {
            ColorMode::TrueColor => {
                let (r, g, b) = hex_to_rgb(hex)?;
                Ok(format!("\x1b[48;2;{r};{g};{b}m"))
            }
            ColorMode::Ansi256 => Ok(format!("\x1b[48;5;{}m", hex_to_256(hex)?)),
            ColorMode::Auto => Ok(format!("\x1b[48;5;{}m", hex_to_256(hex)?)),
            ColorMode::None => Ok(String::new()),
        },
        ColorValue::Var(name) => Err(ThemeError::InvalidColorValue(name.clone())),
    }
}

/// Follow `vars` references until a literal is reached (upstream `resolveVarRefs`).
pub fn resolve_var_refs(
    value: &ColorValue,
    vars: &BTreeMap<String, ColorValue>,
) -> Result<ColorValue, ThemeError> {
    let mut visited = HashSet::new();
    let mut current = value.clone();
    loop {
        match &current {
            ColorValue::Var(name) => {
                if !visited.insert(name.clone()) {
                    return Err(ThemeError::CircularVariableReference(name.clone()));
                }
                let next = vars
                    .get(name)
                    .ok_or_else(|| ThemeError::VariableNotFound(name.clone()))?;
                current = next.clone();
            }
            other => return Ok(other.clone()),
        }
    }
}

// ============================================================================
// Theme JSON document
// ============================================================================

/// The `export` section of a theme document (upstream `ThemeJson.export`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThemeExport {
    /// Page background for HTML export.
    #[serde(rename = "pageBg", default)]
    pub page_bg: Option<ColorValue>,
    /// Card background for HTML export.
    #[serde(rename = "cardBg", default)]
    pub card_bg: Option<ColorValue>,
    /// Info banner background for HTML export.
    #[serde(rename = "infoBg", default)]
    pub info_bg: Option<ColorValue>,
}

/// A parsed theme document (`dark.json` / `light.json` / user themes).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThemeJson {
    /// Optional `$schema` pointer; ignored beyond round-tripping.
    #[serde(rename = "$schema", default, skip_serializing_if = "Option::is_none")]
    pub schema: Option<String>,
    /// Theme name; must not contain `/`.
    pub name: String,
    /// Background the theme is designed for. Detected from the theme's
    /// colours when omitted (upstream v1.3.0 `appearance`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub appearance: Option<TerminalTheme>,
    /// Reusable colour variables.
    #[serde(default)]
    pub vars: BTreeMap<String, ColorValue>,
    /// Token → colour map.
    pub colors: BTreeMap<String, ColorValue>,
    /// Optional export-only colours.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub export: Option<ThemeExport>,
}

impl ThemeJson {
    /// Parse and validate a theme document (upstream
    /// `parseThemeJsonContent` + `validateThemeJson`).
    pub fn parse(label: &str, content: &str) -> Result<Self, ThemeError> {
        let document: Self =
            serde_json::from_str(strip_bom(content)).map_err(|error| ThemeError::InvalidJson {
                label: label.to_string(),
                message: error.to_string(),
            })?;
        document.validate(label)?;
        Ok(document)
    }

    /// Check the invariants the typebox schema enforces upstream: a `name`
    /// without `/`, and every required colour token present.
    pub fn validate(&self, label: &str) -> Result<(), ThemeError> {
        if self.name.contains('/') {
            return Err(ThemeError::InvalidThemeName {
                name: self.name.clone(),
            });
        }
        let mut missing: Vec<String> = ThemeColor::ALL
            .into_iter()
            .filter(|slot| !slot.is_optional())
            .map(ThemeColor::key)
            .chain(
                ThemeBg::ALL
                    .into_iter()
                    .filter(|slot| !slot.is_optional())
                    .map(ThemeBg::key),
            )
            .filter(|key| !self.colors.contains_key(*key))
            .map(str::to_string)
            .collect();
        missing.sort();
        missing.dedup();
        if missing.is_empty() {
            Ok(())
        } else {
            Err(ThemeError::MissingRequiredColors {
                label: label.to_string(),
                missing,
            })
        }
    }

    /// Apply the optional-slot fallbacks and resolve every `vars` reference.
    pub fn resolved_colors(&self) -> Result<HashMap<String, ColorValue>, ThemeError> {
        let mut colors: HashMap<String, ColorValue> = self.colors.clone().into_iter().collect();
        for slot in ThemeColor::ALL {
            if let Some(fallback) = slot.fallback() {
                if !colors.contains_key(slot.key()) {
                    if let Some(value) = colors.get(fallback.key()) {
                        colors.insert(slot.key().to_string(), value.clone());
                    }
                }
            }
        }
        let mut resolved = HashMap::with_capacity(colors.len());
        for (slot, value) in &colors {
            resolved.insert(slot.clone(), resolve_var_refs(value, &self.vars)?);
        }
        Ok(resolved)
    }

    /// Resolved colours as CSS-compatible hex strings (upstream
    /// `getResolvedThemeColors`).
    pub fn css_colors(&self) -> Result<BTreeMap<String, String>, ThemeError> {
        let resolved = self.resolved_colors()?;
        let light = match self.appearance {
            Some(appearance) => appearance == TerminalTheme::Light,
            None => self.name == "light",
        };
        let default_text = if light { "#000000" } else { "#e5e5e7" };
        let mut css = BTreeMap::new();
        for (slot, value) in resolved {
            let hex = match value {
                ColorValue::Index(index) => ansi256_to_hex(index),
                ColorValue::Reset => default_text.to_string(),
                ColorValue::Hex(hex) => hex,
                ColorValue::Var(name) => return Err(ThemeError::InvalidColorValue(name)),
            };
            css.insert(slot, hex);
        }
        Ok(css)
    }
}

/// Remove a UTF-8 BOM, matching upstream `stripBom`.
pub fn strip_bom(content: &str) -> &str {
    content.strip_prefix('\u{feff}').unwrap_or(content)
}

// ============================================================================
// Theme
// ============================================================================

/// A resolved theme: every slot has an ANSI prefix for the active colour mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Theme {
    name: Option<String>,
    source_path: Option<PathBuf>,
    mode: ColorMode,
    fg: HashMap<ThemeColor, String>,
    bg: HashMap<ThemeBg, String>,
    /// The resolved (fallback-applied) source values, kept so the render
    /// pipeline can translate a slot into a backend colour without parsing
    /// the ANSI prefix back out of `fg` / `bg`.
    fg_values: HashMap<ThemeColor, ColorValue>,
    bg_values: HashMap<ThemeBg, ColorValue>,
    /// The background the theme is designed for: declared, or detected from
    /// its own colours. `None` falls back to the terminal's appearance.
    own_appearance: Option<TerminalTheme>,
    /// Foreground tokens rendered faint (SGR 2) on top of their colour
    /// (the `system` theme's indexed tier).
    dim: HashSet<ThemeColor>,
}

/// Average OKLCH lightness of the concrete colours (palette 0-15 follows the
/// user's terminal palette, so it says nothing about the theme).
fn average_lightness<'a>(values: impl Iterator<Item = &'a ColorValue>) -> Option<f64> {
    let lightness: Vec<f64> = values
        .filter_map(|value| match value {
            ColorValue::Hex(hex) => hex_to_rgb(hex).ok(),
            ColorValue::Index(index) if *index >= 16 => Some(color::indexed_to_rgb(*index)),
            _ => None,
        })
        .map(|rgb| color::rgb_to_oklch(rgb).l)
        .collect();
    (!lightness.is_empty()).then(|| lightness.iter().sum::<f64>() / lightness.len() as f64)
}

/// Upstream `detectAppearance`: the background a theme is designed for, from
/// the lightness of its own colours.
fn detect_appearance(
    fg: &HashMap<ThemeColor, ColorValue>,
    bg: &HashMap<ThemeBg, ColorValue>,
) -> Option<TerminalTheme> {
    let fg = average_lightness(fg.values());
    let bg = average_lightness(bg.values());
    let dark = match (fg, bg) {
        (Some(fg), Some(bg)) => bg < fg,
        (None, Some(bg)) => bg < 0.5,
        (Some(fg), None) => fg > 0.5,
        (None, None) => return None,
    };
    Some(if dark {
        TerminalTheme::Dark
    } else {
        TerminalTheme::Light
    })
}

impl Theme {
    /// Build a theme from already-resolved slot maps.
    ///
    /// Optional slots are filled from their fallbacks exactly like the
    /// upstream constructor, and every missing required slot is an error
    /// rather than a silently uncoloured string.
    pub fn new(
        fg_values: HashMap<ThemeColor, ColorValue>,
        bg_values: HashMap<ThemeBg, ColorValue>,
        mode: ColorMode,
        name: Option<String>,
        source_path: Option<PathBuf>,
    ) -> Result<Self, ThemeError> {
        let label = name.clone().unwrap_or_else(|| "<in-memory>".to_string());
        let mut fg = HashMap::new();
        let mut resolved_fg = HashMap::new();
        for slot in ThemeColor::ALL {
            let value = fg_values
                .get(&slot)
                .or_else(|| slot.fallback().and_then(|slot| fg_values.get(&slot)))
                .ok_or_else(|| ThemeError::MissingColorToken {
                    label: label.clone(),
                    token: slot.key().to_string(),
                })?;
            fg.insert(slot, fg_ansi(value, mode)?);
            resolved_fg.insert(slot, value.clone());
        }
        let mut bg = HashMap::new();
        let mut resolved_bg = HashMap::new();
        for slot in ThemeBg::ALL {
            let value = bg_values
                .get(&slot)
                .or_else(|| slot.fallback().and_then(|slot| bg_values.get(&slot)))
                .ok_or_else(|| ThemeError::MissingColorToken {
                    label: label.clone(),
                    token: slot.key().to_string(),
                })?;
            bg.insert(slot, bg_ansi(value, mode)?);
            resolved_bg.insert(slot, value.clone());
        }
        let own_appearance = detect_appearance(&resolved_fg, &resolved_bg);
        Ok(Self {
            name,
            source_path,
            mode,
            fg,
            bg,
            fg_values: resolved_fg,
            bg_values: resolved_bg,
            own_appearance,
            dim: HashSet::new(),
        })
    }

    /// Declare the background the theme is designed for (upstream
    /// `options.appearance`). `None` keeps the detected appearance.
    pub fn with_appearance(mut self, appearance: Option<TerminalTheme>) -> Self {
        if appearance.is_some() {
            self.own_appearance = appearance;
        }
        self
    }

    /// Render `tokens` faint (SGR 2) on top of their colour (upstream
    /// `options.dim`).
    pub fn with_dim(mut self, tokens: impl IntoIterator<Item = ThemeColor>) -> Self {
        self.dim = tokens.into_iter().collect();
        if !self.is_plain() {
            for slot in &self.dim {
                if let Some(prefix) = self.fg.get_mut(slot) {
                    prefix.push_str("\x1b[2m");
                }
            }
        }
        self
    }

    /// Whether a foreground token renders faint.
    pub fn is_dim(&self, color: ThemeColor) -> bool {
        self.dim.contains(&color)
    }

    /// The background the theme is designed for: declared in the theme JSON,
    /// detected from its colours, or the terminal's appearance (upstream
    /// `Theme.appearance`).
    pub fn appearance(&self) -> TerminalTheme {
        self.own_appearance.unwrap_or_else(system::terminal_theme)
    }

    /// Build a theme from a validated document (upstream `createTheme`).
    pub fn from_json(json: &ThemeJson, mode: ColorMode) -> Result<Self, ThemeError> {
        json.validate(&json.name)?;
        let resolved = json.resolved_colors()?;
        let mut fg_values = HashMap::new();
        let mut bg_values = HashMap::new();
        for (key, value) in resolved {
            if let Some(slot) = ThemeColor::from_key(&key) {
                fg_values.insert(slot, value);
            } else if let Some(slot) = ThemeBg::from_key(&key) {
                bg_values.insert(slot, value);
            }
            // Unknown extra keys are ignored, matching the (non-strict) schema.
        }
        Ok(
            Self::new(fg_values, bg_values, mode, Some(json.name.clone()), None)?
                .with_appearance(json.appearance),
        )
    }

    /// The theme name, when it came from a document.
    pub fn name(&self) -> Option<&str> {
        self.name.as_deref()
    }

    /// The file the theme was loaded from, when it was not built in.
    pub fn source_path(&self) -> Option<&Path> {
        self.source_path.as_deref()
    }

    /// The colour mode this palette renders for.
    pub fn color_mode(&self) -> ColorMode {
        self.mode
    }

    /// The raw foreground ANSI prefix for a slot.
    pub fn get_fg_ansi(&self, color: ThemeColor) -> &str {
        self.fg
            .get(&color)
            .map(String::as_str)
            .unwrap_or("\x1b[39m")
    }

    /// The raw background ANSI prefix for a slot.
    pub fn get_bg_ansi(&self, color: ThemeBg) -> &str {
        self.bg
            .get(&color)
            .map(String::as_str)
            .unwrap_or("\x1b[49m")
    }

    /// True when this palette emits no escape sequences at all
    /// ([`ColorMode::None`]).
    pub fn is_plain(&self) -> bool {
        matches!(self.mode, ColorMode::None)
    }

    /// The resolved source value for a foreground slot.
    ///
    /// This is the literal the slot was resolved to (after fallbacks and
    /// `vars` expansion), not the ANSI prefix [`Theme::get_fg_ansi`] returns;
    /// the render pipeline uses it to build a backend [`ratatui::style::Color`]
    /// directly. See [`crate::styled`].
    pub fn fg_value(&self, color: ThemeColor) -> Option<&ColorValue> {
        self.fg_values.get(&color)
    }

    /// The resolved source value for a background slot.
    pub fn bg_value(&self, color: ThemeBg) -> Option<&ColorValue> {
        self.bg_values.get(&color)
    }

    /// Wrap `text` in a foreground colour (resetting only the foreground).
    ///
    /// A plain theme ([`ColorMode::None`]) returns `text` unchanged, including
    /// no trailing `\x1b[39m`.
    pub fn fg(&self, color: ThemeColor, text: &str) -> String {
        if self.is_plain() {
            return text.to_string();
        }
        if self.dim.contains(&color) {
            return format!("{}{}\x1b[22;39m", self.get_fg_ansi(color), text);
        }
        format!("{}{}\x1b[39m", self.get_fg_ansi(color), text)
    }

    /// Wrap `text` in a background colour (resetting only the background).
    ///
    /// A plain theme ([`ColorMode::None`]) returns `text` unchanged, including
    /// no trailing `\x1b[49m`.
    pub fn bg(&self, color: ThemeBg, text: &str) -> String {
        if self.is_plain() {
            return text.to_string();
        }
        format!("{}{}\x1b[49m", self.get_bg_ansi(color), text)
    }

    /// Bold `text` (chalk `bold`).
    pub fn bold(&self, text: &str) -> String {
        if self.is_plain() {
            return text.to_string();
        }
        format!("\x1b[1m{text}\x1b[22m")
    }

    /// Italicise `text` (chalk `italic`).
    pub fn italic(&self, text: &str) -> String {
        if self.is_plain() {
            return text.to_string();
        }
        format!("\x1b[3m{text}\x1b[23m")
    }

    /// Underline `text` (chalk `underline`).
    pub fn underline(&self, text: &str) -> String {
        if self.is_plain() {
            return text.to_string();
        }
        format!("\x1b[4m{text}\x1b[24m")
    }

    /// Invert `text` (chalk `inverse`).
    pub fn inverse(&self, text: &str) -> String {
        if self.is_plain() {
            return text.to_string();
        }
        format!("\x1b[7m{text}\x1b[27m")
    }

    /// Strike through `text` (chalk `strikethrough`).
    pub fn strikethrough(&self, text: &str) -> String {
        if self.is_plain() {
            return text.to_string();
        }
        format!("\x1b[9m{text}\x1b[29m")
    }

    /// The border colour for a thinking level (upstream
    /// `getThinkingBorderColor`).
    pub fn thinking_border(&self, level: ThinkingLevel, text: &str) -> String {
        self.fg(thinking_border_color(level), text)
    }

    /// The bash-mode border colour (upstream `getBashModeBorderColor`).
    pub fn bash_mode_border(&self, text: &str) -> String {
        self.fg(ThemeColor::BashMode, text)
    }

    /// True when the theme is designed for a light background (upstream
    /// v1.3.0 `isLightTheme`, which reads `appearance`).
    pub fn is_light(&self) -> bool {
        self.appearance() == TerminalTheme::Light
    }
}

/// The theme slot upstream's `getThinkingBorderColor` maps a level to.
///
/// Shared by the ANSI path ([`Theme::thinking_border`]) and the App's
/// cell-style render path (which styles the prompt label, the Rust prompt's
/// stand-in for the editor border).
pub fn thinking_border_color(level: ThinkingLevel) -> ThemeColor {
    match level {
        ThinkingLevel::Off => ThemeColor::ThinkingOff,
        ThinkingLevel::Minimal => ThemeColor::ThinkingMinimal,
        ThinkingLevel::Low => ThemeColor::ThinkingLow,
        ThinkingLevel::Medium => ThemeColor::ThinkingMedium,
        ThinkingLevel::High => ThemeColor::ThinkingHigh,
        ThinkingLevel::Xhigh => ThemeColor::ThinkingXhigh,
        ThinkingLevel::Max => ThemeColor::ThinkingMax,
    }
}

/// Whether a theme name denotes a light theme (upstream `isLightTheme`).
pub fn is_light_theme(name: Option<&str>) -> bool {
    name == Some("light")
}

// ============================================================================
// Loading
// ============================================================================

/// The built-in theme documents, in upstream `getBuiltinThemes` order.
pub fn builtin_theme_json(name: &str) -> Option<ThemeJson> {
    let (label, content) = match name {
        "dark" => ("dark", BUILTIN_DARK_JSON),
        "light" => ("light", BUILTIN_LIGHT_JSON),
        _ => return None,
    };
    // The embedded documents are covered by tests; a failure here means the
    // assets were edited into an invalid state.
    ThemeJson::parse(label, content).ok()
}

/// The built-in theme names.
pub fn builtin_theme_names() -> Vec<String> {
    vec!["dark".to_string(), "light".to_string()]
}

/// Build a built-in theme (upstream `createTheme(getBuiltinThemes()[name])`).
pub fn builtin_theme(name: &str, mode: ColorMode) -> Result<Theme, ThemeError> {
    let json =
        builtin_theme_json(name).ok_or_else(|| ThemeError::ThemeNotFound(name.to_string()))?;
    Theme::from_json(&json, mode)
}

/// The default custom themes directory: `$PI_CODING_AGENT_DIR/themes`, else
/// `~/.pi/agent/themes` (upstream `getCustomThemesDir`).
pub fn default_custom_themes_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os(ENV_AGENT_DIR) {
        return Some(PathBuf::from(dir).join("themes"));
    }
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))?;
    Some(PathBuf::from(home).join(".pi").join("agent").join("themes"))
}

/// Build the generated `system` theme from the terminal colours recorded so
/// far (upstream `createSystemTheme`). With nothing recorded it is the
/// palette-index tier, which the terminal renders with its own colours.
pub fn system_theme(mode: ColorMode) -> Theme {
    let colors = system::terminal_colors();
    let generated = system::generate_system_theme_colors(&SystemThemeInput {
        foreground: colors.foreground,
        background: colors.background,
        palette: colors.palette,
        saturation: None,
        appearance_hint: Some(system::terminal_theme()),
    });
    let (fg, bg) = system::system_theme_slot_values(&generated);
    Theme::new(fg, bg, mode, Some(SYSTEM_THEME_NAME.to_string()), None)
        .expect("the generated system theme covers every required token")
        .with_appearance(generated.appearance)
        .with_dim(generated.dim.iter().copied())
}

/// Extra theme sources beyond the built-ins (upstream `setRegisteredThemes`
/// plus `getCustomThemesDir`): the custom themes directory and the files /
/// directories named by the `themes` setting, `--theme <path>` and
/// extension `themePaths`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ThemeSearchPaths {
    /// `~/.pi/agent/themes` (searched as `<dir>/<name>.json`).
    pub custom_dir: Option<PathBuf>,
    /// Theme files, or directories whose `*.json` files are themes. Matched
    /// by the document's `name`.
    pub paths: Vec<PathBuf>,
}

static THEME_SEARCH: std::sync::RwLock<Option<ThemeSearchPaths>> = std::sync::RwLock::new(None);

/// Install the process-wide theme sources [`resolve_theme`] searches.
pub fn set_theme_search_paths(search: ThemeSearchPaths) {
    *THEME_SEARCH
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(search);
}

/// Add theme files / directories to the process-wide sources (extension
/// `themePaths`, `--theme <path>`). Duplicates are ignored.
pub fn add_theme_paths(paths: impl IntoIterator<Item = PathBuf>) {
    let mut guard = THEME_SEARCH
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let search = guard.get_or_insert_with(|| ThemeSearchPaths {
        custom_dir: default_custom_themes_dir(),
        paths: Vec::new(),
    });
    for path in paths {
        if !search.paths.contains(&path) {
            search.paths.push(path);
        }
    }
}

/// The process-wide theme sources; defaults to the custom themes directory
/// only.
pub fn theme_search_paths() -> ThemeSearchPaths {
    THEME_SEARCH
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
        .unwrap_or_else(|| ThemeSearchPaths {
            custom_dir: default_custom_themes_dir(),
            paths: Vec::new(),
        })
}

/// Every theme file the registered paths name: files as-is, directories
/// expanded to their `*.json` entries (sorted, for a stable first match).
fn registered_theme_files(paths: &[PathBuf]) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for path in paths {
        if path.is_dir() {
            let mut entries: Vec<PathBuf> = std::fs::read_dir(path)
                .map(|entries| {
                    entries
                        .flatten()
                        .map(|entry| entry.path())
                        .filter(|path| {
                            path.extension().and_then(|ext| ext.to_str()) == Some("json")
                        })
                        .collect()
                })
                .unwrap_or_default();
            entries.sort();
            files.extend(entries);
        } else if path.is_file() {
            files.push(path.clone());
        }
    }
    files
}

fn parse_theme_file(path: &Path) -> Option<ThemeJson> {
    let content = std::fs::read_to_string(path).ok()?;
    ThemeJson::parse(&path.display().to_string(), &content).ok()
}

/// Load a theme by name: `system`, built-ins, then `<custom_dir>/<name>.json`
/// (upstream `loadTheme` / `loadThemeJson`). The `system` name is reserved
/// and wins over a custom theme of the same name.
pub fn load_theme(
    name: &str,
    mode: ColorMode,
    custom_dir: Option<&Path>,
) -> Result<Theme, ThemeError> {
    if name == SYSTEM_THEME_NAME {
        return Ok(system_theme(mode));
    }
    if let Some(json) = builtin_theme_json(name) {
        return Theme::from_json(&json, mode);
    }
    let dir = custom_dir.ok_or_else(|| ThemeError::ThemeNotFound(name.to_string()))?;
    let path = dir.join(format!("{name}.json"));
    if !path.is_file() {
        return Err(ThemeError::ThemeNotFound(name.to_string()));
    }
    load_theme_from_path(&path, mode)
}

/// Load a theme by name across every source: `system`, built-ins, the
/// registered theme paths (matched by document name), then the custom
/// themes directory.
pub fn resolve_theme(name: &str, mode: ColorMode) -> Result<Theme, ThemeError> {
    let search = theme_search_paths();
    resolve_theme_in(name, mode, &search)
}

/// [`resolve_theme`] against explicit sources.
pub fn resolve_theme_in(
    name: &str,
    mode: ColorMode,
    search: &ThemeSearchPaths,
) -> Result<Theme, ThemeError> {
    if name.contains('/') {
        return Err(ThemeError::InvalidThemeName {
            name: name.to_string(),
        });
    }
    if name == SYSTEM_THEME_NAME || builtin_theme_json(name).is_some() {
        return load_theme(name, mode, None);
    }
    for file in registered_theme_files(&search.paths) {
        if parse_theme_file(&file).is_some_and(|json| json.name == name) {
            return load_theme_from_path(&file, mode);
        }
    }
    load_theme(name, mode, search.custom_dir.as_deref())
}

/// Load a theme document from disk (upstream `loadThemeFromPath`).
pub fn load_theme_from_path(path: &Path, mode: ColorMode) -> Result<Theme, ThemeError> {
    let content = std::fs::read_to_string(path).map_err(|error| ThemeError::Io {
        path: path.display().to_string(),
        message: error.to_string(),
    })?;
    let label = path.display().to_string();
    let json = ThemeJson::parse(&label, &content)?;
    let mut theme = Theme::from_json(&json, mode)?;
    theme.source_path = Some(path.to_path_buf());
    Ok(theme)
}

/// Theme names available from the built-ins plus the custom themes directory
/// (upstream `getAvailableThemesWithPaths`): `system` first, the rest sorted.
/// Unparseable custom files are skipped, as upstream does.
pub fn available_themes(custom_dir: Option<&Path>) -> Vec<String> {
    available_themes_in(&ThemeSearchPaths {
        custom_dir: custom_dir.map(Path::to_path_buf),
        paths: Vec::new(),
    })
}

/// [`available_themes`] across every source in `search`.
pub fn available_themes_in(search: &ThemeSearchPaths) -> Vec<String> {
    let mut names: Vec<String> = builtin_theme_names();
    let mut files = registered_theme_files(&search.paths);
    if let Some(dir) = search.custom_dir.as_deref() {
        files.extend(registered_theme_files(&[dir.to_path_buf()]));
    }
    for file in files {
        if let Some(json) = parse_theme_file(&file) {
            names.push(json.name);
        }
    }
    names.retain(|name| name != SYSTEM_THEME_NAME);
    names.sort();
    names.dedup();
    names.insert(0, SYSTEM_THEME_NAME.to_string());
    names
}

/// Load a theme by name, returning `None` instead of an error
/// (upstream `getThemeByName`).
pub fn get_theme_by_name(name: &str, mode: ColorMode, custom_dir: Option<&Path>) -> Option<Theme> {
    load_theme(name, mode, custom_dir).ok()
}

// ============================================================================
// Terminal theme resolution
// ============================================================================

/// The dark/light axis a theme setting resolves against.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TerminalTheme {
    /// Dark terminal background.
    Dark,
    /// Light terminal background.
    Light,
}

impl TerminalTheme {
    /// The theme name for this axis.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Dark => "dark",
            Self::Light => "light",
        }
    }
}

/// Where a [`TerminalThemeDetection`] came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalThemeSource {
    /// An OSC 11 query answered with the real background colour.
    TerminalBackground,
    /// The `COLORFGBG` environment hint.
    ColorFgbg,
    /// Neither was available; dark is assumed.
    Fallback,
}

impl TerminalThemeSource {
    /// The upstream string form.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::TerminalBackground => "terminal background",
            Self::ColorFgbg => "COLORFGBG",
            Self::Fallback => "fallback",
        }
    }
}

/// How much the detection should be trusted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalThemeConfidence {
    /// The background colour was read directly.
    High,
    /// A heuristic was used.
    Low,
}

impl TerminalThemeConfidence {
    /// The upstream string form.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::High => "high",
            Self::Low => "low",
        }
    }
}

/// The result of a terminal background probe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalThemeDetection {
    /// Detected axis.
    pub theme: TerminalTheme,
    /// How it was detected.
    pub source: TerminalThemeSource,
    /// Human-readable detail, matching the upstream strings.
    pub detail: String,
    /// Confidence in the result.
    pub confidence: TerminalThemeConfidence,
}

/// Parse a `light/dark` auto-theme setting (upstream `parseAutoThemeSetting`).
pub fn parse_auto_theme_setting(setting: Option<&str>) -> Option<(String, String)> {
    let setting = setting?;
    let slash = setting.find('/')?;
    if setting[slash + 1..].contains('/') {
        return None;
    }
    let light = setting[..slash].trim();
    let dark = setting[slash + 1..].trim();
    if light.is_empty() || dark.is_empty() {
        return None;
    }
    Some((light.to_string(), dark.to_string()))
}

/// Resolve a theme setting against the detected terminal axis
/// (upstream `resolveThemeSetting`).
pub fn resolve_theme_setting(setting: Option<&str>, terminal: TerminalTheme) -> Option<String> {
    if let Some((light, dark)) = parse_auto_theme_setting(setting) {
        return Some(if terminal == TerminalTheme::Light {
            light
        } else {
            dark
        });
    }
    match setting {
        Some(setting) if setting.contains('/') => None,
        Some(setting) => Some(setting.to_string()),
        None => None,
    }
}

/// The background palette index encoded in `COLORFGBG`, scanning from the end
/// (upstream `getColorFgBgBackgroundIndex`).
pub fn color_fgbg_background_index(colorfgbg: &str) -> Option<u8> {
    for part in colorfgbg.split(';').rev() {
        if let Some(value) = parse_leading_i64(part) {
            if (0..=255).contains(&value) {
                return Some(value as u8);
            }
        }
    }
    None
}

/// Parse a leading base-10 integer, as JS `parseInt` does (`"15abc"` → 15).
fn parse_leading_i64(text: &str) -> Option<i64> {
    let trimmed = text.trim_start();
    let mut chars = trimmed.char_indices().peekable();
    let mut end = 0;
    if let Some((_, sign)) = chars.peek() {
        if *sign == '+' || *sign == '-' {
            chars.next();
            end = 1;
        }
    }
    let mut saw_digit = false;
    for (index, ch) in chars {
        if ch.is_ascii_digit() {
            saw_digit = true;
            end = index + 1;
        } else {
            break;
        }
    }
    if !saw_digit {
        return None;
    }
    trimmed.get(..end)?.parse::<i64>().ok()
}

/// Relative luminance of an sRGB colour (upstream `getRgbColorLuminance`).
pub fn rgb_luminance(rgb: (u8, u8, u8)) -> f64 {
    let to_linear = |channel: u8| {
        let value = channel as f64 / 255.0;
        if value <= 0.03928 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * to_linear(rgb.0) + 0.7152 * to_linear(rgb.1) + 0.0722 * to_linear(rgb.2)
}

/// Pick dark/light from a background colour (upstream `getThemeForRgbColor`).
pub fn theme_for_rgb(rgb: (u8, u8, u8)) -> TerminalTheme {
    if rgb_luminance(rgb) >= 0.5 {
        TerminalTheme::Light
    } else {
        TerminalTheme::Dark
    }
}

/// Luminance of a 256-colour index (upstream `getAnsiColorLuminance`).
pub fn ansi_color_luminance(index: u8) -> f64 {
    let hex = ansi256_to_hex(index);
    hex_to_rgb(&hex)
        .map(rgb_luminance)
        .unwrap_or_else(|_| rgb_luminance((0, 0, 0)))
}

/// Detect the terminal axis from a `COLORFGBG` value (upstream
/// `detectTerminalBackgroundFromEnv`, without the OSC 11 query).
pub fn detect_terminal_background_from_env(colorfgbg: Option<&str>) -> TerminalThemeDetection {
    if let Some(index) = colorfgbg.and_then(color_fgbg_background_index) {
        return TerminalThemeDetection {
            theme: if ansi_color_luminance(index) >= 0.5 {
                TerminalTheme::Light
            } else {
                TerminalTheme::Dark
            },
            source: TerminalThemeSource::ColorFgbg,
            detail: format!("background color index {index}"),
            confidence: TerminalThemeConfidence::High,
        };
    }
    TerminalThemeDetection {
        theme: TerminalTheme::Dark,
        source: TerminalThemeSource::Fallback,
        detail: "no terminal background hint found".to_string(),
        confidence: TerminalThemeConfidence::Low,
    }
}

/// The theme name used when none is configured (upstream `getDefaultTheme`).
pub fn default_theme_name(colorfgbg: Option<&str>) -> String {
    detect_terminal_background_from_env(colorfgbg)
        .theme
        .as_str()
        .to_string()
}

// ============================================================================
// Controller
// ============================================================================

use std::time::Duration;

use crate::utils::theme_watcher::ThemeWatcher;

/// Holds the active theme and reproduces upstream `initTheme` / `setTheme`
/// fallback semantics (an invalid theme never leaves the caller without a
/// palette).
#[derive(Debug)]
pub struct ThemeController {
    current_name: Option<String>,
    theme: Theme,
    mode: ColorMode,
    custom_dir: Option<PathBuf>,
    /// Optional mtime poller. `Some` only when hot-reload was explicitly
    /// requested AND the current theme is loaded from a user-editable file
    /// (so built-ins stay read-only and cannot accidentally trigger reload
    /// work). Built and replaced by [`Self::enable_hot_reload`].
    watcher: Option<ThemeWatcher>,
}

/// Manual `Clone` so we can drop the watcher on the clone path — the
/// watcher holds no thread handle, so orphaning one is harmless, but the
/// two instances would otherwise race on the same mtime cache. Keeping
/// hot-reload opt-in means the typical caller never sees the difference.
impl Clone for ThemeController {
    fn clone(&self) -> Self {
        Self {
            current_name: self.current_name.clone(),
            theme: self.theme.clone(),
            mode: self.mode,
            custom_dir: self.custom_dir.clone(),
            watcher: None,
        }
    }
}

impl ThemeController {
    /// Create a controller, loading `theme_name` or the `system` default.
    /// Invalid or missing themes fall back to `system`.
    pub fn init(
        theme_name: Option<&str>,
        mode: ColorMode,
        custom_dir: Option<PathBuf>,
    ) -> ThemeController {
        // v1.3.0: without a setting pi uses the generated `system` theme.
        let resolved = theme_name
            .map(str::to_string)
            .unwrap_or_else(|| SYSTEM_THEME_NAME.to_string());
        let mut controller = ThemeController {
            current_name: Some(resolved.clone()),
            theme: system_theme(mode),
            mode,
            custom_dir,
            watcher: None,
        };
        let _ = controller.set_theme(&resolved);
        controller
    }

    /// Switch themes, mirroring upstream `setTheme`: on failure the controller
    /// drops to `system` and returns the original error.
    pub fn set_theme(&mut self, name: &str) -> Result<(), ThemeError> {
        match load_theme(name, self.mode, self.custom_dir.as_deref()) {
            Ok(theme) => {
                self.theme = theme;
                self.current_name = Some(name.to_string());
                Ok(())
            }
            Err(error) => {
                // Upstream v1.3.0 falls back to the system theme.
                self.theme = system_theme(self.mode);
                self.current_name = Some(SYSTEM_THEME_NAME.to_string());
                Err(error)
            }
        }
    }

    /// Install an already-built theme (upstream `setThemeInstance`).
    pub fn set_theme_instance(&mut self, theme: Theme) {
        self.theme = theme;
        self.current_name = None;
    }

    /// The active theme.
    pub fn theme(&self) -> &Theme {
        &self.theme
    }

    /// The active theme name (`None` for in-memory instances).
    pub fn current_name(&self) -> Option<&str> {
        self.current_name.as_deref()
    }

    /// Start watching the active theme's file for edits.
    ///
    /// No-op unless both (a) the active theme was loaded from a
    /// user-editable file on disk (i.e. `Theme::source_path` is set —
    /// built-ins do not qualify) and (b) `custom_dir` was configured at
    /// [`Self::init`]. The watcher polls mtime every 500 ms; a hit is
    /// surfaced by [`Self::poll_theme_change`] on the next call.
    ///
    /// Hot-reload is **opt-in**: callers wire it through `AppConfig`
    /// (default `false`) so the idle CPU stays at zero in the default
    /// configuration. Calling this method twice keeps the existing
    /// watcher's mtime cache when the path is unchanged, so a
    /// re-install that just swaps themes (e.g. `App::set_theme` calling
    /// `enable_hot_reload` after every successful reload) does not
    /// treat the freshly-written file as an unsaved edit.
    pub fn enable_hot_reload(&mut self) {
        let Some(source_path) = self.theme.source_path().map(Path::to_path_buf) else {
            // Built-in themes are read-only; nothing to watch.
            return;
        };
        if let Some(existing) = self.watcher.as_ref() {
            if existing.path() == source_path.as_path() {
                // Same file — keep the cached mtime so the next
                // poll() sees the post-edit state we just wrote
                // and reports no change.
                return;
            }
        }
        self.watcher = Some(ThemeWatcher::new(source_path, Duration::from_millis(500)));
    }

    /// Drop the active watcher. After this call `poll_theme_change`
    /// returns `None` until [`Self::enable_hot_reload`] is invoked
    /// again.
    pub fn disable_hot_reload(&mut self) {
        self.watcher = None;
    }

    /// Whether a watcher is currently armed.
    pub fn hot_reload_enabled(&self) -> bool {
        self.watcher.is_some()
    }

    /// Check whether the watched theme file has been edited since the
    /// last call. Returns `None` when no change is observed; otherwise
    /// returns the freshly-loaded `Theme` (or the parse error) so the
    /// caller can swap it in and trigger a redraw.
    ///
    /// The controller's internal `theme` is **not** mutated here — the
    /// caller decides whether to apply the new theme (`App::set_theme`
    /// or `set_theme_instance`) or surface the error. That two-step
    /// pattern lets `App` keep the previous palette visible while it
    /// shows a reload-failed warning in the footer.
    pub fn poll_theme_change(&mut self) -> Option<Result<Theme, ThemeError>> {
        let watcher = self.watcher.as_mut()?;
        watcher.poll()?;
        let path = watcher.path().to_path_buf();
        Some(load_theme_from_path(&path, self.mode))
    }

    /// The currently-watched theme path, if any. Exposed so tests (and
    /// future status banners) can show the file the user is editing.
    pub fn watched_path(&self) -> Option<&Path> {
        self.watcher.as_ref().map(ThemeWatcher::path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn light_fixture() -> Theme {
        builtin_theme("light", ColorMode::TrueColor).expect("light theme loads")
    }

    #[test]
    fn builtin_themes_parse_and_validate() {
        for name in builtin_theme_names() {
            let json = builtin_theme_json(&name).expect("built-in json");
            assert_eq!(json.name, name);
            json.validate(&name).expect("built-in theme validates");
        }
    }

    #[test]
    fn optional_slots_fall_back_to_their_source_token() {
        // The built-ins define every optional token, so remove them to exercise
        // the upstream `withThemeColorFallbacks` path.
        let mut json = builtin_theme_json("dark").unwrap();
        for key in [
            "scrollbarTrack",
            "scrollbarThumb",
            "searchMatchText",
            "thinkingMax",
            "searchMatchBg",
        ] {
            assert!(json.colors.remove(key).is_some(), "{key} was present");
        }
        json.validate("dark-without-optional").unwrap();
        let theme = Theme::from_json(&json, ColorMode::TrueColor).unwrap();
        assert_eq!(
            theme.get_fg_ansi(ThemeColor::ScrollbarTrack),
            theme.get_fg_ansi(ThemeColor::Muted)
        );
        assert_eq!(
            theme.get_fg_ansi(ThemeColor::ScrollbarThumb),
            theme.get_fg_ansi(ThemeColor::Text)
        );
        assert_eq!(
            theme.get_fg_ansi(ThemeColor::ThinkingMax),
            theme.get_fg_ansi(ThemeColor::ThinkingXhigh)
        );
        assert_eq!(
            theme.get_fg_ansi(ThemeColor::SearchMatchText),
            theme.get_fg_ansi(ThemeColor::Text)
        );
        assert_eq!(
            theme.get_bg_ansi(ThemeBg::SearchMatchBg),
            theme.get_bg_ansi(ThemeBg::SelectedBg)
        );

        // A token that is present is never overwritten by its fallback.
        let builtin = builtin_theme("dark", ColorMode::TrueColor).unwrap();
        assert_ne!(
            builtin.get_fg_ansi(ThemeColor::ThinkingMax),
            builtin.get_fg_ansi(ThemeColor::ThinkingXhigh)
        );
    }

    #[test]
    fn hex_quantises_to_the_same_256_index_as_upstream() {
        // Values cross-checked against the upstream TypeScript implementation.
        assert_eq!(hex_to_256("#000000").unwrap(), 16);
        assert_eq!(hex_to_256("#ffffff").unwrap(), 231);
        assert_eq!(hex_to_256("#ff0000").unwrap(), 196);
        assert_eq!(hex_to_256("#808080").unwrap(), 244);
        // 212 is nearer the 215 cube step than the 208 gray step, so the cube
        // wins even though the colour is neutral.
        assert_eq!(hex_to_256("#d4d4d4").unwrap(), 188);
        // Real hex tokens (historic dark `accent`, light `accent`, dark `darkGray`).
        assert_eq!(hex_to_256("#8abeb7").unwrap(), 109);
        assert_eq!(hex_to_256("#5a8080").unwrap(), 66);
        assert_eq!(hex_to_256("#505050").unwrap(), 239);
    }

    #[test]
    fn var_references_resolve_through_chains() {
        let vars: BTreeMap<String, ColorValue> = BTreeMap::from([
            ("a".to_string(), ColorValue::Var("b".to_string())),
            ("b".to_string(), ColorValue::Hex("#123456".to_string())),
        ]);
        assert_eq!(
            resolve_var_refs(&ColorValue::Var("a".to_string()), &vars).unwrap(),
            ColorValue::Hex("#123456".to_string())
        );
    }

    #[test]
    fn unknown_and_circular_var_references_are_reported() {
        let missing = BTreeMap::new();
        assert_eq!(
            resolve_var_refs(&ColorValue::Var("nope".to_string()), &missing),
            Err(ThemeError::VariableNotFound("nope".to_string()))
        );
        let circular = BTreeMap::from([
            ("a".to_string(), ColorValue::Var("b".to_string())),
            ("b".to_string(), ColorValue::Var("a".to_string())),
        ]);
        assert!(matches!(
            resolve_var_refs(&ColorValue::Var("a".to_string()), &circular),
            Err(ThemeError::CircularVariableReference(_))
        ));
    }

    #[test]
    fn validation_reports_every_missing_token() {
        let document = ThemeJson {
            schema: None,
            name: "partial".to_string(),
            appearance: None,
            vars: BTreeMap::new(),
            colors: BTreeMap::from([("text".to_string(), ColorValue::Hex("#000000".to_string()))]),
            export: None,
        };
        let error = document.validate("partial").unwrap_err();
        match error {
            ThemeError::MissingRequiredColors { missing, .. } => {
                assert_eq!(missing.len(), 50);
                assert!(!missing.contains(&"text".to_string()));
                assert!(missing.contains(&"accent".to_string()));
                assert!(missing.contains(&"selectedBg".to_string()));
                // Optional tokens are never reported.
                assert!(!missing.contains(&"scrollbarTrack".to_string()));
                assert!(!missing.contains(&"searchMatchBg".to_string()));
            }
            other => panic!("unexpected error: {other}"),
        }
    }

    #[test]
    fn theme_names_may_not_contain_a_slash() {
        let mut json = builtin_theme_json("dark").unwrap();
        json.name = "light/dark".to_string();
        assert_eq!(
            json.validate("light/dark"),
            Err(ThemeError::InvalidThemeName {
                name: "light/dark".to_string()
            })
        );
    }

    #[test]
    fn fg_and_bg_reset_only_their_own_attribute() {
        let theme = light_fixture();
        let accent = theme.get_fg_ansi(ThemeColor::Accent);
        assert_eq!(
            theme.fg(ThemeColor::Accent, "hi"),
            format!("{accent}hi\x1b[39m")
        );
        let selected = theme.get_bg_ansi(ThemeBg::SelectedBg);
        assert_eq!(
            theme.bg(ThemeBg::SelectedBg, "hi"),
            format!("{selected}hi\x1b[49m")
        );
    }

    #[test]
    fn ansi256_mode_quantises_every_hex_token() {
        let truecolor = builtin_theme("dark", ColorMode::TrueColor).unwrap();
        let quantised = builtin_theme("dark", ColorMode::Ansi256).unwrap();
        assert!(truecolor
            .get_fg_ansi(ThemeColor::Accent)
            .starts_with("\x1b[38;2;"));
        assert!(quantised
            .get_fg_ansi(ThemeColor::Accent)
            .starts_with("\x1b[38;5;"));
        assert_eq!(
            quantised.get_fg_ansi(ThemeColor::Accent),
            format!("\x1b[38;5;{}m", hex_to_256("#a798d7").unwrap())
        );
    }

    #[test]
    fn thinking_and_bash_borders_use_their_slots() {
        let theme = light_fixture();
        assert_eq!(
            theme.thinking_border(ThinkingLevel::Medium, "x"),
            theme.fg(ThemeColor::ThinkingMedium, "x")
        );
        assert_eq!(
            theme.thinking_border(ThinkingLevel::Max, "x"),
            theme.fg(ThemeColor::ThinkingMax, "x")
        );
        assert_eq!(
            theme.bash_mode_border("x"),
            theme.fg(ThemeColor::BashMode, "x")
        );
    }

    #[test]
    fn auto_theme_setting_requires_exactly_one_slash() {
        assert_eq!(
            parse_auto_theme_setting(Some("light/dark")),
            Some(("light".to_string(), "dark".to_string()))
        );
        assert_eq!(
            parse_auto_theme_setting(Some("my-light / my-dark")),
            Some(("my-light".to_string(), "my-dark".to_string()))
        );
        assert_eq!(parse_auto_theme_setting(Some("dark")), None);
        assert_eq!(parse_auto_theme_setting(Some("a/b/c")), None);
        assert_eq!(parse_auto_theme_setting(Some("/dark")), None);
        assert_eq!(parse_auto_theme_setting(None), None);

        assert_eq!(
            resolve_theme_setting(Some("light/dark"), TerminalTheme::Light),
            Some("light".to_string())
        );
        assert_eq!(
            resolve_theme_setting(Some("light/dark"), TerminalTheme::Dark),
            Some("dark".to_string())
        );
        assert_eq!(
            resolve_theme_setting(Some("solarized"), TerminalTheme::Dark),
            Some("solarized".to_string())
        );
        assert_eq!(
            resolve_theme_setting(Some("a/b/c"), TerminalTheme::Dark),
            None
        );
    }

    #[test]
    fn colorfgbg_detection_matches_upstream_heuristics() {
        // COLORFGBG is `fg;bg`, and upstream scans from the end.
        let light = detect_terminal_background_from_env(Some("0;15"));
        assert_eq!(light.theme, TerminalTheme::Light);
        assert_eq!(light.source, TerminalThemeSource::ColorFgbg);
        assert_eq!(light.detail, "background color index 15");
        assert_eq!(light.confidence, TerminalThemeConfidence::High);

        let dark = detect_terminal_background_from_env(Some("15;0"));
        assert_eq!(dark.theme, TerminalTheme::Dark);
        assert_eq!(dark.detail, "background color index 0");

        let fallback = detect_terminal_background_from_env(None);
        assert_eq!(fallback.theme, TerminalTheme::Dark);
        assert_eq!(fallback.source, TerminalThemeSource::Fallback);
        assert_eq!(fallback.confidence, TerminalThemeConfidence::Low);

        assert_eq!(color_fgbg_background_index("garbage"), None);
        assert_eq!(color_fgbg_background_index(""), None);
        assert_eq!(color_fgbg_background_index("300;7"), Some(7));
        // `parseInt` keeps the leading digits, and the scan skips bad parts.
        assert_eq!(color_fgbg_background_index("oops;12abc"), Some(12));
        assert_eq!(ansi256_to_hex(0), "#000000");
        assert_eq!(ansi256_to_hex(16), "#000000");
        assert_eq!(ansi256_to_hex(231), "#ffffff");
        assert_eq!(ansi256_to_hex(232), "#080808");
        assert_eq!(ansi256_to_hex(255), "#eeeeee");
        assert_eq!(theme_for_rgb((255, 255, 255)), TerminalTheme::Light);
        assert_eq!(theme_for_rgb((0, 0, 0)), TerminalTheme::Dark);
    }

    #[test]
    fn controller_falls_back_to_system_on_invalid_theme() {
        let mut controller = ThemeController::init(Some("dark"), ColorMode::TrueColor, None);
        assert_eq!(controller.current_name(), Some("dark"));
        let error = controller.set_theme("does-not-exist").unwrap_err();
        assert_eq!(
            error,
            ThemeError::ThemeNotFound("does-not-exist".to_string())
        );
        assert_eq!(controller.current_name(), Some("system"));
    }

    #[test]
    fn css_colors_resolve_numbers_and_defaults() {
        let css = builtin_theme_json("light").unwrap().css_colors().unwrap();
        assert_eq!(css.get("accent").map(String::as_str), Some("#7459b4"));
        assert_eq!(css.get("selectedBg").map(String::as_str), Some("#dfe7ec"));
    }

    #[test]
    fn auto_resolves_to_true_color_when_supported() {
        assert_eq!(ColorMode::Auto.resolve(true), ColorMode::TrueColor);
        assert_eq!(ColorMode::Auto.resolve(false), ColorMode::Ansi256);
    }

    #[test]
    fn resolve_passes_through_concrete_modes() {
        assert_eq!(ColorMode::TrueColor.resolve(false), ColorMode::TrueColor);
        assert_eq!(ColorMode::Ansi256.resolve(true), ColorMode::Ansi256);
        assert_eq!(ColorMode::None.resolve(true), ColorMode::None);
    }

    #[test]
    fn emits_ansi_only_for_non_none_modes() {
        assert!(ColorMode::Auto.emits_ansi());
        assert!(ColorMode::TrueColor.emits_ansi());
        assert!(ColorMode::Ansi256.emits_ansi());
        assert!(!ColorMode::None.emits_ansi());
    }
}
