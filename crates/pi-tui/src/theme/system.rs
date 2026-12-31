//! The `system` theme: pi's colours derived from the terminal's own theme.
//!
//! Port of `packages/coding-agent/src/modes/interactive/theme/system-theme.ts`
//! (v1.3.0) plus the terminal-colour state `theme.ts` keeps
//! (`setTerminalColors`, `setTerminalColorScheme`, `getTerminalTheme`).
//!
//! Every token belongs to a colour family (its hue) and has contrast rules: it
//! must reach a contrast level on the background and on the panels it is
//! drawn on. Depending on what the terminal reported, the theme is generated
//! in one of three tiers:
//!
//! * background and palette: hues from the palette, lightness from the
//!   background;
//! * background only: the families' own hues, lightness from the background;
//! * nothing: ANSI palette indices and the terminal default colours, which
//!   the terminal renders with its own theme (neutral tokens are faint).

use std::collections::HashMap;
use std::sync::RwLock;

use super::color::{
    okhsl_to_rgb, oklab_to_okhsl_lightness, oklch_to_rgb, rgb_to_hex, rgb_to_okhsl, rgb_to_oklch,
    Okhsl, Oklch, Rgb,
};
use super::{ColorValue, TerminalTheme, ThemeBg, ThemeColor};

/// The reserved name of the generated theme.
pub const SYSTEM_THEME_NAME: &str = "system";

// ============================================================================
// Terminal colour state
// ============================================================================

/// What the terminal reported about its own colours (upstream
/// `TerminalColors`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TerminalColors {
    /// Default foreground (OSC 10).
    pub foreground: Option<Rgb>,
    /// Default background (OSC 11).
    pub background: Option<Rgb>,
    /// ANSI colours 0-15 (OSC 4), only when all sixteen answered.
    pub palette: Option<Vec<Rgb>>,
}

impl TerminalColors {
    /// True when the terminal reported nothing.
    pub fn is_empty(&self) -> bool {
        self.foreground.is_none() && self.background.is_none() && self.palette.is_none()
    }
}

#[derive(Debug, Default)]
struct TerminalState {
    colors: TerminalColors,
    scheme: Option<TerminalTheme>,
}

static TERMINAL_STATE: RwLock<TerminalState> = RwLock::new(TerminalState {
    colors: TerminalColors {
        foreground: None,
        background: None,
        palette: None,
    },
    scheme: None,
});

/// Record the terminal's reported colours (upstream `setTerminalColors`).
/// Missing fields keep their previous value, the way the TS controller merges
/// a late or partial reply.
pub fn set_terminal_colors(colors: TerminalColors) {
    let mut state = TERMINAL_STATE
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let previous = std::mem::take(&mut state.colors);
    state.colors = TerminalColors {
        foreground: colors.foreground.or(previous.foreground),
        background: colors.background.or(previous.background),
        palette: colors.palette.or(previous.palette),
    };
}

/// The terminal colours recorded so far.
pub fn terminal_colors() -> TerminalColors {
    TERMINAL_STATE
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .colors
        .clone()
}

/// Record the terminal's light/dark report (upstream
/// `setTerminalColorScheme`).
pub fn set_terminal_color_scheme(scheme: Option<TerminalTheme>) {
    TERMINAL_STATE
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .scheme = scheme;
}

/// Dark or light from `COLORFGBG` (upstream v1.3.0 `detectColorFgBgTheme`):
/// the last field must be an index 0-15; 0-6 and 8 are dark, 7 and 9-15 light.
pub fn detect_color_fgbg_theme(colorfgbg: Option<&str>) -> Option<TerminalTheme> {
    let bg = colorfgbg?.split(';').next_back()?.trim();
    if bg.is_empty() || bg.len() > 2 || !bg.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let index: u8 = bg.parse().ok()?;
    if index > 15 {
        return None;
    }
    Some(if index <= 6 || index == 8 {
        TerminalTheme::Dark
    } else {
        TerminalTheme::Light
    })
}

/// Whether the terminal is dark or light (upstream `detectTerminalTheme`):
/// the reported background decides, then the reported scheme, then
/// `COLORFGBG`, then dark.
pub fn detect_terminal_theme(
    colors: &TerminalColors,
    reported: Option<TerminalTheme>,
    colorfgbg: Option<&str>,
) -> TerminalTheme {
    if let Some(background) = colors.background {
        return terminal_appearance(background, colors.foreground);
    }
    reported
        .or_else(|| detect_color_fgbg_theme(colorfgbg))
        .unwrap_or(TerminalTheme::Dark)
}

/// [`detect_terminal_theme`] from everything recorded so far (upstream
/// `getTerminalTheme`).
pub fn terminal_theme() -> TerminalTheme {
    let (colors, scheme) = {
        let state = TERMINAL_STATE
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        (state.colors.clone(), state.scheme)
    };
    let colorfgbg = std::env::var(super::ENV_COLORFGBG).ok();
    detect_terminal_theme(&colors, scheme, colorfgbg.as_deref())
}

// ============================================================================
// Recipe
// ============================================================================

#[derive(Debug, Clone, Copy)]
struct Family {
    hue: f64,
    min: f64,
    max: f64,
    slot: usize,
}

const fn family(hue: f64, min: f64, max: f64, slot: usize) -> Family {
    Family {
        hue,
        min,
        max,
        slot,
    }
}

const NEUTRAL: Family = family(231.49, 0.02, 0.08, 8);
const BLUE: Family = family(231.49, 0.1, 0.68, 4);
const GREEN: Family = family(158.68, 0.1, 0.76, 2);
const RED: Family = family(20.0, 0.1, 0.92, 1);
const YELLOW: Family = family(82.36, 0.5, 1.0, 3);
const ORANGE: Family = family(52.0, 0.12, 0.85, 3);
const VIOLET: Family = family(295.0, 0.2, 0.6, 5);
const CALAMINE: Family = family(202.43, 0.1, 0.74, 6);
const THINKING_SLATE: Family = family(231.49, 0.08, 0.2, 4);
const THINKING_BLUE: Family = family(231.49, 0.2, 0.45, 4);
const THINKING_PERIWINKLE: Family = family(263.25, 0.3, 0.6, 6);
const THINKING_VIOLET: Family = family(295.0, 0.4, 0.75, 5);
const THINKING_MAGENTA: Family = family(337.5, 0.5, 0.85, 13);
const THINKING_RED: Family = family(20.0, 0.95, 1.0, 1);

/// Token → family, in upstream declaration order.
const TOKEN_FAMILIES: &[(&str, Family)] = &[
    ("selectedBg", BLUE),
    ("searchMatchBg", ORANGE),
    ("userMessageBg", BLUE),
    ("customMessageBg", VIOLET),
    ("toolPendingBg", NEUTRAL),
    ("toolSuccessBg", GREEN),
    ("toolErrorBg", RED),
    ("text", NEUTRAL),
    ("userMessageText", NEUTRAL),
    ("customMessageText", NEUTRAL),
    ("toolTitle", NEUTRAL),
    ("syntaxOperator", NEUTRAL),
    ("syntaxPunctuation", NEUTRAL),
    ("muted", NEUTRAL),
    ("dim", NEUTRAL),
    ("thinkingText", NEUTRAL),
    ("toolOutput", NEUTRAL),
    ("mdLinkUrl", NEUTRAL),
    ("mdQuote", NEUTRAL),
    ("mdQuoteBorder", NEUTRAL),
    ("mdHr", NEUTRAL),
    ("mdCodeBlockBorder", NEUTRAL),
    ("toolDiffContext", NEUTRAL),
    ("syntaxComment", NEUTRAL),
    ("scrollbarTrack", NEUTRAL),
    ("scrollbarThumb", NEUTRAL),
    ("searchMatchText", NEUTRAL),
    ("borderMuted", NEUTRAL),
    ("accent", VIOLET),
    ("borderAccent", VIOLET),
    ("customMessageLabel", VIOLET),
    ("mdCode", VIOLET),
    ("mdListBullet", VIOLET),
    ("syntaxType", VIOLET),
    ("border", BLUE),
    ("mdLink", BLUE),
    ("syntaxKeyword", BLUE),
    ("syntaxVariable", CALAMINE),
    ("success", GREEN),
    ("mdCodeBlock", GREEN),
    ("toolDiffAdded", GREEN),
    ("bashMode", GREEN),
    ("syntaxNumber", GREEN),
    ("error", RED),
    ("toolDiffRemoved", RED),
    ("warning", YELLOW),
    ("mdHeading", YELLOW),
    ("syntaxFunction", YELLOW),
    ("syntaxString", ORANGE),
    ("thinkingOff", NEUTRAL),
    ("thinkingMinimal", THINKING_SLATE),
    ("thinkingLow", THINKING_BLUE),
    ("thinkingMedium", THINKING_PERIWINKLE),
    ("thinkingHigh", THINKING_VIOLET),
    ("thinkingXhigh", THINKING_MAGENTA),
    ("thinkingMax", THINKING_RED),
];

fn family_of(token: &str) -> Family {
    TOKEN_FAMILIES
        .iter()
        .find(|(name, _)| *name == token)
        .map_or(NEUTRAL, |(_, family)| *family)
}

/// Palette slots for tokens that would otherwise share a hue with a similar
/// token.
fn token_slot(token: &str) -> Option<usize> {
    match token {
        "syntaxString" => Some(2),
        "syntaxNumber" => Some(5),
        "searchMatchBg" => Some(3),
        _ => None,
    }
}

// ============================================================================
// Contrast levels and rules
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Level {
    Panel,
    Track,
    Thinking(u8),
    Subtle,
    Thumb,
    Readable,
    Emphasis,
    TextOnPanel,
    Text,
}

struct Curve {
    coefficients: [f64; 6],
    reachable: (f64, f64),
}

const fn curve(coefficients: [f64; 6], low: f64, high: f64) -> Curve {
    Curve {
        coefficients,
        reachable: (low, high),
    }
}

fn level_curve(level: Level, appearance: TerminalTheme) -> Curve {
    let dark = appearance == TerminalTheme::Dark;
    match level {
        Level::Panel if dark => curve(
            [0.29131, -0.39746, 2.33185, -0.85524, -1.2076, 0.86276],
            0.0,
            0.979,
        ),
        Level::Panel => curve(
            [-3.74073, 27.94549, -78.44258, 112.6798, -79.60015, 22.11277],
            0.348,
            1.0,
        ),
        Level::Track if dark => curve(
            [0.39028, -0.23015, 0.83573, 2.43829, -4.38292, 2.01582],
            0.0,
            0.946,
        ),
        Level::Track => curve(
            [
                -5.24921, 38.37322, -107.28833, 152.10005, -106.17127, 29.18061,
            ],
            0.368,
            1.0,
        ),
        Level::Thinking(0) if dark => curve(
            [0.52988, -0.05809, -0.30924, 4.63567, -6.52933, 2.89108],
            0.0,
            0.873,
        ),
        Level::Thinking(0) => curve(
            [
                -28.27749, 182.85284, -469.62416, 603.15916, -384.59976, 97.35147,
            ],
            0.51,
            1.0,
        ),
        Level::Thinking(1) if dark => curve(
            [0.55278, -0.03667, -0.45659, 4.95347, -6.90265, 3.0706],
            0.0,
            0.858,
        ),
        Level::Thinking(1) => curve(
            [
                -37.10484, 235.86282, -596.62344, 754.3633, -474.00763, 118.3551,
            ],
            0.535,
            1.0,
        ),
        Level::Thinking(2) if dark => curve(
            [0.57486, -0.01765, -0.58987, 5.25227, -7.27175, 3.25532],
            0.0,
            0.842,
        ),
        Level::Thinking(2) => curve(
            [
                -59.89653, 377.05024, -945.07843, 1182.03145, -734.96375, 181.68658,
            ],
            0.556,
            1.0,
        ),
        Level::Thinking(3) if dark => curve(
            [0.59621, -0.00062, -0.71148, 5.53588, -7.6392, 3.44606],
            0.0,
            0.827,
        ),
        Level::Thinking(3) => curve(
            [
                -72.07122,
                445.84082,
                -1099.57352,
                1353.88793,
                -829.53392,
                202.26164,
            ],
            0.58,
            1.0,
        ),
        Level::Thinking(4) if dark => curve(
            [0.61691, 0.01462, -0.82288, 5.80651, -8.00641, 3.64333],
            0.0,
            0.811,
        ),
        Level::Thinking(4) => curve(
            [
                -110.14338,
                674.21488,
                -1645.75941,
                2004.32367,
                -1215.15899,
                293.3183,
            ],
            0.6,
            1.0,
        ),
        Level::Thinking(5) if dark => curve(
            [0.63702, 0.02826, -0.92498, 6.06465, -8.37246, 3.84651],
            0.0,
            0.795,
        ),
        Level::Thinking(5) => curve(
            [
                -175.47701,
                1063.54495,
                -2570.70594,
                3098.80776,
                -1860.15527,
                444.76392,
            ],
            0.62,
            1.0,
        ),
        Level::Thinking(_) if dark => curve(
            [0.65658, 0.04044, -1.01835, 6.30989, -8.73529, 4.05439],
            0.0,
            0.779,
        ),
        Level::Thinking(_) => curve(
            [
                -183.81712,
                1094.70055,
                -2602.68539,
                3088.71276,
                -1826.91131,
                430.75931,
            ],
            0.643,
            1.0,
        ),
        Level::Subtle if dark => curve(
            [0.56762, -0.02475, -0.5383, 5.12628, -7.10931, 3.17324],
            0.0,
            0.848,
        ),
        Level::Subtle => curve(
            [
                -232.85459,
                1376.54473,
                -3249.11801,
                3827.91186,
                -2248.29472,
                526.55751,
            ],
            0.657,
            1.0,
        ),
        Level::Thumb if dark => curve(
            [0.60323, 0.00278, -0.73328, 5.57157, -7.68067, 3.46933],
            0.0,
            0.823,
        ),
        Level::Thumb => curve(
            [
                -82.89897,
                511.01355,
                -1255.98095,
                1540.76821,
                -940.68087,
                228.58523,
            ],
            0.586,
            1.0,
        ),
        Level::Readable if dark => curve(
            [0.66937, 0.04704, -1.06871, 6.43941, -8.9332, 4.17229],
            0.0,
            0.77,
        ),
        Level::Readable => curve(
            [
                -1554.52576,
                8733.56817,
                -19604.93507,
                21977.72696,
                -12300.99599,
                2749.81288,
            ],
            0.751,
            1.0,
        ),
        Level::Emphasis if dark => curve(
            [0.7303, 0.07695, -1.31626, 7.1681, -10.14436, 4.92846],
            0.0,
            0.712,
        ),
        Level::Emphasis => curve(
            [
                -4948.31942,
                26870.91986,
                -58334.48399,
                63280.17197,
                -34298.01053,
                7430.30146,
            ],
            0.811,
            1.0,
        ),
        Level::TextOnPanel if dark => curve(
            [0.86713, 0.05232, -0.89428, 4.79014, -5.5432, 1.75023],
            0.0,
            0.542,
        ),
        Level::TextOnPanel => curve(
            [
                -8570.89457,
                43954.60805,
                -90084.00702,
                92220.6791,
                -47152.15802,
                9632.27113,
            ],
            0.867,
            1.0,
        ),
        Level::Text if dark => curve(
            [0.89242, 0.02311, -0.44862, 2.34417, -0.06084, -2.63844],
            0.0,
            0.5,
        ),
        Level::Text => curve(
            [
                -2004.67048,
                6664.47299,
                -6060.70202,
                -1792.61209,
                5133.82359,
                -1939.85583,
            ],
            0.894,
            1.0,
        ),
    }
}

struct Rule {
    token: &'static str,
    on: Vec<&'static str>,
    level: Level,
}

const TOOL_PANELS: [&str; 3] = ["toolPendingBg", "toolSuccessBg", "toolErrorBg"];
const MESSAGE_PANELS: [&str; 2] = ["userMessageBg", "customMessageBg"];
const PANELS: [&str; 7] = [
    "userMessageBg",
    "toolPendingBg",
    "toolSuccessBg",
    "toolErrorBg",
    "selectedBg",
    "searchMatchBg",
    "customMessageBg",
];
const THINKING: [&str; 7] = [
    "thinkingOff",
    "thinkingMinimal",
    "thinkingLow",
    "thinkingMedium",
    "thinkingHigh",
    "thinkingXhigh",
    "thinkingMax",
];
const FOREGROUND_TOKENS: [&str; 3] = ["text", "userMessageText", "toolTitle"];
const TEXT_MINIMUM_WCAG_CONTRAST: f64 = 4.5;

fn rules() -> Vec<Rule> {
    let join = |parts: &[&[&'static str]]| -> Vec<&'static str> {
        parts.iter().flat_map(|part| part.iter().copied()).collect()
    };
    let mut rules = Vec::new();
    let mut each = |tokens: &[&'static str], on: Vec<&'static str>, level: Level| {
        for token in tokens {
            rules.push(Rule {
                token: *token,
                on: on.clone(),
                level,
            });
        }
    };
    each(&PANELS, vec!["background"], Level::Panel);
    each(&["text"], vec!["background"], Level::Text);
    each(&["text"], vec!["selectedBg"], Level::TextOnPanel);
    each(
        &["userMessageText"],
        vec!["userMessageBg"],
        Level::TextOnPanel,
    );
    each(&["toolTitle"], TOOL_PANELS.to_vec(), Level::TextOnPanel);
    each(
        &["accent", "success", "error", "warning"],
        join(&[&["background", "selectedBg"], &TOOL_PANELS]),
        Level::Readable,
    );
    each(
        &["muted"],
        join(&[
            &["background", "selectedBg", "customMessageBg"],
            &TOOL_PANELS,
        ]),
        Level::Readable,
    );
    each(
        &["dim"],
        join(&[
            &["background", "selectedBg", "customMessageBg"],
            &TOOL_PANELS,
        ]),
        Level::Subtle,
    );
    each(&["thinkingText"], vec!["background"], Level::Readable);
    each(
        &["customMessageText"],
        join(&[&["customMessageBg"], &TOOL_PANELS]),
        Level::Readable,
    );
    each(
        &["customMessageLabel"],
        join(&[
            &["background", "customMessageBg", "selectedBg"],
            &TOOL_PANELS,
        ]),
        Level::Readable,
    );
    each(
        &["toolOutput"],
        join(&[&["background"], &TOOL_PANELS]),
        Level::Readable,
    );
    each(
        &[
            "mdHeading",
            "mdLink",
            "mdLinkUrl",
            "mdCode",
            "mdQuote",
            "mdCodeBlockBorder",
            "mdListBullet",
        ],
        join(&[&["background"], &MESSAGE_PANELS]),
        Level::Readable,
    );
    each(
        &["mdCodeBlock"],
        join(&[&["background"], &MESSAGE_PANELS, &TOOL_PANELS]),
        Level::Readable,
    );
    each(
        &["toolDiffAdded", "toolDiffRemoved", "toolDiffContext"],
        join(&[&["background"], &TOOL_PANELS]),
        Level::Readable,
    );
    each(
        &[
            "syntaxComment",
            "syntaxKeyword",
            "syntaxFunction",
            "syntaxVariable",
            "syntaxString",
            "syntaxNumber",
            "syntaxType",
            "syntaxOperator",
            "syntaxPunctuation",
        ],
        join(&[&["background"], &MESSAGE_PANELS, &TOOL_PANELS]),
        Level::Readable,
    );
    each(&["searchMatchText"], vec!["searchMatchBg"], Level::Readable);
    each(
        &["bashMode", "border", "borderAccent"],
        vec!["background"],
        Level::Readable,
    );
    each(&["borderMuted"], vec!["background"], Level::Subtle);
    each(
        &["mdQuoteBorder", "mdHr"],
        join(&[&["background"], &MESSAGE_PANELS, &TOOL_PANELS]),
        Level::Readable,
    );
    each(&["scrollbarTrack"], vec!["background"], Level::Track);
    each(&["scrollbarThumb"], vec!["scrollbarTrack"], Level::Thumb);
    for (index, token) in THINKING.iter().enumerate() {
        each(&[*token], vec!["background"], Level::Thinking(index as u8));
    }
    rules
}

fn solve_order(rules: &[Rule]) -> Vec<&'static str> {
    fn visit(token: &'static str, rules: &[Rule], order: &mut Vec<&'static str>) {
        if order.contains(&token) {
            return;
        }
        for rule in rules.iter().filter(|rule| rule.token == token) {
            for surface in &rule.on {
                if *surface != "background" {
                    visit(surface, rules, order);
                }
            }
        }
        order.push(token);
    }
    let mut order = Vec::new();
    for rule in rules {
        visit(rule.token, rules, &mut order);
    }
    order
}

// ============================================================================
// Generation
// ============================================================================

/// Input for [`generate_system_theme_colors`] (upstream `SystemThemeInput`).
#[derive(Debug, Clone, Default)]
pub struct SystemThemeInput {
    /// The terminal's default foreground.
    pub foreground: Option<Rgb>,
    /// The terminal's default background.
    pub background: Option<Rgb>,
    /// ANSI colours 0-15.
    pub palette: Option<Vec<Rgb>>,
    /// Saturation multiplier, 0 (grayscale) to 1.
    pub saturation: Option<f64>,
    /// Appearance when the terminal did not report its background.
    pub appearance_hint: Option<TerminalTheme>,
}

/// The generated palette (upstream `SystemThemeColors`).
#[derive(Debug, Clone)]
pub struct SystemThemeColors {
    /// Token name → colour (`#rrggbb`, palette index, or terminal default).
    pub colors: Vec<(&'static str, ColorValue)>,
    /// Foreground tokens rendered faint (SGR 2).
    pub dim: Vec<ThemeColor>,
    /// The appearance the colours were generated for.
    pub appearance: Option<TerminalTheme>,
}

fn oklab_lightness(rgb: Rgb) -> f64 {
    rgb_to_oklch(rgb).l
}

/// WCAG 2 relative luminance.
pub fn relative_luminance(rgb: Rgb) -> f64 {
    let linear = |channel: u8| {
        let value = channel as f64 / 255.0;
        if value <= 0.04045 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * linear(rgb.0) + 0.7152 * linear(rgb.1) + 0.0722 * linear(rgb.2)
}

/// WCAG 2 contrast ratio, 1-21.
pub fn wcag_contrast(first: Rgb, second: Rgb) -> f64 {
    let a = relative_luminance(first);
    let b = relative_luminance(second);
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// Dark or light from the terminal's reported colours (upstream
/// `terminalAppearance`).
pub fn terminal_appearance(background: Rgb, foreground: Option<Rgb>) -> TerminalTheme {
    let white = (255, 255, 255);
    let black = (0, 0, 0);
    let white_contrast = wcag_contrast(white, background);
    let black_contrast = wcag_contrast(black, background);
    if let Some(foreground) = foreground {
        let foreground_l = oklab_lightness(foreground);
        let background_l = oklab_lightness(background);
        if (foreground_l - background_l).abs() > 0.05 {
            let appearance = if foreground_l > background_l {
                TerminalTheme::Dark
            } else {
                TerminalTheme::Light
            };
            let best = if appearance == TerminalTheme::Dark {
                white_contrast
            } else {
                black_contrast
            };
            if best >= TEXT_MINIMUM_WCAG_CONTRAST {
                return appearance;
            }
        }
    }
    if white_contrast >= black_contrast {
        TerminalTheme::Dark
    } else {
        TerminalTheme::Light
    }
}

fn bell_weight(lightness: f64) -> f64 {
    let gaussian = |x: f64| (-((x - 0.5).powi(2)) / (2.0 * 0.25f64.powi(2))).exp();
    (gaussian(lightness) - gaussian(0.0)) / (1.0 - gaussian(0.0))
}

fn saturation_curve(family: &Family, lightness: f64) -> f64 {
    let floor = if family.max > 0.0 {
        family.min / family.max
    } else {
        1.0
    };
    floor + (1.0 - floor) * bell_weight(lightness)
}

fn level_target(level: Level, appearance: TerminalTheme, surface_l: f64) -> Option<f64> {
    let curve = level_curve(level, appearance);
    if surface_l < curve.reachable.0 || surface_l > curve.reachable.1 {
        return None;
    }
    Some(
        curve
            .coefficients
            .iter()
            .enumerate()
            .map(|(power, coefficient)| coefficient * surface_l.powi(power as i32))
            .sum(),
    )
}

fn okhsl_color(h: f64, s: f64, l: f64) -> Rgb {
    okhsl_to_rgb(h, s.clamp(0.0, 1.0), l.clamp(0.0, 1.0))
}

#[derive(Debug, Clone, Copy)]
struct SourceColor {
    okhsl: Okhsl,
    chroma: f64,
}

fn source_of(rgb: Rgb) -> SourceColor {
    SourceColor {
        okhsl: rgb_to_okhsl(rgb),
        chroma: rgb_to_oklch(rgb).c,
    }
}

fn anchored(source: SourceColor, family: &Family, lightness: f64, saturation: f64) -> Rgb {
    let anchor = saturation_curve(family, source.okhsl.l);
    let falloff = if anchor > 0.0 {
        (saturation_curve(family, lightness) / anchor).min(1.0)
    } else {
        1.0
    };
    let color = okhsl_color(
        source.okhsl.h,
        source.okhsl.s * falloff * saturation,
        lightness,
    );
    let cap = source.chroma * falloff * saturation;
    let oklch = rgb_to_oklch(color);
    if oklch.c <= cap {
        color
    } else {
        oklch_to_rgb(Oklch {
            l: oklch.l.clamp(0.0, 1.0),
            c: cap.max(0.0),
            h: source.okhsl.h,
        })
    }
}

fn with_text_contrast(color: Rgb, surfaces: &[Rgb], lighter: bool) -> Rgb {
    let meets = |candidate: Rgb| {
        surfaces
            .iter()
            .all(|surface| wcag_contrast(candidate, *surface) >= TEXT_MINIMUM_WCAG_CONTRAST)
    };
    if meets(color) {
        return color;
    }
    let Okhsl { h, s, l } = rgb_to_okhsl(color);
    let at = |lightness: f64| okhsl_color(h, s, lightness);
    let extreme = if lighter { 1.0 } else { 0.0 };
    if !meets(at(extreme)) {
        return at(extreme);
    }
    let (mut low, mut high) = (l, extreme);
    for _ in 0..20 {
        let middle = (low + high) / 2.0;
        if meets(at(middle)) {
            high = middle;
        } else {
            low = middle;
        }
    }
    at(high)
}

fn indexed_colors(saturation: f64, appearance: Option<TerminalTheme>) -> SystemThemeColors {
    let mut colors = Vec::new();
    let mut dim = Vec::new();
    for (token, family) in TOKEN_FAMILIES {
        if PANELS.contains(token) {
            colors.push((*token, ColorValue::Reset));
            continue;
        }
        let neutral =
            family.slot == NEUTRAL.slot && family.hue == NEUTRAL.hue && family.max == NEUTRAL.max;
        let value = if !neutral && saturation > 0.0 {
            ColorValue::Index(token_slot(token).unwrap_or(family.slot) as u8)
        } else {
            ColorValue::Reset
        };
        colors.push((*token, value));
        if neutral && !FOREGROUND_TOKENS.contains(token) {
            if let Some(slot) = ThemeColor::from_key(token) {
                dim.push(slot);
            }
        }
    }
    SystemThemeColors {
        colors,
        dim,
        appearance,
    }
}

/// Generate the system theme's colours from the terminal's reported colours
/// (upstream `generateSystemThemeColors`).
pub fn generate_system_theme_colors(input: &SystemThemeInput) -> SystemThemeColors {
    let saturation = input.saturation.unwrap_or(1.0).clamp(0.0, 1.0);
    let Some(background) = input.background else {
        return indexed_colors(saturation, input.appearance_hint);
    };
    let palette: Option<Vec<SourceColor>> = input
        .palette
        .as_ref()
        .filter(|palette| palette.len() == 16)
        .map(|palette| palette.iter().copied().map(source_of).collect());
    let foreground = input.foreground;

    let appearance = terminal_appearance(background, foreground);
    let lighter = appearance == TerminalTheme::Dark;
    let extreme = if lighter { 1.0 } else { 0.0 };
    let background_l = oklab_lightness(background);
    let readable_floor = if lighter {
        Level::Readable
    } else {
        Level::Subtle
    };

    let paint = |token: &str, oklab_l: f64| -> Rgb {
        let lightness = oklab_to_okhsl_lightness(oklab_l);
        let family = family_of(token);
        match &palette {
            None => okhsl_color(
                family.hue,
                (family.min + (family.max - family.min) * bell_weight(lightness)) * saturation,
                lightness,
            ),
            Some(palette) => anchored(
                palette[token_slot(token).unwrap_or(family.slot)],
                &family,
                lightness,
                saturation,
            ),
        }
    };

    let target = |level: Level, surface_l: f64, t: f64| -> Option<f64> {
        let reached = level_target(level, appearance, surface_l);
        if reached.is_none() && t == 0.0 {
            return None;
        }
        let distance = reached.unwrap_or(extreme) - surface_l;
        let floor =
            level_target(readable_floor, appearance, surface_l).unwrap_or(extreme) - surface_l;
        let compressed = if distance.abs() > floor.abs() {
            distance - (distance - floor) * t.min(1.0)
        } else {
            distance
        };
        Some(surface_l + compressed * (1.0 - (t - 1.0).max(0.0)))
    };

    let extreme_text = if lighter { (255, 255, 255) } else { (0, 0, 0) };
    let readable = |color: Rgb| wcag_contrast(extreme_text, color) >= TEXT_MINIMUM_WCAG_CONTRAST;
    let limit_panel = |token: &str, l: f64| -> Rgb {
        let color = paint(token, l);
        if readable(color) {
            return color;
        }
        let (mut low, mut high) = (background_l, l);
        for _ in 0..20 {
            let middle = (low + high) / 2.0;
            if readable(paint(token, middle)) {
                low = middle;
            } else {
                high = middle;
            }
        }
        paint(token, low)
    };

    let rules = rules();
    let order = solve_order(&rules);

    let solve = |t: f64| -> Option<HashMap<&'static str, Rgb>> {
        let mut colors: HashMap<&'static str, Rgb> = HashMap::new();
        colors.insert("background", background);
        for token in &order {
            let mut targets = Vec::new();
            for rule in rules.iter().filter(|rule| rule.token == *token) {
                for surface in &rule.on {
                    let surface_color = colors.get(surface).copied().unwrap_or(background);
                    let value = target(rule.level, oklab_lightness(surface_color), t)?;
                    if !(0.0..=1.0).contains(&value) {
                        return None;
                    }
                    targets.push(value);
                }
            }
            let l = if lighter {
                targets.iter().copied().fold(f64::MIN, f64::max)
            } else {
                targets.iter().copied().fold(f64::MAX, f64::min)
            };
            let color = if PANELS.contains(token) {
                limit_panel(token, l)
            } else {
                paint(token, l)
            };
            colors.insert(*token, color);
        }
        Some(colors)
    };

    let mut relaxation = 0.0;
    let mut solved = solve(0.0);
    if solved.is_none() {
        let (mut low, mut high) = (0.0, 2.0);
        solved = solve(high);
        for _ in 0..20 {
            let middle = (low + high) / 2.0;
            match solve(middle) {
                Some(attempt) => {
                    high = middle;
                    solved = Some(attempt);
                }
                None => low = middle,
            }
        }
        relaxation = high;
    }
    let solved = solved.unwrap_or_default();
    let surfaces_of = |token: &str| -> Vec<Rgb> {
        rules
            .iter()
            .filter(|rule| rule.token == token)
            .flat_map(|rule| {
                rule.on
                    .iter()
                    .map(|surface| solved.get(surface).copied().unwrap_or(background))
            })
            .collect()
    };

    let mut result: Vec<(&'static str, ColorValue)> = TOKEN_FAMILIES
        .iter()
        .map(|(token, _)| {
            let value = solved.get(token).map_or(ColorValue::Reset, |color| {
                ColorValue::Hex(rgb_to_hex(*color))
            });
            (*token, value)
        })
        .collect();
    let mut set = |token: &str, value: ColorValue| {
        if let Some(entry) = result.iter_mut().find(|(name, _)| *name == token) {
            entry.1 = value;
        }
    };

    for token in FOREGROUND_TOKENS {
        let surfaces = surfaces_of(token);
        let mut text = solved.get(token).copied();
        if let Some(foreground) = foreground {
            let targets: Vec<Option<f64>> = surfaces
                .iter()
                .map(|surface| target(Level::Emphasis, oklab_lightness(*surface), relaxation))
                .collect();
            if targets
                .iter()
                .all(|value| matches!(value, Some(v) if (0.0..=1.0).contains(v)))
            {
                let values = targets.iter().flatten().copied();
                let needed = if lighter {
                    values.fold(f64::MIN, f64::max)
                } else {
                    values.fold(f64::MAX, f64::min)
                };
                let foreground_l = oklab_lightness(foreground);
                if (lighter && foreground_l >= needed) || (!lighter && foreground_l <= needed) {
                    set(token, ColorValue::Reset);
                    continue;
                }
                text = Some(anchored(
                    source_of(foreground),
                    &NEUTRAL,
                    oklab_to_okhsl_lightness(needed),
                    saturation,
                ));
            }
        }
        if let Some(text) = text {
            set(
                token,
                ColorValue::Hex(rgb_to_hex(with_text_contrast(text, &surfaces, lighter))),
            );
        }
    }
    SystemThemeColors {
        colors: result,
        dim: Vec::new(),
        appearance: Some(appearance),
    }
}

/// Build the generated palette's slot maps (foreground, background).
pub fn system_theme_slot_values(
    generated: &SystemThemeColors,
) -> (
    HashMap<ThemeColor, ColorValue>,
    HashMap<ThemeBg, ColorValue>,
) {
    let mut fg = HashMap::new();
    let mut bg = HashMap::new();
    for (token, value) in &generated.colors {
        if let Some(slot) = ThemeColor::from_key(token) {
            fg.insert(slot, value.clone());
        } else if let Some(slot) = ThemeBg::from_key(token) {
            bg.insert(slot, value.clone());
        }
    }
    (fg, bg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_report_yields_palette_indices_and_faint_neutrals() {
        let generated = generate_system_theme_colors(&SystemThemeInput::default());
        let get = |token: &str| {
            generated
                .colors
                .iter()
                .find(|(name, _)| *name == token)
                .map(|(_, value)| value.clone())
        };
        assert_eq!(get("accent"), Some(ColorValue::Index(5)));
        assert_eq!(get("selectedBg"), Some(ColorValue::Reset));
        assert_eq!(get("text"), Some(ColorValue::Reset));
        assert!(generated.dim.contains(&ThemeColor::Muted));
        assert!(!generated.dim.contains(&ThemeColor::Text));
    }

    #[test]
    fn a_dark_background_generates_light_text() {
        let generated = generate_system_theme_colors(&SystemThemeInput {
            background: Some((0x1e, 0x1e, 0x2e)),
            foreground: Some((0xcd, 0xd6, 0xf4)),
            ..SystemThemeInput::default()
        });
        assert_eq!(generated.appearance, Some(TerminalTheme::Dark));
        let accent = generated
            .colors
            .iter()
            .find(|(name, _)| *name == "accent")
            .map(|(_, value)| value.clone());
        assert!(matches!(accent, Some(ColorValue::Hex(_))), "{accent:?}");
    }

    #[test]
    fn colorfgbg_classifies_like_vim() {
        assert_eq!(
            detect_color_fgbg_theme(Some("15;0")),
            Some(TerminalTheme::Dark)
        );
        assert_eq!(
            detect_color_fgbg_theme(Some("0;15")),
            Some(TerminalTheme::Light)
        );
        assert_eq!(
            detect_color_fgbg_theme(Some("0;8")),
            Some(TerminalTheme::Dark)
        );
        assert_eq!(detect_color_fgbg_theme(Some("0;default")), None);
        assert_eq!(detect_color_fgbg_theme(Some("0;100")), None);
    }
}
