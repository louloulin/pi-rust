//! Turn an extension component's ANSI line back into themed spans.
//!
//! Upstream's `pi-tui` hands a component a `Theme` whose accessors *wrap the
//! text in SGR escapes* (`theme.fg("accent", x)` is
//! `\x1b[38;5;…m` + `x` + `\x1b[39m`), and `render(width)` returns those
//! strings. pi-rust's own pipeline is slot-based: a [`SpanStyle`] names a
//! [`ThemeColor`] slot and the App resolves it into a `ratatui` style, so a
//! buffer cell never carries an escape sequence (see
//! [`crate::utils::styled`]). A JS component's line therefore has to be
//! parsed back into spans before it is painted.
//!
//! Without that step the escapes are painted as **literal text**: `ESC` is a
//! zero-width control character to [`crate::utils::width`], so the bytes of
//! `theme.fg("accent", "hi")` land in the cell grid as
//! `[38;5;…mhi[39m`. That is the bug this module exists to fix.
//!
//! The reverse map is exact for the colours the host generated, because the
//! same [`Theme`] produces the prefixes the shim publishes as
//! `ctx.ui.theme.fg(slot, …)` (`Theme::get_fg_ansi`). A sequence the palette
//! does not know — a raw `38;5;N` an extension wrote by hand, a title-setting
//! OSC, an unterminated escape — is **dropped** rather than painted
//! literally: an uncoloured character is a smaller error than visible
//! garbage, and the text itself is never lost.

use std::collections::HashMap;

use crate::theme::{Theme, ThemeBg, ThemeColor};
use crate::utils::segments::extract_ansi_code;
use crate::utils::styled::{SpanStyle, StyledLine, StyledSpan};

/// The reverse of the palette the host hands extensions: one
/// SGR-sequence → theme-slot lookup per foreground and background slot.
///
/// Built once per frame (the palette only moves when the theme does) and
/// reused for every line of every live component.
#[derive(Debug, Clone, Default)]
pub struct PaletteSpans {
    fg: HashMap<String, ThemeColor>,
    bg: HashMap<String, ThemeBg>,
}

impl PaletteSpans {
    /// Build the lookup from a live theme.
    ///
    /// A plain theme ([`ColorMode::None`](crate::theme::ColorMode)) emits no
    /// escapes at all, so its map is empty and every line parses to plain
    /// text. The two "no such slot" fallbacks (`\x1b[39m` / `\x1b[49m`) are
    /// skipped on purpose: those are the *reset* codes, and mapping them to a
    /// slot would break `\x1b[39m` at the end of every themed run.
    pub fn from_theme(theme: &Theme) -> Self {
        if theme.is_plain() {
            return Self::default();
        }
        let mut fg = HashMap::with_capacity(ThemeColor::ALL.len());
        for slot in ThemeColor::ALL {
            let prefix = theme.get_fg_ansi(slot);
            if !prefix.is_empty() && prefix != "\x1b[39m" {
                fg.insert(prefix.to_string(), slot);
            }
        }
        let mut bg = HashMap::with_capacity(ThemeBg::ALL.len());
        for slot in ThemeBg::ALL {
            let prefix = theme.get_bg_ansi(slot);
            if !prefix.is_empty() && prefix != "\x1b[49m" {
                bg.insert(prefix.to_string(), slot);
            }
        }
        Self { fg, bg }
    }

    /// Whether the lookup knows no colours at all.
    pub fn is_empty(&self) -> bool {
        self.fg.is_empty() && self.bg.is_empty()
    }

    /// Parse one component line into styled runs.
    ///
    /// Text between escapes is grouped into the span for the style in effect;
    /// a line made only of escapes yields no spans.
    pub fn line(&self, text: &str) -> StyledLine {
        let mut spans: StyledLine = Vec::new();
        let mut style = SpanStyle::PLAIN;
        let mut run = String::new();
        let mut index = 0usize;
        while index < text.len() {
            if let Some(code) = extract_ansi_code(text, index) {
                push_run(&mut spans, &mut run, style);
                self.apply(code.code, &mut style);
                index += code.length;
                continue;
            }
            let ch = text[index..]
                .chars()
                .next()
                .expect("index is on a char boundary");
            index += ch.len_utf8();
            // A lone `ESC` (an unterminated or unsupported sequence) is
            // dropped instead of painted: it is what `strip_ansi` would do,
            // and it cannot be rendered meaningfully as a cell.
            if ch != '\u{1b}' {
                run.push(ch);
            }
        }
        push_run(&mut spans, &mut run, style);
        spans
    }

    /// Apply one escape sequence to the running style.
    fn apply(&self, code: &str, style: &mut SpanStyle) {
        if let Some(slot) = self.fg.get(code) {
            style.fg = Some(*slot);
            return;
        }
        if let Some(slot) = self.bg.get(code) {
            style.bg = Some(*slot);
            return;
        }
        let Some(params) = code
            .strip_prefix("\u{1b}[")
            .and_then(|rest| rest.strip_suffix('m'))
        else {
            // Not SGR (an OSC 8 link, an erase/erase-line sequence, a
            // cursor move): dropped. pi-rust's own OSC 8 model needs an
            // explicit `StyledSpan::link` and the extension paint path does
            // not emit links yet.
            return;
        };
        let parts: Vec<&str> = params.split(';').collect();
        let mut index = 0usize;
        while index < parts.len() {
            let value = if parts[index].is_empty() {
                0
            } else {
                parts[index].parse::<u16>().unwrap_or(u16::MAX)
            };
            match value {
                // Extended colour: `38;5;N` or `38;2;R;G;B`. Consumed whole
                // and dropped — the palette has no entry for a colour the
                // host never generated, and reading the sub-parameters as
                // separate codes would turn them into bogus attributes.
                38 | 48 => {
                    index += match parts
                        .get(index + 1)
                        .and_then(|part| part.parse::<u16>().ok())
                    {
                        Some(5) => 3,
                        Some(2) => 5,
                        _ => 1,
                    };
                    continue;
                }
                0 => *style = SpanStyle::PLAIN,
                1 => style.bold = true,
                3 => style.italic = true,
                4 => style.underline = true,
                7 => style.inverse = true,
                9 => style.strikethrough = true,
                22 => style.bold = false,
                23 => style.italic = false,
                24 => style.underline = false,
                27 => style.inverse = false,
                29 => style.strikethrough = false,
                39 => style.fg = None,
                49 => style.bg = None,
                _ => {}
            }
            index += 1;
        }
    }
}

/// Flush the pending run into `spans`, keeping a trailing blank line blank
/// (`""` never becomes a span).
fn push_run(spans: &mut StyledLine, run: &mut String, style: SpanStyle) {
    if !run.is_empty() {
        spans.push(StyledSpan::new(std::mem::take(run), style));
    }
}

/// Convenience for a one-off line: build the lookup, parse, drop it.
///
/// The per-frame paths hold a [`PaletteSpans`] instead — this is for callers
/// that render a single line outside the frame loop.
pub fn spans_from_ansi(text: &str, theme: &Theme) -> StyledLine {
    PaletteSpans::from_theme(theme).line(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::{builtin_theme, ColorMode};
    use crate::utils::styled::plain_text;

    fn theme() -> Theme {
        builtin_theme("dark", ColorMode::TrueColor).expect("built-in dark theme")
    }

    /// Parsing a themed line and re-rendering the spans has to reproduce the
    /// component's own bytes: that is what "the colours survive" means, and it
    /// stays true even where two theme slots share one colour (the reverse
    /// lookup can then only answer one of them, and the render is identical
    /// either way).
    #[test]
    fn a_themed_foreground_round_trips_byte_for_byte() {
        let theme = theme();
        let palette = PaletteSpans::from_theme(&theme);
        let text = theme.fg(ThemeColor::Accent, "hi there");
        let line = palette.line(&text);
        assert_eq!(line.len(), 1, "{line:#?}");
        assert_eq!(line[0].text, "hi there");
        assert!(line[0].style.fg.is_some(), "{line:#?}");
        assert_eq!(line[0].style.ansi(&theme, &line[0].text), text);
    }

    #[test]
    fn a_background_and_a_nested_foreground_both_survive() {
        let theme = theme();
        let palette = PaletteSpans::from_theme(&theme);
        let inner = theme.fg(ThemeColor::Text, "row");
        let text = theme.bg(ThemeBg::SelectedBg, &inner);
        let line = palette.line(&text);
        assert_eq!(plain_text(&line), "row");
        assert!(line[0].style.fg.is_some(), "{line:#?}");
        assert!(line[0].style.bg.is_some(), "{line:#?}");
        assert_eq!(line[0].style.ansi(&theme, &line[0].text), text);
    }

    #[test]
    fn attributes_and_their_resets_map_onto_the_style() {
        let theme = theme();
        let palette = PaletteSpans::from_theme(&theme);
        let text = format!(
            "{}\u{1b}[1mbold\u{1b}[22m plain\u{1b}[4mtail",
            theme.get_fg_ansi(ThemeColor::Accent),
        );
        let line = palette.line(&text);
        let mut bold = SpanStyle::fg(ThemeColor::Accent).bold();
        bold.fg = line[0].style.fg;
        let mut plain = SpanStyle::PLAIN;
        plain.fg = line[0].style.fg;
        let mut underlined = plain;
        underlined.underline = true;
        let rendered: Vec<(&str, ratatui::style::Style)> = line
            .iter()
            .map(|span| (span.text.as_str(), span.style.to_style(&theme)))
            .collect();
        assert_eq!(
            rendered,
            vec![
                ("bold", bold.to_style(&theme)),
                (" plain", plain.to_style(&theme)),
                ("tail", underlined.to_style(&theme)),
            ],
            "{line:#?}"
        );
    }

    #[test]
    fn a_reset_ends_the_run_without_leaking_the_slot() {
        let theme = theme();
        let palette = PaletteSpans::from_theme(&theme);
        let text = format!("{}red\u{1b}[0m tail", theme.fg(ThemeColor::Accent, ""));
        let line = palette.line(&text);
        assert_eq!(plain_text(&line), "red tail");
        assert_eq!(line[1].style, SpanStyle::PLAIN);
    }

    #[test]
    fn unknown_escapes_are_dropped_not_painted_as_text() {
        let theme = theme();
        let palette = PaletteSpans::from_theme(&theme);
        // A raw truecolour the palette never generated, a title OSC and a
        // non-SGR CSI (`\x1b[2J`, clear screen): every one has to disappear.
        let line = palette.line("\u{1b}[38;2;1;2;3mraw\u{1b}]0;t\u{7}\u{1b}[2Jtail");
        assert_eq!(plain_text(&line), "rawtail");
        assert_eq!(line[0].style, SpanStyle::PLAIN);
    }

    #[test]
    fn a_blank_line_stays_blank() {
        let theme = theme();
        let palette = PaletteSpans::from_theme(&theme);
        assert!(palette.line("").is_empty());
        assert!(palette.line("\u{1b}[0m").is_empty());
    }

    #[test]
    fn a_plain_theme_parses_everything_to_plain_text() {
        let theme = builtin_theme("dark", ColorMode::None).expect("plain dark theme");
        let palette = PaletteSpans::from_theme(&theme);
        assert!(palette.is_empty());
        let line = palette.line("plain \u{1b}[31mred\u{1b}[0m");
        assert_eq!(plain_text(&line), "plain red");
        assert_eq!(line[0].style, SpanStyle::PLAIN);
    }
}
